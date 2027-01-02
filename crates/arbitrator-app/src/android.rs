//! The Android side of the app: the entry point, and the JNI bridge to the
//! Kotlin shell in `android/` (MainActivity, a NativeActivity subclass).
//!
//! Rust calls the activity's methods for what only Android can do (speech,
//! the Keystore). Kotlin calls back through `MainActivity.native*` functions
//! below, from its own threads; those only hand the news to a callback that
//! hops onto the Slint event loop.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use jni::objects::{JObject, JObjectArray, JString, JValue};
use jni::sys::{jboolean, jfloat, jint};
use jni::{JNIEnv, JavaVM};
use slint::android::AndroidApp;

use crate::speech::SpeechEvent;

/// The live activity's handle, tagged with the run of `android_main` that
/// stored it (see `AppGuard`).
static APP: Mutex<Option<(u64, AndroidApp)>> = Mutex::new(None);
static RUNS: AtomicU64 = AtomicU64::new(0);
/// Where speech news from Kotlin goes (set by `speech::Listener::spawn`).
static SPEECH: Mutex<Option<SpeechSink>> = Mutex::new(None);

type SpeechSink = Box<dyn Fn(SpeechEvent) + Send>;
/// Where a widget tap goes while the app is open.
static LISTEN: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);

/// Where an invite's link goes when it is opened while the app is running.
static INVITE: Mutex<Option<Box<dyn Fn(String) + Send>>> = Mutex::new(None);

/// Where news of this phone's room change goes while the app is on screen.
static ROOM: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);

/// Where news of a permission or the picked car goes.
static PHONE: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);

/// Where news of the app leaving the screen or being back goes, and since
/// when it is away. Wall-clock time: the monotonic clock stops while the
/// phone sleeps.
static SHOWN: Mutex<Option<Box<dyn Fn(Option<Duration>) + Send>>> = Mutex::new(None);
static LEFT: Mutex<Option<SystemTime>> = Mutex::new(None);

/// Called by NativeActivity once the activity is up.
#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    let config = android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("arbitrator");
    crate::applog::install(Box::new(android_logger::AndroidLogger::new(config)), log::LevelFilter::Info);
    let run = RUNS.fetch_add(1, Ordering::Relaxed) + 1;
    *APP.lock().unwrap_or_else(|p| p.into_inner()) = Some((run, app.clone()));
    // Android can start the next activity before the old one's
    // android_main has returned. Clear the handle only if it is still this
    // run's, so the old run's cleanup never disconnects the new activity.
    struct AppGuard(u64);
    impl Drop for AppGuard {
        fn drop(&mut self) {
            let mut slot = APP.lock().unwrap_or_else(|p| p.into_inner());
            if slot.as_ref().is_some_and(|(run, _)| *run == self.0) {
                *slot = None;
                drop(slot);
                *SPEECH.lock().unwrap_or_else(|p| p.into_inner()) = None;
                *LISTEN.lock().unwrap_or_else(|p| p.into_inner()) = None;
                *INVITE.lock().unwrap_or_else(|p| p.into_inner()) = None;
                *ROOM.lock().unwrap_or_else(|p| p.into_inner()) = None;
                *PHONE.lock().unwrap_or_else(|p| p.into_inner()) = None;
                *SHOWN.lock().unwrap_or_else(|p| p.into_inner()) = None;
                *LEFT.lock().unwrap_or_else(|p| p.into_inner()) = None;
            }
        }
    }
    let _app_guard = AppGuard(run);
    // Look up the files folder now, while the activity is alive: once Android
    // destroys and rebuilds NativeActivity, internalDataPath is gone.
    let _ = files_dir();
    if let Err(e) = slint::android::init(app) {
        log::error!("slint android init: {e}");
        return;
    }
    if let Err(e) = crate::run() {
        log::error!("app: {e}");
    }
}

