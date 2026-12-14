//! A Home Assistant websocket session: connect, authenticate, send numbered
//! requests, read their results, and read subscribed events.

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::{tungstenite::Message, MaybeTlsStream, WebSocketStream};

use crate::ConnectorError;

pub struct Session {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    /// Size of the last message read, in bytes.
    last_len: usize,
}

fn unreachable(e: impl std::fmt::Display) -> ConnectorError {
    ConnectorError::Unreachable(e.to_string())
}

impl Session {
    pub async fn connect(url: &str, token: &str) -> Result<Self, ConnectorError> {
        let (ws, _) = tokio_tungstenite::connect_async(url).await.map_err(unreachable)?;
        let mut s = Session { ws, next_id: 1, last_len: 0 };
        let hello = s.read_json().await?;
        if hello["type"] != "auth_required" {
            return Err(ConnectorError::Source(format!("unexpected greeting: {}", hello["type"])));
        }
        s.send(json!({ "type": "auth", "access_token": token })).await?;
        let reply = s.read_json().await?;
        match reply["type"].as_str() {
            Some("auth_ok") => Ok(s),
            Some("auth_invalid") => Err(ConnectorError::Auth),
            other => Err(ConnectorError::Source(format!("unexpected auth reply: {other:?}"))),
        }
    }

    /// Send one command and wait for its result. Returns the `result` field.
    pub async fn request(&mut self, mut msg: Value) -> Result<Value, ConnectorError> {
        let id = self.next_id;
        self.next_id += 1;
        msg["id"] = json!(id);
        self.send(msg).await?;
        loop {
            let m = self.read_json().await?;
            if m["id"].as_u64() != Some(id) || m["type"] != "result" {
                continue;
            }
            if m["success"].as_bool() == Some(true) {
                return Ok(m.get("result").cloned().unwrap_or(Value::Null));
            }
            let code = m["error"]["code"].as_str().unwrap_or("unknown");
            if code == "unauthorized" {
                return Err(ConnectorError::Auth);
            }
            return Err(ConnectorError::Source(format!("{code}: {}", m["error"]["message"].as_str().unwrap_or(""))));
        }
    }

    /// Wait for the next subscribed event message and its size in bytes.
    /// Results and pongs in between are skipped.
    pub async fn next_event(&mut self) -> Result<(Value, usize), ConnectorError> {
        loop {
            let m = self.read_json().await?;
            if m["type"] == "event" {
                return Ok((m, self.last_len));
            }
        }
    }

    pub async fn close(mut self) {
        let _ = self.ws.close(None).await;
    }

    async fn send(&mut self, v: Value) -> Result<(), ConnectorError> {
        self.ws.send(Message::text(v.to_string())).await.map_err(unreachable)
    }

    async fn read_json(&mut self) -> Result<Value, ConnectorError> {
        loop {
            let msg = self
                .ws
                .next()
                .await
                .ok_or_else(|| ConnectorError::Unreachable("connection closed".into()))?
                .map_err(unreachable)?;
            match msg {
                Message::Text(t) => {
                    self.last_len = t.len();
                    return serde_json::from_str(t.as_str()).map_err(|e| ConnectorError::Source(e.to_string()))
                }
                Message::Binary(b) => {
                    self.last_len = b.len();
                    return serde_json::from_slice(&b).map_err(|e| ConnectorError::Source(e.to_string()))
                }
                Message::Close(_) => return Err(ConnectorError::Unreachable("connection closed".into())),
                _ => continue,
            }
        }
    }
}
