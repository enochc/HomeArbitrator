//! Client tokens. Each app install or scanner gets its own token so one can be
//! revoked without touching the others. Only a SHA-256 of each token is
//! stored; tokens are 256 random bits, so a plain hash is enough.

use rusqlite::{params, Connection, OptionalExtension, Result};
use sha2::{Digest, Sha256};

const PREFIX: &str = "arb_";
/// `last_seen` is only rewritten when it is older than this, to spare the SD card.
const SEEN_GRANULARITY: i64 = 3600;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn hash_token(token: &str) -> String {
    hex(&Sha256::digest(token.trim().as_bytes()))
}

fn new_token() -> String {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).expect("the OS random source is unavailable");
    format!("{PREFIX}{}", hex(&buf))
}

/// Create a client and return its token. The token is shown once and never
/// stored; lose it and you add the client again.
pub fn add_client(conn: &Connection, name: &str, now: i64) -> Result<String> {
    let token = new_token();
    conn.execute(
        "INSERT INTO clients (name, token_hash, created_at) VALUES (?1, ?2, ?3)",
        params![name, hash_token(&token), now],
    )?;
    Ok(token)
}

/// Mark a client revoked. Returns false if no such client exists.
pub fn revoke_client(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn.execute("UPDATE clients SET revoked = 1 WHERE name = ?1", [name])? > 0)
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClientInfo {
    pub name: String,
    pub created_at: i64,
    pub last_seen: Option<i64>,
    pub revoked: bool,
}

pub fn list_clients(conn: &Connection) -> Result<Vec<ClientInfo>> {
    let mut stmt = conn.prepare("SELECT name, created_at, last_seen, revoked FROM clients ORDER BY name")?;
    let rows = stmt.query_map([], |r| {
        Ok(ClientInfo { name: r.get(0)?, created_at: r.get(1)?, last_seen: r.get(2)?, revoked: r.get(3)? })
    })?;
    rows.collect()
}

/// The client name a token belongs to, if it is valid and not revoked.
pub fn authenticate(conn: &Connection, token: &str, now: i64) -> Result<Option<String>> {
    let found: Option<(i64, String, Option<i64>)> = conn
        .query_row(
            "SELECT id, name, last_seen FROM clients WHERE token_hash = ?1 AND revoked = 0",
            [hash_token(token)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((id, name, last_seen)) = found else { return Ok(None) };
    if last_seen.is_none_or(|t| now - t >= SEEN_GRANULARITY) {
        conn.execute("UPDATE clients SET last_seen = ?2 WHERE id = ?1", params![id, now])?;
    }
    Ok(Some(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;

    #[test]
    fn tokens_authenticate_until_revoked() {
        let c = open_in_memory().unwrap();
        let token = add_client(&c, "phone", 100).unwrap();
        assert!(token.starts_with(PREFIX));
        assert_eq!(authenticate(&c, &token, 200).unwrap().as_deref(), Some("phone"));
        assert_eq!(authenticate(&c, "arb_wrong", 200).unwrap(), None);
        let stored: String = c.query_row("SELECT token_hash FROM clients", [], |r| r.get(0)).unwrap();
        assert_ne!(stored, token, "the token itself must never be stored");
        assert!(revoke_client(&c, "phone").unwrap());
        assert_eq!(authenticate(&c, &token, 300).unwrap(), None);
    }
}
