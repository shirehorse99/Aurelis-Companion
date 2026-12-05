use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, State,
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::{sink::SinkExt, stream::StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, Semaphore};
use std::time::Duration;
use tracing::{debug, info, warn};

use crate::state::AppState;

const MAX_SESSIONS: usize = 16;
const MAX_MESSAGE: usize = 64 * 1024;
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// WebSocket message types for lineup editor
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LineupWsMessage {
    /// Client -> Server: Subscribe to lineup changes
    Subscribe { channel_ids: Option<Vec<String>> },
    /// Client -> Server: Unsubscribe
    Unsubscribe,
    /// Client -> Server: Save a channel override (optimistic)
    SaveOverride { override_data: serde_json::Value },
    /// Client -> Server: Delete a channel override
    DeleteOverride { channel_id: String },
    /// Client -> Server: Bulk save overrides
    BulkSaveOverrides { overrides: Vec<serde_json::Value> },
    /// Client -> Server: Assign channel numbers
    AssignNumbers { request: serde_json::Value },
    /// Client -> Server: Heartbeat
    Ping,
    /// Server -> Client: Override updated
    OverrideUpdated { channel_id: String, override_data: serde_json::Value },
    /// Server -> Client: Override deleted
    OverrideDeleted { channel_id: String },
    /// Server -> Client: Bulk overrides updated
    BulkOverridesUpdated { overrides: Vec<serde_json::Value> },
    /// Server -> Client: Channel numbers assigned
    NumbersAssigned { count: usize, changes: Vec<serde_json::Value> },
    /// Server -> Client: Error
    Error { message: String },
    /// Server -> Client: Pong
    Pong,
    /// Server -> Client: Connected confirmation
    Connected { session_id: String },
}

/// WebSocket session state
struct WsSession {
    subscribed_channels: Option<Vec<String>>,
}

/// Manages WebSocket connections for lineup editor
pub struct LineupWsManager {
    sessions: Arc<Mutex<HashMap<String, WsSession>>>,
    broadcast_tx: broadcast::Sender<LineupWsMessage>,
    slots: Arc<Semaphore>,
}

impl LineupWsManager {
    pub fn new() -> Self {
        let (broadcast_tx, _) = broadcast::channel(64);
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            broadcast_tx,
            slots: Arc::new(Semaphore::new(MAX_SESSIONS)),
        }
    }

    pub fn broadcast(&self, msg: LineupWsMessage) {
        let _ = self.broadcast_tx.send(msg);
    }

    pub fn broadcast_override_updated(&self, channel_id: String, override_data: serde_json::Value) {
        self.broadcast(LineupWsMessage::OverrideUpdated {
            channel_id,
            override_data,
        });
    }

    pub fn broadcast_override_deleted(&self, channel_id: String) {
        self.broadcast(LineupWsMessage::OverrideDeleted { channel_id });
    }

    pub fn broadcast_bulk_overrides_updated(&self, overrides: Vec<serde_json::Value>) {
        self.broadcast(LineupWsMessage::BulkOverridesUpdated { overrides });
    }

    pub fn broadcast_numbers_assigned(&self, count: usize, changes: Vec<serde_json::Value>) {
        self.broadcast(LineupWsMessage::NumbersAssigned { count, changes });
    }

    fn register_session(&self, session_id: String) {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.insert(
            session_id,
            WsSession {
                subscribed_channels: None,
            },
        );
    }

    fn unregister_session(&self, session_id: &str) {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.remove(session_id);
    }

    fn update_subscription(&self, session_id: &str, channels: Option<Vec<String>>) {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(session) = sessions.get_mut(session_id) {
            session.subscribed_channels = channels;
        }
    }
}

impl Default for LineupWsManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Handle WebSocket upgrade for lineup editor
pub async fn lineup_ws_handler(
    ws: WebSocketUpgrade,
    peer: ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    if !crate::operator_request(Some(peer), &headers) {
        return (StatusCode::FORBIDDEN, "Open the lineup from Home Assistant.").into_response();
    }
    let Ok(permit) = state.lineup_ws_manager.slots.clone().try_acquire_owned() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "Too many lineup connections.").into_response();
    };
    ws.max_message_size(MAX_MESSAGE).max_frame_size(MAX_MESSAGE).on_upgrade(move |socket| async move {
        let _permit = permit;
        handle_lineup_ws(socket, peer.0, state).await;
    })
}

