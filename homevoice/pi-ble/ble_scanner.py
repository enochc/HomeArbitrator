#!/usr/bin/env python3
"""Zero-UUID BLE room scanner for Raspberry Pi (Zero W / Zero 2 W / MeatHandler Pi).

Automatically detects every phone running the HomeVoice app (which broadcasts
the shared HOMEVOICE_UUID with a unique per-phone major/minor ID) and forwards
each phone's smoothed RSSI to MeatHandler (/api/voice/presence). No BEACON_UUID
env var is needed on any Pi, and new family members work automatically.
"""

import argparse
import asyncio
import json
import os
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.request
from typing import Optional

from bleak import BleakScanner

try:
    from bleak.backends.bluezdbus.scanner import BlueZScannerArgs
except ImportError:
    BlueZScannerArgs = None  # type: ignore

APPLE_COMPANY_ID = 0x004C
# Shared proximity UUID advertised by every HomeVoice Android app install.
HOMEVOICE_UUID = "484f4d45-564f-4943-4500-000000000001"
# Restart the scan if BlueZ delivers no advertisements at all for this long.
SILENT_RESTART_SECS = 120.0


def reset_adapter() -> None:
    """Power the Bluetooth adapter off and on (needs root, as the service runs).

    On Pi Zeros the shared Wi-Fi/Bluetooth chip can stall so the adapter says
    it is scanning but delivers nothing; a power cycle brings it back.
    """
    for cmd in (["btmgmt", "power", "off"], ["btmgmt", "power", "on"]):
        try:
            subprocess.run(cmd, timeout=10, capture_output=True, check=False)
        except (OSError, subprocess.TimeoutExpired):
            # No btmgmt: fall back to bluetoothctl.
            state = cmd[-1]
            try:
                subprocess.run(["bluetoothctl", "power", state], timeout=10, capture_output=True, check=False)
            except (OSError, subprocess.TimeoutExpired):
                pass
        time.sleep(1.0)
    print("Reset the Bluetooth adapter (power off/on)", file=sys.stderr, flush=True)


def scanner_kwargs(callback) -> dict:
    kw: dict = {"detection_callback": callback}
    if BlueZScannerArgs is not None:
        kw["bluez"] = BlueZScannerArgs(
            filters={"Transport": "le", "DuplicateData": True, "RSSI": -100}
        )
    return kw


def parse_ibeacon(manufacturer_data: dict[int, bytes]) -> Optional[tuple[str, int, int]]:
    """Return (uuid, major, minor) if manufacturer_data holds an Apple iBeacon."""
    raw = manufacturer_data.get(APPLE_COMPANY_ID)
    if not raw or len(raw) < 23 or raw[0] != 0x02 or raw[1] != 0x15:
        return None
    h = raw[2:18].hex()
    uuid = f"{h[0:8]}-{h[8:12]}-{h[12:16]}-{h[16:20]}-{h[20:32]}"
    major, minor = struct.unpack(">HH", raw[18:22])
    return uuid, major, minor


def post_presence(url: str, token: str, room: str, beacon: str, rssi: float, offset: float) -> str:
    payload = json.dumps(
        {"room": room, "beacon": beacon, "rssi": round(rssi, 1), "offset": offset}
    ).encode()
    req = urllib.request.Request(
        url,
        data=payload,
        method="POST",
        headers={
            "Content-Type": "application/json",
            "Authorization": f"Bearer {token}",
        },
    )
    with urllib.request.urlopen(req, timeout=4) as resp:
        return resp.read().decode("utf-8", errors="replace")


