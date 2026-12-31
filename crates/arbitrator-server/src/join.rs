//! Letting a new device in: a signed-in device asks for a short code, and
//! whoever types it on the new one gets a login of their own for it.
//!
//! A code works once and not for long, and is kept in memory only, so a
//! restart forgets it. `/v1/clients/join` is open to anyone who can reach the
//! server; what guards it is the size of the code (30^8) and that every code
//! is dropped after [`MAX_WRONG`] wrong ones.
//!
//! An invite is a link to `GET /v1/join` with the code after a `#`. That page
//! opens the app. It is the same for everyone and never learns the code here.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arbitrator_api::{codes, join_code, Join, JoinCode, Joined};
use arbitrator_core::clients;
use axum::{
    extract::{rejection::JsonRejection, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    Json,
};

use crate::{bad_body, error, internal, App};

const VALID_FOR: Duration = Duration::from_secs(20 * 60);
/// Codes out at the same time. One more, and the oldest stops working.
const MAX_CODES: usize = 10;
const MAX_WRONG: u32 = 100;

#[derive(Default)]
pub struct Codes(Mutex<Out>);

#[derive(Default)]
struct Out {
    /// A code's hash and when it runs out, oldest first.
    codes: Vec<(String, Instant)>,
    /// Wrong ones tried since there was last no code out.
    wrong: u32,
}

impl Codes {
    fn out(&self, now: Instant) -> std::sync::MutexGuard<'_, Out> {
        let mut out = self.0.lock().unwrap_or_else(|p| p.into_inner());
        out.codes.retain(|(_, until)| *until > now);
        if out.codes.is_empty() {
            out.wrong = 0;
        }
        out
    }

    fn add(&self, code: &str, now: Instant) {
        let mut out = self.out(now);
        if out.codes.len() >= MAX_CODES {
            out.codes.remove(0);
        }
        out.codes.push((clients::hash_token(code), now + VALID_FOR));
    }

    /// Whether `typed` is a code that is out. It isn't anymore afterwards.
    fn take(&self, typed: &str, now: Instant) -> bool {
        let mut out = self.out(now);
        let hash = join_code(typed).map(|c| clients::hash_token(&c));
        if let Some(i) = out.codes.iter().position(|(h, _)| Some(h) == hash.as_ref()) {
            out.codes.remove(i);
            return true;
        }
        if !out.codes.is_empty() {
            out.wrong += 1;
            if out.wrong >= MAX_WRONG {
                tracing::warn!("too many wrong codes for a new device, dropping those that are out");
                out.codes.clear();
            }
        }
        false
    }
}

/// `GET /v1/join`: where an invite leads (`join.html`).
pub async fn get_page() -> Html<&'static str> {
    Html(include_str!("join.html"))
}

/// `POST /v1/clients/code`: a code that lets one more device in.
pub async fn post_code(State(app): State<Arc<App>>) -> Response {
    let code = clients::new_code();
    app.join.add(&code, Instant::now());
    tracing::info!("made a code for a new device");
    Json(JoinCode { code, valid_s: VALID_FOR.as_secs() }).into_response()
}

/// `POST /v1/clients/join {code, device}`: trade a code for a login. Needs no
/// token.
pub async fn post_join(State(app): State<Arc<App>>, body: Result<Json<Join>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if !app.join.take(&req.code, Instant::now()) {
        return error(StatusCode::FORBIDDEN, codes::BAD_CODE);
    }
    match app.db(move |c| clients::add_device(c, &req.device, arbitrator_core::now())).await {
        Ok((name, token)) => {
            tracing::info!(client = %name, "a new device joined");
            Json(Joined { token }).into_response()
        }
        Err(e) => internal(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_works_once_and_not_for_long() {
        let (codes, t) = (Codes::default(), Instant::now());
        codes.add("ABCDEFGH", t);
        assert!(!codes.take("ABCDEFGJ", t));
        assert!(codes.take("abcd-efgh", t));
        assert!(!codes.take("ABCDEFGH", t));

        codes.add("ABCDEFGH", t);
        assert!(!codes.take("ABCDEFGH", t + VALID_FOR));
    }

    #[test]
    fn guessing_ends_every_code() {
        let (codes, t) = (Codes::default(), Instant::now());
        codes.add("ABCDEFGH", t);
        for _ in 0..MAX_WRONG {
            assert!(!codes.take("22222222", t));
        }
        assert!(!codes.take("ABCDEFGH", t));
        // The next code starts over.
        codes.add("ABCDEFGH", t);
        assert!(!codes.take("nonsense!", t));
        assert!(codes.take("ABCDEFGH", t));
    }

    #[test]
    fn only_the_newest_codes_are_kept() {
        let (codes, t) = (Codes::default(), Instant::now());
        for i in 0..=MAX_CODES {
            codes.add(&format!("ABCDE{i:03}"), t);
        }
        assert!(!codes.take("ABCDE000", t));
        assert!(codes.take("ABCDE001", t));
    }
}
