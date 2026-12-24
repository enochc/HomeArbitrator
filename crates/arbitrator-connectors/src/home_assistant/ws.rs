//! A Home Assistant websocket session: connect, authenticate, send numbered
//! commands and read what comes back.

use std::{future::Future, time::Duration};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::{tungstenite::Message, MaybeTlsStream, WebSocketStream};

use crate::ConnectorError;

pub struct Session {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
}

fn unreachable(e: impl std::fmt::Display) -> ConnectorError {
    ConnectorError::Unreachable(e.to_string())
}

/// `f`, or [`ConnectorError::Unreachable`] if it takes longer than `limit`.
pub async fn within<T>(
    limit: Duration,
    f: impl Future<Output = Result<T, ConnectorError>>,
) -> Result<T, ConnectorError> {
    tokio::time::timeout(limit, f).await.map_err(|_| unreachable("timed out"))?
}

/// What a `result` message says: its `result` field, or the error.
pub fn answer(m: &Value) -> Result<Value, ConnectorError> {
    if m["success"].as_bool() == Some(true) {
        return Ok(m.get("result").cloned().unwrap_or(Value::Null));
    }
    let code = m["error"]["code"].as_str().unwrap_or("unknown");
    if code == "unauthorized" {
        return Err(ConnectorError::Auth);
    }
    Err(ConnectorError::Source(format!("{code}: {}", m["error"]["message"].as_str().unwrap_or(""))))
}

impl Session {
    pub async fn connect(url: &str, token: &str) -> Result<Self, ConnectorError> {
        let (ws, _) = tokio_tungstenite::connect_async(url).await.map_err(unreachable)?;
        let mut s = Session { ws, next_id: 1 };
        let (hello, _) = s.read().await?;
        if hello["type"] != "auth_required" {
            return Err(ConnectorError::Source(format!("unexpected greeting: {}", hello["type"])));
        }
        s.write(json!({ "type": "auth", "access_token": token })).await?;
        let (reply, _) = s.read().await?;
        match reply["type"].as_str() {
            Some("auth_ok") => Ok(s),
            Some("auth_invalid") => Err(ConnectorError::Auth),
            other => Err(ConnectorError::Source(format!("unexpected auth reply: {other:?}"))),
        }
    }

    /// Send one command and wait for its result. Returns the `result` field.
    pub async fn request(&mut self, msg: Value) -> Result<Value, ConnectorError> {
        let id = self.send(msg).await?;
        loop {
            let (m, _) = self.read().await?;
            if m["id"].as_u64() == Some(id) && m["type"] == "result" {
                return answer(&m);
            }
        }
    }

    /// Send one command without waiting. Its result carries the returned id.
    pub async fn send(&mut self, mut msg: Value) -> Result<u64, ConnectorError> {
        let id = self.next_id;
        self.next_id += 1;
        msg["id"] = json!(id);
        self.write(msg).await?;
        Ok(id)
    }

    /// Ask for a pong, without waiting for it.
    pub async fn ping(&mut self) -> Result<(), ConnectorError> {
        self.send(json!({ "type": "ping" })).await.map(|_| ())
    }

    pub async fn close(&mut self) {
        let _ = self.ws.close(None).await;
    }

    async fn write(&mut self, v: Value) -> Result<(), ConnectorError> {
        self.ws.send(Message::text(v.to_string())).await.map_err(unreachable)
    }

    /// The next message and its size in bytes. Nothing is lost when this is
    /// dropped before it is done.
    pub async fn read(&mut self) -> Result<(Value, usize), ConnectorError> {
        loop {
            let msg = self
                .ws
                .next()
                .await
                .ok_or_else(|| ConnectorError::Unreachable("connection closed".into()))?
                .map_err(unreachable)?;
            let (m, bytes) = match msg {
                Message::Text(t) => (serde_json::from_str(t.as_str()), t.len()),
                Message::Binary(b) => (serde_json::from_slice(&b), b.len()),
                Message::Close(_) => return Err(ConnectorError::Unreachable("connection closed".into())),
                _ => continue,
            };
            return m.map(|m| (m, bytes)).map_err(|e| ConnectorError::Source(e.to_string()));
        }
    }
}
