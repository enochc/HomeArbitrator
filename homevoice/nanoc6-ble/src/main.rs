//! HomeVoice BLE room scanner for the M5Stack NanoC6 (ESP32-C6).
//!
//! Drop-in replacement for a Pi Zero running `pi-ble/ble_scanner.py`: it
//! listens for HomeVoice phone beacons and POSTs each phone's smoothed RSSI to
//! MeatHandler's `POST /api/voice/presence`, with the same JSON body, so the
//! server needs no changes. Wi-Fi, the MeatHandler address, the token and the
//! RSSI offset are built in from `nanoc6.env` as defaults; those and the room
//! can be changed over the network and are kept in flash (`PUT /settings`,
//! `PUT /room`; see `nanoc6-config.sh`, `nanoc6-set-room.sh` and README.md).

#![no_std]
#![no_main]

mod beacon;
mod http;
mod logbuf;
mod recovery;
mod room;
mod settings;

use core::cell::RefCell;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use beacon::{BeaconId, Tracker};
use bt_hci::controller::ExternalController;
use critical_section::Mutex;
use embassy_executor::Spawner;
use embassy_futures::{
    join::join,
    select::{Either, select},
};
use embassy_net::{
    Runner, Stack, StackResources,
    dns::DnsSocket,
    tcp::{
        TcpSocket,
        client::{TcpClient, TcpClientState},
    },
};
use embassy_time::{Duration, Instant, Timer};
use esp_backtrace as _;
use esp_bootloader_esp_idf::partitions::{
    DataPartitionSubType, FlashStorage, PARTITION_TABLE_MAX_LEN, PartitionType, read_partition_table,
};
use esp_hal::{
    clock::CpuClock,
    gpio::{Level, Output, OutputConfig},
    peripherals::TIMG0,
    rng::Rng,
    timer::timg::{MwdtStage, TimerGroup, Wdt},
};
use esp_radio::{
    ble::controller::BleConnector,
    wifi::{AuthenticationMethodConfig, Config, ControllerConfig, Interface, PowerSaveMode, WifiController, sta::StationConfig},
};
use log::{info, warn};
use recovery::{Recovery, Step};
use room::RoomName;
use settings::{ServerLed, Settings};
use reqwless::{
    client::HttpClient,
    headers::ContentType,
    request::{Method, RequestBuilder},
};
use trouble_host::prelude::*;

extern crate alloc;

