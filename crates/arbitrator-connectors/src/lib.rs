//! Sources that feed the house database.
//!
//! Each source implements [`Connector`], the part every source has: an id,
//! discovery and actions. What only some sources can do lives in capability
//! traits, and a connector hands out the ones it supports:
//!
//! - [`PushSource`] through [`Connector::push`]: live state changes.
//! - [`LayoutSync`] through [`Connector::layout`]: rooms, floors and device
//!   moves made in Arbitrator go back to the source.
//! - [`Assistant`] through [`Connector::assistant`]: understands sentences
//!   about its own devices.
//! - [`Household`] through [`Connector::household`]: knows who is home.
//!
//! The server holds connectors as `Arc<dyn Connector>` and never needs to
//! know which kind it is. It asks each one for a capability and skips those
//! that answer `None`, so adding a source (Bond, the Z-Wave garage
//! controller, the BLE scanners) is a new module here, implementing whichever
//! capability traits fit, plus one line where the server builds its list.
//! Everything specific to one source (Home Assistant's area and device
//! registries, its websocket commands) stays in that source's module.

use std::fmt;

use arbitrator_core::{Action, Discovery, HomePlace, LayoutChange, Outcome, OwnPhone, PhoneMove, SourcePeople, SourcePerson, SourceTraffic, StateChange};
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
    /// Carry out several actions that belong together, such as "off" for every
    /// light in a room. One result per action, in the same order. A source
    /// that can address several entities at once does, so they act together;
    /// without that they go one after another.
    async fn execute_all(&self, actions: &[Action]) -> Vec<Result<Outcome, ConnectorError>> {
        let mut results = Vec::with_capacity(actions.len());
        for a in actions {
            results.push(self.execute(a).await);
        }
        results
    }
    /// Live updates, for sources that push them. The server keeps a
    /// subscription running for each connector that answers `Some`. Sources
    /// without push are refreshed on demand.
    fn push(&self) -> Option<&dyn PushSource> {
        None
    }
    /// Layout write-back, for sources that keep their own rooms and floors.
    /// `None` when the source has none, or when write-back is turned off.
    fn layout(&self) -> Option<&dyn LayoutSync> {
        None
    }
    /// The voice assistant that comes with the source, if it has one.
    fn assistant(&self) -> Option<&dyn Assistant> {
        None
    }
    /// Who is home, for sources that follow people's phones.
    fn household(&self) -> Option<&dyn Household> {
        None
    }
}

/// A source that pushes state changes as they happen.
#[async_trait]
pub trait PushSource: Send + Sync {
    /// Sends [`Push::Subscribed`] once the subscription is in place, then a
    /// [`Push::Change`] per state change, and runs until the connection
    /// drops. The server reconnects with backoff. It relies on this returning:
    /// a source must notice a connection that died without closing.
    async fn subscribe(&self, tx: mpsc::Sender<Push>) -> Result<(), ConnectorError>;
    /// What the subscription has received so far, per entity.
    fn traffic(&self) -> SourceTraffic;
}

/// A source that takes layout changes made in Arbitrator, so rooms, floors
/// and device placement match on both sides.
///
/// The server works out which source a room, floor or device belongs to and
/// passes that source's own ids; the connector turns each [`LayoutChange`]
/// into whatever its registries need. A change a source can't express
/// answers [`ConnectorError::Unsupported`], which the server skips quietly.
#[async_trait]
pub trait LayoutSync: Send + Sync {
    /// Apply one change. Answers the new id for [`LayoutChange::CreateRoom`]
    /// and [`LayoutChange::CreateFloor`], else `None`.
    async fn apply_layout(&self, change: &LayoutChange) -> Result<Option<String>, ConnectorError>;
}

/// A source that understands sentences about its own devices.
#[async_trait]
pub trait Assistant: Send + Sync {
    /// What the assistant would do with a sentence, found out without doing
    /// it.
    async fn understands(&self, sentence: &str) -> Result<Understood, ConnectorError>;
}

/// A source that knows who is home. Someone coming or going arrives as
/// [`Push::Person`].
#[async_trait]
pub trait Household: Send + Sync {
    async fn people(&self) -> Result<SourcePeople, ConnectorError>;
    /// Make `phone` the one phone `person` is followed by, or with `None` take
    /// theirs away. Without a `person`, one called `name` is added first.
    async fn link_phone(&self, person: Option<&str>, name: &str, phone: Option<&str>) -> Result<(), ConnectorError>;
    /// Where home is, for a phone that is to notice leaving and coming home.
    async fn home_place(&self) -> Result<HomePlace, ConnectorError>;
    /// Make a phone that reports to Arbitrator known at the source, and follow
    /// `person` by it, unless they are followed by something already. Without
    /// a `person`, one with the phone's name is added.
    async fn add_phone(&self, phone: &OwnPhone, person: Option<&str>) -> Result<(), ConnectorError>;
    /// Pass on that such a phone left or came home. `false` when the source
    /// doesn't know it (any more).
    async fn phone_moved(&self, phone: &OwnPhone, to: PhoneMove) -> Result<bool, ConnectorError>;
    async fn remove_phone(&self, phone: &OwnPhone) -> Result<(), ConnectorError>;
}

/// How an assistant takes a sentence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Understood {
    /// It doesn't know the sentence, or would guess.
    No,
    /// It would only answer, or do what someone set up for this sentence.
    Answers,
    /// It would switch or change something.
    Acts,
}

/// What a subscription sends to the server.
#[derive(Debug, Clone, PartialEq)]
pub enum Push {
    /// The subscription for this source is live. After a reconnect the server
    /// refreshes, since changes made while it was down were missed.
    Subscribed(String),
    Change(StateChange),
    /// Someone came home or left.
    Person(SourcePerson),
}

#[derive(Debug, Clone)]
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
