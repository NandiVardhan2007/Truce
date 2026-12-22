use std::{collections::BTreeMap, path::Path};

use sqlx::{
    Row, Sqlite, SqlitePool, Transaction,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use truce_core::{Event, MemberId, RoomState};

use crate::{HubError, token::TokenHash};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS rooms (
    id TEXT PRIMARY KEY,
    join_hash BLOB NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS members (
    room_id TEXT NOT NULL REFERENCES rooms (id),
    member_id INTEGER NOT NULL,
    token_hash BLOB NOT NULL,
    PRIMARY KEY (room_id, member_id)
) STRICT;
CREATE TABLE IF NOT EXISTS events (
    room_id TEXT NOT NULL REFERENCES rooms (id),
    seq INTEGER NOT NULL,
    event TEXT NOT NULL,
    PRIMARY KEY (room_id, seq)
) STRICT;
";

/// A room as rebuilt from its log.
pub struct StoredRoom {
    pub join_hash: TokenHash,
    pub member_hashes: BTreeMap<MemberId, TokenHash>,
    pub state: RoomState,
}

/// The append-only event log. Rows are only ever inserted.
pub struct Store(SqlitePool);

impl Store {
    pub async fn open(path: &Path) -> Result<Self, HubError> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal);
        // SQLite allows one writer at a time, so more connections gain little.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        sqlx::raw_sql(SCHEMA).execute(&pool).await?;
        Ok(Self(pool))
    }

    pub async fn create_room(
        &self,
        room: &str,
        join_hash: TokenHash,
        creator: (MemberId, TokenHash),
        events: &[Event],
    ) -> Result<(), HubError> {
        let mut tx = self.0.begin().await?;
        sqlx::query("INSERT INTO rooms (id, join_hash) VALUES (?, ?)")
            .bind(room)
            .bind(join_hash.0.as_slice())
            .execute(&mut *tx)
            .await?;
        insert(&mut tx, room, Some(creator), events).await?;
        Ok(tx.commit().await?)
    }

    /// Saves all of `events`, and a new member's token, or nothing.
    pub async fn append(
        &self,
        room: &str,
        new_member: Option<(MemberId, TokenHash)>,
        events: &[Event],
    ) -> Result<(), HubError> {
        let mut tx = self.0.begin().await?;
        insert(&mut tx, room, new_member, events).await?;
        Ok(tx.commit().await?)
    }

    pub async fn load(&self, room: &str) -> Result<Option<StoredRoom>, HubError> {
        let Some(row) = sqlx::query("SELECT join_hash FROM rooms WHERE id = ?")
            .bind(room)
            .fetch_optional(&self.0)
            .await?
        else {
            return Ok(None);
        };
        let join_hash = hash(row.try_get(0)?)?;

        let mut member_hashes = BTreeMap::new();
        for row in sqlx::query("SELECT member_id, token_hash FROM members WHERE room_id = ?")
            .bind(room)
            .fetch_all(&self.0)
            .await?
        {
            member_hashes.insert(to_u64(row.try_get(0)?)?, hash(row.try_get(1)?)?);
        }

        let mut state = RoomState::new();
        for row in sqlx::query("SELECT event FROM events WHERE room_id = ? ORDER BY seq")
            .bind(room)
            .fetch_all(&self.0)
            .await?
        {
            let event: Event = serde_json::from_str(row.try_get(0)?).map_err(corrupt)?;
            state.apply(&event).map_err(corrupt)?;
        }
        Ok(Some(StoredRoom {
            join_hash,
            member_hashes,
            state,
        }))
    }
}

async fn insert(
    tx: &mut Transaction<'_, Sqlite>,
    room: &str,
    new_member: Option<(MemberId, TokenHash)>,
    events: &[Event],
) -> Result<(), HubError> {
    if let Some((id, token_hash)) = new_member {
        sqlx::query("INSERT INTO members (room_id, member_id, token_hash) VALUES (?, ?, ?)")
            .bind(room)
            .bind(to_i64(id)?)
            .bind(token_hash.0.as_slice())
            .execute(&mut **tx)
            .await?;
    }
    for event in events {
        sqlx::query("INSERT INTO events (room_id, seq, event) VALUES (?, ?, ?)")
            .bind(room)
            .bind(to_i64(event.seq)?)
            .bind(serde_json::to_string(event).map_err(corrupt)?)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

fn hash(bytes: &[u8]) -> Result<TokenHash, HubError> {
    Ok(TokenHash(bytes.try_into().map_err(corrupt)?))
}

fn to_i64(n: u64) -> Result<i64, HubError> {
    i64::try_from(n).map_err(corrupt)
}

fn to_u64(n: i64) -> Result<u64, HubError> {
    u64::try_from(n).map_err(corrupt)
}

fn corrupt(error: impl std::fmt::Display) -> HubError {
    HubError::Corrupt(error.to_string())
}
