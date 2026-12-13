# DualSenseMini

![CI](https://github.com/Bonbrake/DualSenseMini/actions/workflows/ci.yml/badge.svg)
![Release](https://img.shields.io/github/v/release/Bonbrake/DualSenseMini)
![License](https://img.shields.io/github/license/Bonbrake/DualSenseMini)
![Windows](https://img.shields.io/badge/Windows-10%20%2F%2011-0078D6)

A small Windows tray app for Sony DualSense (PlayStation 5) controllers,
written in Rust. It shows a live readout of your pad (sticks, triggers,
buttons, touchpad, gyro/accel, battery), gives you the controls that
matter (lightbar, player LEDs, deadzone, vibration cap, forwarding
rate), can power the pad off over Bluetooth when idle, and can emulate
an Xbox 360 controller for games that prefer one.

No profiles, no macros, no gyro mouse - and no network calls: everything
stays on your PC.

![DualSenseMini - General page](docs/screenshot.png)

## Contents

- [Quick start](#quick-start)
- [Features](#features)
- [Settings, in plain English](#settings-in-plain-english)
- [Xbox 360 mode](#xbox-360-mode)
- [Privacy](#privacy)
- [Troubleshooting](#troubleshooting)
- [Building from source](#building-from-source)
- [Project layout](#project-layout)
- [License](#license)

## Quick start

1. Download the latest release zip from
   [Releases](https://github.com/Bonbrake/DualSenseMini/releases/latest).
2. Unzip it somewhere permanent (for example `C:\Tools\DualSenseMini`).
   Keep `dualsense-mini.exe` and `ViGEmClient.dll` in the same folder.
3. Run `dualsense-mini.exe`.
4. Pair your DualSense in Windows Bluetooth settings (or plug in USB-C)
   and press the PS button. The pad appears in the sidebar - click it
   for its live readout and per-pad settings.

> Windows SmartScreen may warn that the exe is unsigned (releases are
> not code-signed). Choose **More info -> Run anyway**, or build from
> source below. Xbox 360 mode additionally needs the free
> [ViGEmBus driver](https://github.com/nefarius/ViGEmBus/releases) - the
> app tells you on the General page if it is missing.

## Features

| | |
|---|---|
| **Live readout per pad** | Sticks (raw and deadzone-shaped), triggers, d-pad, every button, touchpad contact, gyro/accel, battery % / charging, measured report rate (Hz) |
| **Xbox 360 mode** | Per-pad toggle. Emulates an Xbox 360 pad via ViGEmBus, with game rumble passed back to the DualSense when the ViGEm client supports it |
| **Pad controls** | Lightbar RGB + presets, brightness, player-LED toggle, vibration cap, test vibration |
| **Battery savers** | Idle auto power-off over Bluetooth (wake with PS), manual Power off button (Bluetooth only) |
| **Tray app** | Closing the window parks to the tray; Quit button/tray menu exits. Optional start-with-Windows |
| **Privacy** | No network activity. Logs/UI only ever show the last 4 characters of a device id |

Full USB and full Bluetooth reports carry motion/touch/battery data.
If a Bluetooth pad stays in minimal report mode, sticks/buttons/
triggers still work and the log shows the Win32 error (`feature 0x05`).

## Settings, in plain English

Global settings apply to every pad; lightbar, player LEDs and the Xbox
toggle are remembered per pad.

| Setting | What it does |
|---|---|
| Virtual pad rate cap | Limits how often input is forwarded to the virtual Xbox pad (250 Hz down to 15 Hz, or no cap). It does not change the DualSense's own HID report rate - the measured Hz is shown on the pad page |
| Stick deadzone | Ignores stick drift up to the set % before it reaches the virtual pad. The raw values stay visible on the pad page |
| Vibration cap | Caps game rumble (and the test vibration) sent to the real pad |
| Lightbar brightness / RGB | Scales/colours the lightbar. Brightness only affects the lightbar, not the player LEDs |
| Player LED toggle | Turns the four player LEDs on/off (sent independently of the lightbar) |
| Auto power-off after idle | Drops the Bluetooth link after N idle minutes, which powers the pad down. Press PS to wake |
| Start with Windows | Optional autostart (HKCU Run key, starts hidden in the tray) |

## Xbox 360 mode

DualSense input is mapped as follows:
Square/Cross/Circle/Triangle -> X/A/B/Y, L1/R1 -> LB/RB, analog L2/R2 ->
analog triggers, Create/Options/PS -> Back/Start/Guide, L3/R3 and the
d-pad carry over, sticks are deadzone-shaped (Y inverted for Xbox).

Requirements: the ViGEmBus driver plus the bundled `ViGEmClient.dll`
next to the exe. Without HidHide, games may list both the physical
DualSense and the virtual Xbox pad - pick the Xbox one in-game, or
disable Steam PlayStation input for that game.

## Privacy

- The app makes no network connections of its own (links in the About
  section open your browser only when clicked).
- Settings live in `config.json` beside the exe. Per-pad entries are
  keyed by Bluetooth MAC (or USB serial), so treat that file as private
  - it is gitignored here and must never be attached to bug reports.
- `dualsense_mini.log` beside the exe (and the Activity panel) only ever
  contain the **last 4 characters** of a device id.

## Troubleshooting

- **Pad not listed** - pair it in Windows Bluetooth settings or plug in
  USB-C, then press the PS button. It should appear within a second.
- **Battery/motion/touchpad unavailable over Bluetooth** - the pad is in
  minimal BT report mode. Check the log line `feature 0x05 ... err=`;
  USB-C always gives full data.
- **"ViGEmClient.dll not found"** - keep the DLL next to the exe (it is
  in the release zip), or in the project root when running from source.
- **Xbox mode fails / ViGEmBus shows Missing** - install or repair the
  [ViGEmBus driver](https://github.com/nefarius/ViGEmBus/releases).
  "Ready" only means the driver file is present; if connection still
  fails, reinstall it.
- **The app vanished when I closed the window** - it parked in the
  system tray. Click the tray icon to restore it, or use Quit in the
  sidebar/tray menu to exit (quitting powers off Bluetooth pads).
- **SmartScreen / antivirus warnings** - release binaries are unsigned.
  Verify the download hash on the release page, or build from source.
- **Game sees two controllers** - normal without HidHide. Select the
  Xbox 360 pad in-game, or disable Steam PlayStation input per game.

## Building from source

Requires a stable Rust toolchain on Windows:

```
cargo build --release
copy ViGEmClient.dll target\release\
target\release\dualsense-mini.exe
```

During `cargo run` the DLL in the repo root is found automatically.
See [CONTRIBUTING.md](CONTRIBUTING.md) before sending changes.

## Project layout

| File | Role |
|---|---|
| `src/main.rs` | egui UI, tray, device manager |
| `src/hid.rs` | Win32 HID transport (SetupAPI + hid.dll), report parsing, Bluetooth power-off |
| `src/xbox.rs` | ViGEmBus Xbox 360 virtual pad (runtime-loaded `ViGEmClient.dll`) |
| `src/config.rs` | Persisted settings (`config.json` beside the exe) |

Report layouts follow the Linux kernel `hid-playstation` driver (USB
`0x01`, BT `0x31` full / `0x01` minimal, BT output CRC32 seed `0xA2`). Release history is in
[CHANGELOG.md](CHANGELOG.md).

## License

MIT - see [LICENSE](LICENSE). `ViGEmClient.dll` is a third-party binary
distributed under the BSD 3-Clause license; see
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

Not affiliated with Sony Interactive Entertainment. DualSense and
PlayStation are trademarks of their respective owners.
