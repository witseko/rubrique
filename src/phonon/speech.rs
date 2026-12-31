//! Run the bundled helper with private pipes for the selection and speech.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::voice::wav::Audio;

const MAX_SECONDS: usize = 120;

/// Only use the helper installed beside Rubrique, never a program from PATH.
pub fn helper_path() -> Result<PathBuf, &'static str> {
    let path = std::env::current_exe().map_err(|_| "Cannot locate Rubrique")?.with_file_name("rubrique-phonon");
    if !path.is_file() {
        return Err("Install rubrique-phonon beside Rubrique. See Read aloud in the README.");
    }
    Ok(path)
}

/// Verify all assets before passing the checkpoint to a local helper.
pub fn speak(helper: &Path, folder: &Path, text: &str, cancelled: &AtomicBool) -> Result<Audio, String> {
    super::verify(folder).map_err(|error| {
        format!("Could not verify Phonon: {error}. Move {} and download the model again.", folder.display())
    })?;
    if cancelled.load(Ordering::Relaxed) {
        return Err("Speech cancelled".into());
    }
    let mut child = Command::new(helper)
        .arg(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Could not start rubrique-phonon: {error}"))?;
    let result = synthesize(&mut child, text, cancelled);
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result.map_err(|error| format!("Could not read aloud: {error}"))
}

/// Drain stdout while monitoring the process so Stop also works during model load.
fn synthesize(child: &mut Child, text: &str, cancelled: &AtomicBool) -> io::Result<Audio> {
    child.stdin.take().ok_or_else(|| io::Error::other("missing input pipe"))?.write_all(text.as_bytes())?;
    let output = child.stdout.take().ok_or_else(|| io::Error::other("missing audio pipe"))?;
    let reader = std::thread::Builder::new().name("phonon-audio".into()).spawn(move || read_audio(output))?;
    let start = Instant::now();
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(io::Error::other("speech cancelled"));
        }
        if start.elapsed() > Duration::from_secs(180) {
            return Err(io::Error::other("speech timed out"));
        }
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(io::Error::other("Phonon could not generate speech"));
            }
            return reader.join().map_err(|_| io::Error::other("audio reader stopped"))?;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Decode a little-endian u32 sample rate followed by bounded mono f32 samples.
fn read_audio(mut input: impl Read) -> io::Result<Audio> {
    let mut header = [0; 4];
    input.read_exact(&mut header)?;
    let sample_rate = u32::from_le_bytes(header);
    if !(8000..=48000).contains(&sample_rate) {
        return Err(io::Error::other("invalid sample rate"));
    }
    let limit = sample_rate as usize * MAX_SECONDS * 4;
    let mut bytes = Vec::new();
    input.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() > limit || !bytes.len().is_multiple_of(4) {
        return Err(io::Error::other("invalid audio length"));
    }
    let mut samples = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.as_chunks::<4>().0 {
        let sample = f32::from_le_bytes(*chunk);
        if !sample.is_finite() {
            return Err(io::Error::other("invalid audio sample"));
        }
        samples.push(sample.clamp(-1.0, 1.0));
    }
    Ok(Audio { sample_rate, samples })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_the_helper_audio_before_playback() -> io::Result<()> {
        let rate = 24000_u32.to_le_bytes();
        assert!(read_audio(rate.as_slice()).is_err());
        assert!(read_audio([0; 8].as_slice()).is_err());
        assert!(read_audio([rate, f32::NAN.to_le_bytes()].concat().as_slice()).is_err());
        let bytes = [rate, 0.25_f32.to_le_bytes()].concat();
        assert!(read_audio(&bytes[..7]).is_err());
        assert_eq!(read_audio(bytes.as_slice())?, Audio { sample_rate: 24000, samples: vec![0.25] });
        Ok(())
    }
}