/// Shown at startup, in `GET /` and by `flash.sh --info`. `flash.sh` adds the
/// commit that last changed the firmware, as in `0.2.0 (1a2b3c4)`.
const VERSION: &str = match option_env!("FIRMWARE_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

// The defaults of `esp_app_desc!()`, except for the version. Its build date is
// when the dependency was compiled, so it doesn't tell builds apart.
esp_bootloader_esp_idf::esp_app_desc!(
    VERSION,
    env!("CARGO_PKG_NAME"),
    esp_bootloader_esp_idf::BUILD_TIME,
    esp_bootloader_esp_idf::BUILD_DATE,
    esp_bootloader_esp_idf::ESP_IDF_COMPATIBLE_VERSION,
    esp_bootloader_esp_idf::MMU_PAGE_SIZE,
    0,
    u16::MAX,
    esp_bootloader_esp_idf::SECURE_VERSION
);

// Build-time settings. `flash.sh` sets these from `nanoc6.env`.
const WIFI_SSID: &str = env!("WIFI_SSID");
const WIFI_PASSWORD: &str = env!("WIFI_PASSWORD");
/// Room used until one is set over the network. Optional.
const BUILD_ROOM: Option<&str> = option_env!("ROOM");
const MH_VOICE_TOKEN: &str = env!("MH_VOICE_TOKEN");
/// MeatHandler base URL, e.g. `http://<meathandler-host>:<port>`. Comes from
/// the local `nanoc6.env`, never from the repository.
const MEATHANDLER_URL: &str = env!("MEATHANDLER_URL");

// The firmware speaks plain HTTP on the home network, like the Pi scanners.
// Fail the build rather than every report at run time.
const _: () = assert!(
    starts_with(MEATHANDLER_URL.as_bytes(), b"http://"),
    "MEATHANDLER_URL must be MeatHandler's plain http:// LAN address (https is not supported)"
);

const fn starts_with(s: &[u8], prefix: &[u8]) -> bool {
    if s.len() < prefix.len() {
        return false;
    }
    let mut i = 0;
    while i < prefix.len() {
        if s[i] != prefix[i] {
            return false;
        }
        i += 1;
    }
    true
}
const RSSI_OFFSET: &str = match option_env!("RSSI_OFFSET") {
    Some(o) => o,
    None => "0",
};

/// Send at most one reading per phone this often, like the Pi's POST_INTERVAL.
const POST_INTERVAL_MS: u64 = 1_000;
/// Phones remembered at once. Stray HomeVoice installs beyond this push out
/// the one heard longest ago.
const MAX_PHONES: usize = 16;
/// Give up on one report after this long, so a lost packet or a slow server
/// can't hold up every report after it.
const POST_TIMEOUT: Duration = Duration::from_millis(3_500);
/// Give up when MeatHandler has been silent this long during a report. Shorter
/// than [`POST_TIMEOUT`] because it ends better: the connection is reset, so
/// MeatHandler closes its side too. Cutting a report off from outside drops the
/// socket without a word, and MeatHandler would keep that connection open.
const SOCKET_TIMEOUT: Duration = Duration::from_millis(2_500);
/// Reboot if the radio hears no advertisement from any device for this long.
/// The Pi scanner power-cycles its adapter for the same reason.
const SILENT_REBOOT_SECS: u32 = 300;
/// Scan timing. Wi-Fi and BLE share one radio, and the coexistence scheduler
/// splits the time; a window shorter than the interval leaves Wi-Fi room.
/// 25% of the radio's time for Bluetooth (40 ms of every 160 ms): phones
/// advertise every 0.25 to 1 s, so this still hears each one multiple times a
/// second while leaving 75% of the airtime for Wi-Fi.
const SCAN_INTERVAL_MS: u64 = 160;
const SCAN_WINDOW_MS: u64 = 40;

/// Port for `GET /` (status) and `PUT /room`.
const SETTINGS_PORT: u16 = 80;

/// Values saved over the network. Each `None` falls back to the built-in one.
static SETTINGS: Mutex<RefCell<Settings>> = Mutex::new(RefCell::new(Settings {
    room: None,
    meathandler_url: None,
    token: None,
    rssi_offset: None,
    wifi_ssid: None,
    wifi_password: None,
    led: None,
}));
/// After this many failed Wi-Fi connects with saved Wi-Fi settings, go back to
/// the built-in network, so a mistyped password can't strand the board.
const WIFI_FALLBACK_AFTER: u32 = 6;

fn saved() -> Settings {
    critical_section::with(|cs| SETTINGS.borrow_ref(cs).clone())
}

/// The room reports go out as: saved, else the build's `ROOM`.
fn current_room() -> Option<RoomName> {
    saved().room.or_else(|| BUILD_ROOM.and_then(room::validate))
}

fn current_url(s: &Settings) -> &str {
    s.meathandler_url.as_deref().unwrap_or(MEATHANDLER_URL).trim_end_matches('/')
}

fn current_token(s: &Settings) -> &str {
    s.token.as_deref().unwrap_or(MH_VOICE_TOKEN)
}

/// The board's own LED setting. The server's choice, made in the app, wins
/// over it (see [`settings::led_on`]).
fn own_led(s: &Settings) -> bool {
    s.led.unwrap_or(true)
}

fn built_in_offset() -> f32 {
    RSSI_OFFSET.trim().parse().unwrap_or(0.0)
}

fn station_config(ssid: &str, password: &str) -> Option<Config> {
    Some(Config::Station(
        StationConfig::default()
            .with_ssid(ssid.try_into().ok()?)
            .with_authentication(AuthenticationMethodConfig::Wpa2Personal(password.try_into().ok()?)),
    ))
}
static TRACKER: Mutex<RefCell<Tracker<MAX_PHONES>>> = Mutex::new(RefCell::new(Tracker::new()));
/// Uptime in seconds of the last advertisement from any device, for the watchdog.
static LAST_ADV_SECS: AtomicU32 = AtomicU32::new(0);
/// For `GET /status`: when a HomeVoice phone was last heard, report counts
/// since boot, and the last success and failure (seconds since boot, 0 = never).
static LAST_PHONE_SECS: AtomicU32 = AtomicU32::new(0);
static SENT_TOTAL: AtomicU32 = AtomicU32::new(0);
static FAILED_TOTAL: AtomicU32 = AtomicU32::new(0);
static LAST_OK_SECS: AtomicU32 = AtomicU32::new(0);
static LAST_FAIL_SECS: AtomicU32 = AtomicU32::new(0);
/// HTTP status of the last failed report, or 0 when it never got an answer.
static LAST_FAIL_STATUS: AtomicU32 = AtomicU32::new(0);
/// Wi-Fi is associated (set by `wifi_task`), for the no-IP heartbeat and BLE scan gating.
static WIFI_UP: AtomicBool = AtomicBool::new(false);
/// Asks `wifi_task` to drop the connection and join again (see `recovery.rs`).
static WIFI_RECONNECT: AtomicBool = AtomicBool::new(false);
/// Give up on one Wi-Fi connect attempt after this long and try again.
const WIFI_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// With no IP address for this long, restart rather than sit silent.
const NO_IP_REBOOT_SECS: u64 = 120;
/// How often to log while there is no IP address.
const NO_IP_LOG_EVERY: Duration = Duration::from_secs(30);
/// Hardware watchdog timeout and feed interval, so a panic or hung executor reboots.
const HW_WDT_TIMEOUT_SECS: u64 = 30;
const HW_WDT_FEED_EVERY: Duration = Duration::from_secs(5);
/// With an IP address, the watchdog is only fed while the report loop keeps
/// going round. One pass can take up to 16 reports x 3.5 s, so allow 60 s.
const REPORT_LOOP_STALL_SECS: u32 = 60;
/// Uptime in seconds when the report loop last went round (0 = not started).
static REPORT_TICK_SECS: AtomicU32 = AtomicU32::new(0);
/// Lowest free heap seen, for the status page and the minute line.
static HEAP_MIN_FREE: AtomicU32 = AtomicU32::new(u32::MAX);

fn heap_free() -> u32 {
    let free = esp_alloc::HEAP.free() as u32;
    HEAP_MIN_FREE.fetch_min(free, Ordering::Relaxed);
    free
}

/// Recent log lines for `GET /log`.
const LOG_BYTES: usize = 4096;
static LOG_RING: Mutex<RefCell<logbuf::Ring<LOG_BYTES>>> = Mutex::new(RefCell::new(logbuf::Ring::new()));

/// Logs to the USB serial port as before, and keeps a copy for `GET /log`.
struct NetLogger;

impl log::Log for NetLogger {
    fn enabled(&self, m: &log::Metadata<'_>) -> bool {
        m.level() <= log::Level::Info
    }

    fn log(&self, r: &log::Record<'_>) {
        if !self.enabled(r.metadata()) {
            return;
        }
        esp_println::println!("{} - {}", r.level(), r.args());
        let mut line: heapless::String<256> = heapless::String::new();
        let _ = write!(line, "[{:>6}s] {} - {}", Instant::now().as_secs(), r.level(), r.args());
        let _ = line.push('\n');
        critical_section::with(|cs| LOG_RING.borrow_ref_mut(cs).push(line.as_bytes()));
    }

    fn flush(&self) {}
}

static LOGGER: NetLogger = NetLogger;

/// How long the last report took, in milliseconds, for `GET /status`.
static LAST_POST_MS: AtomicU32 = AtomicU32::new(0);

macro_rules! mk_static {
    ($t:ty, $val:expr) => {{
        static STATIC_CELL: static_cell::StaticCell<$t> = static_cell::StaticCell::new();
        #[deny(unused_attributes)]
        let x = STATIC_CELL.uninit().write($val);
        x
    }};
}

#[allow(clippy::large_stack_frames, reason = "buffers live in main for the program's lifetime")]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    // Set once, before any other task runs.
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Info);
    let peripherals = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));

    // Wi-Fi and BLE together need more heap than either alone.
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: esp_bootloader_esp_idf::RECLAIMED_MEMORY_SIZE);
    // A Wi-Fi join beside BLE has been seen to need close to 80 KiB on its own
    // (esp-hal issue 6397), and the BLE receive path panics when allocation fails.
    esp_alloc::heap_allocator!(size: 96 * 1024);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0);

    let mut wdt = timg0.wdt;
    wdt.set_timeout(MwdtStage::Stage0, esp_hal::time::Duration::from_secs(HW_WDT_TIMEOUT_SECS));
    wdt.enable();
    wdt.feed();
    info!("Reset reason: {:?}", esp_hal::system::reset_reason());

    // The NanoC6's blue LED (GPIO7) blinks on each report, unless turned off.
    let led = Output::new(peripherals.GPIO7, Level::Low, OutputConfig::default());

    // Settings saved in flash win; the build's values are the defaults.
    let mut flash = FlashStorage::new(peripherals.FLASH, Default::default()).expect("flash init");
    let stored = load_settings(&mut flash);
    critical_section::with(|cs| *SETTINGS.borrow_ref_mut(cs) = stored.clone());
    info!("Firmware version {VERSION}");
    match current_room() {
        Some(r) => info!("nanoc6-ble starting: room={r:?} -> {}/api/voice/presence", current_url(&stored)),
        None => warn!("nanoc6-ble starting with no room set; reports wait until one is set"),
    }

    let built_in = station_config(WIFI_SSID, WIFI_PASSWORD).expect("WIFI_SSID or WIFI_PASSWORD too long");
    // Saved Wi-Fi, when there is any; the built-in network stays the fallback.
    let custom = (stored.wifi_ssid.is_some() || stored.wifi_password.is_some())
        .then(|| {
            station_config(
                stored.wifi_ssid.as_deref().unwrap_or(WIFI_SSID),
                stored.wifi_password.as_deref().unwrap_or(WIFI_PASSWORD),
            )
        })
        .flatten();
    let station = custom.clone().unwrap_or_else(|| built_in.clone());
    let wifi_interface = Interface::station();
    let mac = wifi_interface.mac_address();
    // Initialize Wi-Fi and modem power save before BLE so coex starts with power save enabled.
    let mut wifi = WifiController::new(peripherals.WIFI, ControllerConfig::default().with_initial_config(station))
        .expect("Wi-Fi init");
    // Wi-Fi with BLE needs modem power save so the radio can be shared.
    wifi.set_power_saving(PowerSaveMode::Minimum).expect("Wi-Fi power save");

    let connector = BleConnector::new(peripherals.BT, Default::default()).expect("BLE init");
    let ble: ExternalController<_, 1> = ExternalController::new(connector);
    wdt.feed();

    let rng = Rng::new();
    let seed = (rng.random() as u64) << 32 | rng.random() as u64;
    // Named nanoc6-xxxx after the end of its MAC, so it is easy to spot in the
    // router's client list (and resolvable by that name on many routers).
    let mut dhcp = embassy_net::DhcpConfig::default();
    let mut hostname: heapless::String<16> = heapless::String::new();
    let _ = write!(hostname, "nanoc6-{:02x}{:02x}", mac[4], mac[5]);
    dhcp.hostname = hostname.as_str().try_into().ok();
    // Sockets: DHCP, DNS, the report client and the settings server.
    let (stack, runner) = embassy_net::new(
        wifi_interface,
        embassy_net::Config::dhcpv4(dhcp),
        mk_static!(StackResources<5>, StackResources::<5>::new()),
        seed,
    );

    spawner.spawn(wifi_task(wifi, custom.map(|_| built_in)).expect("spawn wifi"));
    spawner.spawn(net_task(runner).expect("spawn net"));
    spawner.spawn(ble_task(ble, stack).expect("spawn ble"));
    spawner.spawn(settings_task(stack, flash, mac).expect("spawn settings"));
    spawner.spawn(watchdog_task(stack, wdt).expect("spawn watchdog"));

    stack.wait_config_up().await;
    if let Some(cfg) = stack.config_v4() {
        info!("Got IP {} as {hostname}", cfg.address);
    }

    let mut tcp = TcpClient::new(stack, mk_static!(TcpClientState<1, 1024, 1024>, TcpClientState::new()));
    tcp.set_timeout(Some(SOCKET_TIMEOUT));
    let dns = DnsSocket::new(stack);
    report_loop(stack, &tcp, &dns, led).await
}

