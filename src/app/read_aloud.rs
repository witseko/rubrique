//! Download the Phonon checkpoint on request and read selected text offline.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui::{Context, Ui};

use super::{OpenFile, RubriqueApp, char_to_byte};
use crate::document::{preview_selection, view::editor_selection};
use crate::phonon;
use crate::settings::phonon_model_folder;
use crate::settings::view::{ReadAloudInfo, SettingsGroup};
use crate::voice::{audio::Player, wav::Audio};

const MAX_SELECTION_CHARS: usize = 400;
const REPAINT_INTERVAL: Duration = Duration::from_millis(50);

/// Model download and current speech in this window.
#[derive(Default)]
pub(super) struct ReadAloud {
    state: Speech,
    download: Option<Receiver<Result<(), String>>>,
    download_error: Option<String>,
}

impl std::fmt::Debug for ReadAloud {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("ReadAloud").finish_non_exhaustive()
    }
}

/// Only one selection can be generated or played at a time.
#[derive(Default)]
enum Speech {
    #[default]
    Idle,
    Generating(Generation),
    Playing(Player),
}

/// A stopped job keeps its place until the worker has released its stream.
struct Generation {
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<Audio, String>>,
}

impl ReadAloud {
    /// Verify the model and synthesize off the UI thread.
    fn start(&mut self, ctx: &Context, text: String, model_dir: PathBuf) -> Result<(), String> {
        let helper = phonon::helper_path()?;
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("read-aloud".into())
            .spawn(move || {
                let result = phonon::speak(&helper, &model_dir, &text, &worker_cancelled);
                let _ = sender.send(result);
                ctx.request_repaint();
            })
            .map_err(|error| format!("Could not start Read aloud: {error}"))?;
        self.state = Speech::Generating(Generation { cancelled, result });
        Ok(())
    }

    /// Stop audio immediately and ask the worker to stop generating.
    pub(super) fn stop(&mut self) {
        match &self.state {
            Speech::Idle => {}
            Speech::Generating(job) => job.cancelled.store(true, Ordering::Relaxed),
            Speech::Playing(_) => self.state = Speech::Idle,
        }
    }

    /// Play finished audio only if the job is still active.
    fn poll(&mut self, ctx: &Context) -> Result<(), String> {
        match &self.state {
            Speech::Idle => {}
            Speech::Generating(job) => match job.result.try_recv() {
                Ok(audio) => {
                    let cancelled = job.cancelled.load(Ordering::Relaxed);
                    self.state = Speech::Idle;
                    if !cancelled {
                        self.state = Speech::Playing(play(audio?)?);
                        ctx.request_repaint_after(REPAINT_INTERVAL);
                    }
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(REPAINT_INTERVAL),
                Err(TryRecvError::Disconnected) => {
                    self.state = Speech::Idle;
                    return Err("Read aloud stopped before it could generate speech".into());
                }
            },
            Speech::Playing(player) if player.is_playing() => ctx.request_repaint_after(REPAINT_INTERVAL),
            Speech::Playing(_) => self.state = Speech::Idle,
        }
        Ok(())
    }
}

impl Drop for ReadAloud {
    fn drop(&mut self) {
        self.stop();
    }
}

impl ReadAloud {
    /// Report model availability and the progress of the Settings download.
    pub(super) fn info(&self) -> ReadAloudInfo<'_> {
        if self.download.is_some() {
            ReadAloudInfo::Downloading
        } else if let Err(message) = phonon::helper_path() {
            ReadAloudInfo::HelperMissing(message)
        } else if phonon_model_folder().is_some_and(|folder| phonon::is_installed(&folder)) {
            ReadAloudInfo::Installed
        } else if let Some(error) = self.download_error.as_deref() {
            ReadAloudInfo::Failed(error)
        } else {
            ReadAloudInfo::Missing
        }
    }
}

impl RubriqueApp {
    /// Start a download only from the explicit Settings action.
    pub(super) fn download_phonon(&mut self, ctx: &Context) {
        if self.read_aloud.download.is_some() {
            return;
        }
        match start_download(ctx) {
            Ok(download) => {
                self.read_aloud.download = Some(download);
                self.read_aloud.download_error = None;
            }
            Err(error) => self.read_aloud.download_error = Some(error),
        }
    }

