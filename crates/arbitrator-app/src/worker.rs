//! The network thread. The UI sends [`Command`]s and gets [`Event`]s back
//! through a callback that hops onto the Slint event loop, so no request ever
//! blocks the UI thread (Android kills apps that stall the main looper).
//!
//! Traffic stays minimal: the home is fetched when the app opens and when the
//! person asks, with an ETag so an unchanged home costs a `304`. Room presence
//! comes along with each of those loads (one small request). While the app is
//! on screen the server says what changed (live.rs). Nothing polls.
//!
//! Actions run beside that thread, one at a time per device or room
//! ([`Actions`]), so a device that is slow to answer holds up only itself.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Instant;

use arbitrator_api::{
    ActionRequest, AutomationSpec, AutomationsResponse, Device, DevicePatch, Duplicate, EdgeTried, EdgeTry, FloorPatch, Home, HomePeople, JoinCode,
    Presence, RoomEdge, RoomPatch,
};

use crate::client::{no_answer, Client, ClientError, HomeReply};
use crate::live::{Live, Next};
use crate::secrets::Login;
use crate::voice::{self, Exchange};

/// What an action is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    Device(i64),
    /// All of a room's lights, as one.
    Room(i64),
}

pub enum Command {
    /// Use this server from now on and load the home.
    SetLogin(Login),
    /// Trade a code for this device's own login, at this server.
    Join { url: String, code: String },
    /// Ask for a code that lets one more device in.
    MakeCode,
    /// Fetch the home (304 when unchanged) and presence.
    Load,
    /// Back on screen after a while: fetch what changed meanwhile (or the home,
    /// when that can't be told) and presence.
    CatchUp,
    /// Back on screen: hear about changes again. Quiet.
    Follow,
    /// Fetch presence only, quietly (no spinner, no error banner). Sent every
    /// few seconds while the People panel is open, and never otherwise.
    Presence,
    /// Have the server re-read its sources (finds new devices), then load.
    RefreshSources,
    /// Do something to a device, or to a room's lights. Runs beside
    /// everything else ([`Actions`]).
    Action { target: Target, req: ActionRequest },
    /// Change a device (hide, show, preferred route), then reload.
    Patch { device: i64, patch: DevicePatch },
    /// Fold `from` into `into`, then reload.
    Merge { into: i64, from: i64 },
    /// Say two devices are different.
    Dismiss { a: i64, b: i64 },
    /// Forget every such answer, for the whole home.
    ForgetDismissed,
    /// Rename a room or move it to a floor, then reload.
    PatchRoom { room: i64, patch: RoomPatch },
    /// Fold room `from` into room `into`, then reload.
    MergeRoom { into: i64, from: i64 },
    /// Make a floor, put `room` on it if there is one, then reload.
    AddFloor { name: String, house: i64, room: Option<i64> },
    /// Set several floors' levels (reordering), then reload.
    SetLevels(Vec<(i64, i64)>),
    /// Set (or with `None` forget) a floor's height to the next floor, then reload.
    SetFloorHeight { floor: i64, height: Option<f64> },
    /// Put a person in a room by hand, then refresh presence.
    SetPresenceRoom { beacon: String, room: String },
    /// Walk test: note in the server's log that this phone just entered `room`.
    MarkPresence { room: String, beacon: Option<String> },
    UnmarkPresence { room: String },
    /// Switch a room scanner's light, then refresh presence.
    SetScannerLed { room: String, on: bool },
    /// Set where one room ends and the next begins, then refresh presence.
    SetEdge(RoomEdge),
    /// Ask what an edge would have done with the last minutes.
    TryEdge(EdgeTry),
    /// Stop warning about a room scanner, then refresh presence.
    DismissScanner { room: String },
    /// Drop a stale phone from the People list.
    ForgetPerson { beacon: String },
    /// Rename a phone by hand.
    RenamePerson { beacon: String, name: String },
    /// Ask whether `name` is home and by which phone. Quiet.
    AskHome { name: String },
    /// Follow `name` by this phone, or by none.
    PickPhone { name: String, phone: Option<String> },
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
    /// Minutes the lights stay on after the last person leaves, in every room.
    SetOffAfter { rule: String, minutes: u32 },
    /// Switch a ready-made rule on or off in one room.
    SetRoomRule { room: i64, rule: String, enabled: bool },
    /// Whether a room's lights also come on at sunset with someone there.
    SetLightsAtSunset { room: i64, on: bool },
    /// Whether a room's TV, when it is on, welcomes people in place of the lights.
    SetTvWelcome { room: i64, on: bool },
    /// Put a light in or take it out of its room's lights.
    SetLightFollows { device: i64, follows: bool },
    /// Trigger an automation immediately in Home Assistant.
    RunAutomation { id: String },
}