async fn handle_lineup_ws(socket: WebSocket, addr: SocketAddr, state: Arc<AppState>) {
    let session_id = format!("{}-{}", addr, uuid::Uuid::new_v4().simple());
    info!(%session_id, "Lineup WebSocket connected");

    let manager = state.lineup_ws_manager();
    let (mut sender, mut receiver) = socket.split();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<LineupWsMessage>(16);
    let mut broadcast_rx = manager.broadcast_tx.subscribe();

    // Register session
    manager.register_session(session_id.clone());

    // Send connected confirmation
    let _ = tx.try_send(LineupWsMessage::Connected {
        session_id: session_id.clone(),
    });

    // Single send task that reads from both per-connection channel and manager's broadcast
    let mut send_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(msg) = rx.recv() => {
                    if let Ok(json) = serde_json::to_string(&msg) {
                        if !matches!(tokio::time::timeout(SEND_TIMEOUT, sender.send(Message::Text(json))).await, Ok(Ok(()))) {
                            break;
                        }
                    }
                }
                Ok(msg) = broadcast_rx.recv() => {
                    // Filter by subscription if needed
                    if let Ok(json) = serde_json::to_string(&msg) {
                        if !matches!(tokio::time::timeout(SEND_TIMEOUT, sender.send(Message::Text(json))).await, Ok(Ok(()))) {
                            break;
                        }
                    }
                }
                else => break,
            }
        }
    });

    // Task: handle incoming messages from client
    let manager_clone = manager.clone();
    let session_id_clone = session_id.clone();
    let mut recv_task = tokio::spawn(async move {
        while let Some(msg) = receiver.next().await {
            match msg {
                Ok(Message::Text(text)) => {
                    if let Ok(ws_msg) = serde_json::from_str::<LineupWsMessage>(&text) {
                        handle_incoming_ws_msg(ws_msg, &manager_clone, &session_id_clone, &tx);
                    }
                }
                Ok(Message::Close(_)) => {
                    debug!(%session_id_clone, "Client closed connection");
                    break;
                }
                Ok(Message::Ping(_)) => {
                    let _ = tx.try_send(LineupWsMessage::Pong);
                }
                Err(e) => {
                    warn!(%session_id_clone, error = %e, "WebSocket error");
                    break;
                }
                _ => {}
            }
        }
    });

    // Wait for any task to finish
    tokio::select! {
        _ = (&mut send_task) => recv_task.abort(),
        _ = (&mut recv_task) => send_task.abort(),
    }

    // Cleanup
    manager.unregister_session(&session_id);
    info!(%session_id, "Lineup WebSocket disconnected");
}

fn handle_incoming_ws_msg(
    msg: LineupWsMessage,
    manager: &LineupWsManager,
    session_id: &str,
    tx: &tokio::sync::mpsc::Sender<LineupWsMessage>,
) {
    match msg {
        LineupWsMessage::Subscribe { channel_ids } => {
            let count = channel_ids.as_ref().map(Vec::len);
            manager.update_subscription(session_id, channel_ids);
            debug!(%session_id, ?count, "Updated lineup subscription");
        }
        LineupWsMessage::Unsubscribe => {
            manager.update_subscription(session_id, None);
            debug!(%session_id, "Unsubscribed");
        }
        LineupWsMessage::Ping => {
            let _ = tx.try_send(LineupWsMessage::Pong);
        }
        LineupWsMessage::SaveOverride { override_data } => {
            // This is an optimistic update - the actual save goes through HTTP
            // We just broadcast the optimistic update to other clients
            if let Some(channel_id) = override_data.get("channelId").and_then(|v| v.as_str()) {
                manager.broadcast_override_updated(channel_id.to_string(), override_data);
            }
        }
        LineupWsMessage::DeleteOverride { channel_id } => {
            manager.broadcast_override_deleted(channel_id);
        }
        LineupWsMessage::BulkSaveOverrides { overrides } => {
            manager.broadcast_bulk_overrides_updated(overrides);
        }
        LineupWsMessage::AssignNumbers { request: _ } => {
            // Broadcast that numbers are being assigned
            // Actual assignment happens via HTTP
        }
        _ => {}
    }
}

/// Extension trait for AppState to access WebSocket manager
pub trait AppStateLineupWsExt {
    fn lineup_ws_manager(&self) -> Arc<LineupWsManager>;
}

impl AppStateLineupWsExt for AppState {
    fn lineup_ws_manager(&self) -> Arc<LineupWsManager> {
        self.lineup_ws_manager.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_ws_manager_broadcast() {
        let manager = LineupWsManager::new();
        manager.broadcast(LineupWsMessage::Pong);
        // Should not panic
    }
}