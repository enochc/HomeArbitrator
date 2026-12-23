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

use arbitrator_api::{
    ActionRequest, AutomationSpec, AutomationsResponse, Device, DevicePatch, Duplicate, FloorPatch, Home, Presence,
    RoomPatch,
};

use crate::client::{Client, HomeReply};
use crate::secrets::Login;
use crate::voice::{self, Exchange};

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
    /// Set (or with `None` forget) a floor's height to the next floor, then reload.
    SetFloorHeight { floor: i64, height: Option<f64> },
    /// Put a person in a room by hand, then refresh presence.
    SetPresenceRoom { beacon: String, room: String },
    /// Drop a stale phone from the People list.
    /// Walk test: note in the server's log that this phone just entered `room`.
    MarkPresence { room: String },
    ForgetPerson { beacon: String },
    /// Rename a phone by hand.
    RenamePerson { beacon: String, name: String },
    /// A push-to-talk command. Runs on its own thread, so a slow LLM answer
    /// never holds up a tap on a light. With `person` set, the scanners'
    /// room for that person goes along (one small presence request).
    Voice { text: String, person: String },
    /// Refresh the server's devices, then send `text` again.
    VoiceRefreshRetry { text: String, person: String },
    /// Read the answer gate (`None`) or open/close it. Quiet like presence:
    /// an older server without the route just hides the switch.
    Gate(Option<bool>),
    /// Fetch `/v1/automations` for the Automations view.
    LoadAutomations,
    /// Create (`id: None`) or update (`id: Some`) an Arbitrator automation.
    SaveAutomation { id: Option<String>, spec: AutomationSpec },
    /// Delete an `arbitrator_*` or legacy `homevoice_*` automation from HA.
    DeleteAutomation { id: String },
    /// Enable or disable an automation in Home Assistant.
    SetAutomationEnabled { id: String, enabled: bool },
    /// Switch a ready-made rule on or off in one room.
    SetRoomRule { room: i64, rule: String, enabled: bool },
    /// Put a light in or take it out of the "Lights follow people" rule.
    SetLightFollows { device: i64, follows: bool },
    /// Trigger an automation immediately in Home Assistant.
    RunAutomation { id: String },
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
    /// The voice thread moved on to a slower step ("refreshing").
    VoiceStatus(&'static str),
    /// A voice command finished: cards to add, newest last, what to say, and
    /// whether the reply carried out an action (so devices should reload).
    Voice { cards: Vec<Exchange>, say: String, changed: bool },
    /// Whether the model may answer any question; None when the server
    /// couldn't say.
    Gate(Option<bool>),
    /// Loaded automations response, or an error code.
    Automations(Result<Box<AutomationsResponse>, String>),
    /// Emitted after a create/update succeeds so the editor modal closes.
    AutomationSaved,
}

pub struct Worker {
    tx: Sender<Command>,
    voice_tx: Sender<Command>,
    presence_pending: Arc<AtomicBool>,
}

