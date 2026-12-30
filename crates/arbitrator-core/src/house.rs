//! House facts, rule sets and the voice command log: what moved over from
//! MeatHandler's `house-facts.md`, `answer-rules.json` and `voice-log.jsonl`.

use std::io::BufRead;

use rusqlite::{params, Connection, OptionalExtension, Result};
use serde_json::Value;

/// All facts together, with a newline between each, stay under this. They go
/// into the model's cached prompt, so every character is read by the model after
/// a change. Same limit as MeatHandler.
pub const MAX_FACTS_CHARS: usize = 4000;

/// Name of the answer gate's rule set.
pub const ANSWER_GATE: &str = "answer_gate";

/// Rule `kind` for structured automations stored in the `rules` table.
pub const AUTOMATION_KIND: &str = "automation";

/// Facts from a `house-facts.md`-style text: one per line, list markers and
/// blank lines dropped, `#` lines are comments.
pub fn facts_from_text(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.trim().trim_start_matches(['-', '*']).trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect()
}

pub fn get_facts(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached("SELECT text FROM facts ORDER BY position, id")?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    rows.collect()
}

/// Replace every fact. `Ok(false)` if they are over [`MAX_FACTS_CHARS`], and
/// nothing changes.
pub fn set_facts(conn: &mut Connection, facts: &[String], now: i64) -> Result<bool> {
    let clean: Vec<String> = facts
        .iter()
        .map(|f| f.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|f| !f.is_empty())
        .collect();
    if clean.join("\n").chars().count() > MAX_FACTS_CHARS {
        return Ok(false);
    }
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM facts", [])?;
    for (i, f) in clean.iter().enumerate() {
        tx.execute("INSERT INTO facts (position, text, created_at) VALUES (?1, ?2, ?3)", params![i as i64, f, now])?;
    }
    tx.commit()?;
    Ok(true)
}

pub fn get_rule(conn: &Connection, name: &str) -> Result<Option<Value>> {
    let body: Option<String> =
        conn.query_row("SELECT body FROM rules WHERE name = ?1", [name], |r| r.get(0)).optional()?;
    Ok(body.and_then(|b| serde_json::from_str(&b).ok()))
}

pub fn set_rule(conn: &Connection, name: &str, kind: &str, body: &Value, now: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO rules (name, kind, body, updated_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(name) DO UPDATE SET kind = ?2, body = ?3, updated_at = ?4",
        params![name, kind, body.to_string(), now],
    )?;
    Ok(())
}

/// Every rule of `kind`, ordered by name. Unparseable bodies are skipped.
pub fn list_rules(conn: &Connection, kind: &str) -> Result<Vec<(String, Value)>> {
    let mut stmt = conn.prepare_cached("SELECT name, body FROM rules WHERE kind = ?1 ORDER BY name")?;
    let rows = stmt.query_map([kind], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (name, body) = row?;
        if let Ok(value) = serde_json::from_str(&body) {
            out.push((name, value));
        }
    }
    Ok(out)
}

/// Remove a rule by name. Returns `true` when a row was deleted.
pub fn delete_rule(conn: &Connection, name: &str) -> Result<bool> {
    let n = conn.execute("DELETE FROM rules WHERE name = ?1", [name])?;
    Ok(n > 0)
}

#[derive(Debug, Default, PartialEq)]
pub struct LogImport {
    pub imported: u32,
    /// Already in the database (same time and words).
    pub duplicates: u32,
    /// Not JSON, or missing `heard` or a readable `time`.
    pub unreadable: u32,
}

/// Import a `voice-log.jsonl` stream. Safe to run again: entries already
/// imported are skipped.
pub fn import_voice_log(conn: &mut Connection, input: impl BufRead) -> std::io::Result<LogImport> {
    let mut out = LogImport::default();
    let tx = conn.transaction().map_err(std::io::Error::other)?;
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            out.unreadable += 1;
            continue;
        };
        let (Some(_), Some(time)) = (v["heard"].as_str(), v["time"].as_str()) else {
            out.unreadable += 1;
            continue;
        };
        let Some(at) = parse_rfc3339(time) else {
            out.unreadable += 1;
            continue;
        };
        let inserted = insert_command(&tx, &v, at, time, line.trim()).map_err(std::io::Error::other)?;
        if inserted == 1 {
            out.imported += 1;
        } else {
            out.duplicates += 1;
        }
    }
    tx.commit().map_err(std::io::Error::other)?;
    Ok(out)
}

