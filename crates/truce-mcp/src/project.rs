//! A project's Truce files: `truce.toml`, which is shared through git, and
//! `.truce/credentials.toml`, which never leaves this machine.

use std::path::{Path, PathBuf};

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
    #[error("can't read {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    // The parser's message is left out because it quotes the file, which may
    // hold a token.
    #[error("{0} isn't valid; run `truce join` again")]
    Invalid(PathBuf),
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
}

fn read<T: DeserializeOwned>(path: PathBuf) -> Result<T, ProjectError> {
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).map_err(|_| ProjectError::Invalid(path)),
        Err(source) => Err(ProjectError::Read { path, source }),
    }
}
