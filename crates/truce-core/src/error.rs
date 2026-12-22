use serde::{Deserialize, Serialize};
use thiserror::Error;

/// One clash between a requested claim and an existing one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overlap {
    pub pattern: String,
    pub held_by: String,
    pub their_pattern: String,
}

/// Why a command was refused. Sent to clients as is, so it never holds secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[serde(rename_all = "snake_case")]
pub enum RoomError {
    #[error("{0}")]
    Invalid(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("not allowed: {0}")]
    NotAllowed(String),
    #[error("{}", describe(.0))]
    ClaimOverlap(Vec<Overlap>),
    #[error("unauthorized")]
    Unauthorized,
    #[error("internal hub error")]
    Internal,
}

fn describe(overlaps: &[Overlap]) -> String {
    let clashes: Vec<String> = overlaps
        .iter()
        .map(|o| {
            format!(
                "`{}` overlaps `{}`, claimed by {}",
                o.pattern, o.their_pattern, o.held_by
            )
        })
        .collect();
    clashes.join("; ")
}

pub(crate) fn invalid<T>(why: impl Into<String>) -> Result<T, RoomError> {
    Err(RoomError::Invalid(why.into()))
}
