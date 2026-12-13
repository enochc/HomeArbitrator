//! Opening the database and bringing its schema up to date.
//!
//! Migrations are plain SQL, applied in order inside one transaction each,
//! with SQLite's `user_version` recording how many have run. Append new ones
//! to [`MIGRATIONS`]; never edit one that has shipped.

use std::path::Path;

use rusqlite::{Connection, Result};

/// Each entry moves the schema up one version. Index 0 is version 1.
const MIGRATIONS: &[&str] = &[include_str!("../migrations/0001_core.sql")];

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
}
