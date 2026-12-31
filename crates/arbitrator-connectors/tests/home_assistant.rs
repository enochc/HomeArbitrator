//! The Home Assistant connector against a scripted fake of its websocket API.

use std::{collections::BTreeMap, sync::Mutex, time::Duration};

use arbitrator_connectors::{
    home_assistant::{Config, HomeAssistant},
    Connector, ConnectorError, Push, Understood,
};
use arbitrator_core::{HomePlace, OwnPhone, PhoneMove, Travel, Action, LayoutChange};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

/// Serve one websocket connection like Home Assistant would. Every command
/// seen is sent back over `seen`.
async fn fake_ha(token_ok: bool) -> (String, tokio::sync::mpsc::UnboundedReceiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (sock, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
        let send = |v: Value| Message::text(v.to_string());
        ws.send(send(json!({ "type": "auth_required", "ha_version": "2026.12.0" }))).await.unwrap();
        while let Some(Ok(Message::Text(t))) = ws.next().await {
            let m: Value = serde_json::from_str(t.as_str()).unwrap();
            let _ = tx.send(m.clone());
            if m["type"] == "auth" {
                let ok = token_ok && m["access_token"] == "good";
                ws.send(send(json!({ "type": if ok { "auth_ok" } else { "auth_invalid" } }))).await.unwrap();
                if !ok {
                    return;
                }
                continue;
            }
            let id = m["id"].clone();
            let result = match m["type"].as_str().unwrap() {
                "get_states" => json!([
                    { "entity_id": "light.one", "state": "off", "attributes": { "friendly_name": "One" } },
                    { "entity_id": "update.skip", "state": "off", "attributes": {} },
                    { "entity_id": "person.sam", "state": "unknown", "attributes": { "friendly_name": "Sam" } },
                    { "entity_id": "device_tracker.pixel", "state": "home", "attributes": { "friendly_name": "Pixel" } }
                ]),
                "config/area_registry/list" => json!([{ "area_id": "a1", "name": "Den", "floor_id": null, "aliases": [] }]),
                "config/floor_registry/list" => {
                    // Pretend to be an older Home Assistant without floors.
                    let err = json!({ "id": id, "type": "result", "success": false,
                                      "error": { "code": "unknown_command", "message": "Unknown command." } });
                    ws.send(send(err)).await.unwrap();
                    continue;
                }
                "config/device_registry/list" => json!([]),
                "config/entity_registry/list" => json!([
                    { "entity_id": "light.one", "device_id": null, "area_id": "a1",
                      "hidden_by": null, "disabled_by": null, "entity_category": null },
                    { "entity_id": "person.sam", "platform": "person", "unique_id": "sam_1" },
                    { "entity_id": "device_tracker.pixel", "platform": "mobile_app", "unique_id": "x" }
                ]),
                "person/list" => json!({ "storage": [{ "id": "sam_1", "name": "Sam", "device_trackers": ["device_tracker.router"] }], "config": [] }),
                "person/update" | "person/create" => json!({}),
                "call_service" | "execute_script" => json!({ "context": {} }),
                "config/floor_registry/create" => json!({ "floor_id": "upstairs", "name": m["name"], "level": m["level"] }),
                "config/area_registry/update" => json!({ "area_id": m["area_id"] }),
                "config/entity_registry/update" => json!({ "entity_entry": { "entity_id": m["entity_id"] } }),
                "config/area_registry/delete" => json!("success"),
                "subscribe_events" => {
                    assert_eq!(m["event_type"], "state_changed");
                    ws.send(send(json!({ "id": id, "type": "result", "success": true, "result": null })))
                        .await
                        .unwrap();
                    let change = |eid: &str, state: &str, attrs: Value| {
                        send(json!({ "id": id, "type": "event", "event": { "event_type": "state_changed",
                            "data": { "entity_id": eid,
                                      "new_state": { "entity_id": eid, "state": state, "attributes": attrs } } } }))
                    };
                    ws.send(change("light.one", "on", json!({ "brightness": 255 }))).await.unwrap();
                    // Only an attribute Arbitrator drops changed: filtered out.
                    ws.send(change("light.one", "on", json!({ "brightness": 255, "friendly_name": "One!" })))
                        .await
                        .unwrap();
                    ws.send(change("update.skip", "on", json!({}))).await.unwrap();
                    // On the way out, the location changing twice.
                    let sam = json!({ "friendly_name": "Sam", "latitude": 1.5 });
                    ws.send(change("person.sam", "not_home", sam)).await.unwrap();
                    ws.send(change("person.sam", "Work", json!({ "friendly_name": "Sam", "latitude": 2.5 }))).await.unwrap();
                    ws.send(change("sun.sun", "below_horizon", json!({ "next_rising": "t" }))).await.unwrap();
                    let _ = ws.close(None).await;
                    return;
                }
                other => panic!("unexpected command {other}"),
            };
            // An unrelated event first, as a real server might interleave.
            ws.send(send(json!({ "id": 999, "type": "event", "event": {} }))).await.unwrap();
            ws.send(send(json!({ "id": id, "type": "result", "success": true, "result": result }))).await.unwrap();
        }
    });
    (format!("http://{addr}"), rx)
}

