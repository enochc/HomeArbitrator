//! A small blocking client for Arbitrator's `/v1` API. It only ever runs on
//! the worker thread (worker.rs), never on the UI thread.

use std::time::Duration;

use crate::voice::{RefreshReply, VoiceReply};
use arbitrator_api::{
    ActionRequest, ApiError, AutomationItem, AutomationSpec, AutomationStatePatch, AutomationsResponse, Changes, Device,
    DevicePair, DevicePatch, Duplicate, EdgeTried, EdgeTry, Floor, FloorPatch, Home, HomePeople, Join, JoinCode, Joined, MergeRequest, PersonPhone, Presence, PresenceForget, PresenceMark, PresenceName,
    PresenceRoom, PresenceUnmark, Room, RoomEdge, RoomLightsReply, RoomPatch, RoomRulePatch, RuleOptions, ScannerDismiss, ScannerLed,
};

/// Why a request failed. `code` values are the server's machine codes
/// (`unauthorized`, `source_unreachable`, ...) plus three of the app's own:
/// `network` (no answer), `bad_reply` (an answer that wasn't what the API
/// promises) and `no_server` (no URL or token yet). The UI turns them into
/// translated text.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientError {
    pub code: String,
    /// Detail for the log only; never shown as is.
    pub detail: String,
}

impl ClientError {
    fn new(code: &str, detail: impl ToString) -> Self {
        ClientError { code: code.to_string(), detail: detail.to_string() }
    }
}

/// Whether this code says the server didn't answer, so the next answer of any
/// kind settles it. MeatHandler sends `arbitrator_unreachable` in its place.
pub fn no_answer(code: &str) -> bool {
    matches!(code, "network" | "arbitrator_unreachable")
}

#[derive(Clone)]
pub struct Client {
    base: String,
    token: String,
    agent: ureq::Agent,
}

/// What `GET /v1/home` returned.
pub enum HomeReply {
    Changed { home: Home, etag: Option<String> },
    /// `304`: what the app has is current. Costs a few hundred bytes.
    Unchanged,
}

impl Client {
    pub fn new(base: &str, token: &str) -> Result<Self, ClientError> {
        let base = base.trim().trim_end_matches('/').to_string();
        if base.is_empty() || token.trim().is_empty() {
            return Err(ClientError::new("no_server", "server URL or token missing"));
        }
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            // Actions wait up to 2 s for the new state; leave room for that.
            .timeout(Duration::from_secs(20))
            // Actions on several devices run side by side; keep their connections.
            .max_idle_connections_per_host(4)
            .build();
        Ok(Client { base, token: token.trim().to_string(), agent })
    }

    fn request(&self, method: &str, path: &str) -> ureq::Request {
        self.agent
            .request(method, &format!("{}{path}", self.base))
            .set("Authorization", &format!("Bearer {}", self.token))
    }

    /// `GET /v1/home`, sending `etag` so an unchanged home comes back as 304.
    /// Hidden devices come too, so Settings can offer to show them again.
    pub fn home(&self, etag: Option<&str>) -> Result<HomeReply, ClientError> {
        let mut req = self.request("GET", "/v1/home?include_hidden=true");
        if let Some(e) = etag {
            req = req.set("If-None-Match", e);
        }
        let res = req.call().map_err(error)?;
        if res.status() == 304 {
            return Ok(HomeReply::Unchanged);
        }
        let etag = res.header("etag").map(str::to_string);
        let home = read_json(res)?;
        Ok(HomeReply::Changed { home, etag })
    }

    /// `GET /v1/changes`: what changed after `cursor`, held open by the server
    /// for up to `wait_s` seconds until something does. `etag` is that of the
    /// home on screen.
    pub fn changes(&self, cursor: Option<&str>, etag: Option<&str>, wait_s: u64) -> Result<Changes, ClientError> {
        let wait = wait_s.to_string();
        let mut req = self
            .request("GET", "/v1/changes")
            .timeout(Duration::from_secs(wait_s + 15))
            .query("wait_s", &wait);
        if let Some(c) = cursor {
            req = req.query("cursor", c);
        }
        if let Some(e) = etag {
            req = req.query("home", e.trim_matches('"'));
        }
        read_json(req.call().map_err(error)?)
    }

