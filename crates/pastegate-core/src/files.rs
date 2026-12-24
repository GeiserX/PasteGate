use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::Deserialize;
use tempfile::NamedTempFile;
use toml_edit::{DocumentMut, Table, value};

use crate::{
    config::{Config, ConfigDoc, ConfigError, Preset},
    item::{Direction, PerDirection},
    time::{BootId, Mono, Wall, Window},
};

/// The configuration file. Every write is atomic: a reader sees the old file or
/// the new one, never a part.
#[derive(Debug, Clone)]
pub struct ConfigFile {
    path: PathBuf,
}

impl ConfigFile {
    /// Names the file. Nothing is read yet.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Reads and validates the file.
    pub fn load(&self) -> Result<Config, ConfigError> {
        fs::read_to_string(&self.path).map_err(io_error)?.parse()
    }

    /// Writes a first file, and its folder. Fails when a file is already there.
    pub fn create(&self, preset: Preset) -> Result<Config, ConfigError> {
        let text = ConfigDoc::new(preset).to_string();
        let config = text.parse()?;
        fs::create_dir_all(folder(&self.path)).map_err(io_error)?;
        write_temporary(&self.path, &text)
            .and_then(|file| Ok(file.persist_noclobber(&self.path)?))
            .and_then(|_| sync_folder(&self.path))
            .map_err(io_error)?;
        Ok(config)
    }

    /// Changes the file and keeps its comments. The new text is validated
    /// first: when it is not valid, the file stays as it was. A lock file makes
    /// the settings window and the command take turns.
    pub fn edit(&self, change: impl FnOnce(&mut ConfigDoc)) -> Result<Config, ConfigError> {
        // Every writer must find the same lock, whichever link it came through.
        let path = fs::canonicalize(&self.path).map_err(io_error)?;
        let lock = open_lock(&path).map_err(io_error)?;
        lock.lock().map_err(io_error)?;

        let text = fs::read_to_string(&path).map_err(io_error)?;
        let mut doc = ConfigDoc::parse(&text)?;
        change(&mut doc);
        let text = doc.to_string();
        let config = text.parse()?;
        replace(&path, &text).map_err(io_error)?;
        Ok(config)
    }
}

/// The file that keeps the timed windows across a restart. It is separate from
/// the configuration, which belongs to the user.
#[derive(Debug, Clone)]
pub struct StateFile {
    path: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawState {
    incoming: Option<RawWindow>,
    outgoing: Option<RawWindow>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWindow {
    opened_ms: u64,
    ends_ms: u64,
    deadline_ms: u64,
    boot: String,
}

impl RawWindow {
    fn check(self) -> Result<Window, std::num::ParseIntError> {
        Ok(Window {
            opened: Wall(self.opened_ms),
            ends: Wall(self.ends_ms),
            deadline: Mono(self.deadline_ms),
            boot: BootId(u128::from_str_radix(&self.boot, 16)?),
        })
    }
}

impl StateFile {
    /// Names the file. Nothing is read yet.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The stored windows. A missing or damaged file means no windows, because
    /// a window can only open a direction.
    pub fn load(&self) -> PerDirection<Option<Window>> {
        fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| toml_edit::de::from_str::<RawState>(&text).ok())
            .and_then(|raw| {
                Some(PerDirection {
                    incoming: raw.incoming.map(RawWindow::check).transpose().ok()?,
                    outgoing: raw.outgoing.map(RawWindow::check).transpose().ok()?,
                })
            })
            .filter(PerDirection::is_possible)
            .unwrap_or_default()
    }

    /// Replaces the stored windows.
    pub fn save(&self, windows: &PerDirection<Option<Window>>) -> io::Result<()> {
        let mut doc = DocumentMut::new();
        for (key, direction) in [
            ("incoming", Direction::Incoming),
            ("outgoing", Direction::Outgoing),
        ] {
            if let Some(window) = windows.get(direction) {
                let mut table = Table::new();
                table["opened_ms"] = value(toml_integer(window.opened.0)?);
                table["ends_ms"] = value(toml_integer(window.ends.0)?);
                table["deadline_ms"] = value(toml_integer(window.deadline.0)?);
                table["boot"] = value(format!("{:032x}", window.boot.0));
                doc.insert(key, table.into());
            }
        }
        fs::create_dir_all(folder(&self.path))?;
        replace(&self.path, &doc.to_string())
    }
}

fn toml_integer(ms: u64) -> io::Result<i64> {
    i64::try_from(ms).map_err(io::Error::other)
}

fn io_error(error: io::Error) -> ConfigError {
    if error.kind() == io::ErrorKind::NotFound {
        ConfigError::Missing
    } else {
        ConfigError::Io(error.to_string())
    }
}

/// Adds `.lock` to the whole name, so the lock is never the file itself. The
/// file is not emptied, because someone else may use that name.
fn open_lock(path: &Path) -> io::Result<File> {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(name)
}

fn folder(path: &Path) -> &Path {
    path.parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Writes next to the target, because a rename is atomic only inside one volume.
fn write_temporary(path: &Path, text: &str) -> io::Result<NamedTempFile> {
    let mut file = NamedTempFile::new_in(folder(path))?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    Ok(file)
}

fn replace(path: &Path, text: &str) -> io::Result<()> {
    // Follow a symbolic link, so that a file kept elsewhere stays linked.
    let path = &match fs::canonicalize(path) {
        Ok(target) => target,
        Err(error) if error.kind() == io::ErrorKind::NotFound => path.to_owned(),
        Err(error) => return Err(error),
    };
    let file = write_temporary(path, text)?;
    if let Ok(old) = fs::metadata(path) {
        file.as_file().set_permissions(old.permissions())?;
    }
    file.persist(path)?;
    sync_folder(path)
}

fn sync_folder(path: &Path) -> io::Result<()> {
    File::open(folder(path))?.sync_all()
}