fn connector(url: String, token: &str) -> HomeAssistant {
    HomeAssistant::new(Config { id: "ha_main".into(), url, token: token.into(), domains: vec![], push: true, ignore_platforms: vec![], write_layout: true })
}

#[tokio::test]
async fn discovery_reads_states_and_registries() {
    let (url, mut seen) = fake_ha(true).await;
    let d = connector(url, "good").discover().await.unwrap();
    assert_eq!(d.areas.len(), 1);
    assert_eq!(d.areas[0].name, "Den");
    assert_eq!(d.entities.len(), 1);
    assert_eq!(d.entities[0].external_id, "light.one");
    assert_eq!(d.entities[0].area.as_deref(), Some("a1"));
    assert_eq!(d.entities[0].state.as_ref().unwrap().value, "off");

    let mut types = Vec::new();
    while let Ok(m) = seen.try_recv() {
        types.push(m["type"].as_str().unwrap().to_string());
    }
    assert_eq!(types[0], "auth");
    assert!(types.contains(&"get_states".to_string()));
}

#[tokio::test]
async fn a_bad_token_is_reported_as_auth_failure() {
    let (url, _) = fake_ha(true).await;
    let err = connector(url, "bad").discover().await.unwrap_err();
    assert!(matches!(err, ConnectorError::Auth));
    assert_eq!(err.code(), "auth_failed");
}

#[tokio::test]
async fn an_unreachable_server_is_reported_as_such() {
    // Port 9 on localhost has nothing listening.
    let err = connector("http://127.0.0.1:9".into(), "good").discover().await.unwrap_err();
    assert_eq!(err.code(), "source_unreachable");
}

#[tokio::test]
async fn execute_sends_one_call_service() {
    let (url, mut seen) = fake_ha(true).await;
    let action = Action { external_id: "light.one".into(), action: "set_brightness".into(), value: Some(40.0), saturation: None, option: None };
    connector(url, "good").execute(&action).await.unwrap();
    let _auth = seen.recv().await.unwrap();
    let call = seen.recv().await.unwrap();
    assert_eq!(call["type"], "call_service");
    assert_eq!(call["domain"], "light");
    assert_eq!(call["service"], "turn_on");
    assert_eq!(call["service_data"], json!({ "brightness_pct": 40.0 }));
    assert_eq!(call["target"], json!({ "entity_id": "light.one" }));
}

#[tokio::test]
async fn text_goes_out_as_one_script_step() {
    let (url, mut seen) = fake_ha(true).await;
    let action = Action {
        external_id: "media_player.tv".into(),
        action: "show_message".into(),
        option: Some("Dinner is ready".into()),
        ..Default::default()
    };
    let sent = connector(url, "good").execute_all(&[action]).await;
    assert!(sent[0].is_ok(), "{sent:?}");
    let _auth = seen.recv().await.unwrap();
    let call = seen.recv().await.unwrap();
    assert_eq!(call["type"], "execute_script");
    assert_eq!(call["sequence"].as_array().unwrap().len(), 1);
    assert_eq!(call["sequence"][0]["data"], json!({ "message": "Dinner is ready" }));
}

