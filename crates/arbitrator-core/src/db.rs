//! Opening the database and bringing its schema up to date.
//!
//! Migrations are plain SQL, applied in order inside one transaction each,
//! with SQLite's `user_version` recording how many have run. Append new ones
//! to [`MIGRATIONS`]; never edit one that has shipped.

use std::path::Path;

use rusqlite::{Connection, Result};

/// Each entry moves the schema up one version. Index 0 is version 1.
const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_core.sql"),
    include_str!("../migrations/0002_naming_and_import.sql"),
    include_str!("../migrations/0003_houses_and_floors.sql"),
    include_str!("../migrations/0004_routes_and_duplicates.sql"),
    include_str!("../migrations/0005_room_merges.sql"),
    include_str!("../migrations/0006_phones.sql"),
    include_str!("../migrations/0007_floor_heights.sql"),
    include_str!("../migrations/0008_entity_controls.sql"),
    include_str!("../migrations/0009_lights_follow.sql"),
    include_str!("../migrations/0010_room_marks.sql"),
    include_str!("../migrations/0011_lights_at_sunset.sql"),
    include_str!("../migrations/0012_tv_welcome.sql"),
];

/// Open (or create) the database file and run any pending migrations.
pub fn open(path: impl AsRef<Path>) -> Result<Connection> {
    let conn = Connection::open(path)?;
    configure(&conn)?;
    migrate(&conn)?;
    Ok(conn)
}

/// An in-memory database with the full schema, for tests.
pub fn open_in_memory() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    configure(&conn)?;
    migrate(&conn)?;
    Ok(conn)
}

fn configure(conn: &Connection) -> Result<()> {
    // WAL plus synchronous=NORMAL means one fsync per checkpoint rather than
    // per commit, which is kind to an SD card. A crash can lose the last few
    // commits but never corrupts the file.
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(())
}

/// Schema version this build expects.
pub fn latest_version() -> i64 {
    MIGRATIONS.len() as i64
}

fn migrate(conn: &Connection) -> Result<()> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if current > latest_version() {
        // A newer build wrote this file. Refuse rather than guess.
        return Err(rusqlite::Error::InvalidQuery);
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_run_once_and_reopen_cleanly() {
        let dir = std::env::temp_dir().join(format!("arb-db-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.db");
        let _ = std::fs::remove_file(&path);
        {
            let c = open(&path).unwrap();
            let v: i64 = c.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
            assert_eq!(v, latest_version());
        }
        // Second open must not re-run anything.
        let c = open(&path).unwrap();
        let n: i64 = c.query_row("SELECT count(*) FROM sources", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_v1_database_with_data_upgrades() {
        let c = Connection::open_in_memory().unwrap();
        configure(&c).unwrap();
        c.execute_batch(MIGRATIONS[0]).unwrap();
        c.pragma_update(None, "user_version", 1).unwrap();
        c.execute_batch(
            "INSERT INTO sources (id, kind) VALUES ('ha_main', 'home_assistant');
             INSERT INTO rooms (name, floor, source_id, external_id) VALUES ('Office', 'Upstairs', 'ha_main', 'office');
             INSERT INTO rooms (name, floor, source_id, external_id) VALUES ('Den', 'Upstairs', 'ha_main', 'den');
             INSERT INTO devices (name, kind, created_at) VALUES ('Lamp', 'light', 0);",
        )
        .unwrap();
        migrate(&c).unwrap();
        let v: i64 = c.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(v, latest_version());
        let names: (String, String) = c
            .query_row("SELECT r.source_name, d.source_name FROM rooms r, devices d", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(names, ("Office".into(), "Lamp".into()));
        // 0003: one floor per old floor name, rooms linked to it, one house.
        let floors: Vec<(i64, String)> = c
            .prepare("SELECT f.id, f.name FROM floors f")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(floors.len(), 1);
        assert_eq!(floors[0].1, "Upstairs");
        let linked: i64 =
            c.query_row("SELECT count(*) FROM rooms WHERE floor_id = ?1 AND house_id = 1", [floors[0].0], |r| r.get(0)).unwrap();
        assert_eq!(linked, 2);
    }
}
