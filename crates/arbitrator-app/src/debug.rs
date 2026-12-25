//! Live presence telemetry, snapshot diffing, and signal-margin helpers for
//! the People and Debug views. Pure Rust with no Slint or network types.

use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use arbitrator_api::{PersonPresence, Presence};

use crate::view;

pub const MAX_EVENTS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    Move,
    Scanner,
    Poll,
    Error,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::Move => "move",
            EventKind::Scanner => "scanner",
            EventKind::Poll => "poll",
            EventKind::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugEvent {
    pub seq: u64,
    pub stamp: String,
    pub kind: EventKind,
    pub summary: String,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScannerDelta {
    pub reports_delta: u64,
    pub rssi_delta: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PersonSignalMetrics {
    pub lead_db: Option<f64>,
    pub runner_up: Option<String>,
    pub flapping_risk: bool,
}

/// Linearly map RSSI in `[-95.0, -45.0]` dBm to `[0.0, 1.0]`.
pub fn rssi_strength(rssi: f64) -> f32 {
    if !rssi.is_finite() {
        return 0.0;
    }
    ((rssi + 95.0) / 50.0).clamp(0.0, 1.0) as f32
}

/// Compute the signal lead between the strongest and second-strongest fresh
/// scanners for a person. A lead under 4.0 dB risks room flapping.
pub fn person_signal_metrics(p: &PersonPresence) -> PersonSignalMetrics {
    let mut fresh: Vec<(&str, f64)> = p
        .scanners
        .iter()
        .filter(|s| s.fresh)
        .map(|s| (s.room.as_str(), s.rssi))
        .collect();
    fresh.sort_by(|a, b| b.1.total_cmp(&a.1));
    if fresh.len() >= 2 {
        let lead = (fresh[0].1 - fresh[1].1).max(0.0);
        PersonSignalMetrics {
            lead_db: Some(lead),
            runner_up: Some(fresh[1].0.to_string()),
            flapping_risk: lead < 4.0,
        }
    } else {
        PersonSignalMetrics {
            lead_db: None,
            runner_up: None,
            flapping_risk: false,
        }
    }
}

pub fn active_scanners(p: &Presence) -> usize {
    p.scanners.iter().filter(|s| s.last_report_s <= 30).count()
}

pub fn placed_people(p: &Presence) -> usize {
    p.people.iter().filter(|x| x.room.is_some()).count()
}

fn person_key(p: &PersonPresence) -> String {
    if !p.beacon.is_empty() {
        p.beacon.clone()
    } else {
        view::person_label(p)
    }
}

fn format_stamp(started: Instant, now: Instant) -> String {
    let secs = now.saturating_duration_since(started).as_secs();
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Tracks poll statistics, per-poll scanner/RSSI deltas, and a bounded event
/// stream across presence refreshes.
#[derive(Debug, Clone)]
pub struct PresenceTelemetry {
    pub started: Instant,
    pub polls: u64,
    pub errors: u64,
    pub moves_seen: u64,
    pub last_latency_ms: u32,
    pub total_latency_ms: u64,
    pub last_ok_at: Option<Instant>,
    pub last_error: Option<String>,
    pub prev: Option<Presence>,
    pub scanner_deltas: HashMap<String, ScannerDelta>,
    pub reading_deltas: HashMap<(String, String), f64>,
    pub events: VecDeque<DebugEvent>,
    next_seq: u64,
}

impl Default for PresenceTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

impl PresenceTelemetry {
    pub fn new() -> Self {
        Self::with_start(Instant::now())
    }

    pub fn with_start(started: Instant) -> Self {
        Self {
            started,
            polls: 0,
            errors: 0,
            moves_seen: 0,
            last_latency_ms: 0,
            total_latency_ms: 0,
            last_ok_at: None,
            last_error: None,
            prev: None,
            scanner_deltas: HashMap::new(),
            reading_deltas: HashMap::new(),
            events: VecDeque::new(),
            next_seq: 1,
        }
    }

    fn push_event(&mut self, now: Instant, kind: EventKind, summary: String, detail: String) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.events.push_front(DebugEvent {
            seq,
            stamp: format_stamp(self.started, now),
            kind,
            summary,
            detail,
        });
        if self.events.len() > MAX_EVENTS {
            self.events.truncate(MAX_EVENTS);
        }
    }

    pub fn record_ok(&mut self, next: &Presence, latency_ms: u32, now: Instant) {
        self.polls += 1;
        self.last_latency_ms = latency_ms;
        self.total_latency_ms += latency_ms as u64;
        self.last_ok_at = Some(now);
        self.last_error = None;

        self.scanner_deltas.clear();
        self.reading_deltas.clear();

        if let Some(prev) = self.prev.take() {
            let prev_scanners: HashMap<&str, _> = prev.scanners.iter().map(|s| (s.room.as_str(), s)).collect();
            for s in &next.scanners {
                if let Some(old) = prev_scanners.get(s.room.as_str()) {
                    let reports_delta = s.reports.saturating_sub(old.reports);
                    let rssi_delta = Some(s.rssi - old.rssi).filter(|d| d.abs() >= 0.05);
                    self.scanner_deltas.insert(
                        s.room.clone(),
                        ScannerDelta { reports_delta, rssi_delta },
                    );
                    if reports_delta > 0 {
                        let who = s.name.as_deref().filter(|n| !n.is_empty()).unwrap_or(&s.beacon);
                        self.push_event(
                            now,
                            EventKind::Scanner,
                            format!("{} +{} reports", s.room, reports_delta),
                            format!("{who} at {:.1} dBm ({}s ago)", s.rssi, s.last_report_s),
                        );
                    }
                } else {
                    self.scanner_deltas.insert(
                        s.room.clone(),
                        ScannerDelta { reports_delta: s.reports, rssi_delta: None },
                    );
                    let who = s.name.as_deref().filter(|n| !n.is_empty()).unwrap_or(&s.beacon);
                    self.push_event(
                        now,
                        EventKind::Scanner,
                        format!("{} scanner online ({} reports)", s.room, s.reports),
                        format!("{who} at {:.1} dBm ({}s ago)", s.rssi, s.last_report_s),
                    );
                }
            }

            let prev_people: HashMap<String, &PersonPresence> =
                prev.people.iter().map(|p| (person_key(p), p)).collect();
            for p in &next.people {
                let key = person_key(p);
                let who = view::person_label(p);
                if let Some(old) = prev_people.get(&key) {
                    if old.room != p.room {
                        self.moves_seen += 1;
                        let summary = match (old.room.as_deref(), p.room.as_deref()) {
                            (Some(from), Some(to)) => format!("{who}: {from} -> {to}"),
                            (None, Some(to)) => format!("{who} entered {to}"),
                            (Some(from), None) => format!("{who} left {from}"),
                            (None, None) => unreachable!(),
                        };
                        let metrics = person_signal_metrics(p);
                        let detail = match (metrics.lead_db, metrics.runner_up) {
                            (Some(lead), Some(other)) => format!("+{lead:.1} dB over {other}"),
                            _ => "single scanner reading".into(),
                        };
                        self.push_event(now, EventKind::Move, summary, detail);
                    }
                    let old_readings: HashMap<&str, f64> =
                        old.scanners.iter().map(|r| (r.room.as_str(), r.rssi)).collect();
                    for r in &p.scanners {
                        if let Some(&old_rssi) = old_readings.get(r.room.as_str()) {
                            let delta = r.rssi - old_rssi;
                            if delta.abs() >= 0.05 {
                                self.reading_deltas.insert((key.clone(), r.room.clone()), delta);
                            }
                        }
                    }
                } else if let Some(to) = p.room.as_deref() {
                    self.moves_seen += 1;
                    self.push_event(
                        now,
                        EventKind::Move,
                        format!("{who} entered {to}"),
                        "first seen in this room".into(),
                    );
                }
            }
        } else {
            self.push_event(
                now,
                EventKind::Poll,
                format!("Connected ({} phones, {} scanners)", next.people.len(), next.scanners.len()),
                format!("initial snapshot in {latency_ms} ms"),
            );
        }

        self.prev = Some(next.clone());
    }

    pub fn record_err(&mut self, code: &str, detail: &str, latency_ms: u32, now: Instant) {
        self.polls += 1;
        self.errors += 1;
        self.last_latency_ms = latency_ms;
        self.total_latency_ms += latency_ms as u64;
        self.last_error = Some(code.to_string());
        let detail = if detail.is_empty() {
            format!("failed after {latency_ms} ms")
        } else {
            format!("{detail} ({latency_ms} ms)")
        };
        self.push_event(now, EventKind::Error, format!("Poll failed: {code}"), detail);
    }

    pub fn clear_events(&mut self) {
        self.events.clear();
    }

    pub fn avg_latency_ms(&self) -> u32 {
        (self.total_latency_ms.checked_div(self.polls).unwrap_or(0)) as u32
    }

    pub fn last_ok_ago_s(&self, now: Instant) -> i32 {
        match self.last_ok_at {
            Some(at) => now.saturating_duration_since(at).as_secs().min(i32::MAX as u64) as i32,
            None => -1,
        }
    }

    pub fn scanner_delta(&self, room: &str) -> Option<&ScannerDelta> {
        self.scanner_deltas.get(room)
    }

    pub fn reading_delta(&self, beacon: &str, label: &str, room: &str) -> Option<f64> {
        let key = if !beacon.is_empty() { beacon } else { label };
        self.reading_deltas.get(&(key.to_string(), room.to_string())).copied()
    }

    pub fn filtered_events(&self, filter: &str) -> Vec<&DebugEvent> {
        self.events
            .iter()
            .filter(|e| match filter {
                "move" => e.kind == EventKind::Move,
                "scanner" => e.kind == EventKind::Scanner,
                "error" => e.kind == EventKind::Error,
                _ => true,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use arbitrator_api::{ScannerReading, ScannerStatus};

    fn reading(room: &str, rssi: f64, age_s: u64, fresh: bool) -> ScannerReading {
        ScannerReading { room: room.into(), rssi, age_s, fresh }
    }

    #[test]
    fn rssi_strength_clamps_expected_range() {
        assert_eq!(rssi_strength(-110.0), 0.0);
        assert_eq!(rssi_strength(-95.0), 0.0);
        assert!((rssi_strength(-70.0) - 0.5).abs() < 1e-6);
        assert_eq!(rssi_strength(-45.0), 1.0);
        assert_eq!(rssi_strength(-20.0), 1.0);
        assert_eq!(rssi_strength(f64::NAN), 0.0);
    }

    #[test]
    fn signal_metrics_flags_close_fresh_scanners() {
        let close = PersonPresence {
            beacon: "1111-2222".into(),
            name: Some("Enoch".into()),
            room: Some("Loft".into()),
            last_heard_s: Some(1),
            scanners: vec![
                reading("Loft", -64.0, 1, true),
                reading("Family Room", -67.2, 2, true),
                reading("Kitchen", -80.0, 90, false),
            ],
            ..Default::default()
        };
        let m = person_signal_metrics(&close);
        assert!(m.flapping_risk);
        assert_eq!(m.runner_up.as_deref(), Some("Family Room"));
        assert!((m.lead_db.unwrap() - 3.2).abs() < 1e-6);

        let clear = PersonPresence {
            scanners: vec![
                reading("Office", -55.0, 1, true),
                reading("Loft", -72.0, 2, true),
                reading("Garage", -56.0, 120, false),
            ],
            ..close
        };
        let m = person_signal_metrics(&clear);
        assert!(!m.flapping_risk);
        assert_eq!(m.runner_up.as_deref(), Some("Loft"));
        assert!((m.lead_db.unwrap() - 17.0).abs() < 1e-6);
    }

    #[test]
    fn telemetry_tracks_moves_deltas_errors_and_event_cap() {
        let t0 = Instant::now();
        let mut tel = PresenceTelemetry::with_start(t0);

        let snap1 = Presence {
            people: vec![PersonPresence {
                beacon: "f2b1-4d14".into(),
                name: Some("Enoch".into()),
                room: Some("Office".into()),
                last_heard_s: Some(2),
                scanners: vec![reading("Office", -68.0, 2, true), reading("Loft", -74.0, 4, true)],
                ..Default::default()
            }],
            scanners: vec![ScannerStatus {
                room: "Office".into(),
                last_report_s: 2,
                reports: 10,
                beacon: "f2b1-4d14".into(),
                name: Some("Enoch".into()),
                rssi: -68.0,
                led: None,
            }],
            changes: vec![],
            ..Default::default()
        };
        tel.record_ok(&snap1, 40, t0 + Duration::from_secs(1));
        assert_eq!(tel.polls, 1);
        assert_eq!(tel.events.len(), 1);
        assert_eq!(tel.events[0].kind, EventKind::Poll);

        let snap2 = Presence {
            people: vec![PersonPresence {
                beacon: "f2b1-4d14".into(),
                name: Some("Enoch".into()),
                room: Some("Loft".into()),
                last_heard_s: Some(1),
                scanners: vec![reading("Loft", -62.0, 1, true), reading("Office", -70.5, 3, true)],
                ..Default::default()
            }],
            scanners: vec![ScannerStatus {
                room: "Office".into(),
                last_report_s: 3,
                reports: 14,
                beacon: "f2b1-4d14".into(),
                name: Some("Enoch".into()),
                rssi: -70.5,
                led: None,
            }],
            changes: vec![],
            ..Default::default()
        };
        tel.record_ok(&snap2, 60, t0 + Duration::from_secs(3));
        assert_eq!(tel.polls, 2);
        assert_eq!(tel.moves_seen, 1);
        assert_eq!(tel.avg_latency_ms(), 50);
        assert_eq!(tel.scanner_delta("Office").unwrap().reports_delta, 4);
        assert!((tel.scanner_delta("Office").unwrap().rssi_delta.unwrap() + 2.5).abs() < 1e-6);
        assert!((tel.reading_delta("f2b1-4d14", "Enoch", "Loft").unwrap() - 12.0).abs() < 1e-6);
        assert_eq!(tel.filtered_events("move").len(), 1);
        assert_eq!(tel.filtered_events("scanner").len(), 1);

        tel.record_err("network", "timed out", 3000, t0 + Duration::from_secs(5));
        assert_eq!(tel.errors, 1);
        assert_eq!(tel.last_error.as_deref(), Some("network"));
        assert!(tel.prev.is_some(), "errors must preserve last good snapshot");
        assert_eq!(tel.filtered_events("error").len(), 1);

        for i in 0..220u64 {
            let mut s = snap2.clone();
            s.scanners[0].reports = 20 + i;
            tel.record_ok(&s, 20, t0 + Duration::from_secs(10 + i));
        }
        assert_eq!(tel.events.len(), MAX_EVENTS);
    }
}