#[tokio::test]
async fn subscribe_reports_kept_changes_until_the_connection_drops() {
    let (url, _) = fake_ha(true).await;
    let ha = connector(url, "good");
    let push = ha.push().expect("push is on");
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let err = push.subscribe(tx).await.unwrap_err();
    assert_eq!(err.code(), "source_unreachable");
    let mut got = Vec::new();
    while let Ok(p) = rx.try_recv() {
        got.push(p);
    }
    assert_eq!(got[0], Push::Subscribed("ha_main".into()));
    let changes: Vec<(String, String)> = got[1..]
        .iter()
        .map(|p| match p {
            Push::Change(c) => (c.external_id.clone(), c.state.value.clone()),
            Push::Person(p) => (p.external_id.clone(), format!("{:?}", p.home)),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(
        changes,
        [
            ("light.one".to_string(), "on".to_string()),
            ("person.sam".to_string(), "Some(false)".to_string()),
            ("sun.sun".to_string(), "below_horizon".to_string())
        ]
    );

    let t = push.traffic();
    assert_eq!(t.events, 6);
    assert!(t.bytes > 0);
    let get = |id: &str| t.entities.iter().find(|e| e.entity_id == id).unwrap().clone();
    let one = get("light.one");
    assert_eq!((one.received, one.kept, one.dropped), (2, 1, 1));
    assert_eq!(t.entities[0].entity_id, "light.one", "busiest first");
    let skip = get("update.skip");
    assert_eq!((skip.received, skip.kept, skip.dropped), (1, 0, 1));
}

/// Accepts subscriptions and then says nothing by itself. The first
/// `answered` pings of each connection get a pong and later ones silence,
/// with the socket left open, like a server that lost power. Reports each
/// command as (connection, type).
async fn quiet_ha(answered: usize) -> (String, tokio::sync::mpsc::UnboundedReceiver<(usize, String)>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut conn = 0;
        while let Ok((sock, _)) = listener.accept().await {
            conn += 1;
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
                ws.send(Message::text(json!({ "type": "auth_required" }).to_string())).await.unwrap();
                let mut pings = 0;
                while let Some(Ok(Message::Text(t))) = ws.next().await {
                    let m: Value = serde_json::from_str(t.as_str()).unwrap();
                    let kind = m["type"].as_str().unwrap().to_string();
                    let reply = match kind.as_str() {
                        "auth" => Some(json!({ "type": "auth_ok" })),
                        "subscribe_events" => {
                            Some(json!({ "id": m["id"], "type": "result", "success": true, "result": null }))
                        }
                        "ping" => {
                            pings += 1;
                            (pings <= answered).then(|| json!({ "id": m["id"], "type": "pong" }))
                        }
                        other => panic!("unexpected command {other}"),
                    };
                    let _ = tx.send((conn, kind));
                    if let Some(r) = reply {
                        ws.send(Message::text(r.to_string())).await.unwrap();
                    }
                }
            });
        }
    });
    (format!("http://{addr}"), rx)
}

#[tokio::test]
async fn a_silent_connection_is_pinged_then_given_up_and_can_be_reopened() {
    let (url, mut seen) = quiet_ha(2).await;
    let ha = connector(url, "good").with_quiet_check(Duration::from_millis(50), Duration::from_millis(500));
    let push = ha.push().unwrap();
    for conn in 1..=2 {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let err = tokio::time::timeout(Duration::from_secs(10), push.subscribe(tx))
            .await
            .expect("a dead connection must not hang")
            .unwrap_err();
        assert_eq!(err.code(), "source_unreachable");
        assert_eq!(rx.try_recv().unwrap(), Push::Subscribed("ha_main".into()));
        let mut kinds = Vec::new();
        while let Ok((c, kind)) = seen.try_recv() {
            assert_eq!(c, conn);
            kinds.push(kind);
        }
        // Two answered pings keep it open; the third gets no answer.
        assert_eq!(kinds, ["auth", "subscribe_events", "ping", "ping", "ping"]);
    }
}

