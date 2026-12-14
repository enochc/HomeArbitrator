//! Remembering the server URL and client token.
//!
//! Desktop keeps them in a settings file only the user can read (mode 0600
//! on macOS and Linux), in the usual per-user config folder:
//!
//! - macOS: `~/Library/Application Support/home-arbitrator/login`
//! - Linux: `$XDG_CONFIG_HOME/home-arbitrator/login` (or `~/.config/...`)
//! - Windows: `%APPDATA%\home-arbitrator\login`
//!
//! The OS keychain was tried first, but on macOS every rebuild of an
//! unsigned binary changes its code signature, so the keychain forgot
//! "Always Allow" and asked for the login password several times per launch.
//! The token only controls this home's devices, and it can be revoked on
//! the server with `arbitrator client revoke`.
//!
//! Android gets its Keystore-backed store with the Kotlin shell (M5).

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Login {
    pub url: String,
    pub token: String,
}

impl Login {
    fn encode(&self) -> String {
        format!("v1\n{}\n{}\n", self.url, self.token)
    }

    fn decode(blob: &str) -> Option<Self> {
        let mut parts = blob.lines();
        if parts.next()? != "v1" {
            return None;
        }
        let login = Login { url: parts.next()?.trim().to_string(), token: parts.next()?.trim().to_string() };
        (!login.token.is_empty()).then_some(login)
    }
}

/// The per-user config folder for the app, if the platform has one.
fn dir() -> Option<PathBuf> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(target_os = "macos") {
        env("HOME").map(|h| h.join("Library/Application Support"))
    } else if cfg!(target_os = "windows") {
        env("APPDATA")
    } else if cfg!(target_os = "android") {
        None
    } else {
        env("XDG_CONFIG_HOME").or_else(|| env("HOME").map(|h| h.join(".config")))
    };
    base.map(|b| b.join("home-arbitrator"))
}

fn file() -> Option<PathBuf> {
    dir().map(|d| d.join("login"))
}

/// The saved login, if there is one and it can be read.
pub fn load() -> Option<Login> {
    let path = file()?;
    match std::fs::read_to_string(&path) {
        Ok(text) => Login::decode(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            log::warn!("could not read {}: {e}", path.display());
            None
        }
    }
}

pub fn save(login: &Login) -> bool {
    match write(login) {
        Ok(()) => true,
        Err(e) => {
            log::warn!("could not save login: {e}");
            false
        }
    }
}

fn write(login: &Login) -> std::io::Result<()> {
    let dir = dir().ok_or_else(|| std::io::Error::other("no config folder on this platform"))?;
    write_in(&dir, login)
}

fn write_in(dir: &std::path::Path, login: &Login) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("login");
    let tmp = dir.join("login.tmp");
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        use std::io::Write;
        let mut f = opts.open(&tmp)?;
        f.write_all(login.encode().as_bytes())?;
        f.sync_all()?;
    }
    // Rename over the old file so a crash never leaves half a token.
    std::fs::rename(&tmp, &path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_round_trips_and_rejects_empty_tokens() {
        let l = Login { url: "https://h:8443".into(), token: "abc".into() };
        assert_eq!(Login::decode(&l.encode()), Some(l));
        assert_eq!(Login::decode("v1\nhttps://h\n"), None);
        assert_eq!(Login::decode("v0\na\nb"), None);
    }

    #[test]
    fn the_file_is_private_and_replaced_whole() {
        let dir = std::env::temp_dir().join(format!("arb-login-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write_in(&dir, &Login { url: "u1".into(), token: "t1".into() }).unwrap();
        write_in(&dir, &Login { url: "u2".into(), token: "t2".into() }).unwrap();
        let text = std::fs::read_to_string(dir.join("login")).unwrap();
        assert_eq!(Login::decode(&text), Some(Login { url: "u2".into(), token: "t2".into() }));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("login")).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
