//! Where PasteGate keeps its files.

use std::fs::{DirBuilder, DirEntry, File, Permissions, TryLockError};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

const LOCK: &str = "running.lock";

/// The folder of PasteGate and the files in it.
#[derive(Debug, Clone)]
pub struct Paths {
    folder: PathBuf,
}

impl Paths {
    /// The folder of this user.
    pub fn of_user() -> io::Result<Self> {
        let home = std::env::home_dir().ok_or_else(|| io::Error::other("no home folder"))?;
        Ok(Self::in_folder(
            home.join("Library/Application Support/PasteGate"),
        ))
    }

    /// Another folder, for tests.
    pub fn in_folder(folder: impl Into<PathBuf>) -> Self {
        Self {
            folder: folder.into(),
        }
    }

    /// The configuration file.
    pub fn config(&self) -> PathBuf {
        self.folder.join("config.toml")
    }

    /// The timed windows.
    pub fn state(&self) -> PathBuf {
        self.folder.join("state.toml")
    }

    /// Where the running app listens.
    pub fn socket(&self) -> PathBuf {
        self.folder.join("pastegate.sock")
    }

    /// Whether the app never ran here. The folder can exist already, because
    /// [`Paths::take`] makes it for `reset` and `check` too, with an empty lock
    /// file. So a configuration that somebody deleted never looks like this.
    pub fn is_first_run(&self) -> bool {
        let is_empty_lock = |file: io::Result<DirEntry>| {
            file.is_ok_and(|file| {
                file.file_name() == LOCK && file.metadata().is_ok_and(|data| data.len() == 0)
            })
        };
        match std::fs::read_dir(&self.folder) {
            Ok(mut files) => files.all(is_empty_lock),
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        }
    }

    /// Ends the first run, once the configuration is there.
    pub fn end_first_run(&self) -> io::Result<()> {
        std::fs::write(self.folder.join(LOCK), "The app ran here.\n")
    }

    /// Makes the folder, for this user only, and takes the lock that only one
    /// process can have. `None` means that another one has it. The lock ends with
    /// the file or with the process.
    pub fn take(&self) -> io::Result<Option<File>> {
        make_private(&self.folder)?;
        let lock = File::options()
            .create(true)
            .append(true)
            .open(self.folder.join(LOCK))?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(lock)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }
}

fn make_private(folder: &Path) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    std::fs::set_permissions(folder, Permissions::from_mode(0o700))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_process_has_the_private_folder() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = Paths::in_folder(temporary.path().join("PasteGate"));
        assert!(paths.is_first_run());
        let lock = paths.take().unwrap();
        assert!(lock.is_some());
        assert!(paths.is_first_run(), "only the lock is there");
        assert!(paths.take().unwrap().is_none());
        let mode = std::fs::metadata(&paths.folder).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o700);
        drop(lock);
        assert!(paths.take().unwrap().is_some());
    }

    #[test]
    fn a_lost_configuration_is_not_a_first_run() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = Paths::in_folder(temporary.path().join("PasteGate"));
        let lock = paths.take().unwrap();
        let file = pastegate_core::ConfigFile::new(paths.config());
        file.create(pastegate_core::Preset::default()).unwrap();
        paths.end_first_run().unwrap();
        assert!(!paths.is_first_run());
        std::fs::remove_file(paths.config()).unwrap();
        drop(lock);
        let _lock = paths.take().unwrap();
        assert!(!paths.is_first_run());
    }
}