/// Add one command to the log. `entry` has MeatHandler's voice log fields
/// (`heard`, `room`, `ok`, `say`, `source`, `action`, `entity_id`, `value`,
/// `ms`); `raw` is kept whole. Returns 0 if the same time and words are
/// already there.
pub fn insert_command(conn: &Connection, v: &Value, at: i64, time: &str, raw: &str) -> Result<usize> {
    conn.execute(
        "INSERT OR IGNORE INTO commands (at, time, heard, room, ok, say, source, action, entity_id, value, ms, data)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            at,
            time,
            v["heard"].as_str().unwrap_or(""),
            v["room"].as_str(),
            v["ok"].as_bool(),
            v["say"].as_str(),
            v["source"].as_str(),
            v["action"].as_str(),
            v["entity_id"].as_str().filter(|s| !s.is_empty()),
            v["value"].as_f64(),
            v["ms"].as_i64(),
            raw,
        ],
    )
}

/// Unix seconds from an RFC 3339 time such as `2026-12-01T18:22:01.5-07:00`.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    // Skip fractional seconds.
    let mut i = 19;
    if b.get(i) == Some(&b'.') {
        i += 1;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    let offset = match b.get(i)? {
        b'Z' | b'z' if i + 1 == b.len() => 0,
        sign @ (b'+' | b'-') if i + 6 == b.len() && b[i + 3] == b':' => {
            let m = num(i + 1..i + 3)? * 60 + num(i + 4..i + 6)?;
            if *sign == b'+' {
                m * 60
            } else {
                -m * 60
            }
        }
        _ => return None,
    };
    // Days from the civil date (Howard Hinnant's algorithm).
    let (y, mo) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * mo + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + se - offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;
    use serde_json::json;

    #[test]
    fn rfc3339_times_parse_with_offsets_and_fractions() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2026-12-13T21:53:19+00:00"), Some(1_797_198_799));
        assert_eq!(parse_rfc3339("2026-12-13T14:53:19.582252-07:00"), Some(1_797_198_799));
        assert_eq!(parse_rfc3339("2024-02-29T12:00:00Z"), Some(1_709_208_000));
        assert_eq!(parse_rfc3339("yesterday"), None);
        assert_eq!(parse_rfc3339("2026-13-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("2026-12-13T21:53:19"), None);
    }

    #[test]
    fn facts_read_like_meathandler_and_respect_the_limit() {
        let mut c = open_in_memory().unwrap();
        let facts = facts_from_text("# House\n- Trash day is Tuesday\n\n* The wifi is boss  \n");
        assert_eq!(facts, ["Trash day is Tuesday", "The wifi is boss"]);
        assert!(set_facts(&mut c, &facts, 1).unwrap());
        assert_eq!(get_facts(&c).unwrap(), facts);
        let too_long = vec!["x".repeat(MAX_FACTS_CHARS + 1)];
        assert!(!set_facts(&mut c, &too_long, 2).unwrap());
        assert_eq!(get_facts(&c).unwrap(), facts, "a refused update changes nothing");
    }

    #[test]
    fn rules_round_trip() {
        let c = open_in_memory().unwrap();
        assert_eq!(get_rule(&c, ANSWER_GATE).unwrap(), None);
        set_rule(&c, ANSWER_GATE, "answer_gate", &json!({ "general": false }), 1).unwrap();
        set_rule(&c, ANSWER_GATE, "answer_gate", &json!({ "general": true }), 2).unwrap();
        assert_eq!(get_rule(&c, ANSWER_GATE).unwrap(), Some(json!({ "general": true })));

        set_rule(&c, "arbitrator_b", AUTOMATION_KIND, &json!({ "name": "B" }), 3).unwrap();
        set_rule(&c, "arbitrator_a", AUTOMATION_KIND, &json!({ "name": "A" }), 4).unwrap();
        let list = list_rules(&c, AUTOMATION_KIND).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].0, "arbitrator_a");
        assert_eq!(list[1].0, "arbitrator_b");
        assert!(delete_rule(&c, "arbitrator_a").unwrap());
        assert!(!delete_rule(&c, "arbitrator_a").unwrap());
        assert_eq!(list_rules(&c, AUTOMATION_KIND).unwrap().len(), 1);
    }

    #[test]
    fn voice_log_imports_once_and_counts_bad_lines() {
        let mut c = open_in_memory().unwrap();
        let log = r#"{"heard":"turn on the porch light","room":null,"ok":true,"say":"Porch light on.","source":"matcher","action":"turn_on","entity_id":"light.x","value":null,"ms":120,"time":"2026-12-01T18:22:01.5-07:00"}
not json
{"heard":"what time is it","ok":true,"say":"It's 6:22.","source":"clock","action":"answer","entity_id":"","time":"2026-12-01T18:22:30-07:00"}
{"heard":"no time"}
"#;
        let r = import_voice_log(&mut c, log.as_bytes()).unwrap();
        assert_eq!(r, LogImport { imported: 2, duplicates: 0, unreadable: 2 });
        let r = import_voice_log(&mut c, log.as_bytes()).unwrap();
        assert_eq!(r, LogImport { imported: 0, duplicates: 2, unreadable: 2 });
        let (entity, ms): (Option<String>, Option<i64>) = c
            .query_row("SELECT entity_id, ms FROM commands WHERE source = 'clock'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((entity, ms), (None, None));
    }
}
