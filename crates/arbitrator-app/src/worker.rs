//! The network thread. The UI sends [`Command`]s and gets [`Event`]s back
//! through a callback that hops onto the Slint event loop, so no request ever
//! blocks the UI thread (Android kills apps that stall the main looper).
//!
//! Traffic stays minimal: the home is fetched when the app opens and when the
//! person asks, with an ETag so an unchanged home costs a `304`. Nothing polls.

use std::sync::mpsc::{channel, Sender};
use std::thread;

use arbitrator_api::{ActionRequest, Device, Home};

use crate::client::{Client, HomeReply};
use crate::secrets::Login;

pub enum Command {
    /// Use this server from now on and load the home.
    SetLogin(Login),
    /// Fetch the home (304 when unchanged).
    Load,
    /// Have the server re-read its sources (finds new devices), then load.
    RefreshSources,
    Action { device: i64, req: ActionRequest },
}

#[derive(Debug)]
pub enum Event {
    Busy(bool),
    Home(Box<Home>),
    /// The home was already current.
    Unchanged,
    Device(Box<Device>),
    /// A machine code from [`crate::client::ClientError`].
    Error(String),
}

pub struct Worker {
    tx: Sender<Command>,
}

impl Worker {
    pub fn spawn(emit: impl Fn(Event) + Send + 'static) -> Self {
        let (tx, rx) = channel::<Command>();
        thread::Builder::new()
            .name("arbitrator-net".into())
            .spawn(move || {
                let mut client: Option<Client> = None;
                let mut etag: Option<String> = None;
                for cmd in rx {
                    emit(Event::Busy(true));
                    let result = match cmd {
                        Command::SetLogin(login) => {
                            etag = None;
                            client = None;
                            Client::new(&login.url, &login.token).map(|c| {
                                client = Some(c);
                            })
                            .and_then(|_| load(client.as_ref(), &mut etag, &emit))
                        }
                        Command::Load => load(client.as_ref(), &mut etag, &emit),
                        Command::RefreshSources => match &client {
                            Some(c) => c.refresh_sources().and_then(|_| load(Some(c), &mut etag, &emit)),
                            None => Err(no_server()),
                        },
                        Command::Action { device, req } => match &client {
                            Some(c) => c.action(device, &req).map(|d| emit(Event::Device(Box::new(d)))),
                            None => Err(no_server()),
                        },
                    };
                    if let Err(e) = result {
                        log::warn!("request failed: {} ({})", e.code, e.detail);
                        if e.code == arbitrator_api::codes::UNAUTHORIZED || e.code == "no_server" {
                            etag = None;
                        }
                        emit(Event::Error(e.code));
                    }
                    emit(Event::Busy(false));
                }
            })
            .expect("spawn network thread");
        Worker { tx }
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(cmd);
    }
}

fn no_server() -> crate::client::ClientError {
    crate::client::ClientError { code: "no_server".into(), detail: "no server set".into() }
}

fn load(client: Option<&Client>, etag: &mut Option<String>, emit: &impl Fn(Event)) -> Result<(), crate::client::ClientError> {
    let client = client.ok_or_else(no_server)?;
    match client.home(etag.as_deref())? {
        HomeReply::Changed { home, etag: tag } => {
            *etag = tag;
            emit(Event::Home(Box::new(home)));
        }
        HomeReply::Unchanged => emit(Event::Unchanged),
    }
    Ok(())
}