/// Every second: send due readings, log a summary each minute, and reboot if
/// the radio has gone quiet.
async fn report_loop(
    stack: Stack<'static>,
    tcp: &TcpClient<'_, 1, 1024, 1024>,
    dns: &DnsSocket<'_>,
    mut led: Output<'static>,
) -> ! {
    if RSSI_OFFSET.trim().parse::<f32>().is_err() {
        warn!("RSSI_OFFSET {RSSI_OFFSET:?} is not a number; using 0");
    }
    let mut announced: heapless::Vec<BeaconId, MAX_PHONES> = heapless::Vec::new();
    let mut sent = 0u32;
    let mut failed = 0u32;
    let mut post_ms_total = 0u32;
    let mut post_ms_max = 0u32;
    let mut last_summary = Instant::now();
    let mut last_err_log: Option<Instant> = None;
    let mut server_led = ServerLed::Unheard;
    let mut recovery = Recovery::new();

    loop {
        Timer::after(Duration::from_secs(1)).await;
        let now = Instant::now();
        REPORT_TICK_SECS.store(now.as_secs().max(1) as u32, Ordering::Relaxed);
        heap_free();

        let mut due = [(BeaconId { major: 0, minor: 0 }, 0.0f32); MAX_PHONES];
        let n = critical_section::with(|cs| {
            TRACKER.borrow_ref_mut(cs).take_due(now.as_millis(), POST_INTERVAL_MS, &mut due)
        });

        // Read every second, so a change over the network applies at once.
        let s = saved();
        let url = {
            let mut u: heapless::String<128> = heapless::String::new();
            let _ = write!(u, "{}/api/voice/presence", current_url(&s));
            u
        };
        let auth = {
            let mut a: heapless::String<160> = heapless::String::new();
            let _ = write!(a, "Bearer {}", current_token(&s));
            a
        };
        let target = Target { url: &url, auth: &auth, offset: s.rssi_offset.unwrap_or_else(built_in_offset), led: own_led(&s) };

        let Some(room) = current_room() else {
            // Nothing to report as until a room is set; drop the readings.
            if now - last_summary >= Duration::from_secs(60) {
                last_summary = now;
                match stack.config_v4() {
                    Some(c) => warn!("No room set. Run: ./nanoc6-set-room.sh {} \"Room Name\"", c.address.address()),
                    None => warn!("No room set, and no IP yet"),
                }
            }
            continue;
        };

        for &(id, rssi) in &due[..n] {
            if settings::led_on(server_led, s.led) {
                led.set_high();
            }
            let started = Instant::now();
            let result = match embassy_time::with_timeout(POST_TIMEOUT, post_presence(tcp, dns, &target, &room, id, rssi)).await {
                Ok(r) => r,
                Err(_) => Err(PostError::Timeout),
            };
            let took = (Instant::now() - started).as_millis() as u32;
            LAST_POST_MS.store(took, Ordering::Relaxed);
            post_ms_total += took;
            post_ms_max = post_ms_max.max(took);
            led.set_low();
            let step = match &result {
                Ok(_) | Err(PostError::Status(_)) => {
                    recovery.answered();
                    Step::Wait
                }
                Err(PostError::Body) => Step::Wait,
                Err(PostError::Http(_) | PostError::Timeout) => recovery.unanswered(Instant::now().as_secs() as u32),
            };
            match step {
                Step::Wait => {}
                Step::Reconnect => {
                    warn!("MeatHandler has not answered any report for minutes; reconnecting Wi-Fi");
                    WIFI_RECONNECT.store(true, Ordering::Relaxed);
                }
                Step::Restart => {
                    warn!("Still no answer from MeatHandler after reconnecting; restarting");
                    Timer::after(Duration::from_millis(200)).await;
                    esp_hal::system::software_reset();
                }
            }
            match result {
                Ok(led_choice) => {
                    server_led = led_choice.unwrap_or(server_led);
                    sent += 1;
                    SENT_TOTAL.fetch_add(1, Ordering::Relaxed);
                    LAST_OK_SECS.store(now.as_secs().max(1) as u32, Ordering::Relaxed);
                    if !announced.contains(&id) {
                        let _ = announced.push(id);
                        info!("Presence report accepted: room={room:?} beacon=\"{id}\" rssi={rssi:.1}");
                    }
                }
                Err(e) => {
                    failed += 1;
                    FAILED_TOTAL.fetch_add(1, Ordering::Relaxed);
                    LAST_FAIL_SECS.store(now.as_secs().max(1) as u32, Ordering::Relaxed);
                    let status = if let PostError::Status(code) = &e { *code as u32 } else { 0 };
                    LAST_FAIL_STATUS.store(status, Ordering::Relaxed);
                    if last_err_log.is_none_or(|t| now - t >= Duration::from_secs(60)) {
                        warn!("POST {url} failed: {e}");
                        last_err_log = Some(now);
                    }
                }
            }
        }

        if now - last_summary >= Duration::from_secs(60) {
            last_summary = now;
            let mut line: heapless::String<256> = heapless::String::new();
            critical_section::with(|cs| {
                TRACKER.borrow_ref_mut(cs).summary(|id, heard, best| {
                    let _ = write!(line, "{id} heard {heard}x (best {best} dBm); ");
                });
            });
            let ip = stack.config_v4().map(|c| c.address.address());
            let no_phones = line.is_empty();
            let free = heap_free();
            let _ = write!(line, "heap {}k free (low {}k); ", free / 1024, HEAP_MIN_FREE.load(Ordering::Relaxed) / 1024);
            if no_phones {
                info!("last minute ({room}, {ip:?}): no HomeVoice phones heard; {line}{sent} sent, {failed} failed{}", timing(sent + failed, post_ms_total, post_ms_max));
            } else {
                info!("last minute ({room}, {ip:?}): {line}{sent} sent, {failed} failed{}", timing(sent + failed, post_ms_total, post_ms_max));
            }
            sent = 0;
            failed = 0;
            post_ms_total = 0;
            post_ms_max = 0;
        }

        let quiet = (now.as_secs() as u32).saturating_sub(LAST_ADV_SECS.load(Ordering::Relaxed));
        if quiet > SILENT_REBOOT_SECS {
            warn!("No Bluetooth advertisements for {quiet}s; rebooting");
            Timer::after(Duration::from_millis(200)).await;
            esp_hal::system::software_reset();
        }
    }
}

