//! Sources that feed the house database.
//!
//! Each source implements [`Connector`]. The server holds them as
//! `Arc<dyn Connector>` and never needs to know which kind it is, so adding a
//! source (Bond, the Z-Wave garage controller, the BLE scanners) is a new
//! module here plus one line where the server builds its list.

use std::fmt;

use arbitrator_core::{Action, Discovery, LayoutChange, Outcome, SourceTraffic, StateChange};
use async_trait::async_trait;
use tokio::sync::mpsc;

pub mod home_assistant;

#[async_trait]
pub trait Connector: Send + Sync {
    /// The instance ID, e.g. `ha_main`. Stored in `sources.id`.
    fn id(&self) -> &str;
    /// The connector type, e.g. `home_assistant`. Stored in `sources.kind`.
    fn kind(&self) -> &'static str;
    /// Full list of what this source exposes. Run at start and on refresh.
    async fn discover(&self) -> Result<Discovery, ConnectorError>;
    /// Carry out one action on one of this source's entities.
    async fn execute(&self, action: &Action) -> Result<Outcome, ConnectorError>;
    /// Whether [`Connector::subscribe`] does anything. The server only keeps
    /// a subscription running for connectors that say yes.
    fn supports_push(&self) -> bool {
        false
    }
    /// Push updates. Sends [`Push::Subscribed`] once the subscription is in
    /// place, then a [`Push::Change`] per state change, and runs until the
    /// connection drops. Sources without push are refreshed on demand.
    async fn subscribe(&self, _tx: mpsc::Sender<Push>) -> Result<(), ConnectorError> {
        Err(ConnectorError::Unsupported)
    }
    /// Send a room or floor change made in Arbitrator back to the source.
    /// Answers the new floor's id for [`LayoutChange::CreateFloor`], else
    /// `None`. Sources that can't take layout changes say `Unsupported`.
    async fn change_layout(&self, _change: &LayoutChange) -> Result<Option<String>, ConnectorError> {
        Err(ConnectorError::Unsupported)
    }
    /// What the subscription has received so far, per entity. None for
    /// sources without push.
    fn traffic(&self) -> Option<SourceTraffic> {
        None
    }
}

/// What a subscription sends to the server.
#[derive(Debug, Clone, PartialEq)]
pub enum Push {
    /// The subscription for this source is live. After a reconnect the server
    /// refreshes, since changes made while it was down were missed.
    Subscribed(String),
    Change(StateChange),
}

#[derive(Debug)]
pub enum ConnectorError {
    /// Could not reach the source, or it timed out.
    Unreachable(String),
    /// The source refused our credentials.
    Auth,
    /// The source answered but not in a way we understood, or refused a request.
    Source(String),
    /// The action does not apply to this entity.
    Unsupported,
}

impl ConnectorError {
    /// Stable code for API responses and `sources.last_error`.
    pub fn code(&self) -> &'static str {
        match self {
            ConnectorError::Unreachable(_) => "source_unreachable",
            ConnectorError::Auth => "auth_failed",
            ConnectorError::Source(_) => "source_error",
            ConnectorError::Unsupported => "unsupported_action",
        }
    }
}

impl fmt::Display for ConnectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectorError::Unreachable(m) => write!(f, "source unreachable: {m}"),
            ConnectorError::Auth => write!(f, "source rejected the credentials"),
            ConnectorError::Source(m) => write!(f, "source error: {m}"),
            ConnectorError::Unsupported => write!(f, "action not supported for this entity"),
        }
    }
}

impl std::error::Error for ConnectorError {}