impl Worker {
    pub fn spawn(emit: impl Fn(Event) + Send + Sync + 'static) -> Self {
        let emit = Arc::new(emit);
        let voice_tx = spawn_voice({
            let emit = emit.clone();
            move |e| emit(e)
        });
        let emit = move |e: Event| emit(e);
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
                    if let Command::Gate(set) = cmd {
                        let result = client.as_ref().ok_or_else(no_server).and_then(|c| match set {
                            Some(open) => c.set_gate(open),
                            None => c.gate(),
                        });
                        if let Err(e) = &result {
                            log::warn!("answer gate: {} ({})", e.code, e.detail);
                        }
                        emit(Event::Gate(result.ok()));
                        continue;
                    }
                    emit(Event::Busy(true));
                    let result = match cmd {
                        Command::Presence | Command::Gate(_) => unreachable!("handled above"),
                        Command::Voice { .. } | Command::VoiceRefreshRetry { .. } => unreachable!("sent to the voice thread"),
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
                            Some(c) => c.set_presence_room(&beacon, &room).map(|_| emit_presence(c, &emit, false)),
                            None => Err(no_server()),
                        },
                        Command::MarkPresence { room } => match &client {
                            Some(c) => c.mark_presence(&room),
                            None => Err(no_server()),
                        },
                        Command::ForgetPerson { beacon } => match &client {
                            Some(c) => c.forget_person(&beacon).map(|_| emit_presence(c, &emit, false)),
                            None => Err(no_server()),
                        },
                        Command::RenamePerson { beacon, name } => match &client {
                            Some(c) => c.rename_person(&beacon, &name).map(|_| emit_presence(c, &emit, false)),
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
                        Command::SetFloorHeight { floor, height } => match &client {
                            Some(c) => c
                                .patch_floor(floor, &FloorPatch { height_m: Some(height), ..Default::default() })
                                .and_then(|_| load(Some(c), &mut etag, &emit)),
                            None => Err(no_server()),
                        },
                        Command::LoadAutomations => match &client {
                            Some(c) => {
                                emit_automations(c, &emit);
                                Ok(())
                            }
                            None => Err(no_server()),
                        },
                        Command::SaveAutomation { id, spec } => match &client {
                            Some(c) => {
                                let res = match id {
                                    Some(existing) => c.update_automation(&existing, &spec),
                                    None => c.create_automation(&spec),
                                };
                                res.map(|_| {
                                    emit(Event::AutomationSaved);
                                    emit_automations(c, &emit);
                                    let _ = load(Some(c), &mut etag, &emit);
                                })
                            }
                            None => Err(no_server()),
                        },
                        Command::DeleteAutomation { id } => match &client {
                            Some(c) => c.delete_automation(&id).map(|_| {
                                emit_automations(c, &emit);
                                let _ = load(Some(c), &mut etag, &emit);
                            }),
                            None => Err(no_server()),
                        },
                        Command::SetAutomationEnabled { id, enabled } => match &client {
                            Some(c) => c.set_automation_enabled(&id, enabled).map(|_| {
                                emit_automations(c, &emit);
                            }),
                            None => Err(no_server()),
                        },
                        Command::SetRoomRule { room, rule, enabled } => match &client {
                            Some(c) => c.set_room_rule(room, &rule, enabled).map(|_| {
                                emit_automations(c, &emit);
                            }),
                            None => Err(no_server()),
                        },
                        Command::SetLightFollows { device, follows } => match &client {
                            Some(c) => c
                                .patch_device(device, &DevicePatch { lights_follow: Some(Some(follows)), ..Default::default() })
                                .map(|_| emit_automations(c, &emit)),
                            None => Err(no_server()),
                        },
                        Command::RunAutomation { id } => match &client {
                            Some(c) => c.run_automation(&id),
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
        Worker { tx, voice_tx, presence_pending }
    }

    pub fn send(&self, cmd: Command) {
        match cmd {
            Command::Voice { .. } | Command::VoiceRefreshRetry { .. } => {
                let _ = self.voice_tx.send(cmd);
                return;
            }
            Command::SetLogin(ref login) => {
                let _ = self.voice_tx.send(Command::SetLogin(login.clone()));
            }
            _ => {}
        }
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

/// The voice thread: one command at a time, each a request or two.
fn spawn_voice(emit: impl Fn(Event) + Send + 'static) -> Sender<Command> {
    let (tx, rx) = channel::<Command>();
    thread::Builder::new()
        .name("arbitrator-voice".into())
        .spawn(move || {
            let mut client: Option<Client> = None;
            for cmd in rx {
                match cmd {
                    Command::SetLogin(login) => client = Client::new(&login.url, &login.token).ok(),
                    Command::Voice { text, person } => {
                        let (card, changed) = ask(client.as_ref(), &text, &person, &emit);
                        let say = card.reply.clone();
                        emit(Event::Voice { cards: vec![card], say, changed });
                    }
                    Command::VoiceRefreshRetry { text, person } => {
                        emit(Event::VoiceStatus("refreshing"));
                        let refreshed = client.as_ref().ok_or_else(no_server).and_then(|c| c.voice_refresh());
                        let (cards, changed) = match refreshed {
                            Ok(r) => {
                                emit(Event::VoiceStatus("thinking"));
                                let (card, changed) = ask(client.as_ref(), &text, &person, &emit);
                                (vec![Exchange::note(voice::refresh_summary(&r)), card], changed)
                            }
                            Err(e) => (vec![Exchange::error("", voice_error(&e.code), &e.code)], false),
                        };
                        let say = cards.last().map(|c| c.reply.clone()).unwrap_or_default();
                        emit(Event::Voice { cards, say, changed });
                    }
                    _ => {}
                }
            }
        })
        .expect("spawn voice thread");
    tx
}

fn ask(client: Option<&Client>, text: &str, person: &str, emit: &impl Fn(Event)) -> (Exchange, bool) {
    let Some(c) = client else { return (Exchange::error(text, voice_error("no_server"), "no_server"), false) };
    // Presence failing is fine: the command just goes without a room. A
    // fresh reading also updates the room shown in the header, for free.
    let room = if person.trim().is_empty() {
        None
    } else {
        let started = Instant::now();
        let presence = c.presence().ok();
        let room = presence.as_ref().and_then(|p| voice::room_for(p, person));
        if let Some(p) = presence {
            emit(Event::Presence { result: Ok(p), latency_ms: started.elapsed().as_millis().min(u32::MAX as u128) as u32 });
        }
        room
    };
    log::info!("voice: {text:?} (room {room:?})");
    match c.voice(text, room.as_deref()) {
        Ok(r) => {
            log::info!("voice reply: ok={} source={} say={:?}", r.ok, r.source, r.say);
            let changed = r.ok && !r.action.is_empty();
            (Exchange::from_reply(text, &r, room.as_deref()), changed)
        }
        Err(e) => {
            log::warn!("voice failed: {} ({})", e.code, e.detail);
            (Exchange::error(text, voice_error(&e.code), &e.code), false)
        }
    }
}

/// Spoken, so plain English like the phone's replies.
fn voice_error(code: &str) -> String {
    match code {
        "no_server" => "Add the server and token in Settings first.".into(),
        "network" => "I can't reach the server.".into(),
        "unauthorized" => "The server didn't accept the token. Check it in Settings.".into(),
        "server_outdated" => "The server is older than this app and has no voice commands. Update Arbitrator.".into(),
        "refresh_busy" => "The server is already refreshing. Try again in a moment.".into(),
        other => format!("Something went wrong ({other})."),
    }
}

fn no_server() -> crate::client::ClientError {
    crate::client::ClientError { code: "no_server".into(), detail: "no server set".into() }
}

fn emit_presence(client: &Client, emit: &impl Fn(Event), log_err: bool) {
    let started = Instant::now();
    let result = client.presence().map_err(|e| {
        if log_err {
            log::info!("no room presence: {}", e.code);
        }
        (e.code, e.detail)
    });
    let latency_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
    emit(Event::Presence { result, latency_ms });
}

fn emit_automations(c: &Client, emit: &impl Fn(Event)) {
    match c.automations() {
        Ok(data) => emit(Event::Automations(Ok(Box::new(data)))),
        Err(e) => {
            log::warn!("automations: {} ({})", e.code, e.detail);
            emit(Event::Automations(Err(e.code)));
        }
    }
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
    emit_presence(client, emit, true);
    Ok(())
}