/// The app's private files folder (`Context.getFilesDir()`), the same one
/// the Kotlin side reads settings.json from. Found once at startup and kept:
/// asked later, after Android destroyed and rebuilt the NativeActivity,
/// android-activity's `internal_data_path()` returns nothing ("Can't get
/// internal data path after NativeActivity has been destroyed"), which left
/// settings with nowhere to go. Asked of the activity over JNI first, with
/// `internal_data_path()` as the fallback.
pub fn files_dir() -> Option<PathBuf> {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    if let Some(dir) = DIR.get() {
        return Some(dir.clone());
    }
    let from_java = with_activity(|env, activity| {
        let file = env.call_method(activity, "getFilesDir", "()Ljava/io/File;", &[])?.l()?;
        let path = env.call_method(&file, "getAbsolutePath", "()Ljava/lang/String;", &[])?.l()?;
        let path: String = env.get_string(&JString::from(path))?.into();
        Ok(PathBuf::from(path))
    });
    let dir = from_java.or_else(|| {
        APP.lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .and_then(|(_, a)| a.internal_data_path())
    });
    log::info!("settings folder: {dir:?}");
    if let Some(ref d) = dir {
        let _ = DIR.set(d.clone());
    }
    dir
}

/// Run `f` with a JNI environment and the activity object.
fn with_activity<T>(f: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<T>) -> Option<T> {
    let (_, app) = APP.lock().unwrap_or_else(|p| p.into_inner()).clone()?;
    // SAFETY: android-activity hands out the process's JavaVM and a global
    // reference to the activity, both valid for the activity's lifetime.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut jni::sys::JavaVM) }.ok()?;
    let mut env = vm.attach_current_thread().ok()?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr() as jni::sys::jobject) };
    let out = env.with_local_frame(16, |env| f(env, &activity));
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
    }
    match out {
        Ok(v) => Some(v),
        Err(e) => {
            log::warn!("JNI call failed: {e}");
            None
        }
    }
}

fn get_string(env: &mut JNIEnv, obj: JObject) -> jni::errors::Result<Option<String>> {
    if obj.is_null() {
        return Ok(None);
    }
    let s = JString::from(obj);
    let text: String = env.get_string(&s)?.into();
    Ok(Some(text))
}

// ---------- Rust -> Kotlin ----------

pub fn listen(prompt: &str) -> bool {
    with_activity(|env, a| {
        let p = env.new_string(prompt)?;
        env.call_method(a, "listen", "(Ljava/lang/String;)V", &[JValue::Object(&p)])?;
        Ok(())
    })
    .is_some()
}

pub fn stop_listening() {
    with_activity(|env, a| env.call_method(a, "stopListening", "()V", &[]).map(|_| ()));
}

pub fn speak(text: &str, voice: &str, volume: u8) {
    with_activity(|env, a| {
        let (t, v) = (env.new_string(text)?, env.new_string(voice)?);
        env.call_method(
            a,
            "speak",
            "(Ljava/lang/String;Ljava/lang/String;I)V",
            &[JValue::Object(&t), JValue::Object(&v), JValue::Int(volume as i32)],
        )?;
        Ok(())
    });
}

pub fn stop_speaking() {
    with_activity(|env, a| env.call_method(a, "stopSpeaking", "()V", &[]).map(|_| ()));
}

/// The phone's voices as (id, label); empty until its voice engine is ready.
pub fn voices() -> Vec<(String, String)> {
    with_activity(|env, a| {
        let arr = JObjectArray::from(env.call_method(a, "voices", "()[Ljava/lang/String;", &[])?.l()?);
        let n = env.get_array_length(&arr)?;
        let mut out = Vec::new();
        for i in 0..n {
            let line = env.with_local_frame(4, |env| {
                let item = env.get_object_array_element(&arr, i)?;
                get_string(env, item)
            })?;
            if let Some(line) = line {
                if let Some((id, label)) = line.split_once('\t') {
                    out.push((id.to_string(), label.to_string()));
                }
            }
        }
        Ok(out)
    })
    .unwrap_or_default()
}

/// The phone's model, such as "Pixel 9".
pub fn model() -> String {
    with_activity(|env, _| {
        let model = env.get_static_field("android/os/Build", "MODEL", "Ljava/lang/String;")?.l()?;
        get_string(env, model)
    })
    .flatten()
    .unwrap_or_default()
}

/// The saved login blob, decrypted by the Keystore-backed store in Kotlin.
pub fn load_secret() -> Result<Option<String>, String> {
    with_activity(|env, a| {
        let obj = env.call_method(a, "loadSecret", "()Ljava/lang/String;", &[])?.l()?;
        get_string(env, obj)
    })
    .ok_or_else(|| "keystore unavailable".to_string())
}