    /// `POST /v1/devices/{id}/action`. Returns the device after the action.
    pub fn action(&self, device: i64, req: &ActionRequest) -> Result<Device, ClientError> {
        let body = serde_json::to_string(req).map_err(|e| ClientError::new("bad_reply", e))?;
        let res = self
            .request("POST", &format!("/v1/devices/{device}/action"))
            .set("Content-Type", "application/json")
            .send_string(&body)
            .map_err(error)?;
        read_json(res)
    }

    fn send<T: serde::Serialize>(&self, method: &str, path: &str, body: &T) -> Result<ureq::Response, ClientError> {
        let body = serde_json::to_string(body).map_err(|e| ClientError::new("bad_reply", e))?;
        self.request(method, path).set("Content-Type", "application/json").send_string(&body).map_err(error)
    }

    /// `PATCH /v1/devices/{id}`: hide, show, or pick the route used first.
    pub fn patch_device(&self, device: i64, patch: &DevicePatch) -> Result<Device, ClientError> {
        read_json(self.send("PATCH", &format!("/v1/devices/{device}"), patch)?)
    }

    /// `PATCH /v1/rooms/{id}`: rename a room or put it on a floor.
    pub fn patch_room(&self, room: i64, patch: &RoomPatch) -> Result<Room, ClientError> {
        read_json(self.send("PATCH", &format!("/v1/rooms/{room}"), patch)?)
    }

    /// `POST /v1/rooms/{id}/lights`: switch or dim a room's lights together.
    pub fn room_lights(&self, room: i64, req: &ActionRequest) -> Result<RoomLightsReply, ClientError> {
        read_json(self.send("POST", &format!("/v1/rooms/{room}/lights"), req)?)
    }

    /// `POST /v1/rooms/{into}/merge`: fold room `from` into room `into`.
    pub fn merge_room(&self, into: i64, from: i64) -> Result<Room, ClientError> {
        read_json(self.send("POST", &format!("/v1/rooms/{into}/merge"), &MergeRequest { from })?)
    }

    /// `POST /v1/floors`: a new floor in the room's house.
    pub fn add_floor(&self, patch: &FloorPatch) -> Result<Floor, ClientError> {
        read_json(self.send("POST", "/v1/floors", patch)?)
    }

    /// `PATCH /v1/floors/{id}`: rename a floor or change its level.
    pub fn patch_floor(&self, floor: i64, patch: &FloorPatch) -> Result<Floor, ClientError> {
        read_json(self.send("PATCH", &format!("/v1/floors/{floor}"), patch)?)
    }

    /// `POST /v1/clients/code`: a code that lets one more device in.
    pub fn join_code(&self) -> Result<JoinCode, ClientError> {
        read_json(self.request("POST", "/v1/clients/code").call().map_err(error)?)
    }

    /// `POST /v1/clients/join`: trade a code for this device's own token.
    pub fn join(base: &str, code: &str, device: &str) -> Result<String, ClientError> {
        // The server looks at no token here.
        let c = Client::new(base, "none")?;
        let joined: Joined = read_json(c.send("POST", "/v1/clients/join", &Join { code: code.into(), device: device.into() })?)?;
        Ok(joined.token)
    }

    /// `GET /v1/duplicates`.
    pub fn duplicates(&self) -> Result<Vec<Duplicate>, ClientError> {
        read_json(self.request("GET", "/v1/duplicates").call().map_err(error)?)
    }

    /// `POST /v1/devices/{into}/merge`.
    pub fn merge(&self, into: i64, from: i64) -> Result<Device, ClientError> {
        read_json(self.send("POST", &format!("/v1/devices/{into}/merge"), &MergeRequest { from })?)
    }

    /// `POST /v1/duplicates/dismiss`.
    pub fn dismiss(&self, a: i64, b: i64) -> Result<(), ClientError> {
        self.send("POST", "/v1/duplicates/dismiss", &DevicePair { a, b })?;
        Ok(())
    }

