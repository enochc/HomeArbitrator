#!/usr/bin/env python3
"""Lightweight BLE iBeacon room scanner for Raspberry Pi (Zero W / Zero 2 W / MeatHandler Pi).

Listens for your phone's Home Assistant Companion App BLE Transmitter (iBeacon
UUID) — or an optional fixed MAC address — and POSTs smoothed RSSI reports to
MeatHandler (/api/voice/presence). Uses BlueZ DuplicateData + short scan cycles
so BlueZ keeps reporting even when the phone sits motionless on a desk.
"""

import argparse
import asyncio
import json
import os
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


def scanner_kwargs(callback) -> dict:
    kw: dict = {"detection_callback": callback}
    if BlueZScannerArgs is not None:
        # Setting RSSI + DuplicateData tells BlueZ not to swallow repeated
        # advertisements from a stationary iBeacon.
        kw["bluez"] = BlueZScannerArgs(
            filters={"Transport": "le", "DuplicateData": True, "RSSI": -100}
        )
    return kw


def parse_ibeacon_uuid(manufacturer_data: dict[int, bytes]) -> Optional[str]:
    """Return canonical lowercase UUID if manufacturer_data holds an Apple iBeacon."""
    raw = manufacturer_data.get(APPLE_COMPANY_ID)
    if not raw or len(raw) < 23 or raw[0] != 0x02 or raw[1] != 0x15:
        return None
    h = raw[2:18].hex()
    return f"{h[0:8]}-{h[8:12]}-{h[12:16]}-{h[16:20]}-{h[20:32]}"


def post_presence(url: str, token: str, room: str, rssi: float, offset: float) -> str:
    payload = json.dumps({"room": room, "rssi": round(rssi, 1), "offset": offset}).encode()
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
    seen: dict[str, tuple[int, str]] = {}

    def on_detect(device, adv) -> None:
        uuid = parse_ibeacon_uuid(adv.manufacturer_data or {})
        if uuid and adv.rssi is not None:
            seen[uuid] = (adv.rssi, device.address)

    try:
        async with BleakScanner(**scanner_kwargs(on_detect)):
            await asyncio.sleep(seconds)
    except Exception:
        async with BleakScanner(detection_callback=on_detect):
            await asyncio.sleep(seconds)

    if not seen:
        print("No iBeacons heard. Check Home Assistant app -> BLE Transmitter is On.", flush=True)
        return
    for uuid, (rssi, addr) in sorted(seen.items(), key=lambda kv: kv[1][0], reverse=True):
        print(f"  UUID={uuid}  RSSI={rssi} dBm  addr={addr}", flush=True)


async def run_scanner(
    room: str,
    url: str,
    token: str,
    target_uuids: set[str],
    target_macs: set[str],
    offset: float,
    post_interval: float,
    cycle_secs: float,
) -> None:
    endpoint = url.rstrip("/") + "/api/voice/presence"
    loop = asyncio.get_running_loop()
    last_post = 0.0
    smoothed: Optional[float] = None
    logged_first_ok = False
    last_err_log = 0.0
    use_bluez_filters = BlueZScannerArgs is not None

    def send_report(rssi_val: float) -> None:
        nonlocal logged_first_ok, last_err_log
        try:
            reply = post_presence(endpoint, token, room, rssi_val, offset)
            if not logged_first_ok:
                print(f"First presence report accepted: room={room!r} rssi={rssi_val:.1f} -> {reply}", flush=True)
                logged_first_ok = True
        except (urllib.error.URLError, TimeoutError, OSError) as exc:
            now = time.monotonic()
            if now - last_err_log >= 60.0:
                print(f"POST {endpoint} failed: {exc}", file=sys.stderr, flush=True)
                last_err_log = now

    def on_detect(device, adv) -> None:
        nonlocal last_post, smoothed
        uuid = parse_ibeacon_uuid(adv.manufacturer_data or {})
        matched = (uuid in target_uuids) or (device.address.lower() in target_macs)
        if not matched or adv.rssi is None:
            return
        now = time.monotonic()
        smoothed = float(adv.rssi) if smoothed is None else (smoothed * 0.5 + adv.rssi * 0.5)
        if now - last_post >= post_interval:
            last_post = now
            val = smoothed
            smoothed = None
            loop.run_in_executor(None, send_report, val)

    print(
        f"homevoice-ble starting: room={room!r} uuids={sorted(target_uuids)} macs={sorted(target_macs)} -> {endpoint}",
        flush=True,
    )

    while True:
        try:
            kw = scanner_kwargs(on_detect) if use_bluez_filters else {"detection_callback": on_detect}
            # Cycling discovery every cycle_secs guarantees fresh advertisements even on
            # BlueZ builds that ignore DuplicateData when the phone doesn't move, and
            # automatically recovers if BlueZ ever stalls.
            async with BleakScanner(**kw):
                await asyncio.sleep(cycle_secs)
            if smoothed is not None and (time.monotonic() - last_post) >= post_interval:
                last_post = time.monotonic()
                val = smoothed
                smoothed = None
                loop.run_in_executor(None, send_report, val)
        except Exception as exc:
            if use_bluez_filters:
                print(f"BlueZ filter unsupported ({exc}); falling back to standard scan cycles", file=sys.stderr, flush=True)
                use_bluez_filters = False
            else:
                print(f"BLE scanner error: {exc}; retrying in 5s", file=sys.stderr, flush=True)
                await asyncio.sleep(5.0)


def main() -> None:
    parser = argparse.ArgumentParser(description="HomeVoice Pi BLE room scanner")
    parser.add_argument("--discover", type=int, metavar="SECS", help="List nearby iBeacon UUIDs and exit")
    args = parser.parse_args()

    if args.discover:
        asyncio.run(discover(args.discover))
        return

    room = os.environ.get("ROOM", "").strip()
    url = os.environ.get("MEATHANDLER_URL", "http://10.43.1.57:8080").strip()
    token = os.environ.get("MH_VOICE_TOKEN", "").strip()
    uuids = {u.strip().lower() for u in os.environ.get("BEACON_UUID", "").split(",") if u.strip()}
    macs = {m.strip().lower() for m in os.environ.get("BEACON_MAC", "").split(",") if m.strip()}
    offset = float(os.environ.get("RSSI_OFFSET", "0"))
    interval = float(os.environ.get("POST_INTERVAL", "1.0"))
    cycle_secs = float(os.environ.get("SCAN_CYCLE_SECS", "8.0"))

    if not room or not token or (not uuids and not macs):
        print(
            "Required env vars: ROOM, MH_VOICE_TOKEN, and BEACON_UUID (or BEACON_MAC).",
            file=sys.stderr,
        )
        sys.exit(2)

    asyncio.run(run_scanner(room, url, token, uuids, macs, offset, interval, cycle_secs))


if __name__ == "__main__":
    main()
