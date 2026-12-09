//! Write a local file reference to the desktop clipboard.

use super::RubriqueApp;
use std::fmt;
use std::path::{Path, PathBuf};

/// Keep the file clipboard open while X11 serves paste requests.
#[derive(Default)]
pub(super) struct FileClipboard(Option<arboard::Clipboard>);

impl fmt::Debug for FileClipboard {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("FileClipboard").field("open", &self.0.is_some()).finish()
    }
}

impl FileClipboard {
    /// Open the desktop clipboard if necessary and write a file list to it.
    fn copy(&mut self, path: &Path) -> Result<(), String> {
        let path = clipboard_path(path)?;
        let clipboard = match &mut self.0 {
            Some(clipboard) => clipboard,
            None => self.0.insert(arboard::Clipboard::new().map_err(|error| error.to_string())?),
        };
        clipboard.set().file_list(&[path]).map_err(|error| error.to_string())
    }
}

impl RubriqueApp {
    /// Copy the file for pasting in another app and report the result.
    pub(super) fn copy_file(&mut self, path: &Path) {
        let message = match self.file_clipboard.copy(path) {
            Ok(()) => "File copied to clipboard".into(),
            Err(error) => format!("Could not copy file: {error}"),
        };
        self.show_status(message);
    }
}

/// Validate the file before taking ownership of the system clipboard.
fn clipboard_path(path: &Path) -> Result<PathBuf, String> {
    if crate::remote::is_mirror(path) {
        return Err("only local files can be copied".into());
    }
    // arboard resolves symlinks. Reject a link so Copy File cannot copy its target by mistake.
    let metadata = path.symlink_metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file() {
        return Err("select a regular file".into());
    }
    let path = path.canonicalize().map_err(|error| error.to_string())?;
    if crate::remote::is_mirror(&path) {
        return Err("only local files can be copied".into());
    }
    // The macOS clipboard backend constructs an NSString from the path.
    if cfg!(target_os = "macos") && path.to_str().is_none() {
        return Err("the file name cannot be represented on this clipboard".into());
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::{FileClipboard, clipboard_path};
    use crate::test_support::TempFolder;

    #[test]
    fn keeps_the_file_name_for_the_clipboard() {
        let folder = TempFolder::new();
        let file = folder.write("café #1%.md", "contents");
        assert_eq!(clipboard_path(&file).unwrap(), file);
    }

    #[test]
    fn leaves_the_clipboard_alone_for_missing_files_and_folders() {
        let folder = TempFolder::new();
        let mut clipboard = FileClipboard::default();
        assert!(clipboard.copy(&folder.path().join("missing.md")).is_err());
        assert!(clipboard.copy(folder.path()).is_err());
        assert!(clipboard.0.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn leaves_the_clipboard_alone_for_file_symlinks() {
        let folder = TempFolder::new();
        let file = folder.write("file.md", "contents");
        let link = folder.path().join("link.md");
        std::os::unix::fs::symlink(&file, &link).unwrap();

        let mut clipboard = FileClipboard::default();
        assert!(clipboard.copy(&link).is_err());
        assert!(clipboard.0.is_none());
    }
}
