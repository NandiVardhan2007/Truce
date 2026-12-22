use std::{sync::Arc, time::Duration};

use axum::{
    extract::{
        State,
        ws::{Message, Utf8Bytes, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use tokio::time::{Instant, interval, timeout};
use truce_core::{Hello, Request, RoomError, ServerFrame, protocol::MAX_CLIENT_FRAME_BYTES};

use crate::room::{Rooms, encode};

const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const PING_EVERY: Duration = Duration::from_secs(30);
const SILENCE_LIMIT: Duration = Duration::from_secs(90);

pub async fn upgrade(
    State(rooms): State<Arc<Rooms>>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    // Only browsers send `Origin`, and Truce has no web client. Without this
    // check, any web page a teammate opens could talk to a hub on localhost.
    if headers.contains_key(header::ORIGIN) {
        return (StatusCode::FORBIDDEN, "browsers can't connect to a hub").into_response();
    }
    upgrade
        .max_message_size(MAX_CLIENT_FRAME_BYTES)
        .max_frame_size(MAX_CLIENT_FRAME_BYTES)
        .on_upgrade(|socket| handle(socket, rooms))
}

async fn handle(mut socket: WebSocket, rooms: Arc<Rooms>) {
    let Ok(Some(Ok(Message::Text(text)))) = timeout(HELLO_TIMEOUT, socket.recv()).await else {
        return;
    };
    // The parse error isn't logged or returned: it could quote a token.
    let entered = match serde_json::from_str::<Hello>(&text) {
        Ok(hello) => rooms.enter(hello).await,
        Err(_) => Err(RoomError::Invalid("the first frame must be a hello".into())),
    };
    let (session, mut outbox) = match entered {
        Ok(entered) => entered,
        Err(error) => {
            tracing::info!(%error, "refused a connection");
            if let Some(text) = encode(&ServerFrame::Error { id: None, error }) {
                send(&mut socket, Message::Text(text)).await;
            }
            return;
        }
    };
    let member = session.member;
    tracing::info!(member, "connected");

    let mut ping = interval(PING_EVERY);
    let mut last_heard = Instant::now();
    loop {
        // Commands run in a branch body, never in the awaited expression, so a
        // disconnect can't cancel one halfway.
        let open = tokio::select! {
            frame = outbox.recv() => match frame {
                Some(text) => send(&mut socket, Message::Text(text)).await,
                None => false, // too slow, so the room dropped this connection
            },
            message = socket.recv() => {
                last_heard = Instant::now();
                match message {
                    Some(Ok(Message::Text(text))) => match serde_json::from_str::<Request>(&text) {
                        Ok(request) => {
                            session.run(request).await;
                            true
                        }
                        Err(error) => send(&mut socket, bad_request(&error)).await,
                    },
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => true,
                    _ => false,
                }
            },
            _ = ping.tick() => {
                last_heard.elapsed() < SILENCE_LIMIT
                    && send(&mut socket, Message::Ping(Default::default())).await
            }
        };
        if !open {
            break;
        }
    }
    session.leave().await;
    tracing::info!(member, "disconnected");
}

/// Sends one message and says whether the connection still works.
async fn send(socket: &mut WebSocket, message: Message) -> bool {
    matches!(
        timeout(SEND_TIMEOUT, socket.send(message)).await,
        Ok(Ok(()))
    )
}

fn bad_request(error: &serde_json::Error) -> Message {
    let frame = ServerFrame::Error {
        id: None,
        error: RoomError::Invalid(format!("not a valid request: {error}")),
    };
    Message::Text(encode(&frame).unwrap_or_else(|| Utf8Bytes::from_static("{}")))
}
