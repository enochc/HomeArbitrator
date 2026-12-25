//! Weather questions, answered from Home Assistant's weather entity (Met.no
//! by default, set up when Home Assistant was installed) without the model.
//!
//! Home Assistant's Assist only knows "what's the weather" (right now). The
//! forecast comes from the `weather.get_forecasts` action:
//! `POST /api/services/weather/get_forecasts?return_response` with
//! `{"entity_id", "type": "daily" | "hourly"}` answers
//! `{"service_response": {"weather.x": {"forecast": [...]}}}`. Each forecast
//! entry has `datetime` (UTC), `condition`, `temperature` (the high, for a
//! day), `templow`, `precipitation`, sometimes `precipitation_probability`,
//! and `wind_speed`, in the units the entity's attributes name.
//!
//! Everything here is pure: voice.rs fetches, this file reads and phrases.

use chrono::{DateTime, Datelike, Duration, NaiveDate, TimeZone, Weekday};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Topic {
    Rain,
    Snow,
    Wind,
    Temperature,
    Overview,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum When {
    Now,
    Today,
    Tonight,
    Tomorrow,
    On(Weekday),
    Weekend,
    Week,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Question {
    pub topic: Topic,
    pub when: When,
}

impl Question {
    /// Whether answering needs the hourly forecast (only today and tonight do).
    pub fn needs_hourly(&self) -> bool {
        matches!(self.when, When::Today | When::Tonight) && matches!(self.topic, Topic::Rain | Topic::Snow | Topic::Wind)
    }
}

fn words(s: &str) -> String {
    let cleaned: String =
        s.to_lowercase().chars().map(|c| if c.is_alphanumeric() || c == ' ' { c } else { ' ' }).collect();
    format!(" {} ", cleaned.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// A weather question, or None. Rooms are the caller's business: "how warm
/// is the loft" is a thermostat question, so voice.rs skips sentences that
/// name a room.
pub fn question(text: &str) -> Option<Question> {
    let w = words(text);
    let any = |list: &[&str]| list.iter().any(|x| w.contains(&format!(" {x} ")));
    let topic = if any(&["snow", "snowing", "snowy", "blizzard", "flurries", "snowfall"]) {
        Topic::Snow
    } else if any(&["rain", "raining", "rainy", "umbrella", "showers", "storm", "storms", "stormy", "thunder", "thunderstorm",
        "thunderstorms", "drizzle", "precipitation", "wet"])
    {
        Topic::Rain
    } else if any(&["wind", "windy", "breezy", "breeze", "gusts", "gusty"]) {
        Topic::Wind
    } else if any(&["cold", "hot", "warm", "cool", "chilly", "freezing", "jacket", "coat", "sweater", "high", "low", "highs",
        "lows"])
        || (any(&["temperature", "degrees", "temp"]) && any(&["outside", "outdoors", "today", "tonight", "tomorrow", "weather"]))
    {
        Topic::Temperature
    } else if any(&["weather", "forecast"]) {
        Topic::Overview
    } else {
        return None;
    };
    // "the high", "low" and friends only count with a sign it's about weather.
    if topic == Topic::Temperature
        && !any(&["cold", "hot", "warm", "cool", "chilly", "freezing", "jacket", "coat", "sweater", "temperature",
            "degrees", "temp"])
        && !any(&["today", "tonight", "tomorrow", "weather", "outside"])
        && !w.contains(" the high ")
        && !w.contains(" the low ")
    {
        return None;
    }
    let days = [
        ("monday", Weekday::Mon), ("tuesday", Weekday::Tue), ("wednesday", Weekday::Wed), ("thursday", Weekday::Thu),
        ("friday", Weekday::Fri), ("saturday", Weekday::Sat), ("sunday", Weekday::Sun),
    ];
    let future = any(&["will", "going", "gonna", "forecast", "expected", "supposed", "should", "need"]);
    let when = if any(&["tonight", "overnight"]) || w.contains(" this evening ") {
        When::Tonight
    } else if any(&["tomorrow"]) {
        When::Tomorrow
    } else if let Some((_, d)) = days.iter().find(|(n, _)| any(&[n])) {
        When::On(*d)
    } else if any(&["weekend"]) {
        When::Weekend
    } else if w.contains(" this week ") || w.contains(" next few days ") || w.contains(" next week ") || any(&["week"]) {
        When::Week
    } else if any(&["today"]) || w.contains(" this afternoon ") || w.contains(" this morning ") || future {
        When::Today
    } else if topic == Topic::Overview || topic == Topic::Temperature {
        When::Now
    } else {
        When::Today // "is it raining" -> rest of today, the closest the forecast gets
    };
    Some(Question { topic, when })
}

/// One forecast entry, read loosely: Met.no leaves some fields out.
#[derive(Debug, Clone)]
struct Entry<Tz: TimeZone> {
    at: DateTime<Tz>,
    condition: String,
    high: Option<f64>,
    low: Option<f64>,
    precip: f64,
    chance: Option<f64>,
    wind: Option<f64>,
}

fn entries<Tz: TimeZone>(forecast: &[Value], tz: &Tz) -> Vec<Entry<Tz>> {
    forecast
        .iter()
        .filter_map(|f| {
            let at = DateTime::parse_from_rfc3339(f.get("datetime")?.as_str()?).ok()?.with_timezone(tz);
            let num = |k: &str| f.get(k).and_then(Value::as_f64);
            Some(Entry {
                at,
                condition: f.get("condition").and_then(Value::as_str).unwrap_or("").to_string(),
                high: num("temperature"),
                low: num("templow"),
                precip: num("precipitation").unwrap_or(0.0),
                chance: num("precipitation_probability"),
                wind: num("wind_speed"),
            })
        })
        .collect()
}

/// Units from the weather entity's attributes.
struct Units {
    temp: String,
    precip: String,
    wind: String,
}

impl Units {
    fn from(state: &Value) -> Self {
        let a = |k: &str, d: &str| state.pointer(&format!("/attributes/{k}")).and_then(Value::as_str).unwrap_or(d).to_string();
        Self { temp: a("temperature_unit", "°F"), precip: a("precipitation_unit", "in"), wind: a("wind_speed_unit", "mph") }
    }
    fn metric_temp(&self) -> bool {
        self.temp.contains('C')
    }
    /// Precipitation that counts as "it will rain": about half a millimeter.
    fn wet(&self) -> f64 {
        if self.precip == "mm" { 0.5 } else { 0.02 }
    }
    /// Wind that counts as windy: about 20 mph.
    fn windy(&self) -> f64 {
        match self.wind.as_str() {
            "km/h" => 32.0,
            "m/s" => 9.0,
            "kn" => 17.0,
            _ => 20.0,
        }
    }
    /// Cold enough that precipitation is probably snow: about 34 °F.
    fn snowy(&self) -> f64 {
        if self.metric_temp() { 1.0 } else { 34.0 }
    }
}

const WET: [&str; 7] = ["rainy", "pouring", "snowy", "snowy-rainy", "lightning-rainy", "hail", "lightning"];

fn is_wet<Tz: TimeZone>(e: &Entry<Tz>, u: &Units) -> bool {
    WET.contains(&e.condition.as_str()) || e.precip >= u.wet() || e.chance.is_some_and(|c| c >= 50.0)
}

/// Snow when the forecast says so. When it only gives an amount (no rain or
/// snow condition), it's snow if it stays near freezing all day: the high (or
/// the hour's temperature) at about 34 °F or below.
fn is_snow<Tz: TimeZone>(e: &Entry<Tz>, u: &Units) -> bool {
    match e.condition.as_str() {
        "snowy" | "snowy-rainy" => true,
        "rainy" | "pouring" | "lightning-rainy" => false,
        _ => is_wet(e, u) && e.high.is_some_and(|t| t <= u.snowy()),
    }
}

/// Home Assistant's condition names as words.
fn condition(c: &str) -> &str {
    match c {
        "clear-night" => "clear",
        "exceptional" => "unusual weather",
        "fog" => "foggy",
        "lightning" => "thunderstorms",
        "lightning-rainy" => "thunderstorms and rain",
        "partlycloudy" => "partly cloudy",
        "pouring" => "heavy rain",
        "rainy" => "rain",
        "snowy" => "snow",
        "snowy-rainy" => "rain and snow",
        "windy-variant" => "windy and cloudy",
        other => other,
    }
}

fn day_name<Tz: TimeZone>(d: NaiveDate, now: &DateTime<Tz>) -> String {
    match (d - now.date_naive()).num_days() {
        0 => "today".into(),
        1 => "tomorrow".into(),
        _ => d.format("%A").to_string(),
    }
}

fn hour<Tz: TimeZone>(t: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    t.format("%-I %p").to_string()
}

fn round(x: f64) -> i64 {
    x.round() as i64
}

/// The answer to [q]. [state] is the weather entity's state (now, units),
/// [daily] and [hourly] its forecasts (hourly may be empty).
pub fn answer<Tz: TimeZone>(q: Question, state: &Value, daily: &[Value], hourly: &[Value], now: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let tz = now.timezone();
    let u = Units::from(state);
    let days = entries(daily, &tz);
    let hours = entries(hourly, &tz);
    let today = now.date_naive();
    let deg = if u.metric_temp() { "°C" } else { "°F" };
    let day = |d: NaiveDate| days.iter().find(|e| e.at.date_naive() == d);

    // The days a question covers, and how to name them.
    let span: Vec<NaiveDate> = match q.when {
        When::Now | When::Today | When::Tonight => vec![today],
        When::Tomorrow => vec![today + Duration::days(1)],
        When::On(wd) => {
            let ahead = (wd.num_days_from_monday() as i64 - today.weekday().num_days_from_monday() as i64).rem_euclid(7);
            vec![today + Duration::days(ahead)]
        }
        When::Weekend => {
            let to_sat = (5 - today.weekday().num_days_from_monday() as i64).rem_euclid(7);
            // On Sunday "this weekend" is just today.
            if today.weekday() == Weekday::Sun { vec![today] } else { vec![today + Duration::days(to_sat), today + Duration::days(to_sat + 1)] }
        }
        When::Week => (0..7).map(|i| today + Duration::days(i)).collect(),
    };
    let label = match q.when {
        When::Tonight => "tonight".to_string(),
        When::Weekend => "this weekend".to_string(),
        When::Week => "in the next week".to_string(),
        _ => day_name(span[0], now),
    };
    // Hourly entries for the rest of today, or for tonight (6 PM to 6 AM).
    let window: Vec<&Entry<Tz>> = match q.when {
        When::Today => hours.iter().filter(|e| e.at.date_naive() == today && e.at >= now.clone() - Duration::hours(1)).collect(),
        When::Tonight => {
            let from = today.and_hms_opt(18, 0, 0).unwrap();
            let to = (today + Duration::days(1)).and_hms_opt(6, 0, 0).unwrap();
            hours.iter().filter(|e| e.at.naive_local() >= from && e.at.naive_local() < to && e.at >= now.clone() - Duration::hours(1)).collect()
        }
        _ => Vec::new(),
    };
    let use_hours = !window.is_empty();
    let covered: Vec<&Entry<Tz>> = span.iter().filter_map(|d| day(*d)).collect();
    if !use_hours && covered.is_empty() && q.when != When::Now {
        return format!("Home Assistant's forecast doesn't reach {label} yet.");
    }
    let names = |list: &[&Entry<Tz>]| -> String {
        let n: Vec<String> = list.iter().map(|e| day_name(e.at.date_naive(), now)).collect();
        match n.len() {
            0 => String::new(),
            1 => n[0].clone(),
            _ => format!("{} and {}", n[..n.len() - 1].join(", "), n[n.len() - 1]),
        }
    };

    match q.topic {
        Topic::Rain | Topic::Snow => {
            let snow = q.topic == Topic::Snow;
            if use_hours {
                let first_wet = window.iter().find(|e| is_wet(e, &u));
                let first_snow = window.iter().find(|e| is_snow(e, &u));
                return match (snow, first_wet, first_snow) {
                    (true, _, Some(e)) => format!("Yes, snow is likely {label}, from around {}.", hour(&e.at)),
                    (true, Some(e), None) => format!("No snow, but rain is likely {label}, from around {}.", hour(&e.at)),
                    (false, Some(e), _) => {
                        let what = if window.iter().any(|e| is_snow(e, &u)) { "snow" } else { "rain" };
                        format!("Yes, {what} is likely {label}, from around {}.", hour(&e.at))
                    }
                    _ => format!("No {} expected {label}.", if snow { "snow" } else { "rain" }),
                };
            }
            let wet: Vec<&Entry<Tz>> = covered.iter().copied().filter(|e| is_wet(e, &u)).collect();
            let snowy: Vec<&Entry<Tz>> = wet.iter().copied().filter(|e| is_snow(e, &u)).collect();
            let amount = |list: &[&Entry<Tz>]| {
                let total: f64 = list.iter().map(|e| e.precip).sum();
                match u.precip.as_str() {
                    _ if total < u.wet() => String::new(),
                    "mm" => format!(", about {} mm", round(total)),
                    // Would read as "about 0.0 in".
                    unit if total < 0.05 => format!(", less than 0.1 {unit}"),
                    unit => format!(", about {total:.1} {unit}"),
                }
            };
            if snow {
                if !snowy.is_empty() {
                    format!("Yes, snow is expected {}{}.", names(&snowy), amount(&snowy))
                } else if !wet.is_empty() {
                    if covered.len() == 1 {
                        format!("No snow {label}, but rain is expected.")
                    } else {
                        format!("No snow {label}, but rain is expected {}.", names(&wet))
                    }
                } else {
                    format!("No snow in the forecast {}.", if covered.len() > 1 { label.clone() } else { format!("for {label}") })
                }
            } else if !wet.is_empty() {
                let what = if wet.iter().all(|e| is_snow(e, &u)) { "snow" } else if snowy.is_empty() { "rain" } else { "rain and snow" };
                let verb = if what.contains(" and ") { "are" } else { "is" };
                format!("Yes, {what} {verb} expected {}{}.", names(&wet), amount(&wet))
            } else {
                format!("No rain in the forecast {}.", if covered.len() > 1 { label.clone() } else { format!("for {label}") })
            }
        }
        Topic::Wind => {
            let source: Vec<&Entry<Tz>> = if use_hours { window.clone() } else { covered.clone() };
            let peak = source.iter().filter_map(|e| e.wind).fold(None, |m: Option<f64>, w| Some(m.map_or(w, |m| m.max(w))));
            let windy_condition = source.iter().any(|e| e.condition.starts_with("windy"));
            match peak {
                Some(p) if p >= u.windy() || windy_condition => format!("Yes, it'll be windy {label}, up to {} {}.", round(p), u.wind),
                Some(p) => format!("Not very. Wind up to {} {} {label}.", round(p), u.wind),
                None if windy_condition => format!("Yes, it'll be windy {label}."),
                None => format!("The forecast doesn't give wind {label}."),
            }
        }
        Topic::Temperature | Topic::Overview => {
            let current = state.pointer("/attributes/temperature").and_then(Value::as_f64);
            let now_part = |with_condition: bool| -> Option<String> {
                let t = current?;
                let c = state.get("state").and_then(Value::as_str).map(condition).filter(|c| !c.is_empty() && *c != "unknown");
                Some(match (with_condition, c) {
                    (true, Some(c)) => format!("Right now it's {c} and {}{deg}", round(t)),
                    _ => format!("It's {}{deg} outside", round(t)),
                })
            };
            let day_part = |e: &Entry<Tz>, with_condition: bool| -> String {
                let mut s = String::new();
                if with_condition && !e.condition.is_empty() {
                    s.push_str(condition(&e.condition));
                    s.push_str(", ");
                }
                match (e.high, e.low) {
                    (Some(h), Some(l)) => s.push_str(&format!("high of {}{deg}, low of {}", round(h), round(l))),
                    (Some(h), None) => s.push_str(&format!("high of {}{deg}", round(h))),
                    (None, Some(l)) => s.push_str(&format!("low of {}{deg}", round(l))),
                    _ => {}
                }
                s.trim_end_matches(", ").to_string()
            };
            let overview = q.topic == Topic::Overview;
            match q.when {
                When::Now | When::Today => {
                    let today_entry = day(today);
                    let mut out = now_part(overview).map(|s| s + ".").unwrap_or_default();
                    if let Some(e) = today_entry {
                        let part = day_part(e, overview && out.is_empty());
                        if !part.is_empty() {
                            if !out.is_empty() {
                                out.push(' ');
                            }
                            out.push_str(&format!("Today: {part}."));
                        }
                    }
                    if out.is_empty() { "Home Assistant has no weather readings right now.".into() } else { out }
                }
                When::Tonight => match covered.first().and_then(|e| e.low) {
                    Some(l) => format!("Tonight's low is {}{deg}.", round(l)),
                    None => "The forecast doesn't give tonight's low.".into(),
                },
                When::Weekend | When::Week if covered.len() > 1 => {
                    let highs: Vec<i64> = covered.iter().filter_map(|e| e.high.map(round)).collect();
                    let lows: Vec<i64> = covered.iter().filter_map(|e| e.low.map(round)).collect();
                    let mut out = String::new();
                    if let (Some(hmin), Some(hmax)) = (highs.iter().min(), highs.iter().max()) {
                        out = if hmin == hmax { format!("highs around {hmin}{deg}") } else { format!("highs {hmin} to {hmax}{deg}") };
                        if let Some(lmin) = lows.iter().min() {
                            out.push_str(&format!(", lows down to {lmin}"));
                        }
                    }
                    if overview {
                        let wet: Vec<&Entry<Tz>> = covered.iter().copied().filter(|e| is_wet(e, &u)).collect();
                        if !wet.is_empty() {
                            let snowy: Vec<&Entry<Tz>> = wet.iter().copied().filter(|e| is_snow(e, &u)).collect();
                            let what = if snowy.len() == wet.len() { "snow" } else if snowy.is_empty() { "rain" } else { "rain or snow" };
                            out.push_str(&format!("; {what} {}", names(&wet)));
                        } else {
                            out.push_str("; dry");
                        }
                    }
                    let label = if q.when == When::Weekend { "This weekend" } else { "This week" };
                    format!("{label}: {out}.")
                }
                _ => {
                    let e = covered[0];
                    let part = day_part(e, overview);
                    let mut s = label.clone();
                    if let Some(first) = s.get_mut(0..1) {
                        first.make_ascii_uppercase();
                    }
                    format!("{s}: {part}.")
                }
            }
        }
    }
}

/// The entity Met.no makes when it's added the usual way.
pub const USUAL_ENTITY: &str = "weather.forecast_home";

/// The weather entity to use: ARB_WEATHER_ENTITY if set, else
/// [`USUAL_ENTITY`], else the first weather entity.
pub fn pick_entity(states: &Value, wanted: Option<&str>) -> Option<Value> {
    let list = states.as_array()?;
    let is = |s: &&Value, id: &str| s.get("entity_id").and_then(Value::as_str) == Some(id);
    if let Some(id) = wanted {
        return list.iter().find(|s| is(s, id)).cloned();
    }
    list.iter()
        .find(|s| is(s, USUAL_ENTITY))
        .or_else(|| list.iter().find(|s| s.get("entity_id").and_then(Value::as_str).is_some_and(|e| e.starts_with("weather."))))
        .cloned()
}

/// The forecast list from a `get_forecasts?return_response` reply.
pub fn forecast_list(reply: &Value, entity_id: &str) -> Vec<Value> {
    reply
        .pointer("/service_response")
        .and_then(|r| r.get(entity_id))
        .and_then(|e| e.get("forecast"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;
    use serde_json::json;

    fn mst() -> FixedOffset {
        FixedOffset::west_opt(7 * 3600).unwrap()
    }

    /// Tuesday Dec 1, 2026, 3 PM in Provo.
    fn now() -> DateTime<FixedOffset> {
        mst().with_ymd_and_hms(2026, 12, 1, 15, 0, 0).unwrap()
    }

    fn state() -> Value {
        json!({ "entity_id": "weather.forecast_home", "state": "partlycloudy", "attributes": {
            "temperature": 34.6, "temperature_unit": "°F", "precipitation_unit": "in", "wind_speed": 6.2,
            "wind_speed_unit": "mph" } })
    }

    /// Daily entries are dated 12:00 MST (19:00 UTC).
    fn daily() -> Vec<Value> {
        let d = |day: u32, cond: &str, hi: f64, lo: f64, p: f64, wind: f64| json!({
            "datetime": format!("2026-12-{day:02}T19:00:00+00:00"), "condition": cond, "temperature": hi,
            "templow": lo, "precipitation": p, "wind_speed": wind });
        vec![
            d(1, "partlycloudy", 41.0, 23.0, 0.0, 8.0),  // Tue
            d(2, "rainy", 45.0, 33.0, 0.31, 14.0),       // Wed
            d(3, "windy", 39.0, 27.0, 0.0, 28.0),        // Thu
            d(4, "sunny", 37.0, 20.0, 0.0, 6.0),         // Fri
            d(5, "snowy", 30.0, 18.0, 0.42, 10.0),       // Sat
            d(6, "cloudy", 33.0, 19.0, 0.0, 9.0),        // Sun
            d(7, "sunny", 35.0, 17.0, 0.0, 5.0),         // Mon
        ]
    }

    fn hourly(wet_from: Option<u32>) -> Vec<Value> {
        (15..30)
            .map(|h| {
                let (day, hh) = if h >= 24 { (2, h - 24) } else { (1, h) };
                let utc = mst().with_ymd_and_hms(2026, 12, day, hh, 0, 0).unwrap().with_timezone(&chrono::Utc);
                let wet = wet_from.is_some_and(|w| h >= w);
                json!({ "datetime": utc.to_rfc3339(), "condition": if wet { "rainy" } else { "cloudy" },
                        "temperature": 36.0, "precipitation": if wet { 0.05 } else { 0.0 }, "wind_speed": 9.0 })
            })
            .collect()
    }

    fn ask(text: &str) -> String {
        let q = question(text).unwrap_or_else(|| panic!("not a weather question: {text}"));
        answer(q, &state(), &daily(), &hourly(None), &now())
    }

    #[test]
    fn questions_are_recognized() {
        let q = |t: &str| question(t).unwrap();
        assert_eq!(q("will it rain tomorrow"), Question { topic: Topic::Rain, when: When::Tomorrow });
        assert_eq!(q("is it going to snow this weekend"), Question { topic: Topic::Snow, when: When::Weekend });
        assert_eq!(q("do I need an umbrella today"), Question { topic: Topic::Rain, when: When::Today });
        assert_eq!(q("will it be windy on Thursday"), Question { topic: Topic::Wind, when: When::On(Weekday::Thu) });
        assert_eq!(q("how cold will it be tonight"), Question { topic: Topic::Temperature, when: When::Tonight });
        assert_eq!(q("how cold is it"), Question { topic: Topic::Temperature, when: When::Now });
        assert_eq!(q("what's the high today"), Question { topic: Topic::Temperature, when: When::Today });
        assert_eq!(q("what's the weather"), Question { topic: Topic::Overview, when: When::Now });
        assert_eq!(q("what's the forecast for this week"), Question { topic: Topic::Overview, when: When::Week });
        assert_eq!(q("do I need a jacket"), Question { topic: Topic::Temperature, when: When::Today });
        for not in ["turn on the lights", "set the thermostat to 70", "what's 17 times 23", "turn the volume down low"] {
            assert_eq!(question(not), None, "{not}");
        }
    }

    #[test]
    fn rain_and_snow_by_day() {
        assert_eq!(ask("will it rain tomorrow"), "Yes, rain is expected tomorrow, about 0.3 in.");
        assert_eq!(ask("will it rain on Friday"), "No rain in the forecast for Friday.");
        assert_eq!(ask("is it going to snow this weekend"), "Yes, snow is expected Saturday, about 0.4 in.");
        assert_eq!(ask("will it snow tomorrow"), "No snow tomorrow, but rain is expected.");
        assert_eq!(ask("will it rain this week"), "Yes, rain and snow are expected tomorrow and Saturday, about 0.7 in.");
    }

    #[test]
    fn a_trace_of_rain_is_not_zero() {
        let q = question("will it rain tomorrow").unwrap();
        let say = |unit: &str, amount: f64| {
            let (mut state, mut daily) = (state(), daily());
            state["attributes"]["precipitation_unit"] = json!(unit);
            daily[1]["precipitation"] = json!(amount);
            answer(q, &state, &daily, &[], &now())
        };
        assert_eq!(say("in", 0.03), "Yes, rain is expected tomorrow, less than 0.1 in.");
        assert_eq!(say("in", 0.05), "Yes, rain is expected tomorrow, about 0.1 in.");
        assert_eq!(say("in", 0.0), "Yes, rain is expected tomorrow.");
        assert_eq!(say("mm", 0.5), "Yes, rain is expected tomorrow, about 1 mm.");
    }

    #[test]
    fn rain_today_uses_the_hourly_forecast() {
        let q = question("will it rain today").unwrap();
        assert_eq!(answer(q, &state(), &daily(), &hourly(Some(19)), &now()), "Yes, rain is likely today, from around 7 PM.");
        assert_eq!(answer(q, &state(), &daily(), &hourly(None), &now()), "No rain expected today.");
        let tonight = question("will it rain tonight").unwrap();
        assert_eq!(answer(tonight, &state(), &daily(), &hourly(Some(26)), &now()), "Yes, rain is likely tonight, from around 2 AM.");
        // No hourly forecast: fall back to the day.
        assert_eq!(answer(q, &state(), &daily(), &[], &now()), "No rain in the forecast for today.");
    }

    #[test]
    fn wind_and_temperature() {
        assert_eq!(ask("will it be windy on Thursday"), "Yes, it'll be windy Thursday, up to 28 mph.");
        assert_eq!(ask("will it be windy tomorrow"), "Not very. Wind up to 14 mph tomorrow.");
        assert_eq!(ask("how cold is it"), "It's 35°F outside. Today: high of 41°F, low of 23.");
        assert_eq!(ask("how cold will it be tonight"), "Tonight's low is 23°F.");
        assert_eq!(ask("how warm will it be tomorrow"), "Tomorrow: high of 45°F, low of 33.");
        assert_eq!(ask("how cold will it be this weekend"), "This weekend: highs 30 to 33°F, lows down to 18.");
    }

    #[test]
    fn overviews() {
        assert_eq!(ask("what's the weather"), "Right now it's partly cloudy and 35°F. Today: high of 41°F, low of 23.");
        assert_eq!(ask("what's the weather tomorrow"), "Tomorrow: rain, high of 45°F, low of 33.");
        assert_eq!(ask("what's the forecast for this week"), "This week: highs 30 to 45°F, lows down to 17; rain or snow tomorrow and Saturday.");
    }

    #[test]
    fn beyond_the_forecast_says_so() {
        let q = Question { topic: Topic::Rain, when: When::Tomorrow };
        assert_eq!(answer(q, &state(), &daily()[..1], &[], &now()), "Home Assistant's forecast doesn't reach tomorrow yet.");
    }

    #[test]
    fn finds_the_weather_entity_and_forecast() {
        let states = json!([{ "entity_id": "light.x" }, { "entity_id": "weather.other" }, { "entity_id": "weather.forecast_home" }]);
        assert_eq!(pick_entity(&states, None).unwrap()["entity_id"], "weather.forecast_home");
        assert_eq!(pick_entity(&states, Some("weather.other")).unwrap()["entity_id"], "weather.other");
        assert!(pick_entity(&json!([{ "entity_id": "light.x" }]), None).is_none());
        let reply = json!({ "changed_states": [], "service_response": { "weather.forecast_home": { "forecast": [{ "condition": "sunny" }] } } });
        assert_eq!(forecast_list(&reply, "weather.forecast_home").len(), 1);
        assert!(forecast_list(&reply, "weather.other").is_empty());
    }
}
