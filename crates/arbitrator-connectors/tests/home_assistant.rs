//! The Home Assistant connector against a scripted fake of its websocket API.

use std::time::Duration;

use arbitrator_connectors::{
    home_assistant::{Config, HomeAssistant},
    Connector, ConnectorError, Push,
};
use arbitrator_core::{Action, LayoutChange};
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
                    { "entity_id": "update.skip", "state": "off", "attributes": {} }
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
                      "hidden_by": null, "disabled_by": null, "entity_category": null }
                ]),
                "call_service" => json!({ "context": {} }),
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
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(
        changes,
        [("light.one".to_string(), "on".to_string()), ("sun.sun".to_string(), "below_horizon".to_string())]
    );

    let t = push.traffic();
    assert_eq!(t.events, 4);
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