#[derive(Debug)]
enum PostError {
    Http(reqwless::Error),
    Status(u16),
    Body,
    Timeout,
}

/// ", reports took 120 ms on average (max 480 ms)" for the minute's log line.
fn timing(count: u32, total_ms: u32, max_ms: u32) -> heapless::String<64> {
    let mut s = heapless::String::new();
    if let Some(avg) = total_ms.checked_div(count) {
        let _ = write!(s, ", reports took {avg} ms on average (max {max_ms} ms)");
    }
    s
}

impl core::fmt::Display for PostError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            PostError::Http(e) => write!(f, "{e:?}"),
            PostError::Status(s) => write!(f, "HTTP {s}"),
            PostError::Body => f.write_str("request body too long"),
            PostError::Timeout => f.write_str("no answer within 3.5 s"),
        }
    }
}

/// Where reports go and how they are signed.
struct Target<'a> {
    url: &'a str,
    auth: &'a str,
    offset: f32,
    /// The board's own LED setting, so the app knows there is one to show.
    led: bool,
}

/// One report, the same JSON the Pi scanner sends:
/// `{"room": "...", "beacon": "7a3f-19b2", "rssi": -61.5, "offset": 0}`.
async fn post_presence(
    tcp: &TcpClient<'_, 1, 1024, 1024>,
    dns: &DnsSocket<'_>,
    target: &Target<'_>,
    room: &str,
    id: BeaconId,
    rssi: f32,
) -> Result<Option<ServerLed>, PostError> {
    let mut body: heapless::String<224> = heapless::String::new();
    (|| -> core::fmt::Result {
        body.write_str("{\"room\":\"")?;
        beacon::write_json_str(&mut body, room)?;
        write!(body, "\",\"beacon\":\"{id}\",\"rssi\":{rssi:.1},\"offset\":{},\"led\":{}}}", target.offset, target.led)
    })()
    .map_err(|_| PostError::Body)?;

    let mut client = HttpClient::new(tcp, dns);
    let mut rx = [0u8; 512];
    let request = client.request(Method::POST, target.url).await.map_err(PostError::Http)?;
    let headers = [("Authorization", target.auth), ("Connection", "close")];
    let mut request = request
        .headers(&headers)
        .content_type(ContentType::ApplicationJson)
        .body(body.as_bytes());
    let response = request.send(&mut rx).await.map_err(PostError::Http)?;
    if !response.status.is_successful() {
        return Err(PostError::Status(response.status.0));
    }
    // Only the start of the answer: the LED choice is within it, and the rest
    // grows with the number of rooms.
    let mut start = [0u8; 256];
    let mut n = 0;
    let mut reader = response.body().reader();
    while n < start.len() {
        match embedded_io_async::Read::read(&mut reader, &mut start[n..]).await {
            Ok(0) => break,
            Ok(k) => n += k,
            // The report itself was accepted.
            Err(_) => return Ok(None),
        }
    }
    Ok(Some(settings::led_in_reply(&start[..n])))
}

