//! Prepare a printable copy of the active text document for the browser.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use eframe::egui::{Context, OpenUrl};

use super::{OpenFile, RubriqueApp};
use crate::explorer::paths::name_text;
use crate::explorer::tree::is_markdown_path;
use crate::markdown::blocks::parse_blocks;
use crate::markdown::html::{escape, file_url, html_body, is_html_path};
use crate::markdown::html_blocks::parse_html_blocks;
use crate::rst::{is_rst_path, parse_rst};

/// The pages opened to print during this Rubrique session.
#[derive(Debug)]
pub(super) struct PrintFolder(PathBuf);

impl PrintFolder {
    /// Create a private directory without following existing paths.
    fn new() -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("rubrique-print-{:016x}", random_id()?));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        builder.create(&path)?;
        Ok(Self(path))
    }

    /// Keep a separate copy for each print dialog so its page can be reloaded.
    fn write_page(&self, page: &str) -> io::Result<PathBuf> {
        let path = self.0.join(format!("{:016x}.html", random_id()?));
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
        if let Err(error) = file.write_all(page.as_bytes()) {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        Ok(path)
    }
}

impl Drop for PrintFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Generate a name independent of the file being printed.
fn random_id() -> io::Result<u64> {
    getrandom::u64().map_err(|error| io::Error::other(error.to_string()))
}

impl RubriqueApp {
    /// Whether the active tab can be copied to a browser print page.
    pub(super) fn can_print_document(&self) -> bool {
        !self.app_locked() && matches!(&self.open_file, OpenFile::Text { document, .. } if !document.is_encrypted())
    }

    /// Open the browser's print preview with the current text, including unsaved edits.
    pub(super) fn print_document(&mut self, ctx: &Context) {
        if !self.can_print_document() {
            return;
        }
        self.finish_block_edit();
        let OpenFile::Text { document, .. } = &self.open_file else {
            return;
        };
        let copy = print_nonce()
            .map(|nonce| print_page(&document.path, &document.text, &nonce))
            .and_then(|page| self.write_print_page(&page));
        self.settings_open = false;
        match copy {
            Ok(path) => {
                ctx.open_url(OpenUrl::new_tab(file_url(&path)));
                self.show_status("Use Print in your browser".to_string());
            }
            Err(error) => self.show_status(format!("Cannot prepare the print page: {error}")),
        }
    }

    /// Create the session's print folder when the first printable page is ready.
    fn write_print_page(&mut self, page: &str) -> io::Result<PathBuf> {
        if let Some(folder) = &self.print_folder {
            return folder.write_page(page);
        }
        let folder = PrintFolder::new()?;
        let path = folder.write_page(page)?;
        self.print_folder = Some(folder);
        Ok(path)
    }
}

/// The only script allowed on a print page. The button also works when a
/// browser suppresses the initial print dialog.
const PRINT_SCRIPT: &str = "window.addEventListener('beforeprint', () => {
    for (const section of document.querySelectorAll('details')) {
        section.open = true;
    }
});
window.addEventListener('load', () => window.print());
document.getElementById('print').addEventListener('click', () => window.print());";

/// Paper colors and line wrapping, independent of the app's selected theme.
const PRINT_STYLE: &str = "body { max-width: 760px; margin: auto; padding: 1.25rem;
  font: 11pt/1.5 system-ui, sans-serif; color: black; background: white; overflow-wrap: anywhere; }
pre { white-space: pre-wrap; tab-size: 4; }
img { max-width: 100%; height: auto; }
table { border-collapse: collapse; }
th, td { padding: .2em .5em; border: 1px solid #999; }
a { color: inherit; }
@media print {
  button, audio, video { display: none; }
  body { max-width: none; padding: 0; }
  h1, h2, h3 { break-after: avoid; }
}";

/// Generate the one-use nonce that allows the page's own style and script.
fn print_nonce() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    let mut nonce = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(nonce, "{byte:02x}");
    }
    Ok(nonce)
}