async def discover(seconds: int) -> None:
    print(f"Scanning for iBeacons for {seconds}s...", flush=True)
    seen: dict[str, tuple[int, str, bool]] = {}
    other_apple: dict[str, tuple[int, str]] = {}

    def on_detect(device, adv) -> None:
        md = adv.manufacturer_data or {}
        parsed = parse_ibeacon(md)
        if not parsed and APPLE_COMPANY_ID in md and adv.rssi is not None:
            # Apple-format data that is not an iBeacon (iPhones, AirTags, or a malformed beacon).
            other_apple[device.address] = (adv.rssi, md[APPLE_COMPANY_ID][:6].hex())
        if parsed and adv.rssi is not None:
            uuid, major, minor = parsed
            is_hv = uuid == HOMEVOICE_UUID
            key = f"{major:04x}-{minor:04x}" if is_hv else f"{uuid} ({major}:{minor})"
            seen[key] = (adv.rssi, device.address, is_hv)

    try:
        async with BleakScanner(**scanner_kwargs(on_detect)):
            await asyncio.sleep(seconds)
    except Exception:
        async with BleakScanner(detection_callback=on_detect):
            await asyncio.sleep(seconds)

    if other_apple:
        print(f"  ({len(other_apple)} other Apple-format advertisers heard, not iBeacons)", flush=True)
    if not seen:
        print("No iBeacons heard. Open HomeVoice on your phone (on home Wi-Fi) with Room presence on.", flush=True)
        return
    for key, (rssi, addr, is_hv) in sorted(seen.items(), key=lambda kv: kv[1][0], reverse=True):
        tag = "[HomeVoice phone]" if is_hv else "[Other iBeacon]"
        print(f"  {tag} beacon={key}  RSSI={rssi} dBm  addr={addr}", flush=True)


async def run_scanner(
    room: str,
    url: str,
    token: str,
    extra_uuids: set[str],
    extra_macs: set[str],
    offset: float,
    post_interval: float,
    cycle_secs: float,
) -> None:
    endpoint = url.rstrip("/") + "/api/voice/presence"
    loop = asyncio.get_running_loop()
    last_post: dict[str, float] = {}
    smoothed: dict[str, float] = {}
    announced_beacons: set[str] = set()
    last_err_log = 0.0
    # Per-minute summary counters: beacon -> [packets heard, reports sent, best rssi]
    heard: dict[str, list] = {}
    sent_ok: dict[str, int] = {}
    failed = 0
    last_summary = time.monotonic()
    use_bluez_filters = BlueZScannerArgs is not None
    # Time of the last advertisement from any device, for the silent-radio watchdog.
    last_adv = [time.monotonic()]

    def send_report(beacon_id: str, rssi_val: float) -> None:
        nonlocal last_err_log, failed
        try:
            reply = post_presence(endpoint, token, room, beacon_id, rssi_val, offset)
            sent_ok[beacon_id] = sent_ok.get(beacon_id, 0) + 1
            if beacon_id not in announced_beacons:
                announced_beacons.add(beacon_id)
                print(
                    f"Presence report accepted: room={room!r} beacon={beacon_id!r} rssi={rssi_val:.1f} -> {reply}",
                    flush=True,
                )
        except (urllib.error.URLError, TimeoutError, OSError) as exc:
            failed += 1
            now = time.monotonic()
            if now - last_err_log >= 60.0:
                print(f"POST {endpoint} failed: {exc}", file=sys.stderr, flush=True)
                last_err_log = now

    def on_detect(device, adv) -> None:
        last_adv[0] = time.monotonic()
        if adv.rssi is None:
            return
        beacon_id: Optional[str] = None
        parsed = parse_ibeacon(adv.manufacturer_data or {})
        if parsed is not None:
            uuid, major, minor = parsed
            if uuid == HOMEVOICE_UUID:
                beacon_id = f"{major:04x}-{minor:04x}"
            elif uuid in extra_uuids:
                beacon_id = uuid[:8]
        if beacon_id is None and device.address.lower() in extra_macs:
            beacon_id = device.address.lower()
        if beacon_id is None:
            return

        now = time.monotonic()
        h = heard.setdefault(beacon_id, [0, -999])
        h[0] += 1
        h[1] = max(h[1], adv.rssi)
        prev = smoothed.get(beacon_id)
        smoothed[beacon_id] = float(adv.rssi) if prev is None else (prev * 0.5 + adv.rssi * 0.5)
        if now - last_post.get(beacon_id, 0.0) >= post_interval:
            last_post[beacon_id] = now
            val = smoothed.pop(beacon_id)
            loop.run_in_executor(None, send_report, beacon_id, val)

    print(f"homevoice-ble starting: room={room!r} (auto-detecting all HomeVoice phones) -> {endpoint}", flush=True)

    def flush_and_summarize() -> None:
        nonlocal failed, last_summary
        now = time.monotonic()
        # Send any reading that was held back by POST_INTERVAL.
        for b_id, val in list(smoothed.items()):
            if now - last_post.get(b_id, 0.0) >= post_interval:
                last_post[b_id] = now
                smoothed.pop(b_id, None)
                loop.run_in_executor(None, send_report, b_id, val)
        if now - last_summary >= 60.0:
            if heard:
                parts = [
                    f"{b} heard {n}x (best {best} dBm), {sent_ok.get(b, 0)} sent"
                    for b, (n, best) in sorted(heard.items())
                ]
                print("last minute: " + "; ".join(parts) + (f"; {failed} failed" if failed else ""), flush=True)
            else:
                print("last minute: no HomeVoice phones heard" + (f"; {failed} failed" if failed else ""), flush=True)
            heard.clear()
            sent_ok.clear()
            failed = 0
            last_summary = now

    # One long scan instead of stopping and starting every few seconds: BlueZ
    # answers a restart that comes too soon with "Operation already in
    # progress", and a start or stop can hang. Restart only if the radio goes
    # silent, and give up to systemd (Restart=always) after repeated failures.
    failures = 0
    while True:
        kw = scanner_kwargs(on_detect) if use_bluez_filters else {"detection_callback": on_detect}
        scanner = None
        silent = False
        try:
            scanner = BleakScanner(**kw)
            await asyncio.wait_for(scanner.start(), timeout=20.0)
            failures = 0
            last_adv[0] = time.monotonic()
            while True:
                await asyncio.sleep(1.0)
                flush_and_summarize()
                if time.monotonic() - last_adv[0] > SILENT_RESTART_SECS:
                    print(f"No Bluetooth advertisements for {SILENT_RESTART_SECS:.0f}s; resetting the adapter", file=sys.stderr, flush=True)
                    silent = True
                    break
        except asyncio.TimeoutError:
            failures += 1
            print(f"Starting the Bluetooth scan timed out (x{failures})", file=sys.stderr, flush=True)
        except Exception as exc:
            failures += 1
            if "InProgress" in str(exc):
                print(f"Bluetooth busy (another scan running?), retrying (x{failures})", file=sys.stderr, flush=True)
            elif use_bluez_filters:
                print(f"BlueZ filter unsupported ({exc}); using a plain scan", file=sys.stderr, flush=True)
                use_bluez_filters = False
            else:
                print(f"BLE scanner error: {exc} (x{failures})", file=sys.stderr, flush=True)
        finally:
            if scanner is not None:
                try:
                    await asyncio.wait_for(scanner.stop(), timeout=10.0)
                except Exception:
                    pass
        if silent or failures in (3, 5):
            await loop.run_in_executor(None, reset_adapter)
        if failures >= 5:
            print("Bluetooth scan failed 5 times in a row; exiting so systemd restarts the scanner", file=sys.stderr, flush=True)
            sys.exit(1)
        await asyncio.sleep(3.0)