    /// Report completion when the download worker releases its result.
    fn poll_phonon_download(&mut self) {
        let Some(download) = &self.read_aloud.download else {
            return;
        };
        let result = match download.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("The model download stopped. Try again.".into()),
        };
        self.read_aloud.download = None;
        match result {
            Ok(()) => self.show_status("Phonon is ready. Select text to read aloud.".into()),
            Err(error) => self.read_aloud.download_error = Some(error),
        }
    }

    /// Keep Stop available even while the status bar shows a message.
    pub(super) fn read_aloud_button(&mut self, ui: &mut Ui) {
        match &self.read_aloud.state {
            Speech::Generating(job) if job.cancelled.load(Ordering::Relaxed) => {
                ui.label("Stopping speech");
            }
            Speech::Generating(_) | Speech::Playing(_) => {
                if ui.button("Stop reading").clicked() {
                    self.read_aloud.stop();
                }
            }
            Speech::Idle => {
                let Some(text) = self.read_aloud_selection(ui.ctx()) else {
                    return;
                };
                let response = ui.button("Read aloud").on_hover_text("Speak the selection with local Phonon");
                if self.showing_any_preview() {
                    preview_selection::set_read_aloud_button_rect(ui.ctx(), response.rect);
                }
                if response.clicked() {
                    let selection = validate_selection(&text).map(str::to_owned);
                    if let Err(error) = selection.and_then(|text| self.start_read_aloud(ui.ctx(), text)) {
                        self.show_status(error);
                    }
                }
            }
        }
    }

    /// Get only the explicit selection in the current document.
    fn read_aloud_selection(&self, ctx: &Context) -> Option<Cow<'_, str>> {
        let OpenFile::Text { document, .. } = &self.open_file else {
            return None;
        };
        if self.app_locked() || document.is_encrypted() || self.merging.is_some() || self.block_edit.is_some() {
            return None;
        }
        let text = if self.showing_any_preview() {
            let selection = preview_selection::current(ctx)?;
            self.ask.page_rect.filter(|page| page.contains(selection.pointer))?;
            Cow::Owned(selection.text)
        } else {
            let (first, last) = editor_selection(ctx)?;
            let range = char_to_byte(&document.text, first)..char_to_byte(&document.text, last);
            Cow::Borrowed(document.text.get(range)?)
        };
        (!text.trim().is_empty()).then_some(text)
    }

    /// Open model setup if needed, or play the selection from the local model.
    fn start_read_aloud(&mut self, ctx: &Context, text: String) -> Result<(), String> {
        let model_dir = phonon_model_folder().ok_or("Could not find the settings folder for Phonon")?;
        if phonon::helper_path().is_err() || !phonon::is_installed(&model_dir) {
            self.settings_group = SettingsGroup::ReadAloud;
            self.settings_open = true;
            return Ok(());
        }
        if self.voice.is_recording() {
            return Err("Stop recording before using Read aloud".into());
        }
        self.voice.stop_playback();
        self.read_aloud.start(ctx, text, model_dir)
    }

    /// Cancel speech on lock, or when the current document becomes encrypted.
    pub(super) fn poll_read_aloud(&mut self, ctx: &Context) {
        self.poll_phonon_download();
        if self.app_locked() || self.open_file.is_encrypted() {
            self.read_aloud.stop();
        }
        if let Err(error) = self.read_aloud.poll(ctx) {
            self.show_status(error);
        }
    }
}

/// Run the download off the UI thread and wake the window when it finishes.
fn start_download(ctx: &Context) -> Result<Receiver<Result<(), String>>, String> {
    let folder = phonon_model_folder().ok_or("Could not find the settings folder for Phonon")?;
    let curl = crate::install::find_installer("curl").ok_or("Install curl to download Phonon, then try again.")?;
    let (sender, receiver) = mpsc::channel();
    let ctx = ctx.clone();
    std::thread::Builder::new()
        .name("phonon-download".into())
        .spawn(move || {
            let result = phonon::download(&curl, &folder).map_err(|error| format!("Phonon download failed: {error}"));
            let _ = sender.send(result);
            ctx.request_repaint();
        })
        .map_err(|error| format!("Could not start the Phonon download: {error}"))?;
    Ok(receiver)
}

/// Bound CPU work to a short selection and measure length in characters.
fn validate_selection(text: &str) -> Result<&str, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Select text to read aloud".into());
    }
    if text.chars().nth(MAX_SELECTION_CHARS).is_some() {
        return Err(format!("Select {MAX_SELECTION_CHARS} characters or fewer to read aloud"));
    }
    Ok(text)
}