/// A Home Assistant that takes any number of connections and commands. The
/// entity decides how a `call_service` goes: a list with `light.bad` in it
/// fails, `light.slow` answers late, and on the first connection
/// `light.lost` and `switch.lost` make it go silent with the socket open.
/// Reports each command as (connection, message).
async fn busy_ha() -> (String, tokio::sync::mpsc::UnboundedReceiver<(usize, Value)>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut conn = 0;
        while let Ok((sock, _)) = listener.accept().await {
            conn += 1;
            let tx = tx.clone();
            tokio::spawn(async move {
                let (mut out, mut ws) = tokio_tungstenite::accept_async(sock).await.unwrap().split();
                let (say, mut to_say) = tokio::sync::mpsc::unbounded_channel::<Value>();
                tokio::spawn(async move {
                    while let Some(v) = to_say.recv().await {
                        let _ = out.send(Message::text(v.to_string())).await;
                    }
                });
                say.send(json!({ "type": "auth_required" })).unwrap();
                let mut silent = false;
                while let Some(Ok(Message::Text(t))) = ws.next().await {
                    let m: Value = serde_json::from_str(t.as_str()).unwrap();
                    let _ = tx.send((conn, m.clone()));
                    let targets = m["target"].to_string();
                    silent |= conn == 1 && targets.contains(".lost");
                    let mut reply = json!({ "id": m["id"], "type": "result", "success": true, "result": null });
                    match m["type"].as_str().unwrap() {
                        _ if silent => continue,
                        "auth" => reply = json!({ "type": "auth_ok" }),
                        "ping" => reply["type"] = json!("pong"),
                        "conversation/agent/homeassistant/debug" => {
                            let found = SAID.lock().unwrap().get(m["sentences"][0].as_str().unwrap()).cloned();
                            reply["result"] = json!({ "results": Vec::from_iter(found) });
                        }
                        _ if targets.contains("light.bad") => {
                            reply["success"] = json!(false);
                            reply["error"] = json!({ "code": "home_assistant_error", "message": "no answer" });
                        }
                        _ => {}
                    }
                    let say = say.clone();
                    let late = if targets.contains("light.slow") { 300 } else { 0 };
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(late)).await;
                        let _ = say.send(reply);
                    });
                }
            });
        }
    });
    (format!("http://{addr}"), rx)
}

/// How [`busy_ha`] takes a sentence. It has no result for others.
static SAID: Mutex<BTreeMap<String, Value>> = Mutex::new(BTreeMap::new());

fn act(id: &str, action: &str) -> Action {
    Action { external_id: id.into(), action: action.into(), ..Default::default() }
}

/// `ha` with its push connection open, as in the running server.
async fn subscribed(ha: HomeAssistant) -> std::sync::Arc<HomeAssistant> {
    let ha = std::sync::Arc::new(ha);
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let running = ha.clone();
    tokio::spawn(async move { running.push().unwrap().subscribe(tx).await });
    assert_eq!(rx.recv().await.unwrap(), Push::Subscribed("ha_main".into()));
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    ha
}

/// The service calls seen so far, as (connection, target).
fn calls(seen: &mut tokio::sync::mpsc::UnboundedReceiver<(usize, Value)>) -> Vec<(usize, Value)> {
    std::iter::from_fn(|| seen.try_recv().ok())
        .filter(|(_, m)| m["type"] == "call_service")
        .map(|(conn, m)| (conn, m["target"]["entity_id"].clone()))
        .collect()
}

