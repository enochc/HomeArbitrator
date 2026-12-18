# NanoC6 Coexistence & Arbitrator Desktop App Findings

## 1. NanoC6 (ESP32-C6) Wi-Fi/BLE Coexistence Research & Live Findings

### Live Hardware Investigation
- **Why `./nanoc6-logs.sh` appeared silent on the real board:**
  - When first inspecting the Mac, a stale `espflash monitor` process had been holding the NanoC6 USB serial port for ~19 minutes with only 989 bytes read, and `<nanoc6-ip>` was `(incomplete)` in the local ARP table (the board had wedged before completing boot/network setup).
  - Once the serial port was freed and the board was reset, the PR 31 firmware booted cleanly, joined `<ssid>` in ~1 s, acquired `<nanoc6-ip>`, started passive BLE scanning, and immediately began reporting presence with `failed: 0`.
  - Two operational gotchas made the working board look silent:
    1. `nanoc6-xxxx` is sent as a DHCP hostname, not mDNS, so `nanoc6-xxxx` does not resolve via local DNS on macOS. `./nanoc6-logs.sh --wifi <nanoc6-ip>` works reliably when given the board's IP.
    2. After the ~2 s boot sequence, the firmware intentionally logs only once every 60 s (`last minute ...`), so a healthy serial monitor sits quiet for a minute at a time.

### Audit of `esp-radio =1.0.0-rc.0` (`no_std`)
Inspecting the cached `esp-radio 1.0.0-rc.0` source confirmed that Wi-Fi/BLE coexistence is genuinely wired up on ESP32-C6, while also surfacing real release-candidate rough edges:
- **What works:** Enabling `features = ["ble", "coex", "esp-alloc", "esp32c6", "wifi"]` links Espressif's `libcoexist.a` and initializes `coex_pre_init`, `coex_init`, `coex_enable`, and the coexistence scheduler callbacks. Setting `PowerSaveMode::Minimum` is required so the Wi-Fi modem releases the single 2.4 GHz RF path between DTIM beacons for BLE windows.
- **RC sharp edges found in `esp-radio 1.0.0-rc.0`:**
  - In `src/ble/npl/mod.rs`, `coex_wifi_sleep_set` and `coex_core_ble_conn_dyn_prio_get` in `G_COEX_FUNCS` are still `todo!()` stubs (and `reset_modem` in `src/ble/npl/os_adapter_esp32c6.rs` is also `todo!()`). Passive BLE scanning avoids the connection callback and did not trigger `coex_wifi_sleep_set` during testing, but any code path invoking those stubs will panic.
  - `esp-radio`'s BLE HCI receive queue panics (`out_of_memory`) if heap allocation fails during a packet burst.
  - With `esp-backtrace` alone, any panic halts the chip forever instead of rebooting.

### Comparison Against Proven ESP32-C6 Scanners
- **ESPHome (`esp32_ble_tracker`):** Uses `software_coexistence: true` and defaults to `interval: 320ms`, `window: 30ms` (~9.4% BLE duty cycle). ESPHome explicitly warns against high duty cycles (>50%) on single-radio ESP32-C6 boards because Wi-Fi loses beacons (`bcn_timeout`) and DHCP stalls.
- **ESPresense:** Recommends a 25-50% BLE duty cycle (for example `100-160 ms` interval, `40-50 ms` window) with passive scanning when scan-response data is unnecessary.
- **PR 31 baseline:** `100 ms` / `40 ms` (40% duty cycle, passive, waiting for first IP) ran cleanly during initial checks (~60 beacon hits/min, ~80 ms average HTTP report latency).

### Hardening Changes Implemented & Verified (`homevoice/nanoc6-ble`)
Implemented in `homevoice/nanoc6-ble/src/main.rs` and `homevoice/nanoc6-ble/README.md`, flashed to `/dev/cu.usbmodem101`, and verified past >60 s uptime (`failed: 0`):
1. **25% BLE scan duty cycle (`160 ms` interval / `40 ms` window):** Leaves 75% of 2.4 GHz airtime for Wi-Fi while still catching 0.25-1 s phone beacons multiple times per second (`43x` hits/min, `39` reports sent, `0` failed, `98 ms` avg latency in the first minute after flash).
2. **Wi-Fi-before-BLE initialization order:** `WifiController::new` and `set_power_saving(PowerSaveMode::Minimum)` now run before `BleConnector::new`, because `WifiController::new` resets power save to `PowerSaveMode::None` before returning.
3. **Live Wi-Fi/IP gating in `ble_task`:** Replaced the one-time `HAVE_IP` latch with a continuous `WIFI_UP && stack.config_v4().is_some()` check, dropping the `ScanSession` whenever Wi-Fi or DHCP drops so reconnects get 100% of the radio.
4. **30 s hardware watchdog (`TIMG0` `Wdt`):** Enabled `MwdtStage::Stage0` system reset at 30 s, fed every 5 s by `watchdog_task`, so an unattended panic or hung executor automatically resets the board instead of hanging indefinitely.