/// Send the generated samples to the same output player as voice memos.
fn play(audio: Audio) -> Result<Player, String> {
    let player = Player::new(audio)?;
    player.try_play()?;
    Ok(player)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn validates_selected_characters() {
        assert_eq!(validate_selection("  hello  "), Ok("hello"));
        assert!(validate_selection("  ").is_err());
        assert!(validate_selection(&"é".repeat(MAX_SELECTION_CHARS)).is_ok());
        assert!(validate_selection(&"é".repeat(MAX_SELECTION_CHARS + 1)).is_err());
    }

    #[test]
    fn reports_a_missing_checkpoint() {
        assert!(phonon::verify(std::path::Path::new("/dev/null")).is_err());
    }

    #[test]
    fn lock_stops_a_pending_reading() {
        let ctx = Context::default();
        let mut app = RubriqueApp::new(&ctx, crate::settings::Settings::default(), vec![], None);
        app.settings.privacy.pin_hash = Some("test".into());
        let (_sender, result) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        app.read_aloud.state = Speech::Generating(Generation { cancelled: Arc::clone(&cancelled), result });
        app.lock_app();
        assert!(app.app_locked());
        assert!(cancelled.load(Ordering::Relaxed));
    }

    #[test]
    fn encrypted_documents_do_not_expose_selected_text() {
        use eframe::egui::{
            Id, TextEdit,
            text::{CCursor, CCursorRange},
        };
        let ctx = Context::default();
        let mut app = RubriqueApp::new(&ctx, crate::settings::Settings::default(), vec![], None);
        let path = std::path::Path::new("note.txt");
        let text = "Selected";
        let (vault, _) = crate::crypto::Vault::create("test");
        for key in [None, Some(Arc::new(vault))] {
            let encrypted = key.is_some();
            let document = crate::document::text_file::Document::missing(path, text.into(), text.into(), key);
            app.open_file = OpenFile::Text {
                document,
                preview: None,
                delimited: None,
                disk_notice: None,
                editor: None,
                source: true,
                team: None,
            };
            let id = Id::unique("rubrique-editor");
            let mut state = TextEdit::load_state(&ctx, id).unwrap_or_default();
            state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(text.len()))));
            state.store(&ctx, id);
            assert_eq!(app.read_aloud_selection(&ctx).as_deref(), (!encrypted).then_some(text));
        }
    }

    #[test]
    fn stop_ignores_a_late_worker_result() -> Result<(), String> {
        let (sender, result) = mpsc::channel();
        let mut speech = ReadAloud {
            state: Speech::Generating(Generation { cancelled: Arc::new(AtomicBool::new(false)), result }),
            download: None,
            download_error: None,
        };
        speech.stop();
        sender.send(Err("discard this result".into())).map_err(|error| error.to_string())?;
        speech.poll(&Context::default())?;
        assert!(matches!(speech.state, Speech::Idle));
        Ok(())
    }

    #[test]
    #[ignore = "requires a local Phonon checkpoint and a working playback device"]
    fn offline_phonon_playback() -> Result<(), String> {
        let model_dir =
            PathBuf::from(std::env::var_os("RUBRIQUE_PHONON_MODEL_DIR").ok_or("Set the test model directory")?);
        let text = "This is Rubrique reading the selected text with a local model.";
        let helper = PathBuf::from(std::env::var_os("RUBRIQUE_PHONON_HELPER").ok_or("Set the helper path")?);
        let started = Instant::now();
        let audio = phonon::speak(&helper, &model_dir, text, &AtomicBool::new(false))?;
        assert!(audio.samples.iter().all(|sample| sample.is_finite()));
        assert!(audio.samples.iter().any(|sample| sample.abs() > 0.01));
        let duration = crate::voice::wav::count(audio.samples.len()) / f64::from(audio.sample_rate);
        let synthesized = started.elapsed();
        let player = play(audio)?;
        while player.position_seconds() == 0.0 && started.elapsed() < synthesized + Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(player.position_seconds() > 0.0, "audio callback did not consume samples");
        let startup = started.elapsed();
        eprintln!(
            "synthesis {} ms, output started {} ms, {:.2} s audio",
            synthesized.as_millis(),
            startup.as_millis(),
            duration
        );
        let deadline = Instant::now() + Duration::from_secs_f64(duration + 2.0);
        while player.is_playing() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(!player.is_playing(), "audio did not reach the end");
        Ok(())
    }
}