pub fn save_secret(blob: &str) -> Result<(), String> {
    let ok = with_activity(|env, a| {
        let b = env.new_string(blob)?;
        env.call_method(a, "saveSecret", "(Ljava/lang/String;)Z", &[JValue::Object(&b)])?.z()
    });
    match ok {
        Some(true) => Ok(()),
        _ => Err("keystore save failed".into()),
    }
}

/// Tell the shell the settings file changed, so its services (beacon,
/// motion, stairs) reread it.
pub fn prefs_changed() {
    with_activity(|env, a| env.call_method(a, "prefsChanged", "()V", &[]).map(|_| ()));
}

/// True once if the app was opened from the home screen widget.
pub fn take_listen_request() -> bool {
    with_activity(|env, a| env.call_method(a, "takeListenRequest", "()Z", &[])?.z()).unwrap_or(false)
}

/// The link of the invite the app was opened with; once.
pub fn take_invite() -> Option<String> {
    with_activity(|env, a| {
        let link = env.call_method(a, "takeInvite", "()Ljava/lang/String;", &[])?.l()?;
        get_string(env, link)
    })
    .flatten()
}

/// What to do when an invite is opened while the app is open.
pub fn set_invite_sink(f: Box<dyn Fn(String) + Send>) {
    *INVITE.lock().unwrap_or_else(|p| p.into_inner()) = Some(f);
}

/// Open the messaging app with this text to `number`, for the person to send.
/// False if there is no such app.
pub fn write_text(number: &str, text: &str) -> bool {
    with_activity(|env, a| {
        let (n, t) = (env.new_string(number)?, env.new_string(text)?);
        env.call_method(a, "writeText", "(Ljava/lang/String;Ljava/lang/String;)Z", &[JValue::Object(&n), JValue::Object(&t)])?.z()
    })
    .unwrap_or(false)
}

/// Show the last reply on the home screen widget.
pub fn widget_status(text: &str) {
    with_activity(|env, a| {
        let t = env.new_string(text)?;
        env.call_method(a, "widgetStatus", "(Ljava/lang/String;)V", &[JValue::Object(&t)]).map(|_| ())
    });
}

/// One line on the beacon and the motion gate, for Settings.
pub fn presence_status() -> String {
    with_activity(|env, a| {
        let obj = env.call_method(a, "presenceStatus", "()Ljava/lang/String;", &[])?.l()?;
        get_string(env, obj)
    })
    .flatten()
    .unwrap_or_default()
}

/// The car picked on this phone, empty for none.
pub fn car_name() -> String {
    with_activity(|env, a| {
        let obj = env.call_method(a, "carName", "()Ljava/lang/String;", &[])?.l()?;
        get_string(env, obj)
    })
    .flatten()
    .unwrap_or_default()
}

/// Have the shell ask which paired Bluetooth device is the car.
pub fn pick_car() {
    with_activity(|env, a| env.call_method(a, "pickCar", "()V", &[]).map(|_| ()));
}

/// The barometer floor meter (`FloorMeter.kt`), see `altimeter.rs`.
pub fn floor_meter_available() -> bool {
    with_activity(|env, a| env.call_method(a, "floorMeterAvailable", "()Z", &[])?.z()).unwrap_or(false)
}

pub fn floor_meter_start() -> bool {
    with_activity(|env, a| env.call_method(a, "floorMeterStart", "()Z", &[])?.z()).unwrap_or(false)
}

/// Metres climbed so far; `None` while the starting height is being read.
pub fn floor_meter_climb() -> Option<f32> {
    with_activity(|env, a| env.call_method(a, "floorMeterClimb", "()F", &[])?.f()).filter(|m| m.is_finite())
}

/// Stops the meter: metres from the start to now, `None` if it couldn't tell.
pub fn floor_meter_finish() -> Option<f32> {
    with_activity(|env, a| env.call_method(a, "floorMeterFinish", "()F", &[])?.f()).filter(|m| m.is_finite())
}

pub fn floor_meter_cancel() {
    with_activity(|env, a| env.call_method(a, "floorMeterCancel", "()V", &[]).map(|_| ()));
}