    /// `DELETE /v1/duplicates/dismissed`: forget every "not the same" answer.
    /// The look-alikes to ask about again.
    pub fn forget_dismissed(&self) -> Result<Vec<Duplicate>, ClientError> {
        read_json(self.request("DELETE", "/v1/duplicates/dismissed").call().map_err(error)?)
    }

    /// `GET /v1/presence`: who the room scanners place in which room.
    pub fn presence(&self) -> Result<Presence, ClientError> {
        read_json(self.request("GET", "/v1/presence").call().map_err(error)?)
    }

    /// The same with how each phone's room is being decided, for a debug view.
    pub fn presence_why(&self) -> Result<Presence, ClientError> {
        read_json(self.request("GET", "/v1/presence").query("why", "1").call().map_err(error)?)
    }

    /// `POST /v1/presence/edge`: where one room ends and the next begins.
    pub fn set_edge(&self, edge: &RoomEdge) -> Result<(), ClientError> {
        self.send("POST", "/v1/presence/edge", edge)?;
        Ok(())
    }

    /// `POST /v1/presence/edge/try`: the rooms the last minutes would have given.
    pub fn try_edge(&self, ask: &EdgeTry) -> Result<EdgeTried, ClientError> {
        read_json(self.send("POST", "/v1/presence/edge/try", ask)?)
    }

    /// `POST /v1/presence/room`: "this person is in this room".
    pub fn set_presence_room(&self, beacon: &str, room: &str) -> Result<(), ClientError> {
        self.send("POST", "/v1/presence/room", &PresenceRoom { beacon: beacon.into(), room: room.into() })?;
        Ok(())
    }

    /// `POST /v1/presence/mark`: "I just walked in here". The server saves what
    /// the scanners hear of `beacon` there; without one it only logs.
    pub fn mark_presence(&self, room: &str, beacon: Option<&str>) -> Result<(), ClientError> {
        self.send("POST", "/v1/presence/mark", &PresenceMark { room: room.into(), beacon: beacon.map(Into::into) })?;
        Ok(())
    }

    /// `POST /v1/presence/unmark`: forget a room's saved marks.
    pub fn unmark_presence(&self, room: &str) -> Result<(), ClientError> {
        self.send("POST", "/v1/presence/unmark", &PresenceUnmark { room: room.into() })?;
        Ok(())
    }

    /// `POST /v1/presence/scanner/dismiss`: stop warning about a scanner.
    pub fn dismiss_scanner(&self, room: &str) -> Result<(), ClientError> {
        self.send("POST", "/v1/presence/scanner/dismiss", &ScannerDismiss { room: room.into() })?;
        Ok(())
    }

    /// `POST /v1/presence/scanner`: switch a room scanner's light.
    pub fn set_scanner_led(&self, room: &str, led: bool) -> Result<(), ClientError> {
        self.send("POST", "/v1/presence/scanner", &ScannerLed { room: room.into(), led })?;
        Ok(())
    }

    /// `POST /v1/presence/forget`: drop a stale phone from the list.
    pub fn forget_person(&self, beacon: &str) -> Result<(), ClientError> {
        self.send("POST", "/v1/presence/forget", &PresenceForget { beacon: beacon.into() })?;
        Ok(())
    }

    /// `POST /v1/presence/name`: rename a phone by hand ("" hands naming back
    /// to the phone).
    pub fn rename_person(&self, beacon: &str, name: &str) -> Result<(), ClientError> {
        self.send("POST", "/v1/presence/name", &PresenceName { beacon: beacon.into(), name: name.into() })?;
        Ok(())
    }

    /// `GET /v1/people`: who is home, and by which phone.
    pub fn people(&self) -> Result<HomePeople, ClientError> {
        read_json(self.request("GET", "/v1/people").call().map_err(error)?)
    }

    /// `PUT /v1/people/phone`: the phone that says whether someone is home.
    pub fn set_person_phone(&self, name: &str, phone: Option<&str>) -> Result<HomePeople, ClientError> {
        read_json(self.send("PUT", "/v1/people/phone", &PersonPhone { name: name.into(), phone: phone.map(Into::into) })?)
    }

    /// `GET /v1/automations`: Arbitrator, legacy HomeVoice, and Home Assistant automations.
    pub fn automations(&self) -> Result<AutomationsResponse, ClientError> {
        read_json(self.request("GET", "/v1/automations").call().map_err(error)?)
    }

