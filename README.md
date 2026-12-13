# DualSenseMini

Minimal Windows tray app for Sony DualSense (PlayStation 5) controllers,
written in Rust (egui). Designed for one or two pads (every detected pad
gets its own page): no profiles, no macros, no gyro mouse — just a live
readout of your pad plus the controls that matter day to day.

![DualSenseMini — General page](docs/screenshot.png)

## Features

- **Supported DualSense pads, USB and Bluetooth** — detected
automatically, each with its own page: sticks (raw and deadzone-shaped),
triggers, d-pad, every button, and the measured HID report rate in Hz.
Full-rate reports also carry touchpad contact, gyro/accel, and
battery % / charging state.
- **Virtual-pad forwarding cap** — limit how often input is forwarded to the virtual
  Xbox pad (fastest = no cap, up to 66 ms). The DualSense itself chooses
  its HID report rate; this only throttles forwarding.
- **Deadzone** slider (0–30%) applied to the sticks sent to the virtual pad.
- **Xbox 360 mode** (per pad) — emulates an Xbox 360 controller through
  the ViGEmBus driver: Square/Cross/Circle/Triangle → X/A/B/Y, bumpers,
  analog triggers, sticks, d-pad, Create/Options/PS → Back/Start/Guide,
  with game rumble passed back to the DualSense (scaled by the vibration
  cap) when the ViGEm client supports rumble registration; if it does
  not, the app logs a warning and input still works.
- **Battery savers** — lightbar brightness slider (scales only the
  lightbar colour, 0 = off), separate player-LED toggle, vibration cap.
- **Idle auto-disconnect** — after N idle minutes the app drops the
  Bluetooth link, which powers the DualSense down (there is no HID
  power-off report). Wake the pad with the PS button. USB pads cannot
  power off over HID — unplug USB-C. A manual **Power off** button does
  the same on demand.
- **Tray app** — with a tray icon, closing the window parks DualSenseMini
  in the system tray (click to restore); without one, close quits. Use **Quit** (sidebar button or tray menu) to
  exit; quitting powers off connected Bluetooth pads. Optional autostart
  via the HKCU Run key.

Per-pad settings (lightbar, player LEDs, Xbox preference) persist by
Bluetooth MAC or USB serial in `config.json` beside the exe; polling,
deadzone, vibration, idle and autostart are global. Logs go to `dualsense_mini.log` beside the
exe and only ever carry the **last 4 characters** of a device id — full
Bluetooth MACs are never written to log files or shown in the UI.

## Install / run

Prerequisites: Windows 10/11 and a DualSense (model CFI-ZCT1).

```
cargo build --release
copy ViGEmClient.dll target\release\        (if not already there)
target\release\dualsense-mini.exe
```

`ViGEmClient.dll` ships in this repo’s root (see Third-party notices) and
is also found in the project root during `cargo run`, the current
directory, or `System32`.

**Xbox 360 mode additionally requires the ViGEmBus driver** — install it
from the [ViGEmBus releases](https://github.com/nefarius/ViGEmBus/releases)
(the General page shows whether `ViGEmBus.sys` is present). Without HidHide, games may see
both the physical DualSense and the virtual Xbox pad; pick the Xbox pad
in-game or disable Steam PlayStation input for that game.

## Troubleshooting

- **Pad not listed** — wake it with the PS button over Bluetooth, or
  plug in USB-C.
- **Battery/motion/touchpad unavailable on Bluetooth** — the pad stayed
  in minimal BT report mode (the log line `feature 0x05 ... err=` shows
  the Win32 error). Sticks/buttons/triggers still work; USB and full BT
  reports carry the rest.
- **“ViGEmClient.dll not found”** — put the DLL next to the exe (see above).
- **Xbox mode fails with a driver error** — install/repair ViGEmBus and
  confirm the General page reports it Ready.

## Implementation notes

- HID via raw Win32 FFI (SetupAPI + hid.dll loaded dynamically, kernel32
  overlapped I/O). BT pads are enumerated via both the HID GUID and the
  Bluetooth HID service GUID `{00001124-...}`.
- Report layouts follow the Linux kernel hid-playstation driver
  (USB `0x01`, BT `0x31` full / `0x01` minimal; BT output CRC32 seed `0xA2`).
- `src\main.rs` — UI, tray, device manager · `src\hid.rs` — HID transport
  and report parsing · `src\xbox.rs` — ViGEmBus Xbox 360 sink ·
  `src\config.rs` — persisted settings.

## License

MIT — see `LICENSE`. `ViGEmClient.dll` is a third-party binary under the
BSD 3-Clause license; see `THIRD_PARTY_NOTICES.md`.

Not affiliated with Sony Interactive Entertainment. DualSense and
PlayStation are trademarks of their respective owners.