/// Records every advertisement report into [`TRACKER`].
struct AdvHandler;

impl EventHandler for AdvHandler {
    fn on_adv_reports(&self, mut reports: LeAdvReportsIter<'_>) {
        let now = Instant::now();
        LAST_ADV_SECS.store(now.as_secs() as u32, Ordering::Relaxed);
        while let Some(Ok(report)) = reports.next() {
            if let Some(id) = beacon::parse_homevoice(report.data) {
                LAST_PHONE_SECS.store(now.as_secs().max(1) as u32, Ordering::Relaxed);
                critical_section::with(|cs| {
                    TRACKER.borrow_ref_mut(cs).record(id, report.rssi, now.as_millis());
                });
            }
        }
    }
}

#[embassy_executor::task]
async fn ble_task(controller: ExternalController<BleConnector<'static>, 1>, stack: Stack<'static>) {
    let mut resources: HostResources<_, DefaultPacketPool, 1, 1> = HostResources::new();
    let stack_ble = trouble_host::new(controller, &mut resources)
        .set_random_address(Address::random([0xc6, 0x4e, 0x41, 0x4e, 0x4f, 0xc6]))
        .build();
    let mut runner = stack_ble.runner();
    let mut scanner = Scanner::new(stack_ble.central());
    let handler = AdvHandler;
    let net_ready = || WIFI_UP.load(Ordering::Relaxed) && stack.config_v4().is_some();

    let (res, _) = join(runner.run_with_handler(&handler), async {
        // The iBeacon is in the advertisement itself, so a passive scan is enough
        // and keeps the phones from answering scan requests.
        let config = ScanConfig {
            active: false,
            interval: Duration::from_millis(SCAN_INTERVAL_MS),
            window: Duration::from_millis(SCAN_WINDOW_MS),
            ..Default::default()
        };
        loop {
            while !net_ready() {
                Timer::after(Duration::from_millis(250)).await;
            }
            match scanner.scan(&config).await {
                Ok(session) => {
                    info!("BLE scan running");
                    while net_ready() {
                        Timer::after(Duration::from_millis(500)).await;
                    }
                    drop(session);
                    info!("BLE scan paused while Wi-Fi reconnects");
                }
                Err(e) => {
                    warn!("Starting the BLE scan failed: {e:?}; retrying");
                    Timer::after(Duration::from_secs(5)).await;
                }
            }
        }
    })
    .await;
    warn!("BLE host stopped: {res:?}; rebooting");
    Timer::after(Duration::from_millis(200)).await;
    esp_hal::system::software_reset();
}