def main() -> None:
    parser = argparse.ArgumentParser(description="HomeVoice Pi BLE room scanner")
    parser.add_argument("--discover", type=int, metavar="SECS", help="List nearby iBeacons and exit")
    args = parser.parse_args()

    if args.discover:
        asyncio.run(discover(args.discover))
        return

    room = os.environ.get("ROOM", "").strip()
    url = os.environ.get("MEATHANDLER_URL", "").strip()
    token = os.environ.get("MH_VOICE_TOKEN", "").strip()
    extra_uuids = {
        u.strip().lower()
        for u in os.environ.get("BEACON_UUID", "").split(",")
        if u.strip() and u.strip().upper() != "YOUR-UUID-HERE"
    }
    extra_macs = {m.strip().lower() for m in os.environ.get("BEACON_MAC", "").split(",") if m.strip()}
    offset = float(os.environ.get("RSSI_OFFSET", "0"))
    interval = float(os.environ.get("POST_INTERVAL", "1.0"))
    cycle_secs = float(os.environ.get("SCAN_CYCLE_SECS", "8.0"))

    if not room or not token or not url:
        print("Required env vars: ROOM, MH_VOICE_TOKEN and MEATHANDLER_URL.", file=sys.stderr)
        sys.exit(2)

    asyncio.run(run_scanner(room, url, token, extra_uuids, extra_macs, offset, interval, cycle_secs))


if __name__ == "__main__":
    main()