#[tokio::test]
async fn actions_share_the_open_connection_and_a_slow_one_holds_up_only_itself() {
    let (url, mut seen) = busy_ha().await;
    let ha = subscribed(connector(url, "good")).await;
    let started = std::time::Instant::now();
    let slow = tokio::spawn({
        let ha = ha.clone();
        async move { ha.execute(&act("light.slow", "turn_on")).await }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    ha.execute(&act("light.one", "turn_on")).await.unwrap();
    assert!(started.elapsed() < Duration::from_millis(250), "{:?}", started.elapsed());
    slow.await.unwrap().unwrap();
    assert!(started.elapsed() >= Duration::from_millis(300));
    let err = ha.execute(&act("light.bad", "turn_on")).await.unwrap_err();
    assert_eq!(err.code(), "source_error");
    assert_eq!(calls(&mut seen), [(1, json!("light.slow")), (1, json!("light.one")), (1, json!("light.bad"))]);
}

#[tokio::test]
async fn a_room_goes_out_as_one_message_per_service() {
    let (url, mut seen) = busy_ha().await;
    let ha = subscribed(connector(url, "good")).await;
    let off = |id: &str| act(id, "turn_off");
    let results = ha
        .execute_all(&[off("light.a"), off("switch.b"), act("light.x", "no_such"), off("light.c"), off("light.d")])
        .await;
    let codes: Vec<_> = results.iter().map(|r| r.as_ref().err().map(|e| e.code())).collect();
    assert_eq!(codes, [None, None, Some("unsupported_action"), None, None]);
    let mut got = calls(&mut seen);
    got.sort_by_key(|(_, target)| target.to_string());
    assert_eq!(got, [(1, json!("switch.b")), (1, json!(["light.a", "light.c", "light.d"]))]);

    // Doing these twice is not the same as once, so each goes by itself.
    ha.execute_all(&[act("light.a", "toggle"), act("light.c", "toggle")]).await;
    assert_eq!(calls(&mut seen).len(), 2);
}

#[tokio::test]
async fn one_failing_light_is_told_apart_from_the_rest() {
    let (url, mut seen) = busy_ha().await;
    // Also without an open connection.
    let ha = connector(url, "good");
    let results = ha.execute_all(&[act("light.a", "turn_off"), act("light.bad", "turn_off"), act("light.c", "turn_off")]).await;
    let ok: Vec<bool> = results.iter().map(|r| r.is_ok()).collect();
    assert_eq!(ok, [true, false, true]);
    assert_eq!(calls(&mut seen).len(), 4, "together first, then each");
}

#[tokio::test]
async fn an_action_lost_with_the_connection_is_sent_again_unless_that_could_do_it_twice() {
    for (id, action, sent) in [("light.lost", "turn_on", 2), ("switch.lost", "toggle", 1)] {
        let (url, mut seen) = busy_ha().await;
        let ha = connector(url, "good").with_quiet_check(Duration::from_millis(100), Duration::from_millis(100));
        let ha = subscribed(ha).await;
        let res = tokio::time::timeout(Duration::from_secs(5), ha.execute(&act(id, action))).await.expect("must not hang");
        assert_eq!(res.is_ok(), sent == 2, "{action}: {res:?}");
        let got = calls(&mut seen);
        assert_eq!(got.len(), sent, "{got:?}");
        // The connection is gone, so the next one opens its own.
        ha.execute(&act("light.one", "turn_on")).await.unwrap();
        assert_ne!(calls(&mut seen)[0].0, 1);
    }
}

/// The answers are what Home Assistant 2026.2.3 gave.
#[tokio::test]
async fn assist_is_only_sure_of_sentences_it_knows() {
    let (url, mut seen) = busy_ha().await;
    let ha = subscribed(connector(url, "good")).await;
    for (sentence, found, want) in [
        ("who wrote hamlet", json!(null), Understood::No),
        // It would switch on the light called Office.
        (
            "what is the capital of france in the office",
            json!({ "match": true, "fuzzy_match": true, "source": "builtin", "intent": { "name": "HassTurnOn" } }),
            Understood::No,
        ),
        // The closest one it has, without all it needs.
        (
            "play some music",
            json!({ "match": false, "fuzzy_match": false, "source": "builtin", "intent": { "name": "HassMediaSearchAndPlay" } }),
            Understood::No,
        ),
        (
            "what lights are on",
            json!({ "match": true, "fuzzy_match": false, "source": "builtin", "intent": { "name": "HassGetState" } }),
            Understood::Answers,
        ),
        (
            "close the garage door",
            json!({ "match": true, "fuzzy_match": false, "source": "builtin", "intent": { "name": "HassTurnOff" } }),
            Understood::Acts,
        ),
        // Set up by the household for exactly these words.
        (
            "is it movie time",
            json!({ "match": true, "source": "trigger", "sentence_template": "is it movie time" }),
            Understood::Answers,
        ),
    ] {
        SAID.lock().unwrap().insert(sentence.into(), found);
        assert_eq!(ha.assistant().unwrap().understands(sentence).await.unwrap(), want, "{sentence}");
    }
    let asked: Vec<(usize, Value)> =
        std::iter::from_fn(|| seen.try_recv().ok()).filter(|(_, m)| m.get("sentences").is_some()).collect();
    assert_eq!(asked.len(), 6);
    assert!(asked.iter().all(|(conn, m)| *conn == 1 && m["type"] == "conversation/agent/homeassistant/debug"), "{asked:?}");
    // A Home Assistant without the command, or with another answer to it.
    let err = ha.assistant().unwrap().understands("never heard").await.unwrap_err();
    assert_eq!(err.code(), "source_error");
}

#[tokio::test]
async fn layout_changes_go_to_the_registries() {
    let (url, mut seen) = fake_ha(true).await;
    let ha = connector(url, "good");
    let id = ha
        .layout()
        .unwrap()
        .apply_layout(&LayoutChange::CreateFloor { name: "Upstairs".into(), level: Some(1) })
        .await
        .unwrap();
    assert_eq!(id.as_deref(), Some("upstairs"));
    let mut cmds = Vec::new();
    while let Ok(m) = seen.try_recv() {
        cmds.push(m);
    }
    let create = cmds.iter().find(|m| m["type"] == "config/floor_registry/create").unwrap();
    assert_eq!((create["name"].as_str(), create["level"].as_i64()), (Some("Upstairs"), Some(1)));

    let off = HomeAssistant::new(Config {
        id: "ha_main".into(),
        url: "http://127.0.0.1:9".into(),
        token: "good".into(),
        domains: vec![],
        push: true,
        ignore_platforms: vec![],
        write_layout: false,
    });
    assert!(off.layout().is_none(), "write-back off: no layout sync");
}

#[tokio::test]
async fn merging_an_area_moves_its_contents_before_deleting_it() {
    let (url, mut seen) = fake_ha(true).await;
    let ha = connector(url, "good");
    let change = LayoutChange::MergeRooms { from: "a1".into(), into: "a2".into(), names: vec!["Den".into()] };
    ha.layout().unwrap().apply_layout(&change).await.unwrap();
    let mut writes = Vec::new();
    while let Ok(m) = seen.try_recv() {
        if !matches!(m["type"].as_str(), Some("auth" | "config/area_registry/list" | "config/device_registry/list" | "config/entity_registry/list")) {
            writes.push(m);
        }
    }
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert_eq!((writes[0]["type"].as_str(), writes[0]["entity_id"].as_str()), (Some("config/entity_registry/update"), Some("light.one")));
    assert_eq!(writes[0]["area_id"], "a2");
    assert_eq!((writes[1]["type"].as_str(), writes[1]["area_id"].as_str()), (Some("config/area_registry/delete"), Some("a1")));
}

#[test]
fn merge_area_commands_move_devices_entities_and_names() {
    use arbitrator_connectors::home_assistant::merge_area_commands;
    let areas = json!([
        { "area_id": "family_room", "name": "Family Room", "aliases": ["den"] },
        { "area_id": "living_room", "name": "Living Room", "aliases": [] }
    ]);
    let devices = json!([
        { "id": "d1", "area_id": "living_room" },
        { "id": "d2", "area_id": "family_room" },
        { "id": "d3", "area_id": null }
    ]);
    let entities = json!([
        { "entity_id": "light.lamp", "area_id": "living_room" },
        { "entity_id": "light.fan", "area_id": null }
    ]);
    let names = vec!["Living Room".to_string(), "Den".to_string(), "family room".to_string()];
    let cmds = merge_area_commands("living_room", "family_room", &names, &areas, &devices, &entities);
    assert_eq!(
        cmds,
        [
            json!({ "type": "config/device_registry/update", "device_id": "d1", "area_id": "family_room" }),
            json!({ "type": "config/entity_registry/update", "entity_id": "light.lamp", "area_id": "family_room" }),
            json!({ "type": "config/area_registry/update", "area_id": "family_room", "aliases": ["den", "Living Room"] }),
            json!({ "type": "config/area_registry/delete", "area_id": "living_room" }),
        ]
    );
}

#[test]
fn layout_commands_match_home_assistants_registry_api() {
    use arbitrator_connectors::home_assistant::layout_command;
    let m = layout_command(&LayoutChange::RoomFloor { room: "loft".into(), floor: Some("top".into()) }).unwrap();
    assert_eq!(m, json!({ "type": "config/area_registry/update", "area_id": "loft", "floor_id": "top" }));
    let m = layout_command(&LayoutChange::RoomFloor { room: "loft".into(), floor: None }).unwrap();
    assert!(m["floor_id"].is_null());
    let m = layout_command(&LayoutChange::UpdateFloor { floor: "top".into(), name: None, level: Some(2) }).unwrap();
    assert_eq!(m, json!({ "type": "config/floor_registry/update", "floor_id": "top", "level": 2 }));
}

#[test]
fn moving_a_device_moves_its_whole_ha_device() {
    use arbitrator_connectors::home_assistant::move_device_commands;
    use arbitrator_core::MovedEntity;
    let registry = json!([
        { "entity_id": "fan.loft", "device_id": "d1", "area_id": null },
        { "entity_id": "light.loft_fan", "device_id": "d1", "area_id": "office" },
        { "entity_id": "light.porch", "device_id": "d2", "area_id": null },
        { "entity_id": "automation.lone", "device_id": null, "area_id": "loft" }
    ]);
    let e = |id: &str, group: Option<&str>| MovedEntity { external_id: id.into(), group: group.map(str::to_string) };
    // A fan and its light, combined with a second device, plus loose entities.
    let entities = vec![
        e("fan.loft", Some("d1")),
        e("light.loft_fan", Some("d1")),
        e("light.porch", Some("d2")),
        e("automation.lone", None),
        e("light.yaml_only", None),
    ];
    assert_eq!(
        move_device_commands(&entities, Some("loft"), &registry),
        [
            json!({ "type": "config/device_registry/update", "device_id": "d1", "area_id": "loft" }),
            json!({ "type": "config/device_registry/update", "device_id": "d2", "area_id": "loft" }),
            // The light was pinned elsewhere: set back to follow its fan.
            json!({ "type": "config/entity_registry/update", "entity_id": "light.loft_fan", "area_id": null }),
        ]
    );
    let cmds = move_device_commands(&entities, None, &registry);
    assert_eq!(cmds[0], json!({ "type": "config/device_registry/update", "device_id": "d1", "area_id": null }));
    assert!(cmds.contains(&json!({ "type": "config/entity_registry/update", "entity_id": "automation.lone", "area_id": null })));
}

#[test]
fn creating_a_room_makes_an_area() {
    use arbitrator_connectors::home_assistant::layout_command;
    let m = layout_command(&LayoutChange::CreateRoom { name: "Den".into() }).unwrap();
    assert_eq!(m, json!({ "type": "config/area_registry/create", "name": "Den" }));
}

#[tokio::test]
async fn a_phone_is_linked_to_a_person_and_other_trackers_stay() {
    let (url, mut seen) = fake_ha(true).await;
    let ha = connector(url, "good");
    let h = ha.household().unwrap();
    h.link_phone(Some("person.sam"), "Sam", Some("device_tracker.pixel")).await.unwrap();
    let mut last = Value::Null;
    while let Ok(m) = seen.try_recv() {
        last = m;
    }
    assert_eq!(last["type"], "person/update");
    assert_eq!(last["person_id"], "sam_1");
    assert_eq!(last["device_trackers"], json!(["device_tracker.router", "device_tracker.pixel"]));
}

#[tokio::test]
async fn someone_unknown_is_added_and_only_phones_can_be_linked() {
    let (url, mut seen) = fake_ha(true).await;
    connector(url, "good").household().unwrap().link_phone(None, "Kim", Some("device_tracker.pixel")).await.unwrap();
    let mut last = Value::Null;
    while let Ok(m) = seen.try_recv() {
        last = m;
    }
    assert_eq!((&last["type"], &last["name"]), (&json!("person/create"), &json!("Kim")));

    let (url, _seen) = fake_ha(true).await;
    let res = connector(url, "good").household().unwrap().link_phone(Some("person.sam"), "Sam", Some("light.one")).await;
    assert!(matches!(res, Err(ConnectorError::Unsupported)));
}

/// Home Assistant's REST side and websocket on one port, as in real life.
/// `known`: the phone is registered already. Everything asked is sent back.
async fn ha_with_phones(known: bool) -> (String, tokio::sync::mpsc::UnboundedReceiver<Value>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let known = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(known));
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (tx, known) = (tx.clone(), known.clone());
            tokio::spawn(async move {
                let mut start = [0u8; 18];
                while sock.peek(&mut start).await.unwrap() < start.len() {}
                if !start.starts_with(b"GET /api/websocket") {
                    let mut req = Vec::new();
                    while !String::from_utf8_lossy(&req).contains("\r\n\r\n") || (req.starts_with(b"POST") && !req.ends_with(b"}")) {
                        sock.read_buf(&mut req).await.unwrap();
                    }
                    let req = String::from_utf8(req).unwrap();
                    let (head, body) = req.split_once("\r\n\r\n").unwrap();
                    assert!(head.contains("Bearer good"));
                    // The real one answers 201, then fails to set the phone up.
                    assert!(!req.starts_with("POST") || body.contains("os_version"));
                    known.store(true, std::sync::atomic::Ordering::SeqCst);
                    let line = head.lines().next().unwrap().trim_end_matches(" HTTP/1.1");
                    let _ = tx.send(json!({ "type": line, "body": serde_json::from_str::<Value>(body).unwrap_or_default() }));
                    sock.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await.unwrap();
                    return;
                }
                let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
                ws.send(Message::text(json!({ "type": "auth_required" }).to_string())).await.unwrap();
                while let Some(Ok(Message::Text(t))) = ws.next().await {
                    let m: Value = serde_json::from_str(t.as_str()).unwrap();
                    if m["type"] == "auth" {
                        ws.send(Message::text(json!({ "type": "auth_ok" }).to_string())).await.unwrap();
                        continue;
                    }
                    let _ = tx.send(m.clone());
                    let known = known.load(std::sync::atomic::Ordering::SeqCst);
                    let mut entities = vec![json!({ "entity_id": "person.sam", "platform": "person", "unique_id": "sam_1" })];
                    let mut hooks = vec![json!({ "webhook_id": "other", "domain": "mobile_app", "name": "Mobile App: Pixel" })];
                    if known {
                        entities.push(json!({ "entity_id": "device_tracker.sam_a", "platform": "mobile_app",
                            "unique_id": "arbitrator-1a2b-3c4d", "config_entry_id": "e1" }));
                        hooks.push(json!({ "webhook_id": "h1", "domain": "mobile_app", "name": "Mobile App: Sam (Arbitrator 1a2b)" }));
                    }
                    let result = match m["type"].as_str().unwrap() {
                        "config/entity_registry/list" => json!(entities),
                        "webhook/list" => json!(hooks),
                        "webhook/handle" => json!({ "status": 200, "body": "{}" }),
                        "person/list" => json!({ "storage": [{ "id": "sam_1", "name": "Sam", "device_trackers": [] }], "config": [] }),
                        "get_config" => json!({ "latitude": 1.5, "longitude": -2.5, "radius": 120 }),
                        _ => json!({}),
                    };
                    let res = json!({ "id": m["id"], "type": "result", "success": true, "result": result });
                    ws.send(Message::text(res.to_string())).await.unwrap();
                }
            });
        }
    });
    (format!("http://{addr}"), rx)
}

