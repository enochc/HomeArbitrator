//! The network thread. The UI sends [`Command`]s and gets [`Event`]s back
//! through a callback that hops onto the Slint event loop, so no request ever
//! blocks the UI thread (Android kills apps that stall the main looper).
//!
//! Traffic stays minimal: the home is fetched when the app opens and when the
//! person asks, with an ETag so an unchanged home costs a `304`. Room presence
//! comes along with each of those loads (one small request). Nothing polls.

use std::sync::mpsc::{channel, Sender};
use std::thread;

use arbitrator_api::{ActionRequest, Device, DevicePatch, Duplicate, Home, Presence};

use crate::client::{Client, HomeReply};
use crate::secrets::Login;

pub enum Command {
    /// Use this server from now on and load the home.
    SetLogin(Login),
    /// Fetch the home (304 when unchanged), then presence.
    Load,
    /// Fetch presence only, quietly (no spinner, no error banner). Sent every
    /// few seconds while the People panel is open, and never otherwise.
    Presence,
    /// Have the server re-read its sources (finds new devices), then load.
    RefreshSources,
    Action { device: i64, req: ActionRequest },
    /// Change a device (hide, show, preferred route), then reload.
    Patch { device: i64, patch: DevicePatch },
    /// Fold `from` into `into`, then reload.
    Merge { into: i64, from: i64 },
    /// Say two devices are different, then reload.
    Dismiss { a: i64, b: i64 },
}

#[derive(Debug)]
pub enum Event {
    Busy(bool),
    /// A changed home and the duplicates the server now suggests.
    Home(Box<Home>, Vec<Duplicate>),
    /// The home was already current.
    Unchanged,
    Device(Box<Device>),
    /// Who is in which room, or the machine code saying why that is unknown.
    /// Never shown in the error banner: the rest of the app works without it.
    Presence(Result<Presence, String>),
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
                    if let Command::Presence = cmd {
                        let result = client.as_ref().ok_or_else(no_server).and_then(|c| c.presence());
                        emit(Event::Presence(result.map_err(|e| e.code)));
                        continue;
                    }
                    emit(Event::Busy(true));
                    let result = match cmd {
                        Command::Presence => unreachable!("handled above"),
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
                        Command::Patch { device, patch } => match &client {
                            Some(c) => c.patch_device(device, &patch).and_then(|_| load(Some(c), &mut etag, &emit)),
                            None => Err(no_server()),
                        },
                        Command::Merge { into, from } => match &client {
                            Some(c) => c.merge(into, from).and_then(|_| load(Some(c), &mut etag, &emit)),
                            None => Err(no_server()),
                        },
                        Command::Dismiss { a, b } => match &client {
                            Some(c) => c.dismiss(a, b).and_then(|_| load(Some(c), &mut etag, &emit)),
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
            // Only when the home changed, so an unchanged refresh stays one
            // small request. A server without the route just suggests nothing.
            let dups = client.duplicates().unwrap_or_else(|e| {
                log::info!("no duplicate suggestions: {}", e.code);
                Vec::new()
            });
            *etag = tag;
            emit(Event::Home(Box::new(home), dups));
        }
        HomeReply::Unchanged => emit(Event::Unchanged),
    }
    emit(Event::Presence(client.presence().map_err(|e| {
        log::info!("no room presence: {}", e.code);
        e.code
    })));
    Ok(())
}
