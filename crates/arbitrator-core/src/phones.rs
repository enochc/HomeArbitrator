//! Saved phone names for room presence. The server keeps everything else
//! about a phone (its room, signal readings, when it was last heard) in
//! memory only; this table holds just what a person would have to type again.

use rusqlite::{params, Connection, Result};

/// One phone's saved name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Phone {
    pub beacon: String,
    pub name: String,
    /// Set by hand in the app. The phone registering its own name doesn't
    /// replace it.
    pub custom: bool,
}

pub fn list(conn: &Connection) -> Result<Vec<Phone>> {
    let mut stmt = conn.prepare_cached("SELECT beacon, name, custom FROM phones ORDER BY beacon")?;
    let rows = stmt.query_map([], |r| Ok(Phone { beacon: r.get(0)?, name: r.get(1)?, custom: r.get(2)? }))?;
    rows.collect()
}

/// Save or replace one phone's name.
pub fn save(conn: &Connection, phone: &Phone, now: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO phones (beacon, name, custom, updated_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(beacon) DO UPDATE SET name = excluded.name, custom = excluded.custom, updated_at = excluded.updated_at",
        params![phone.beacon, phone.name, phone.custom, now],
    )?;
    Ok(())
}

/// Forget a phone's name. True when there was one.
pub fn remove(conn: &Connection, beacon: &str) -> Result<bool> {
    Ok(conn.execute("DELETE FROM phones WHERE beacon = ?1", [beacon])? > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;

    #[test]
    fn save_replace_remove() {
        let c = open_in_memory().unwrap();
        let p = Phone { beacon: "1-2".into(), name: "Enoch".into(), custom: false };
        save(&c, &p, 1).unwrap();
        save(&c, &Phone { name: "Dad".into(), custom: true, ..p.clone() }, 2).unwrap();
        assert_eq!(list(&c).unwrap(), vec![Phone { beacon: "1-2".into(), name: "Dad".into(), custom: true }]);
        assert!(remove(&c, "1-2").unwrap());
        assert!(!remove(&c, "1-2").unwrap());
        assert!(list(&c).unwrap().is_empty());
    }
}