### Fallback Options if Longer Soak Tests Trip `esp-radio` RC Issues
- **Option A (`esp-idf-svc` in Rust):** Keeps the scanner in Rust while running on Espressif's production ESP-IDF coexistence and NimBLE stack (eliminating `esp-radio 1.0.0-rc.0` `todo!()` stubs).
- **Option B (ESPHome):** Zero-code stopgap on ESP32-C6 if needed, though it moves away from MeatHandler's direct HTTP presence contract.

---

## 2. Arbitrator Desktop App (`crates/arbitrator-app`) Review & Improvements

### Root Causes Found in the People Window & Live Path
1. **Why the People view felt static ("no live updates"):**
   - Every fresh reading within 0-30 s was collapsed into the literal string `"now"` in both `PersonCard` and the `Scanners` list, hiding whether a reading updated 1 s ago vs 28 s ago.
   - RSSI was rounded to whole integers (`-68 dBm`), hiding 0.1-0.9 dB movement between polls.
   - There was no poll heartbeat, poll counter, round-trip latency, or "updated X s ago" timer, so there was no visual proof that the 5 s refresh was actually running or succeeding.
   - Scanner rows showed cumulative `reports` since MeatHandler booted, without highlighting per-poll `(+N)` report deltas or RSSI changes.
   - Clicking `Close` or letting a single transient fetch fail (`Event::Presence(Err(..))`) wiped `screen.presence = None`, erasing all visible scanner/person state on one hiccup.
2. **UI disruption & polling inefficiencies:**
   - `Event::Presence` called `Screen::render(ui)`, which rebuilt the entire window state (`houses`, `floors`, `devices`, `duplicates`, `hidden_devices`, and `open_menu`), disrupting active sliders/menus every 5 s.
   - `Worker::send(Command::Presence)` did not deduplicate in-flight requests, allowing slow responses to queue up behind each other.
   - The `People` modal was capped at 460 px wide with no quick rate/pause controls or signal-margin diagnostics for room-flapping debugging.

### Improvements Implemented (`crates/arbitrator-app`)
1. **Pure telemetry & diff engine (`crates/arbitrator-app/src/debug.rs`):**
   - Tracks poll count, error count, room moves observed, last/average latency (ms), last successful update time, per-scanner `reports_delta` / `rssi_delta`, per-phone/room RSSI deltas, signal strength normalization (`rssi_strength`), and lead margin (`person_signal_metrics`, flagging `< 4.0 dB` leads as flapping risk).
   - Maintains a bounded 200-entry newest-first `DebugEvent` ring buffer (`Move`, `Scanner`, `Poll`, `Error`) with kind filtering.
2. **Timed, deduplicated worker polling (`crates/arbitrator-app/src/worker.rs`):**
   - Measures round-trip latency on every `client.presence()` call and returns structured error `(code, detail)`.
   - Uses an atomic `presence_pending` flag to drop overlapping `Command::Presence` ticks while a request is already in flight.
3. **Upgraded People modal & full-window Debug panel (`ui/theme.slint`, `ui/widgets.slint`, `ui/app.slint`, `src/lib.rs`):**
   - **People modal (widened to 640 px max):** Added a live status bar with health dot, poll interval/count/latency/`updated Xs ago` ticker, `2s`/`5s` rate pills, `Pause`/`Resume`, `Now`, and a `Debug` jump button. Preserves last good presence data behind an inline warning banner on transient errors.
   - **Signal clarity:** `PersonCard` and `ScannerStatusRow` now show exact `Labels.ago(...)` ages (green `<= 10s`/`<= 15s`), `SignalBar` meters, 1-decimal RSSI (`-68.4 dBm`), `+N` / RSSI delta badges, and lead-margin / flapping-risk callouts.
   - **Full-window `Debug` panel:** Toggled from the top header (mutually exclusive with `Settings` and room grid). Includes a live toolbar (`1s`/`2s`/`5s`, `Pause`/`Resume`, `Poll now`, `Clear log`), summary cards (`Phones`, `Active scanners`, `Moves seen`, `Errors`), `Scanners & Signal Margins` column, and a filterable (`All` / `Moves` / `Scanners` / `Errors`) `Live Presence Feed`.
   - **Zero-disruption updates & zero background polling:** Split `Screen::render_presence(ui)` from `Screen::render(ui)` so presence ticks never rebuild device tiles or open device menus, and stopped both the network poll timer and 1 s UI clock ticker whenever both `People` and `Debug` are closed.

---

## 3. Recommended Next Steps
1. **Soak-test the hardened NanoC6 firmware:** Leave the Office NanoC6 running on the 25% duty cycle + hardware WDT firmware and monitor it via the new Arbitrator `Debug` panel (or `./nanoc6-logs.sh --wifi <nanoc6-ip>`).
2. **Tune MeatHandler room-switching hysteresis:** Use the `Debug` panel's live lead-margin readout (`+X.X dB over <room>`) and `< 4 dB` flapping-risk indicator to observe real room boundaries (such as Loft vs Family Room) before widening MeatHandler's 4 dB / 2 s hold rule.
3. **Optional QoL follow-ups:** Add mDNS (`nanoc6-xxxx.local`) or static DHCP/DNS reservations so `--wifi nanoc6-xxxx` works without looking up `<nanoc6-ip>`, and consider multiple concurrent TCP sockets in NanoC6 `settings_task` if multiple clients poll `/log` or `/` simultaneously.
