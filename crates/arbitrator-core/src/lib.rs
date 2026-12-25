//! The house database: schema, migrations, and the queries everything else
//! goes through. Sources feed it through [`sync::apply_discovery`]; clients read
//! it through [`home::load_home`].
//!
//! No network code and no async runtime here, so the same crate can back a
//! test, a CLI or the server. Callers on an async runtime should run these
//! functions on a blocking thread.

pub mod clients;
pub mod db;
pub mod edit;
pub mod home;
pub mod house;
pub mod model;
pub mod phones;
pub mod room_marks;
pub mod sync;

pub use db::open;
pub use model::*;

/// Current time in Unix seconds.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