#[derive(Debug)]
pub enum Event {
    Busy(bool),
    /// An action on this is running (or no longer is).
    Acting(Target, bool),
    /// A changed home, and how many actions had finished when it was asked
    /// for: a device whose action finished later is newer than in here.
    Home(Box<Home>, u64),
    /// The duplicates the server suggests.
    Duplicates(Vec<Duplicate>),
    /// The server remembers that these two are different.
    Dismissed(i64, i64),
    /// Every such answer is forgotten; these are to be asked about again.
    DismissedForgotten(Vec<Duplicate>),
    /// The home was already current.
    Unchanged,
    /// The devices an action was for as they are after it, and that action's
    /// number, counting finished ones.
    Devices(Vec<Device>, u64),
    /// Devices that changed on the server, as they are now.
    Changed(Vec<Device>),
    /// This device's own login, for a code that is now used up.
    Joined(Login),
    /// A code for a new device.
    Code(JoinCode),
    /// Who is home, asked for this person, or why that can't be said.
    HomePeople(String, Result<HomePeople, String>),
    /// Who is where, after someone changed rooms.
    People(Box<Presence>),
    /// Who is in which room, or the machine code and detail saying why that is
    /// unknown, paired with round-trip latency in ms.
    /// Never shown in the error banner: the rest of the app works without it.
    Presence {
        result: Result<Presence, (String, String)>,
        latency_ms: u32,
    },
    /// The server answers again after it didn't.
    Reached,
    /// A machine code from [`crate::client::ClientError`], and its detail.
    Error { code: String, detail: String },
    /// The voice thread moved on to a slower step ("refreshing").
    VoiceStatus(&'static str),
    /// A voice command finished: cards to add, newest last, what to say, and
    /// whether the reply carried out an action (so devices should reload).
    Voice { cards: Vec<Exchange>, say: String, changed: bool },
    /// The last minutes with the saved edge and with the one asked about.
    EdgeTried(EdgeTried),
    /// Whether the model may answer any question; None when the server
    /// couldn't say.
    Gate(Option<bool>),
    /// Loaded automations response, or an error code.
    Automations(Result<Box<AutomationsResponse>, String>),
    /// Emitted after a create/update succeeds so the editor modal closes.
    AutomationSaved,
}

/// Runs actions off the network thread: in order for one device or room,
/// side by side for different ones. A thread lives only while its target has
/// something to do.
struct Actions {
    emit: Arc<dyn Fn(Event) + Send + Sync>,
    client: Mutex<Option<Client>>,
    /// What each target still has to do. It is here while its thread runs.
    queues: Mutex<HashMap<Target, VecDeque<ActionRequest>>>,
    /// Actions finished so far, so a home can be told older or newer than one.
    finished: AtomicU64,
    live: Arc<Live>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Actions {
    fn run(self: &Arc<Self>, target: Target, req: ActionRequest) {
        {
            let mut queues = lock(&self.queues);
            if let Some(q) = queues.get_mut(&target) {
                q.push_back(req);
                return;
            }
            queues.insert(target, VecDeque::from([req]));
        }
        let actions = Arc::clone(self);
        let spawned = thread::Builder::new().name("arbitrator-act".into()).spawn(move || {
            (actions.emit)(Event::Acting(target, true));
            let mut lost = false;
            while let Some(req) = actions.next(target) {
                let _flight = actions.live.flight();
                let client = lock(&actions.client).clone();
                let result = client.ok_or_else(no_server).and_then(|c| match target {
                    Target::Device(id) => c.action(id, &req).map(|d| (vec![d], Vec::new())),
                    Target::Room(id) => c.room_lights(id, &req).map(|r| (r.devices, r.failed)),
                });
                let number = actions.finished.fetch_add(1, Ordering::AcqRel) + 1;
                let error = match result {
                    Ok((devices, failed)) => {
                        let names: Vec<&str> =
                            devices.iter().filter(|d| failed.contains(&d.id)).map(|d| d.name.as_str()).collect();
                        let error = (!failed.is_empty()).then(|| ("some_lights".to_string(), names.join(", ")));
                        // No longer the home its ETag is for.
                        actions.live.set_etag(None);
                        (actions.emit)(Event::Devices(devices, number));
                        error
                    }
                    Err(e) => Some((e.code, e.detail)),
                };
                if let Some((code, detail)) = error {
                    log::warn!("action failed: {code} ({detail})");
                    lost |= no_answer(&code);
                    (actions.emit)(Event::Error { code, detail });
                }
            }
            (actions.emit)(Event::Acting(target, false));
            // Last, so the error is still up when the action ends.
            if lost {
                actions.lost();
            }
        });
        if let Err(e) = spawned {
            lock(&self.queues).remove(&target);
            (self.emit)(Event::Error { code: "network".into(), detail: e.to_string() });
            (self.emit)(Event::Acting(target, false));
        }
    }

    /// Follow the server from here on, in place of an earlier thread.
    fn follow(self: &Arc<Self>) {
        let (emit, me) = (Arc::clone(&self.emit), Arc::clone(self));
        self.live.start(move |e| emit(e), move |c| load_home(c, &me.live, &|e| (me.emit)(e), &me.finished));
    }

    /// The person was just told the server doesn't answer: look for it right
    /// away, so they also hear when it does.
    fn lost(self: &Arc<Self>) {
        self.live.lost();
        self.follow();
    }

    /// The target's next request, or `None` once it has nothing left (which
    /// also ends its turn, so the next action starts a new thread).
    fn next(&self, target: Target) -> Option<ActionRequest> {
        let mut queues = lock(&self.queues);
        let next = queues.get_mut(&target).and_then(VecDeque::pop_front);
        if next.is_none() {
            queues.remove(&target);
        }
        next
    }
}

pub struct Worker {
    tx: Sender<Command>,
    voice_tx: Sender<Command>,
    presence_pending: Arc<AtomicBool>,
    /// Presence is fetched with how each room is being decided.
    why: Arc<AtomicBool>,
    actions: Arc<Actions>,
}

impl Worker {
    pub fn spawn(emit: impl Fn(Event) + Send + Sync + 'static) -> Self {
        let emit: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(emit);
        let actions = Arc::new(Actions {
            emit: Arc::clone(&emit),
            client: Mutex::new(None),
            queues: Mutex::new(HashMap::new()),
            finished: AtomicU64::new(0),
            live: Arc::default(),
        });
        let voice_tx = spawn_voice({
            let emit = emit.clone();
            move |e| emit(e)
        });
        let live = Arc::clone(&actions.live);
        let emit = move |e: Event| emit(e);
        let (tx, rx) = channel::<Command>();
        let presence_pending = Arc::new(AtomicBool::new(false));
        let worker_pending = Arc::clone(&presence_pending);
        let why = Arc::new(AtomicBool::new(false));
        let worker_why = Arc::clone(&why);
        let done = Arc::clone(&actions);
        thread::Builder::new()
            .name("arbitrator-net".into())
            .spawn(move || {
                let mut client: Option<Client> = None;
                for cmd in rx {
                    if let Command::Presence = cmd {
                        let started = Instant::now();
                        let result = client
                            .as_ref()
                            .ok_or_else(no_server)
                            .and_then(|c| if worker_why.load(Ordering::Acquire) { c.presence_why() } else { c.presence() })
                            .map_err(|e| (e.code, e.detail));
                        let latency_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
                        worker_pending.store(false, Ordering::Release);
                        emit(Event::Presence { result, latency_ms });
                        continue;
                    }
                    if let Command::Follow = cmd {
                        done.follow();
                        continue;
                    }
                    if let Command::TryEdge(ask) = cmd {
                        // Only a preview: nothing to show when it fails.
                        match client.as_ref().ok_or_else(no_server).and_then(|c| c.try_edge(&ask)) {
                            Ok(tried) => emit(Event::EdgeTried(tried)),
                            Err(e) => log::info!("could not try the room edge: {} ({})", e.code, e.detail),
                        }
                        continue;
                    }
                    if let Command::AskHome { name } = cmd {
                        emit(home_people(name, client.as_ref().ok_or_else(no_server).and_then(Client::people)));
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
                    // A code can be for another server than the one followed.
                    let joining = matches!(cmd, Command::Join { .. });
                    let result = match cmd {
                        Command::Presence | Command::Follow | Command::Gate(_) | Command::TryEdge(_) | Command::AskHome { .. } => unreachable!("handled above"),
                        Command::Action { .. } => unreachable!("sent to its own thread"),
                        Command::Voice { .. } | Command::VoiceRefreshRetry { .. } => unreachable!("sent to the voice thread"),
                        Command::SetLogin(login) => {
                            live.set_client(None);
                            client = None;
                            *lock(&done.client) = None;
                            let loaded = Client::new(&login.url, &login.token).map(|c| {
                                *lock(&done.client) = Some(c.clone());
                                live.set_client(Some(c.clone()));
                                client = Some(c);
                            })
                            .and_then(|_| load(client.as_ref(), &live, &emit, &done.finished));
                            done.follow();
                            loaded
                        }
                        Command::Join { url, code } => Client::join(&url, &code, &crate::device_name())
                            .map(|token| emit(Event::Joined(Login { url, token }))),
                        Command::MakeCode => match &client {
                            Some(c) => c.join_code().map(|j| emit(Event::Code(j))),
                            None => Err(no_server()),
                        },
                        Command::CatchUp => {
                            let caught = catch_up(client.as_ref(), &live, &emit, &done.finished);
                            done.follow();
                            caught
                        }
                        Command::Load => load(client.as_ref(), &live, &emit, &done.finished),
                        Command::RefreshSources => match &client {
                            Some(c) => c.refresh_sources().and_then(|_| load(Some(c), &live, &emit, &done.finished)),
                            None => Err(no_server()),
                        },
                        Command::Patch { device, patch } => match &client {
                            Some(c) => c.patch_device(device, &patch).and_then(|_| load(Some(c), &live, &emit, &done.finished)),
                            None => Err(no_server()),
                        },
                        Command::Merge { into, from } => match &client {
                            Some(c) => c.merge(into, from).and_then(|_| load(Some(c), &live, &emit, &done.finished)),
                            None => Err(no_server()),
                        },
                        Command::Dismiss { a, b } => match &client {
                            Some(c) => c.dismiss(a, b).map(|_| emit(Event::Dismissed(a, b))),
                            None => Err(no_server()),
                        },
                        Command::ForgetDismissed => match &client {
                            Some(c) => c.forget_dismissed().map(|d| emit(Event::DismissedForgotten(d))),
                            None => Err(no_server()),
                        },
                        Command::PatchRoom { room, patch } => match &client {
                            Some(c) => c.patch_room(room, &patch).and_then(|_| load(Some(c), &live, &emit, &done.finished)),
                            None => Err(no_server()),
                        },
                        Command::MergeRoom { into, from } => match &client {
                            Some(c) => c.merge_room(into, from).and_then(|_| load(Some(c), &live, &emit, &done.finished)),
                            None => Err(no_server()),
                        },
                        Command::AddFloor { name, house, room } => match &client {
                            Some(c) => c
                                .add_floor(&FloorPatch { name: Some(Some(name)), house_id: Some(house), ..Default::default() })
                                .and_then(|f| {
                                    let Some(room) = room else { return Ok(()) };
                                    c.patch_room(room, &RoomPatch { floor_id: Some(Some(f.id)), ..Default::default() }).map(|_| ())
                                })
                                .and_then(|_| load(Some(c), &live, &emit, &done.finished)),
                            None => Err(no_server()),
                        },
                        Command::SetPresenceRoom { beacon, room } => match &client {
                            Some(c) => c.set_presence_room(&beacon, &room).map(|_| emit_presence(c, &emit, false)),
                            None => Err(no_server()),
                        },
                        Command::SetScannerLed { room, on } => match &client {
                            Some(c) => c.set_scanner_led(&room, on).map(|_| emit_presence(c, &emit, false)),
                            None => Err(no_server()),
                        },
                        Command::SetEdge(edge) => match &client {
                            Some(c) => c.set_edge(&edge).map(|_| emit_presence(c, &emit, false)),
                            None => Err(no_server()),
                        },
                        Command::DismissScanner { room } => match &client {
                            Some(c) => c.dismiss_scanner(&room).map(|_| emit_presence(c, &emit, false)),
                            None => Err(no_server()),
                        },
                        Command::MarkPresence { room, beacon } => match &client {
                            Some(c) => c.mark_presence(&room, beacon.as_deref()).map(|_| emit_presence(c, &emit, false)),
                            None => Err(no_server()),
                        },
                        Command::UnmarkPresence { room } => match &client {
                            Some(c) => c.unmark_presence(&room).map(|_| emit_presence(c, &emit, false)),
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
                        Command::PickPhone { name, phone } => {
                            // What went wrong shows next to the phones.
                            let picked = client.as_ref().ok_or_else(no_server).and_then(|c| c.set_person_phone(&name, phone.as_deref()));
                            emit(home_people(name, picked));
                            Ok(())
                        }
                        Command::SetLevels(levels) => match &client {
                            Some(c) => levels
                                .iter()
                                .try_for_each(|(id, level)| {
                                    c.patch_floor(*id, &FloorPatch { level: Some(Some(*level)), ..Default::default() }).map(|_| ())
                                })
                                .and_then(|_| load(Some(c), &live, &emit, &done.finished)),
                            None => Err(no_server()),
                        },
                        Command::SetFloorHeight { floor, height } => match &client {
                            Some(c) => c
                                .patch_floor(floor, &FloorPatch { height_m: Some(height), ..Default::default() })
                                .and_then(|_| load(Some(c), &live, &emit, &done.finished)),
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
                                    let _ = load(Some(c), &live, &emit, &done.finished);
                                })
                            }
                            None => Err(no_server()),
                        },
                        Command::DeleteAutomation { id } => match &client {
                            Some(c) => c.delete_automation(&id).map(|_| {
                                emit_automations(c, &emit);
                                let _ = load(Some(c), &live, &emit, &done.finished);
                            }),
                            None => Err(no_server()),
                        },
                        Command::SetAutomationEnabled { id, enabled } => match &client {
                            Some(c) => c.set_automation_enabled(&id, enabled).map(|_| {
                                emit_automations(c, &emit);
                            }),
                            None => Err(no_server()),
                        },
                        Command::SetOffAfter { rule, minutes } => match &client {
                            Some(c) => c.set_off_after(&rule, minutes).map(|_| {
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
                        Command::SetLightsAtSunset { room, on } => match &client {
                            Some(c) => c.patch_room(room, &RoomPatch { lights_at_sunset: Some(on), ..Default::default() }).map(|_| {
                                emit_automations(c, &emit);
                            }),
                            None => Err(no_server()),
                        },
                        Command::SetTvWelcome { room, on } => match &client {
                            Some(c) => c.patch_room(room, &RoomPatch { tv_welcome: Some(on), ..Default::default() }).map(|_| {
                                emit_automations(c, &emit);
                            }),
                            None => Err(no_server()),
                        },
                        Command::SetLightFollows { device, follows } => match &client {
                            Some(c) => c
                                .patch_device(device, &DevicePatch { lights_follow: Some(Some(follows)), ..Default::default() })
                                .and_then(|_| {
                                    // Its room's lights changed with it.
                                    emit_automations(c, &emit);
                                    load(Some(c), &live, &emit, &done.finished)
                                }),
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
                            live.set_etag(None);
                        }
                        let lost = !joining && no_answer(&e.code);
                        emit(Event::Error { code: e.code, detail: e.detail });
                        if lost {
                            done.lost();
                        }
                    }
                    emit(Event::Busy(false));
                }
            })
            .expect("spawn network thread");
        Worker { tx, voice_tx, presence_pending, why, actions }
    }

    /// Fetch presence with how each phone's room is being decided from now on.
    pub fn ask_why(&self, on: bool) {
        self.why.store(on, Ordering::Release);
    }

    /// Whether anyone can see the app. Nothing is asked while nobody can.
    /// Pass `follow = false` when `Command::CatchUp` will start following right after.
    pub fn set_on_screen(&self, on: bool) {
        self.set_on_screen_follow(on, true);
    }

    pub fn set_on_screen_follow(&self, on: bool, follow: bool) {
        if on {
            self.actions.live.show();
            if follow {
                self.send(Command::Follow);
            }
        } else {
            self.actions.live.hide();
        }
    }

    pub fn send(&self, cmd: Command) {
        if let Command::Action { target, req } = cmd {
            self.actions.run(target, req);
            return;
        }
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

fn home_people(name: String, res: Result<HomePeople, ClientError>) -> Event {
    if let Err(e) = &res {
        log::warn!("home and away: {} ({})", e.code, e.detail);
    }
    Event::HomePeople(name, res.map_err(|e| e.code))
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

/// The home and who is where, side by side: Home opens on the person's room,
/// so it needs both.
fn load(
    client: Option<&Client>,
    live: &Live,
    emit: &(impl Fn(Event) + Sync),
    actions_finished: &AtomicU64,
) -> Result<(), crate::client::ClientError> {
    let client = client.ok_or_else(no_server)?;
    with_presence(client, emit, || load_home(client, live, emit, actions_finished))
}

/// Like [`load`], but only what changed since the app was last in sync.
fn catch_up(
    client: Option<&Client>,
    live: &Live,
    emit: &(impl Fn(Event) + Sync),
    actions_finished: &AtomicU64,
) -> Result<(), crate::client::ClientError> {
    let client = client.ok_or_else(no_server)?;
    with_presence(client, emit, || match live.catch_up(client, emit) {
        None => load_home(client, live, emit, actions_finished),
        Some(Ok(Next::Load(cursor))) => {
            load_home(client, live, emit, actions_finished)?;
            live.loaded(cursor);
            Ok(())
        }
        // What crossed a tap is asked for again by the live thread.
        Some(Ok(_)) => Ok(()),
        Some(Err(e)) => Err(e),
    })
}

/// Run `f` and fetch presence beside it.
fn with_presence<T>(client: &Client, emit: &(impl Fn(Event) + Sync), f: impl FnOnce() -> T) -> T {
    thread::scope(|scope| {
        let beside = thread::Builder::new()
            .name("arbitrator-presence".into())
            .spawn_scoped(scope, || emit_presence(client, emit, true));
        let result = f();
        if beside.is_err() {
            emit_presence(client, emit, true);
        }
        result
    })
}

fn load_home(
    client: &Client,
    live: &Live,
    emit: &impl Fn(Event),
    actions_finished: &AtomicU64,
) -> Result<(), crate::client::ClientError> {
    let _one = live.loading();
    let _flight = live.flight();
    let asked = actions_finished.load(Ordering::Acquire);
    match client.home(live.etag().as_deref())? {
        HomeReply::Changed { home, etag: tag } => {
            // An action that finished meanwhile stays on screen, so then it is
            // not quite this home.
            live.set_etag(tag.filter(|_| actions_finished.load(Ordering::Acquire) == asked));
            emit(Event::Home(Box::new(home), asked));
            // Only when the home changed, so an unchanged refresh stays one
            // small request. A server without the route just suggests nothing.
            emit(Event::Duplicates(client.duplicates().unwrap_or_else(|e| {
                log::info!("no duplicate suggestions: {}", e.code);
                Vec::new()
            })));
        }
        HomeReply::Unchanged => emit(Event::Unchanged),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;

    /// Answer one connection's actions; device 1 takes its time.
    fn answer(stream: TcpStream) {
        let mut out = stream.try_clone().unwrap();
        let mut lines = BufReader::new(stream);
        loop {
            let (mut path, mut len) = (String::new(), 0);
            loop {
                let mut line = String::new();
                if lines.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                if path.is_empty() {
                    path = line.split(' ').nth(1).unwrap_or_default().to_string();
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; len];
            lines.read_exact(&mut body).unwrap();
            let device: i64 = path.split('/').nth(3).unwrap().parse().unwrap();
            let action = serde_json::from_slice::<ActionRequest>(&body).unwrap().action;
            if device == 1 {
                thread::sleep(Duration::from_millis(400));
            }
            // The action comes back as the name, to see which one this was.
            let mut d = crate::sample::home().devices.remove(0);
            (d.id, d.name) = (device, action);
            let d = serde_json::to_string(&d).unwrap();
            write!(out, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{d}", d.len()).unwrap();
        }
    }

    #[test]
    fn a_slow_device_holds_up_only_itself() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for s in listener.incoming() {
                let s = s.unwrap();
                thread::spawn(move || answer(s));
            }
        });
        let (tx, rx) = channel();
        let actions = Arc::new(Actions {
            emit: Arc::new(move |e| {
                let _ = tx.send(match e {
                    Event::Acting(Target::Device(d), on) => format!("{d} {}", if on { "busy" } else { "free" }),
                    Event::Devices(d, _) => format!("{} {}", d[0].id, d[0].name),
                    e => format!("{e:?}"),
                });
            }),
            client: Mutex::new(Client::new(&url, "tok").ok()),
            queues: Mutex::default(),
            finished: AtomicU64::new(0),
            live: Arc::default(),
        });
        let act = |device, action: &str| actions.run(Target::Device(device), ActionRequest { action: action.into(), ..Default::default() });
        act(1, "turn_on");
        act(1, "turn_off");
        act(2, "turn_on");
        let events: Vec<String> = (0..7).map(|_| rx.recv_timeout(Duration::from_secs(10)).unwrap()).collect();
        let of = |d: &str| events.iter().filter(|e| e.starts_with(d)).cloned().collect::<Vec<_>>();
        assert_eq!(of("1"), ["1 busy", "1 turn_on", "1 turn_off", "1 free"]);
        assert_eq!(of("2"), ["2 busy", "2 turn_on", "2 free"]);
        let at = |e: &str| events.iter().position(|x| x == e).unwrap();
        assert!(at("2 free") < at("1 turn_on"), "{events:?}");
        assert_eq!(actions.finished.load(Ordering::Acquire), 3);
        assert!(lock(&actions.queues).is_empty());
    }

    #[test]
    fn a_server_that_answers_again_is_told() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let down = Arc::new(AtomicBool::new(false));
        let (asked_tx, asked) = channel();
        let server = Arc::clone(&down);
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let (server, asked) = (Arc::clone(&server), asked_tx.clone());
                thread::spawn(move || {
                    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                    let Some(first) = lines.next() else { return };
                    let _headers: Vec<String> = lines.by_ref().take_while(|l| !l.is_empty()).collect();
                    if server.load(Ordering::Acquire) {
                        return;
                    }
                    let path = first.split(' ').nth(1).unwrap_or_default();
                    let body = if path.starts_with("/v1/changes") {
                        let _ = asked.send(path.to_string());
                        if path.contains("wait_s=60") {
                            // Nothing changes.
                            thread::sleep(Duration::from_secs(30));
                        }
                        r#"{"cursor":"a-1"}"#.to_string()
                    } else if path.starts_with("/v1/home") {
                        serde_json::to_string(&crate::sample::home()).unwrap()
                    } else {
                        "[]".into()
                    };
                    let head = format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", body.len());
                    let _ = (&stream).write_all((head + &body).as_bytes());
                });
            }
        });
        let (tx, rx) = channel();
        let worker = Worker::spawn(move |e| {
            let _ = tx.send(e);
        });
        let until = |what: &str, is: &dyn Fn(&Event) -> bool| loop {
            let e = rx.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("no {what}"));
            if is(&e) {
                break;
            }
            assert!(!matches!(e, Event::Reached), "too early, before {what}");
        };
        worker.send(Command::SetLogin(Login { url, token: "tok".into() }));
        until("end of the load", &|e| matches!(e, Event::Busy(false)));
        assert!(asked.recv_timeout(Duration::from_secs(10)).unwrap().contains("wait_s=60"));

        // The request held open is fine; only the tap doesn't get through.
        down.store(true, Ordering::Release);
        worker.send(Command::Action { target: Target::Device(7), req: ActionRequest::default() });
        until("error", &|e| matches!(e, Event::Error { code, .. } if code == "network"));
        until("end of the tap", &|e| matches!(e, Event::Acting(_, false)));
        down.store(false, Ordering::Release);
        until("answer", &|e| matches!(e, Event::Reached));
        // Asked without a wait, then held open again.
        assert!(asked.recv_timeout(Duration::from_secs(10)).unwrap().contains("wait_s=0"));
        assert!(asked.recv_timeout(Duration::from_secs(10)).unwrap().contains("wait_s=60"));
    }

