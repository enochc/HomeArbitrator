//! The network thread. The UI sends [`Command`]s and gets [`Event`]s back
//! through a callback that hops onto the Slint event loop, so no request ever
//! blocks the UI thread (Android kills apps that stall the main looper).
//!
//! Traffic stays minimal: the home is fetched when the app opens and when the
//! person asks, with an ETag so an unchanged home costs a `304`. Room presence
//! comes along with each of those loads (one small request). Nothing polls.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use arbitrator_api::{ActionRequest, Device, DevicePatch, Duplicate, FloorPatch, Home, Presence, RoomPatch};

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
    /// Rename a room or move it to a floor, then reload.
    PatchRoom { room: i64, patch: RoomPatch },
    /// Fold room `from` into room `into`, then reload.
    MergeRoom { into: i64, from: i64 },
    /// Make a floor and put `room` on it, then reload.
    AddFloor { name: String, house: i64, room: i64 },
    /// Set several floors' levels (reordering), then reload.
    SetLevels(Vec<(i64, i64)>),
    /// Put a person in a room by hand, then refresh presence.
    SetPresenceRoom { beacon: String, room: String },
}

#[derive(Debug)]
pub enum Event {
    Busy(bool),
    /// A changed home and the duplicates the server now suggests.
    Home(Box<Home>, Vec<Duplicate>),
    /// The home was already current.
    Unchanged,
    Device(Box<Device>),
    /// Who is in which room, or the machine code and detail saying why that is
    /// unknown, paired with round-trip latency in ms.
    /// Never shown in the error banner: the rest of the app works without it.
    Presence {
        result: Result<Presence, (String, String)>,
        latency_ms: u32,
    },
    /// A machine code from [`crate::client::ClientError`].
    Error(String),
}

pub struct Worker {
    tx: Sender<Command>,
    presence_pending: Arc<AtomicBool>,
}

impl Worker {
    pub fn spawn(emit: impl Fn(Event) + Send + 'static) -> Self {
        let (tx, rx) = channel::<Command>();
        let presence_pending = Arc::new(AtomicBool::new(false));
        let worker_pending = Arc::clone(&presence_pending);
        thread::Builder::new()
            .name("arbitrator-net".into())
            .spawn(move || {
                let mut client: Option<Client> = None;
                let mut etag: Option<String> = None;
                for cmd in rx {
                    if let Command::Presence = cmd {
                        let started = Instant::now();
                        let result = client
                            .as_ref()
                            .ok_or_else(no_server)
                            .and_then(|c| c.presence())
                            .map_err(|e| (e.code, e.detail));
                        let latency_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
                        worker_pending.store(false, Ordering::Release);
                        emit(Event::Presence { result, latency_ms });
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
                        Command::PatchRoom { room, patch } => match &client {
                            Some(c) => c.patch_room(room, &patch).and_then(|_| load(Some(c), &mut etag, &emit)),
                            None => Err(no_server()),
                        },
                        Command::MergeRoom { into, from } => match &client {
                            Some(c) => c.merge_room(into, from).and_then(|_| load(Some(c), &mut etag, &emit)),
                            None => Err(no_server()),
                        },
                        Command::AddFloor { name, house, room } => match &client {
                            Some(c) => c
                                .add_floor(&FloorPatch { name: Some(Some(name)), house_id: Some(house), ..Default::default() })
                                .and_then(|f| {
                                    c.patch_room(room, &RoomPatch { floor_id: Some(Some(f.id)), ..Default::default() })
                                })
                                .and_then(|_| load(Some(c), &mut etag, &emit)),
                            None => Err(no_server()),
                        },
                        Command::SetPresenceRoom { beacon, room } => match &client {
                            Some(c) => c.set_presence_room(&beacon, &room).map(|_| {
                                let started = Instant::now();
                                let result = c.presence().map_err(|e| (e.code, e.detail));
                                let latency_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
                                emit(Event::Presence { result, latency_ms });
                            }),
                            None => Err(no_server()),
                        },
                        Command::SetLevels(levels) => match &client {
                            Some(c) => levels
                                .iter()
                                .try_for_each(|(id, level)| {
                                    c.patch_floor(*id, &FloorPatch { level: Some(Some(*level)), ..Default::default() }).map(|_| ())
                                })
                                .and_then(|_| load(Some(c), &mut etag, &emit)),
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
        Worker { tx, presence_pending }
    }

    pub fn send(&self, cmd: Command) {
        if matches!(cmd, Command::Presence)
            && self.presence_pending.swap(true, Ordering::AcqRel)
        {
            return;
        }
        if self.tx.send(cmd).is_err() {
            self.presence_pending.store(false, Ordering::Release);
        }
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
    let started = Instant::now();
    let result = client.presence().map_err(|e| {
        log::info!("no room presence: {}", e.code);
        (e.code, e.detail)
    });
    let latency_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
    emit(Event::Presence { result, latency_ms });
    Ok(())
}
