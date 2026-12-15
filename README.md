# DualSenseMini

Windows tray app for Sony DualSense owners: live input/battery readout, per-pad controls, optional Xbox 360 mode.
No profiles, no macros, no accounts.

[![Release](https://img.shields.io/github/v/release/Bonbrake/DualSenseMini)](https://github.com/Bonbrake/DualSenseMini/releases/latest)
![CI](https://github.com/Bonbrake/DualSenseMini/actions/workflows/ci.yml/badge.svg)

[Download and connect](#download-and-connect) - [Day to day](#day-to-day) - [Settings](#settings) - [Xbox 360 mode](#xbox-360-mode) - [Troubleshooting](#troubleshooting) - [Build from source](#building-from-source)

<p align="center">
  <img src="docs/screenshot-general.png" alt="DualSenseMini General page: ViGEmBus status, virtual pad rate cap, deadzone, vibration cap and idle power-off settings" width="880">
</p>
<p align="center"><em>General settings — ViGEmBus status, virtual-pad rate cap, deadzone, idle power-off and autostart.</em></p>

<p align="center">
  <img src="docs/screenshot-about.png" alt="DualSenseMini Activity log and About section with version and update check" width="880">
</p>
<p align="center"><em>Activity log and About — everything stays on your PC; updates are checked only when you ask.</em></p>

## Download and connect

1. Download the zip from [Releases](https://github.com/Bonbrake/DualSenseMini/releases/latest) and unzip it somewhere permanent.
2. Keep `dualsense-mini.exe` and `ViGEmClient.dll` together in that folder.
3. Run the exe. Pair your DualSense in Windows Bluetooth settings (hold PS + Create) or plug in USB-C, then press PS.
4. Click your pad in the sidebar - its live readout appears there (sticks, buttons, battery, and more).

> Unsigned build: if SmartScreen blocks it, choose **More info -> Run anyway**.

Needs Windows 10/11 (64-bit) and a standard DualSense (DualSense Edge is not recognized). Portable - about 12 MB, no installer. No pad handy? Run `dualsense-mini.exe --demo` to preview the interface with simulated input.

## Day to day

- **Close window = tray.** The app keeps running in the system tray (bottom-right, behind ^). Click the tray icon to bring the window back - or just double-click the exe again.
- **Quit** (sidebar button, or right-click the tray icon -> Quit) exits - and powers off your Bluetooth pads.
- **Settings stick per pad** for lightbar and Xbox mode; global ones (rate cap, deadzone, vibration, idle timer) apply to all pads.

## Settings

| Setting | What it does |
|---|---|
| **Live readout** | Sticks, triggers, buttons, touchpad, gyro/accel, battery/charging in ~10% steps, measured report rate |
| **Virtual pad rate cap** | Limits forwarding to the virtual pad only; does not change the pad's own report rate |
| **Deadzone + vibration cap** | Virtual-pad stick deadzone; rumble cap with test button |
| **Lightbar + player LEDs** | Color/brightness and LED toggle, sent independently |
| **Xbox 360 mode** | Optional ViGEmBus emulation; rumble forwarded where supported |
| **Idle power-off** | Drops the Bluetooth link after N idle minutes (wake with PS); manual button is Bluetooth-only. Off by default - set it under General |
| **Tray + autostart** | Closing parks to tray; Quit exits (and powers off Bluetooth pads) |

## Xbox 360 mode

Mapping: Square/Cross/Circle/Triangle -> X/A/B/Y, bumpers, analog triggers, sticks, d-pad, Create/Options/PS -> Back/Start/Guide. Touchpad, mic, adaptive triggers and HD haptics are not forwarded.

Needs the free [ViGEmBus driver](https://github.com/nefarius/ViGEmBus/releases) and the bundled `ViGEmClient.dll` next to the exe. Without HidHide a game may list both pads - pick the Xbox 360 pad in-game, or disable Steam PlayStation input for that game.

## Privacy

- No network calls except optional update checks you start yourself (GitHub only, checksum-verified before installing); links open your browser only when clicked.
- `config.json` beside the exe is keyed by your pad's full Bluetooth MAC/serial - treat it as private and never attach it to bug reports.
- Logs and the Activity panel only ever show the last 4 characters of a device id.

## Troubleshooting

- **Battery/motion/touchpad unavailable over Bluetooth** - the pad only sends minimal Bluetooth reports; check the log line `feature 0x05 ... err=`. USB-C gives full data. If it persists, update the pad firmware with Sony's Firmware Updater.
- **ViGEmBus shows Missing, or Xbox 360 mode fails** - install or repair [the driver](https://github.com/nefarius/ViGEmBus/releases). "Ready" only means the driver file is present; reinstall if connection still fails.
- **`ViGEmClient.dll` not found** - keep the DLL next to the exe (included in the release zip).
- **App vanished when I closed the window** - it parked in the tray. Click the tray icon to restore; Quit (sidebar/tray menu) exits.
- **Taskbar shortcut does nothing (or its icon went blank)** - the pin pointed at a build output such as `target\debug\dualsense-mini.exe`, deleted by `cargo clean` or a folder move. Run `scripts\install.ps1` from a clone to reinstall to a permanent folder and repair the pin, or re-pin the installed exe under `%LOCALAPPDATA%\Programs\DualSenseMini`.
- **Double-clicking did nothing** - DualSenseMini is already running (single instance); double-clicking again brings its window back. If you cannot find it, check the tray (bottom-right, behind ^).
- **Game lists two pads / wrong pad works** - pick one path: Xbox 360 mode ON + Steam PlayStation Input OFF for that game, or Xbox mode OFF + let Steam handle the pad. HidHide (optional) can hide the physical pad - whitelist dualsense-mini.exe or this app loses its readout.
- **Pad never appears / fifth pad missing** - Pair in Windows Bluetooth settings or plug in USB-C, then press PS; only four pads are shown - a fifth appears when a connected pad disconnects.
- **Uninstall / move / update** - Quit, turn off Start with Windows (General > Automation) first, then delete or replace the whole folder (exe + ViGEmClient.dll + config.json/dualsense_mini.log beside it); the ViGEmBus driver is separate. Keep the old folder's config.json to keep your settings when updating. To update, use Check for updates in the app (About), or replace the exe manually.

## Building from source

```
cargo build --release
copy ViGEmClient.dll target\release\
target\release\dualsense-mini.exe
```

`cargo run` finds the DLL in the repo root automatically. See [CONTRIBUTING](CONTRIBUTING.md).

To install a release build for day-to-day use, run `scripts\install.ps1` (add `-SkipBuild` to reuse the build in `target\release`). It copies the exe and `ViGEmClient.dll` to `%LOCALAPPDATA%\Programs\DualSenseMini`, creates a Start Menu shortcut, and repairs a taskbar pin or autostart entry that pointed at a deleted build output - re-run it after `cargo clean` or moving the repo. Quit a running copy first (tray icon -> Quit).

## License

MIT - see [LICENSE](LICENSE). `ViGEmClient.dll` is third-party BSD-3-Clause - see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). Release history: [CHANGELOG.md](CHANGELOG.md).
Not affiliated with Sony Interactive Entertainment; DualSense/PlayStation are their owners' trademarks.