    /// `POST /v1/automations`: create a structured automation in Home Assistant.
    pub fn create_automation(&self, spec: &AutomationSpec) -> Result<AutomationItem, ClientError> {
        read_json(self.send("POST", "/v1/automations", spec)?)
    }

    /// `PUT /v1/automations/{id}`: update an Arbitrator-managed automation.
    pub fn update_automation(&self, id: &str, spec: &AutomationSpec) -> Result<AutomationItem, ClientError> {
        read_json(self.send("PUT", &format!("/v1/automations/{id}"), spec)?)
    }

    /// `DELETE /v1/automations/{id}`: delete an `arbitrator_*` or legacy `homevoice_*` automation.
    pub fn delete_automation(&self, id: &str) -> Result<(), ClientError> {
        self.request("DELETE", &format!("/v1/automations/{id}")).call().map_err(error)?;
        Ok(())
    }

    /// `POST /v1/automations/{id}/state`: enable or disable an automation.
    pub fn set_automation_enabled(&self, id: &str, enabled: bool) -> Result<(), ClientError> {
        self.send("POST", &format!("/v1/automations/{id}/state"), &AutomationStatePatch { enabled })?;
        Ok(())
    }

    /// `PUT /v1/rules/{rule}`: minutes the lights stay on after the last person leaves.
    pub fn set_off_after(&self, rule: &str, minutes: u32) -> Result<(), ClientError> {
        self.send("PUT", &format!("/v1/rules/{rule}"), &RuleOptions { off_after_min: minutes })?;
        Ok(())
    }

    /// `PUT /v1/rooms/{id}/rules/{rule}`: switch a ready-made rule on or off in a room.
    pub fn set_room_rule(&self, room: i64, rule: &str, enabled: bool) -> Result<(), ClientError> {
        self.send("PUT", &format!("/v1/rooms/{room}/rules/{rule}"), &RoomRulePatch { enabled })?;
        Ok(())
    }

    /// `POST /v1/automations/{id}/run`: trigger an automation now.
    pub fn run_automation(&self, id: &str) -> Result<(), ClientError> {
        self.request("POST", &format!("/v1/automations/{id}/run")).call().map_err(error)?;
        Ok(())
    }

    /// `POST /v1/voice`: a spoken or typed command. The server may ask the
    /// LLM, so this can take several seconds.
    pub fn voice(&self, text: &str, room: Option<&str>) -> Result<VoiceReply, ClientError> {
        let mut body = serde_json::json!({ "text": text });
        if let Some(room) = room {
            body["room"] = room.into();
        }
        let res = self
            .request("POST", "/v1/voice")
            .timeout(Duration::from_secs(45))
            .set("Content-Type", "application/json")
            .send_string(&body.to_string())
            .map_err(error)?;
        read_json(res)
    }

    /// `POST /v1/voice/refresh`: re-read every source and warm the LLM.
    /// Can take up to a minute when the device list changed.
    pub fn voice_refresh(&self) -> Result<RefreshReply, ClientError> {
        let res = self
            .request("POST", "/v1/voice/refresh")
            .timeout(Duration::from_secs(90))
            .set("Content-Type", "application/json")
            .send_string("{}")
            .map_err(error)?;
        read_json(res)
    }

    /// `GET /v1/voice/gate`: whether the model may answer any question.
    pub fn gate(&self) -> Result<bool, ClientError> {
        let v: serde_json::Value = read_json(self.request("GET", "/v1/voice/gate").call().map_err(error)?)?;
        Ok(v["open"].as_bool().unwrap_or(false))
    }

    /// `PATCH /v1/voice/gate`: open or close it; answers the new setting.
    pub fn set_gate(&self, open: bool) -> Result<bool, ClientError> {
        let v: serde_json::Value = read_json(self.send("PATCH", "/v1/voice/gate", &serde_json::json!({ "open": open }))?)?;
        Ok(v["open"].as_bool().unwrap_or(open))
    }

    /// `POST /v1/refresh`: have the server re-read its sources. Needed only
    /// for new devices; state arrives by push.
    pub fn refresh_sources(&self) -> Result<(), ClientError> {
        self.request("POST", "/v1/refresh").call().map_err(error)?;
        Ok(())
    }
}