/// Read the saved settings from the start of the NVS partition (unused
/// otherwise; this firmware does not use ESP-IDF's NVS format).
fn load_settings(flash: &mut FlashStorage<'_>) -> Settings {
    (|| {
        let mut table = [0u8; PARTITION_TABLE_MAX_LEN];
        let pt = read_partition_table(flash, &mut table).ok()?;
        let nvs = pt.find_partition(PartitionType::Data(DataPartitionSubType::Nvs)).ok()??;
        let mut region = nvs.as_flash_region(flash).ok()?;
        let mut rec = [0u8; settings::RECORD_LEN];
        region.read(0, &mut rec).ok()?;
        Some(settings::decode(&rec))
    })()
    .unwrap_or_default()
}

fn save_settings(flash: &mut FlashStorage<'_>, s: &Settings) -> Result<(), ()> {
    let mut table = [0u8; PARTITION_TABLE_MAX_LEN];
    let pt = read_partition_table(flash, &mut table).map_err(|_| ())?;
    let nvs = pt.find_partition(PartitionType::Data(DataPartitionSubType::Nvs)).map_err(|_| ())?.ok_or(())?;
    let mut region = nvs.as_flash_region(flash).map_err(|_| ())?;
    region.erase(0, 4096).map_err(|_| ())?;
    region.write(0, &settings::encode(s)).map_err(|_| ())
}