/// What to do when the widget is tapped while the app is open.
pub fn set_listen_sink(f: Box<dyn Fn() + Send>) {
    *LISTEN.lock().unwrap_or_else(|p| p.into_inner()) = Some(f);
}

/// What to do when this phone's room changes while the app is on screen.
pub fn set_room_sink(f: Box<dyn Fn() + Send>) {
    *ROOM.lock().unwrap_or_else(|p| p.into_inner()) = Some(f);
}

/// What to do when a permission was answered or a car picked.
pub fn set_phone_sink(f: Box<dyn Fn() + Send>) {
    *PHONE.lock().unwrap_or_else(|p| p.into_inner()) = Some(f);
}

/// What to do when the app leaves the screen (`None`) or is back, given how
/// long it was away.
pub fn set_shown_sink(f: Box<dyn Fn(Option<Duration>) + Send>) {
    *SHOWN.lock().unwrap_or_else(|p| p.into_inner()) = Some(f);
}

pub fn set_speech_sink(f: SpeechSink) {
    *SPEECH.lock().unwrap_or_else(|p| p.into_inner()) = Some(f);
}

fn emit(e: SpeechEvent) {
    if let Some(f) = SPEECH.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        f(e);
    }
}

// ---------- Kotlin -> Rust ----------
//
// `kind`: 0 listening, 1 level, 2 working, 3 heard, 4 error, 5 partial. `text` carries
// what was heard or the error code; `level` is 0 to 1.

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_enoch_arbitrator_MainActivity_nativeSpeech<'l>(
    mut env: JNIEnv<'l>,
    _class: JObject<'l>,
    kind: jint,
    text: JString<'l>,
    level: jfloat,
) {
    let text: String = env.get_string(&text).map(Into::into).unwrap_or_default();
    emit(match kind {
        0 => SpeechEvent::Listening,
        1 => SpeechEvent::Level(level.clamp(0.0, 1.0)),
        2 => SpeechEvent::Transcribing,
        3 => SpeechEvent::Heard(crate::voice::tidy_transcript(&text)),
        5 => SpeechEvent::Partial(text),
        _ => SpeechEvent::Error(if text.is_empty() { "speech_failed".into() } else { text }),
    });
}

/// The voice engine finished starting: its voices can be listed now.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_enoch_arbitrator_MainActivity_nativeVoicesReady<'l>(_env: JNIEnv<'l>, _class: JObject<'l>) {
    emit(SpeechEvent::VoicesReady);
}

/// This phone's room changed (`RoomWatcher.kt`), while the app is on screen.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_enoch_arbitrator_MainActivity_nativeRoomChanged<'l>(_env: JNIEnv<'l>, _class: JObject<'l>) {
    if let Some(f) = ROOM.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        f();
    }
}

/// A permission was answered or a car was picked.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_enoch_arbitrator_MainActivity_nativePhoneChanged<'l>(_env: JNIEnv<'l>, _class: JObject<'l>) {
    if let Some(f) = PHONE.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        f();
    }
}

/// The app came on screen (`onStart`) or left it (`onStop`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_enoch_arbitrator_MainActivity_nativeShown<'l>(_env: JNIEnv<'l>, _class: JObject<'l>, shown: jboolean) {
    let mut left = LEFT.lock().unwrap_or_else(|p| p.into_inner());
    let away = if shown == 0 {
        *left = Some(SystemTime::now());
        None
    } else {
        // The first time on screen isn't a return.
        let Some(since) = left.take() else { return };
        Some(since.elapsed().unwrap_or_default())
    };
    if let Some(f) = SHOWN.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        f(away);
    }
}

/// The widget was tapped while the app was already open. Returns true if a
/// live sink handled it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_enoch_arbitrator_MainActivity_nativeListenRequested<'l>(_env: JNIEnv<'l>, _class: JObject<'l>) -> jboolean {
    if let Some(f) = LISTEN.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        f();
        1
    } else {
        0
    }
}

/// An invite's link was opened while the app was already open. Returns true if
/// a live sink handled it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_enoch_arbitrator_MainActivity_nativeInvite<'l>(mut env: JNIEnv<'l>, _class: JObject<'l>, link: JString<'l>) -> jboolean {
    let Ok(link) = env.get_string(&link).map(String::from) else { return 0 };
    if let Some(f) = INVITE.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        f(link);
        1
    } else {
        0
    }
}