    #[test]
    fn a_rooms_lights_go_in_one_request() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert!(lines.read_line(&mut head).unwrap() > 0);
            }
            // The whole request, body too: closing with some of it unread resets
            // the connection, and the app may see that instead of the answer.
            let len = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse().ok());
            lines.read_exact(&mut vec![0; len.unwrap()]).unwrap();
            let devices = crate::sample::home().devices.into_iter().filter(|d| [3, 12].contains(&d.id)).collect();
            let body = serde_json::to_string(&arbitrator_api::RoomLightsReply { devices, failed: vec![12] }).unwrap();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            head.lines().next().unwrap().to_string()
        });
        let (tx, rx) = channel();
        let actions = Arc::new(Actions {
            emit: Arc::new(move |e| {
                let _ = tx.send(e);
            }),
            client: Mutex::new(Client::new(&url, "tok").ok()),
            queues: Mutex::default(),
            finished: AtomicU64::new(0),
            live: Arc::default(),
        });
        actions.run(Target::Room(2), ActionRequest { action: "turn_off".into(), ..Default::default() });
        let next = || rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(next(), Event::Acting(Target::Room(2), true)));
        let e = next();
        assert!(matches!(&e, Event::Devices(d, 1) if d.len() == 2), "{e:?}");
        // The one that failed, by name.
        assert!(matches!(next(), Event::Error { code, detail } if code == "some_lights" && detail == "Office"));
        assert!(matches!(next(), Event::Acting(Target::Room(2), false)));
        assert!(server.join().unwrap().starts_with("POST /v1/rooms/2/lights "));
    }

    #[test]
    fn a_home_says_which_actions_it_can_know_about() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = Client::new(&format!("http://{}", listener.local_addr().unwrap()), "tok").unwrap();
        let finished = Arc::new(AtomicU64::new(4));
        let server = finished.clone();
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let server = server.clone();
                thread::spawn(move || {
                    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                    while let Some(first) = lines.next() {
                        let _headers: Vec<String> = lines.by_ref().take_while(|l| !l.is_empty()).collect();
                        let body = match first.split(' ').nth(1).unwrap_or_default().split('?').next().unwrap() {
                            "/v1/home" => {
                                // An action ends after the server read the home.
                                server.fetch_add(1, Ordering::AcqRel);
                                serde_json::to_string(&crate::sample::home()).unwrap()
                            }
                            "/v1/duplicates" => "[]".into(),
                            _ => serde_json::to_string(&crate::sample::presence()).unwrap(),
                        };
                        let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", body.len());
                        (&stream).write_all((head + &body).as_bytes()).unwrap();
                    }
                });
            }
        });
        let events = Mutex::new(Vec::new());
        load(Some(&client), &Live::default(), &|e| lock(&events).push(e), &finished).unwrap();
        let events = events.into_inner().unwrap();
        assert!(events.iter().any(|e| matches!(e, Event::Home(_, 4))), "{events:?}");
        assert!(events.iter().any(|e| matches!(e, Event::Presence { result: Ok(_), .. })));
        assert_eq!(finished.load(Ordering::Acquire), 5, "the home is fetched once");
    }

    #[test]
    fn not_the_same_clears_the_question_without_a_changed_home() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                thread::spawn(move || {
                    let mut out = stream.try_clone().unwrap();
                    let mut lines = BufReader::new(stream);
                    loop {
                        let mut first = String::new();
                        if lines.read_line(&mut first).unwrap_or(0) == 0 {
                            return;
                        }
                        let mut len = 0;
                        loop {
                            let mut line = String::new();
                            lines.read_line(&mut line).unwrap();
                            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                                len = v.trim().parse().unwrap();
                            }
                            if line == "\r\n" {
                                break;
                            }
                        }
                        lines.read_exact(&mut vec![0; len]).unwrap();
                        // The home never changes.
                        let head = if first.starts_with("POST /v1/duplicates/dismiss ") {
                            "204 No Content\r\n"
                        } else {
                            "304 Not Modified\r\nContent-Length: 0\r\n"
                        };
                        write!(out, "HTTP/1.1 {head}\r\n").unwrap();
                    }
                });
            }
        });
        let (tx, rx) = channel();
        let worker = Worker::spawn(move |e| {
            let _ = tx.send(e);
        });
        worker.send(Command::SetLogin(Login { url, token: "tok".into() }));
        worker.send(Command::Dismiss { a: 3, b: 12 });
        let cleared = std::iter::from_fn(|| rx.recv_timeout(Duration::from_secs(10)).ok()).any(|e| matches!(e, Event::Dismissed(3, 12)));
        assert!(cleared);
    }

    #[test]
    fn an_action_without_a_server_says_so() {
        let (tx, rx) = channel();
        let worker = Worker::spawn(move |e| {
            let _ = tx.send(e);
        });
        worker.send(Command::Action { target: Target::Device(7), req: ActionRequest::default() });
        let next = || rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(next(), Event::Acting(Target::Device(7), true)));
        assert!(matches!(next(), Event::Error { code, .. } if code == "no_server"));
        assert!(matches!(next(), Event::Acting(Target::Device(7), false)));
    }
}
