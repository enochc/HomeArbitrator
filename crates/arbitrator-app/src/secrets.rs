//! Remembering the server URL and client token in the operating system's
//! secret store: Keychain on macOS, Credential Manager on Windows, Secret
//! Service (GNOME Keyring, KWallet) on Linux, all through the `keyring` crate.
//!
//! macOS remembers "Always Allow" by the program's code signature, so a
//! development build may ask again after each rebuild. The app reads the
//! keychain once per launch and writes only when the login changed (lib.rs).
//!
//! On Android the Kotlin shell encrypts the login with a key held in the
//! Android Keystore (SecretStore.kt). On any other platform nothing is
//! remembered rather than stored badly.

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Login {
    pub url: String,
    pub token: String,
}

impl Login {
    fn encode(&self) -> String {
        format!("v1\n{}\n{}", self.url, self.token)
    }

    fn decode(blob: &str) -> Option<Self> {
        let mut parts = blob.splitn(3, '\n');
        if parts.next()? != "v1" {
            return None;
        }
        let login = Login { url: parts.next()?.to_string(), token: parts.next()?.to_string() };
        (!login.token.is_empty()).then_some(login)
    }
}

/// The saved login, if there is one and it can be read.
pub fn load() -> Option<Login> {
    match backend::load() {
        Ok(Some(blob)) => Login::decode(&blob),
        Ok(None) => None,
        Err(e) => {
            log::warn!("could not read saved login: {e}");
            None
        }
    }
}

pub fn save(login: &Login) -> bool {
    match backend::save(&login.encode()) {
        Ok(()) => true,
        Err(e) => {
            log::warn!("could not save login: {e}");
            false
        }
    }
}

#[cfg(all(any(target_os = "macos", target_os = "windows", target_os = "linux"), not(target_os = "android")))]
mod backend {
    const SERVICE: &str = "home-arbitrator";
    const ACCOUNT: &str = "server";

    fn entry() -> Result<keyring::Entry, String> {
        keyring::Entry::new(SERVICE, ACCOUNT).map_err(|e| e.to_string())
    }

    pub fn load() -> Result<Option<String>, String> {
        match entry()?.get_password() {
            Ok(s) => Ok(Some(s)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn save(blob: &str) -> Result<(), String> {
        entry()?.set_password(blob).map_err(|e| e.to_string())
    }
}

#[cfg(target_os = "android")]
mod backend {
    pub fn load() -> Result<Option<String>, String> {
        crate::android::load_secret()
    }
    pub fn save(blob: &str) -> Result<(), String> {
        crate::android::save_secret(blob)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux", target_os = "android")))]
mod backend {
    pub fn load() -> Result<Option<String>, String> {
        Ok(None)
    }
    pub fn save(_: &str) -> Result<(), String> {
        Err("no secret store on this platform yet".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_round_trips_and_rejects_empty_tokens() {
        let l = Login { url: "https://h:1234".into(), token: "abc".into() };
        assert_eq!(Login::decode(&l.encode()), Some(l));
        assert_eq!(Login::decode("v1\nhttps://h\n"), None);
        assert_eq!(Login::decode("v0\na\nb"), None);
    }
}