fn read_json<T: serde::de::DeserializeOwned>(res: ureq::Response) -> Result<T, ClientError> {
    let text = res.into_string().map_err(|e| ClientError::new("network", e))?;
    serde_json::from_str(&text).map_err(|e| ClientError::new("bad_reply", e))
}

fn error(e: ureq::Error) -> ClientError {
    match e {
        ureq::Error::Status(status, res) => {
            let body = res.into_string().unwrap_or_default();
            match serde_json::from_str::<ApiError>(&body) {
                Ok(api) => ClientError::new(&api.code, format!("HTTP {status}")),
                // Every route answers a missing thing with a JSON code, so a bare
                // 404 means the server doesn't have the route: it is older than
                // this app.
                Err(_) if status == 404 => ClientError::new("server_outdated", "HTTP 404 with no code"),
                Err(_) => ClientError::new("bad_reply", format!("HTTP {status}: {}", body.chars().take(120).collect::<String>())),
            }
        }
        ureq::Error::Transport(t) => ClientError::new("network", t),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Serve one canned HTTP reply and hand back the request it got.
    fn serve(reply: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            // Read the whole request (headers, then Content-Length bytes of
            // body) before answering. Replying and closing early resets the
            // connection on some systems (macOS) while the client still sends.
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = s.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().to_string()))
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(0);
                    if got.len() >= end + 4 + len {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            s.write_all(reply.as_bytes()).unwrap();
            String::from_utf8_lossy(&got).to_string()
        });
        (url, handle)
    }

    #[test]
    fn voice_sends_text_and_room_and_reads_the_reply() {
        let body = r#"{"heard":"lights on","say":"Done","ok":true,"source":"matcher","action":"turn_on","entity_id":"light.loft","ms":90,"room":"Loft","can_refresh":false}"#;
        let reply: &'static str =
            Box::leak(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_boxed_str());
        let (url, h) = serve(reply);
        let r = Client::new(&url, "tok").unwrap().voice("lights on", Some("Loft")).unwrap();
        let req = h.join().unwrap();
        assert!(req.starts_with("POST /v1/voice "));
        assert!(req.contains(r#""room":"Loft""#) && req.contains(r#""text":"lights on""#));
        assert_eq!((r.say.as_str(), r.ok, r.room.as_deref()), ("Done", true, Some("Loft")));
    }

    #[test]
    fn a_code_is_traded_for_a_token() {
        let (url, h) = serve("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 17\r\n\r\n{\"token\":\"arb_x\"}");
        assert_eq!(Client::join(&url, "ABCDEFGH", "Pixel 9").unwrap(), "arb_x");
        let req = h.join().unwrap();
        assert!(req.starts_with("POST /v1/clients/join ") && req.contains(r#"{"code":"ABCDEFGH","device":"Pixel 9"}"#));
    }

    #[test]
    fn unchanged_home_is_a_304_with_the_etag_sent() {
        let (url, h) = serve("HTTP/1.1 304 Not Modified\r\nContent-Length: 0\r\n\r\n");
        let c = Client::new(&url, "tok").unwrap();
        assert!(matches!(c.home(Some("\"abc\"")).unwrap(), HomeReply::Unchanged));
        let req = h.join().unwrap().to_lowercase();
        assert!(req.contains("authorization: bearer tok"));
        assert!(req.contains("if-none-match: \"abc\""));
    }

    #[test]
    fn server_error_codes_come_through() {
        let (url, h) =
            serve("HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 23\r\n\r\n{\"code\":\"unauthorized\"}");
        let e = Client::new(&url, "tok").unwrap().home(None).err().unwrap();
        assert_eq!(e.code, "unauthorized");
        h.join().unwrap();
        assert_eq!(Client::new("", "tok").err().unwrap().code, "no_server");

        let (url, h) = serve("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        let e = Client::new(&url, "tok").unwrap().action(1, &ActionRequest { action: "turn_on".into(), ..Default::default() });
        assert_eq!(e.err().unwrap().code, "server_outdated");
        h.join().unwrap();
    }
}
