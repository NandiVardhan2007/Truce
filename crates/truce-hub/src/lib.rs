//! The shared room server: one WebSocket endpoint, `/ws`, over a SQLite log.

mod room;
mod socket;
mod store;
mod token;

use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use axum::{Router, routing::get};
use thiserror::Error;
use tokio::net::TcpListener;
use truce_core::Secret;

pub use token::new_token;

const MIN_CREATE_KEY_CHARS: usize = 16;

pub struct Config {
    pub database: PathBuf,
    /// When set, creating a room needs this key.
    pub create_key: Option<Secret>,
}

#[derive(Debug, Error)]
pub enum HubError {
    #[error(
        "{0} is reachable from other machines, so creating rooms needs a key; set TRUCE_CREATE_KEY"
    )]
    CreateKeyRequired(SocketAddr),
    #[error("the create key must have at least {MIN_CREATE_KEY_CHARS} characters")]
    CreateKeyTooShort,
    #[error("database: {0}")]
    Database(#[from] sqlx::Error),
    #[error("a stored event can't be read: {0}")]
    Corrupt(String),
    #[error("system random number generator: {0}")]
    Random(#[from] getrandom::Error),
    #[error("network: {0}")]
    Io(#[from] std::io::Error),
}

/// Runs the hub on `listener` until it fails.
pub async fn serve(listener: TcpListener, config: Config) -> Result<(), HubError> {
    let address = listener.local_addr()?;
    match &config.create_key {
        None if !address.ip().is_loopback() => return Err(HubError::CreateKeyRequired(address)),
        Some(key) if key.0.chars().count() < MIN_CREATE_KEY_CHARS => {
            return Err(HubError::CreateKeyTooShort);
        }
        _ => {}
    }
    let store = store::Store::open(&config.database).await?;
    let rooms = Arc::new(room::Rooms::new(store, config.create_key));
    let app = Router::new()
        .route("/ws", get(socket::upgrade))
        .with_state(rooms);
    tracing::info!(%address, "hub is listening");
    axum::serve(listener, app).await?;
    Ok(())
}
