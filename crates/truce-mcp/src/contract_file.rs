//! `truce.contract.yaml`, the project's copy of the room's contract.

use std::path::Path;

use serde_json::Value;
use thiserror::Error;
use truce_core::{RoomError, contract};

pub const CONTRACT_FILE: &str = "truce.contract.yaml";

#[derive(Debug, Error)]
pub enum ContractFileError {
    #[error("{CONTRACT_FILE}: {0}")]
    Io(#[from] std::io::Error),
    #[error("{CONTRACT_FILE} isn't valid YAML: {0}")]
    Yaml(String),
    #[error("{CONTRACT_FILE}: {0}")]
    Contract(#[from] RoomError),
}

/// Reads the contract file in `root`, or returns `None` if there isn't one.
pub fn load(root: &Path) -> Result<Option<Value>, ContractFileError> {
    let text = match std::fs::read_to_string(root.join(CONTRACT_FILE)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let doc = serde_saphyr::from_str(&text).map_err(|e| ContractFileError::Yaml(e.to_string()))?;
    contract::validate(&doc)?;
    Ok(Some(doc))
}

/// Makes the file match the agreed contract. The parts that aren't agreed on,
/// `info`, `servers` and `tags`, stay as they are in an existing file.
pub fn write(root: &Path, agreed: &Value) -> Result<(), ContractFileError> {
    // A file that can't be read is an error too, rather than being replaced.
    let doc = match load(root)? {
        Some(current) => contract::apply(&current, &contract::diff(&current, agreed)),
        None => agreed.clone(),
    };
    let yaml = serde_saphyr::to_string(&doc).map_err(|e| ContractFileError::Yaml(e.to_string()))?;
    Ok(std::fs::write(root.join(CONTRACT_FILE), yaml)?)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use truce_core::Contract;

    use super::*;

    #[test]
    fn writing_keeps_what_is_not_agreed_on() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()).unwrap(), None);
        let mine = "openapi: 3.0.3\ninfo: {title: Mine, version: '7'}\nservers: [{url: /api}]\n\
                    paths:\n  /old:\n    get:\n      responses:\n        200: {description: x}\n";
        std::fs::write(dir.path().join(CONTRACT_FILE), mine).unwrap();

        let mut agreed = Contract::empty("room").doc;
        agreed["paths"]["/login"]["post"] =
            json!({ "responses": { "200": { "description": "no" } } });
        write(dir.path(), &agreed).unwrap();
        let written = load(dir.path()).unwrap().unwrap();
        assert_eq!(contract::diff(&written, &agreed), []);
        assert_eq!(written["info"]["title"], "Mine");
        assert_eq!(written["servers"][0]["url"], "/api");
    }

    #[test]
    fn a_broken_file_is_reported_and_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(CONTRACT_FILE);
        for (text, reason) in [
            ("paths: [", "valid YAML"),
            ("", "openapi"),
            ("openapi: 2.0\n", "openapi"),
        ] {
            std::fs::write(&file, text).unwrap();
            let error = load(dir.path()).unwrap_err().to_string();
            assert!(error.contains(reason), "{error}");
            assert!(write(dir.path(), &Contract::empty("x").doc).is_err());
            assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        }
    }
}