/// Reuse the built-in page renderer and escape any text shown as source.
/// The policy allows local images and Rubrique's style and script. Only the
/// renderer's fixed declarations and validated values reach style attributes.
fn print_page(path: &Path, text: &str, nonce: &str) -> String {
    let policy = format!(
        "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; style-src-attr 'unsafe-inline'; \
         img-src file:; base-uri file:; form-action 'none'"
    );
    let title = escape(&name_text(path));
    let base = path.parent().map(|folder| format!("<base href=\"{}/\">", file_url(folder))).unwrap_or_default();
    let rendered = if is_markdown_path(path) {
        html_body(&parse_blocks(text))
    } else if is_rst_path(path) {
        html_body(&parse_rst(text))
    } else if is_html_path(path) {
        html_body(&parse_html_blocks(text))
    } else {
        format!("<pre><code>{}</code></pre>", escape(text))
    };
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\n\
         <meta http-equiv=\"Content-Security-Policy\" content=\"{policy}\">\n\
         <title>{title}</title>{base}<style nonce=\"{nonce}\">{PRINT_STYLE}</style></head>\n\
         <body><button id=\"print\">Print…</button><main>{rendered}</main>\n\
         <script nonce=\"{nonce}\">{PRINT_SCRIPT}</script></body></html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Document;
    use crate::document::view::BlockEdit;
    use crate::settings::{Settings, view::SettingsAction};
    use crate::test_support::TempFolder;
    use eframe::egui::{OutputCommand, RawInput};

    const NONCE: &str = "test-print-nonce";

    #[test]
    fn plain_text_printing_escapes_the_name_and_document() {
        let page = print_page(Path::new("/notes/<report>.txt"), "\nif x < 5 {\n  log(\"safe\");\n}\n", NONCE);
        assert!(page.contains("<title>&lt;report&gt;.txt</title>"));
        assert!(page.contains("<pre><code>\nif x &lt; 5 {\n  log(&quot;safe&quot;);\n}\n</code></pre>"));
    }

    #[test]
    fn print_renders_document_markup_without_running_file_scripts() {
        let markdown = print_page(Path::new("/field notes/report.md"), "# Tides\n\n**High water**\n", NONCE);
        assert!(markdown.contains("<base href=\"file:///field%20notes/\">"));
        assert!(markdown.contains("<h1>Tides</h1>"));
        assert!(markdown.contains("<strong>High water</strong>"));

        let html = print_page(
            Path::new("/notes/report.html"),
            "<script>should_not_run()</script><h1 onclick=\"should_not_run()\">Tides</h1>",
            NONCE,
        );
        assert!(html.contains("<h1>Tides</h1>"));
        assert!(!html.contains("should_not_run"));
    }

    #[test]
    fn print_expands_collapsed_details_before_the_browser_lays_out_the_page() {
        let page = print_page(
            Path::new("/notes/report.html"),
            "<details><summary>Setup</summary><p>More information</p></details>",
            NONCE,
        );
        assert!(page.contains("<details><summary>Setup</summary>"));
        assert!(page.contains("<p>More information</p>"));
        assert!(page.contains("window.addEventListener('beforeprint'"));
        assert!(page.contains("section.open = true;"));
    }

    #[test]
    fn settings_print_uses_the_open_block_edit_without_saving_it() {
        let temp = TempFolder::new();
        let original = "# Original";
        let path = temp.write("note.md", original);
        let ctx = Context::default();
        let mut app = RubriqueApp::new(&ctx, Settings::default(), vec![], None);
        app.open_in_tab(path.clone());
        app.block_edit = Some(BlockEdit {
            index: 0,
            range: 0..original.len(),
            text: "# Current".to_string(),
            focused: false,
            cell: None,
            inserting: false,
        });

        let output = ctx.run_ui(RawInput::default(), |ui| {
            app.apply_settings_action(ui.ctx(), SettingsAction::PrintDocument, [None; 4]);
        });
        let folder = app.print_folder.as_ref().unwrap();
        let copy = fs::read_dir(&folder.0).unwrap().next().unwrap().unwrap().path();
        assert!(output.platform_output.commands.contains(&OutputCommand::OpenUrl(OpenUrl::new_tab(file_url(&copy)))));
        output.drop_without_applying_deltas();
        assert!(fs::read_to_string(copy).unwrap().contains("<h1>Current</h1>"));
        assert_eq!(fs::read_to_string(path).unwrap(), original);
    }

    #[test]
    fn settings_print_refuses_an_unlocked_encrypted_scratch() {
        use std::sync::Arc;

        let path = PathBuf::from("secret.md");
        let text = "# Secret";
        let vault = Arc::new(crate::crypto::Vault::create("print-test").0);
        let ctx = Context::default();
        let mut app = RubriqueApp::new(&ctx, Settings::default(), vec![], None);
        app.add_tab(OpenFile::Text {
            document: Document::missing(&path, text.to_string(), text.to_string(), Some(vault)),
            preview: None,
            delimited: None,
            disk_notice: None,
            editor: None,
            source: false,
            team: None,
        });

        assert!(!app.can_print_document());
        let output = ctx.run_ui(RawInput::default(), |ui| {
            app.apply_settings_action(ui.ctx(), SettingsAction::PrintDocument, [None; 4]);
        });
        assert!(!output.platform_output.commands.iter().any(|command| matches!(command, OutputCommand::OpenUrl(_))));
        output.drop_without_applying_deltas();
        assert!(app.print_folder.is_none());
    }

    #[test]
    fn print_copies_stay_separate_and_are_removed_at_exit() {
        let directory = PrintFolder::new().unwrap();
        let first = directory.write_page("first").unwrap();
        let second = directory.write_page("second").unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read_to_string(&first).unwrap(), "first");
        assert_eq!(fs::read_to_string(&second).unwrap(), "second");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let permissions = fs::metadata(&directory.0).unwrap().permissions();
            assert_eq!(permissions.mode() & 0o077, 0);
        }
        drop(directory);
        assert!(!first.exists());
        assert!(!second.exists());
    }
}
