//! Phones that notice themselves when they leave and come home. The phone
//! watches a circle around the house and says only "left" or "came home" and
//! how (driving, biking, walking), never where it is. That is passed on to the source that knows who is
//! home.
//!
//! Doors may one day open by this, so a wrong "came home" has to be avoided.
//! GPS that drifts indoors looks like leaving, then coming home a minute
//! later. So a phone the scanners hear hasn't left: it is turned away, and
//! tries again until it is out of earshot or back in its circle.
//!
//! Nothing is kept here. Whoever can't be told right now is told when the
//! phone tries again.

use std::{sync::Arc, time::Instant};

use arbitrator_api::{codes, ArrivedBy, HomeCircle, HomeWatch, PhoneMoved};
use arbitrator_connectors::{ConnectorError, Household};
use arbitrator_core::{OwnPhone, PhoneMove, Travel};
use axum::{
    extract::{rejection::JsonRejection, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

use super::{
    announce,
    household::{find, refused, source},
    tracker,
};
use crate::{bad_body, error, App};

fn phone(app: &App, beacon: &str) -> Option<OwnPhone> {
    let name = app.presence.tracker.name_of(beacon)?;
    Some(OwnPhone { id: tracker::norm_beacon(beacon), name })
}

async fn add(h: &dyn Household, phone: &OwnPhone) -> Result<(), ConnectorError> {
    let all = h.people().await?;
    h.add_phone(phone, find(&phone.name, all.people.iter()).map(|p| p.external_id.as_str())).await
}

/// `PUT /v1/presence/home-watch {beacon, on}`: this phone will say when it
/// leaves and comes home, or no longer. On answers with the circle to watch.
/// The phone has to have a name first.
pub async fn put_watch(State(app): State<Arc<App>>, body: Result<Json<HomeWatch>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    let household = source(&app).and_then(|c| c.household());
    let phone = phone(&app, &req.beacon);
    if !req.on {
        let id = tracker::norm_beacon(&req.beacon);
        if let (Some(h), false) = (household, id.is_empty()) {
            let name = phone.map(|p| p.name).unwrap_or_default();
            let own = OwnPhone { id, name };
            if let Err(e) = h.remove_phone(&own).await {
                return refused(e);
            }
            tracing::info!(person = %own.name, beacon = %own.id, "presence: phone no longer says when it leaves home");
        }
        return StatusCode::NO_CONTENT.into_response();
    }
    let Some(h) = household else { return error(StatusCode::NOT_FOUND, codes::PEOPLE_OFF) };
    let Some(phone) = phone else { return error(StatusCode::NOT_FOUND, codes::NOT_FOUND) };
    let place = match h.home_place().await {
        Ok(p) => p,
        Err(e) => return refused(e),
    };
    if let Err(e) = add(h, &phone).await {
        return refused(e);
    }
    tracing::info!(person = %phone.name, "presence: phone says when it leaves home from now on");
    Json(HomeCircle { lat: place.lat, lon: place.lon, radius_m: place.radius_m }).into_response()
}

/// `POST /v1/presence/home {beacon, home, by, own_car}`: the phone left or came home. On
/// any error the phone tries again.
pub async fn post_home(State(app): State<Arc<App>>, body: Result<Json<PhoneMoved>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    let Some(phone) = phone(&app, &req.beacon) else { return error(StatusCode::NOT_FOUND, codes::NOT_FOUND) };
    if !req.home {
        if app.presence.tracker.heard_at(&req.beacon, Instant::now()) {
            tracing::info!(person = %phone.name, "presence: phone says it left home, but it is still heard");
            return error(StatusCode::CONFLICT, codes::STILL_HEARD);
        }
        let upd = app.presence.tracker.mark_away(&req.beacon);
        if upd.changed {
            announce(&app, upd);
        }
    }
    let to = match (req.home, req.by) {
        (false, _) => PhoneMove::Left,
        (true, by) => PhoneMove::Arrived {
            by: by.map(|b| match b {
                ArrivedBy::Driving => Travel::Driving,
                ArrivedBy::Biking => Travel::Biking,
                ArrivedBy::Walking => Travel::Walking,
            }),
            own_car: req.own_car,
        },
    };
    if let Some(h) = source(&app).and_then(|c| c.household()) {
        if let Err(e) = tell(h, &phone, to).await {
            return refused(e);
        }
    }
    tracing::info!(person = %phone.name, ?to, "presence: phone left or came home");
    StatusCode::NO_CONTENT.into_response()
}

async fn tell(h: &dyn Household, phone: &OwnPhone, to: PhoneMove) -> Result<(), ConnectorError> {
    if h.phone_moved(phone, to).await? {
        return Ok(());
    }
    // Removed at the source, or known there by an older name.
    add(h, phone).await?;
    if h.phone_moved(phone, to).await? {
        Ok(())
    } else {
        Err(ConnectorError::Source("it doesn't know the phone it was just given".into()))
    }
}
