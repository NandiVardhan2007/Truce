//! A project's Truce files: `truce.toml`, which is shared through git, and
//! `.truce/credentials.toml`, which never leaves this machine.

use std::{
    io::Write,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use thiserror::Error;
use truce_core::Secret;

pub const CONFIG_FILE: &str = "truce.toml";
pub const CREDENTIALS_FILE: &str = ".truce/credentials.toml";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// The hub's WebSocket address, such as `ws://127.0.0.1:4180/ws`.
    pub hub: String,
    pub room: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    pub member_token: Secret,
    /// Only for the member who created the room, to let others in later.
    pub join_token: Option<Secret>,
    /// Only on the computer that runs the hub: its local address, which works
    /// even when the shared one doesn't.
    pub local_hub: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Project {
    pub root: PathBuf,
    pub config: Config,
    pub credentials: Credentials,
}

#[derive(Debug, Error)]
pub enum ProjectError {
    #[error("no {CONFIG_FILE} in {0} or the folders above it; run `truce init` or `truce join`")]
    NotFound(PathBuf),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    // The parser's message is left out because it quotes the file, which may
    // hold a token.
    #[error("{0} isn't valid")]
    Invalid(PathBuf),
    #[error("can't encode {CONFIG_FILE}: {0}")]
    Encode(#[from] toml::ser::Error),
}

impl Project {
    /// Loads the project that contains `dir`.
    pub fn find(dir: &Path) -> Result<Self, ProjectError> {
        let root = dir
            .ancestors()
            .find(|d| d.join(CONFIG_FILE).is_file())
            .ok_or_else(|| ProjectError::NotFound(dir.to_owned()))?;
        Ok(Self {
            root: root.to_owned(),
            config: read(root.join(CONFIG_FILE))?,
            credentials: read(root.join(CREDENTIALS_FILE))?,
        })
    }

    /// The hub's address from this computer.
    pub fn hub(&self) -> &str {
        let local = self.credentials.local_hub.as_ref();
        local.unwrap_or(&self.config.hub)
    }

    /// Writes both files. The token goes first: it is the part that can't be
    /// recovered.
    pub fn save(&self) -> Result<(), ProjectError> {
        private_folder(&self.root)?;

        let path = self.root.join(CREDENTIALS_FILE);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let text = toml::to_string(&self.credentials)?;
        options
            .open(&path)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .map_err(io(&path))?;

        let path = self.root.join(CONFIG_FILE);
        std::fs::write(&path, toml::to_string(&self.config)?).map_err(io(&path))
    }
}

/// Creates `.truce/`, which keeps itself out of git without touching the user's
/// .gitignore.
pub fn private_folder(root: &Path) -> Result<PathBuf, ProjectError> {
    let private = root.join(".truce");
    std::fs::create_dir_all(&private).map_err(io(&private))?;
    let ignore = private.join(".gitignore");
    std::fs::write(&ignore, "*\n").map_err(io(&ignore))?;
    Ok(private)
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> ProjectError {
    let path = path.to_owned();
    |source| ProjectError::Io { path, source }
}

/// Reads one of the two files.
pub fn read<T: DeserializeOwned>(path: PathBuf) -> Result<T, ProjectError> {
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).map_err(|_| ProjectError::Invalid(path)),
        Err(source) => Err(ProjectError::Io { path, source }),
    }
}