/// Tiny HTTP server for reading and changing settings:
///
/// - `GET /` returns the settings in use (`room`, `meathandler_url`,
///   `rssi_offset`, `wifi_ssid`, `led`; never the token or Wi-Fi password), `saved`
///   (which of them were changed over the network), `mac`, `version`, and how
///   it is doing: `uptime_s`, `heap_free`, `heap_min_free`, `sent` and `failed` reports since boot,
///   `last_ok_s` / `last_fail_s` (seconds ago, null for never),
///   `last_fail_status` (HTTP status, 0 for no answer), `phone_heard_s` (seconds
///   since a HomeVoice phone was heard) and `adv_heard_s` (any Bluetooth).
/// - `PUT /settings` with `key=value` lines (see the settings module) and
///   `Authorization: Bearer <token in use>` saves them. An empty value goes back
///   to the built-in one. Wi-Fi changes restart the board; the rest apply at once.
/// - `PUT /room` with just the room name, as before.
#[embassy_executor::task]
async fn settings_task(stack: Stack<'static>, mut flash: FlashStorage<'static>, mac: [u8; 6]) {
    let mut rx = [0u8; 1024];
    let mut tx = [0u8; 512];
    let mut buf = [0u8; 1024];
    let mut log_copy = [0u8; LOG_BYTES];
    loop {
        let mut sock = TcpSocket::new(stack, &mut rx, &mut tx);
        sock.set_timeout(Some(Duration::from_secs(5)));
        if sock.accept(SETTINGS_PORT).await.is_err() {
            continue;
        }
        let mut n = 0;
        let complete = loop {
            match http::parse(&buf[..n]) {
                http::Parse::Partial if n < buf.len() => {}
                http::Parse::Done(_) => break true,
                _ => break false,
            }
            match sock.read(&mut buf[n..]).await {
                Ok(0) | Err(_) => break false,
                Ok(k) => n += k,
            }
        };
        if let (true, http::Parse::Done(req)) = (complete, http::parse(&buf[..n]))
            && req.method == "GET"
            && req.path == "/log"
        {
            let len = critical_section::with(|cs| LOG_RING.borrow_ref(cs).copy_to(&mut log_copy));
            let mut head: heapless::String<128> = heapless::String::new();
            let _ = write!(
                head,
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
            );
            use embedded_io_async::Write as _;
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = sock.write_all(&log_copy[..len]).await;
            let _ = sock.flush().await;
            sock.close();
            Timer::after(Duration::from_millis(50)).await;
            continue;
        }
        let (status, body, restart) = match (complete, http::parse(&buf[..n])) {
            (true, http::Parse::Done(req)) => handle_settings(&req, &mut flash, mac),
            _ => ("400 Bad Request", json_error("bad_request"), false),
        };
        let mut head: heapless::String<128> = heapless::String::new();
        let _ = write!(
            head,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        use embedded_io_async::Write as _;
        let _ = sock.write_all(head.as_bytes()).await;
        let _ = sock.write_all(body.as_bytes()).await;
        let _ = sock.flush().await;
        sock.close();
        Timer::after(Duration::from_millis(50)).await;
        if restart {
            info!("Wi-Fi settings changed; restarting");
            Timer::after(Duration::from_millis(500)).await;
            esp_hal::system::software_reset();
        }
    }
}

type Body = heapless::String<768>;

fn json_error(code: &str) -> Body {
    let mut s = Body::new();
    let _ = write!(s, "{{\"code\":\"{code}\"}}");
    s
}

fn handle_settings(req: &http::Request<'_>, flash: &mut FlashStorage<'_>, mac: [u8; 6]) -> (&'static str, Body, bool) {
    let mut restart = false;
    match (req.method, req.path) {
        ("GET", "/") | ("GET", "/status") => {}
        ("PUT", "/room" | "/settings") | ("POST", "/room" | "/settings") => {
            let mut next = saved();
            if !http::token_matches(req.bearer, current_token(&next)) {
                return ("401 Unauthorized", json_error("unauthorized"), false);
            }
            let Ok(text) = core::str::from_utf8(req.body) else {
                return ("400 Bad Request", json_error("bad_request"), false);
            };
            let result = if req.path == "/room" {
                settings::apply(&mut next, "room", text).map(|_| settings::Changed { wifi: false, other: true })
            } else {
                settings::apply_body(&mut next, text)
            };
            let changed = match result {
                Ok(c) => c,
                Err(e) => return ("400 Bad Request", json_error(e.code()), false),
            };
            if save_settings(flash, &next).is_err() {
                return ("500 Internal Server Error", json_error("flash_write_failed"), false);
            }
            critical_section::with(|cs| *SETTINGS.borrow_ref_mut(cs) = next);
            info!("Settings saved; room={:?} -> {}", current_room(), current_url(&saved()));
            restart = changed.wifi;
        }
        _ => return ("404 Not Found", json_error("not_found"), false),
    }
    let st = saved();
    let room = current_room();
    let mut s = Body::new();
    let _ = (|| -> core::fmt::Result {
        let str_field = |s: &mut Body, key: &str, v: Option<&str>| -> core::fmt::Result {
            write!(s, "\"{key}\":")?;
            match v {
                Some(v) => {
                    s.write_char('"')?;
                    beacon::write_json_str(s, v)?;
                    s.write_char('"')
                }
                None => s.write_str("null"),
            }
        };
        s.write_char('{')?;
        str_field(&mut s, "room", room.as_deref())?;
        s.write_char(',')?;
        str_field(&mut s, "meathandler_url", Some(current_url(&st)))?;
        write!(s, ",\"rssi_offset\":{}", st.rssi_offset.unwrap_or_else(built_in_offset))?;
        s.write_char(',')?;
        str_field(&mut s, "wifi_ssid", Some(st.wifi_ssid.as_deref().unwrap_or(WIFI_SSID)))?;
        write!(s, ",\"led\":\"{}\"", settings::on_off(own_led(&st)))?;
        s.write_str(",\"saved\":[")?;
        let mut first = true;
        for (name, on) in [
            ("room", st.room.is_some()),
            ("meathandler_url", st.meathandler_url.is_some()),
            ("token", st.token.is_some()),
            ("rssi_offset", st.rssi_offset.is_some()),
            ("wifi_ssid", st.wifi_ssid.is_some()),
            ("wifi_password", st.wifi_password.is_some()),
            ("led", st.led.is_some()),
        ] {
            if on {
                if !first {
                    s.write_char(',')?;
                }
                first = false;
                write!(s, "\"{name}\"")?;
            }
        }
        s.write_char(']')?;
        write!(
            s,
            ",\"restarting\":{restart},\"mac\":\"{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}\",\"version\":\"{}\"",
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
            VERSION
        )?;
        let up = Instant::now().as_secs() as u32;
        let ago = |at: &AtomicU32| match at.load(Ordering::Relaxed) {
            0 => None,
            t => Some(up.saturating_sub(t)),
        };
        let opt = |s: &mut Body, key: &str, v: Option<u32>| -> core::fmt::Result {
            match v {
                Some(v) => write!(s, ",\"{key}\":{v}"),
                None => write!(s, ",\"{key}\":null"),
            }
        };
        write!(
            s,
            ",\"uptime_s\":{up},\"heap_free\":{},\"heap_min_free\":{},\"last_post_ms\":{},\"sent\":{},\"failed\":{},\"last_fail_status\":{}",
            heap_free(),
            HEAP_MIN_FREE.load(Ordering::Relaxed),
            LAST_POST_MS.load(Ordering::Relaxed),
            SENT_TOTAL.load(Ordering::Relaxed),
            FAILED_TOTAL.load(Ordering::Relaxed),
            LAST_FAIL_STATUS.load(Ordering::Relaxed)
        )?;
        opt(&mut s, "last_ok_s", ago(&LAST_OK_SECS))?;
        opt(&mut s, "last_fail_s", ago(&LAST_FAIL_SECS))?;
        opt(&mut s, "phone_heard_s", ago(&LAST_PHONE_SECS))?;
        opt(&mut s, "adv_heard_s", ago(&LAST_ADV_SECS))?;
        s.write_char('}')
    })();
    ("200 OK", s, restart)
}

/// Feeds the hardware watchdog so a panic, a hung executor or a stuck report
/// loop restarts the board.
/// Also watches the IP lease: while there is no IP address, logs every 30 s
/// what it is waiting on and restarts the board after two minutes without one.
#[embassy_executor::task]
async fn watchdog_task(stack: Stack<'static>, mut wdt: Wdt<TIMG0<'static>>) {
    let mut without_since: Option<Instant> = Some(Instant::now());
    let mut last_no_ip_log: Option<Instant> = None;
    loop {
        Timer::after(HW_WDT_FEED_EVERY).await;
        let now = Instant::now();
        if stack.config_v4().is_some() {
            // With an address, feed only while the report loop is making
            // progress, so a report loop stuck somewhere also restarts the board.
            let tick = REPORT_TICK_SECS.load(Ordering::Relaxed);
            let stalled = tick != 0 && (now.as_secs() as u32).saturating_sub(tick) > REPORT_LOOP_STALL_SECS;
            if stalled {
                warn!("Report loop has not run for over {REPORT_LOOP_STALL_SECS}s; letting the watchdog restart the board");
            } else {
                wdt.feed();
            }
            without_since = None;
            last_no_ip_log = None;
            continue;
        }
        wdt.feed();
        let since = *without_since.get_or_insert(now);
        let waited = (now - since).as_secs();
        if waited >= NO_IP_LOG_EVERY.as_secs() && last_no_ip_log.is_none_or(|t| now - t >= NO_IP_LOG_EVERY) {
            last_no_ip_log = Some(now);
            let up = now.as_secs() as u32;
            let ago = |at: &AtomicU32| match at.load(Ordering::Relaxed) {
                0 => u32::MAX,
                t => up.saturating_sub(t),
            };
            warn!(
                "No IP address for {waited}s (Wi-Fi {}); Bluetooth heard {}s ago, a phone {}s ago",
                if WIFI_UP.load(Ordering::Relaxed) { "associated, waiting for DHCP" } else { "not connected" },
                ago(&LAST_ADV_SECS),
                ago(&LAST_PHONE_SECS),
            );
        }
        if waited >= NO_IP_REBOOT_SECS {
            warn!("No IP address for {waited}s; restarting");
            Timer::after(Duration::from_millis(200)).await;
            esp_hal::system::software_reset();
        }
    }
}

#[embassy_executor::task]
/// Keeps Wi-Fi up. `fallback` is the built-in network when saved Wi-Fi
/// settings are in use: after [`WIFI_FALLBACK_AFTER`] failed connects in a row
/// the board switches to it until the next restart.
async fn wifi_task(mut controller: WifiController<'static>, mut fallback: Option<Config>) {
    let mut failures = 0u32;
    loop {
        info!("Wi-Fi connecting...");
        let attempt = match embassy_time::with_timeout(WIFI_CONNECT_TIMEOUT, controller.connect_async()).await {
            Ok(r) => r.map_err(Some),
            Err(_) => Err(None),
        };
        match attempt {
            Ok(info) => {
                failures = 0;
                WIFI_UP.store(true, Ordering::Relaxed);
                info!("Wi-Fi connected: {info:?}");
                WIFI_RECONNECT.store(false, Ordering::Relaxed);
                let asked = async {
                    while !WIFI_RECONNECT.load(Ordering::Relaxed) {
                        Timer::after(Duration::from_millis(500)).await;
                    }
                };
                let ended = select(controller.wait_for_disconnect_async(), asked).await;
                WIFI_UP.store(false, Ordering::Relaxed);
                match ended {
                    Either::First(why) => warn!("Wi-Fi disconnected: {:?}", why.ok()),
                    Either::Second(()) => {
                        let _ = embassy_time::with_timeout(Duration::from_secs(5), controller.disconnect_async()).await;
                        warn!("Wi-Fi dropped to join again");
                    }
                }
            }
            Err(None) => {
                failures += 1;
                warn!("Wi-Fi connect gave no answer in {}s; retrying", WIFI_CONNECT_TIMEOUT.as_secs());
                // Clear the half-finished attempt before the next one.
                let _ = embassy_time::with_timeout(Duration::from_secs(5), controller.disconnect_async()).await;
            }
            Err(Some(e)) => {
                failures += 1;
                warn!("Wi-Fi connect failed: {e:?}");
                if failures >= WIFI_FALLBACK_AFTER
                    && let Some(cfg) = fallback.take()
                {
                    warn!("Saved Wi-Fi settings keep failing; using the built-in network {WIFI_SSID:?} until restart");
                    if let Err(e) = controller.set_config(&cfg) {
                        warn!("Switching to the built-in network failed: {e:?}");
                    }
                    failures = 0;
                }
            }
        }
        Timer::after(Duration::from_secs(5)).await;
    }
}

#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static, Interface>) {
    runner.run().await
}