#[tokio::test]
async fn a_phone_that_reports_itself_gets_a_tracker_and_says_how_it_came_home() {
    let phone = OwnPhone { id: "1a2b-3c4d".into(), name: "Sam".into() };
    let (url, mut seen) = ha_with_phones(false).await;
    let ha = connector(url, "good");
    let h = ha.household().unwrap();
    let mut asked = || std::iter::from_fn(|| seen.try_recv().ok()).collect::<Vec<_>>();
    assert_eq!(h.home_place().await.unwrap(), HomePlace { lat: 1.5, lon: -2.5, radius_m: 120.0 });
    assert!(!h.phone_moved(&phone, PhoneMove::Left).await.unwrap(), "not known yet");
    asked();

    h.add_phone(&phone, Some("person.sam")).await.unwrap();
    let all = asked();
    let new = all.iter().find(|m| m["type"] == "POST /api/mobile_app/registrations").unwrap();
    assert_eq!((&new["body"]["device_id"], &new["body"]["device_name"]), (&json!("arbitrator-1a2b-3c4d"), &json!("Sam (Arbitrator 1a2b)")));
    let last = all.last().unwrap();
    assert_eq!((&last["type"], &last["device_trackers"]), (&json!("person/update"), &json!(["device_tracker.sam_a"])));

    assert!(h.phone_moved(&phone, PhoneMove::Arrived { by: Some(Travel::Driving), own_car: Some(true) }).await.unwrap());
    let sent: Vec<_> = asked().into_iter().filter(|m| m["type"] == "webhook/handle").collect();
    assert!(sent.iter().all(|m| m["webhook_id"] == "h1"));
    let said: Vec<Value> = sent.iter().map(|m| serde_json::from_str(m["body"].as_str().unwrap()).unwrap()).collect();
    assert_eq!(said[0]["data"]["attributes"], json!({ "own_car": true }));
    assert_eq!(said[0]["data"]["state"], "driving", "before the arrival that rules start on");
    assert_eq!(said[1], json!({ "type": "update_location", "data": { "in_zones": ["zone.home"] } }));

    assert!(h.phone_moved(&phone, PhoneMove::Left).await.unwrap());
    let sent = asked();
    assert!(sent[1]["body"].as_str().unwrap().contains("unsure"));
    assert!(sent[2]["body"].as_str().unwrap().contains(r#""in_zones":[]"#));

    h.remove_phone(&phone).await.unwrap();
    assert_eq!(asked().last().unwrap()["type"], "DELETE /api/config/config_entries/entry/e1");

    // Home Assistant replaces the old registration by itself. Deleting it
    // first would take the tracker from its person.
    let renamed = OwnPhone { id: "1a2b-3c4d".into(), name: "Samuel".into() };
    h.add_phone(&renamed, Some("person.sam")).await.unwrap();
    let all = asked();
    assert!(!all.iter().any(|m| m["type"].as_str().is_some_and(|t| t.starts_with("DELETE"))));
    let new = all.iter().find(|m| m["type"] == "POST /api/mobile_app/registrations").expect("registered again");
    assert_eq!(new["body"]["device_name"], "Samuel (Arbitrator 1a2b)");
}
