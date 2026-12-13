# Changelog

All notable changes to DualSenseMini are documented here.
Format follows [Keep a Changelog](https://keepachangelog.com/), versions
follow [Semantic Versioning](https://semver.org/).

## [2.3.0] - 2026-12-13

### Added

- Reset global settings to defaults (two-click confirm) on the General page; per-pad settings and autostart are kept
- One-time low-battery warning in the activity log when a pad reaches the lowest battery step while discharging
- About card on the General page: version, project/release/issue links, and where settings/logs live
- Clear button for the activity log
- Documented, in-app guidance when no pad is connected (numbered first steps) and when the ViGEmBus driver is missing (with download link)
- CI workflow building the release binary on GitHub, and a tag-triggered release workflow that packages and publishes releases
- Bug report template, CONTRIBUTING guide, `.editorconfig`, Dependabot

### Changed

- Clearer labels: "Virtual pad rate cap" and "Forwarding" in the sidebar
- Window title now shows the app version
- Professional README: quick start, settings explained, Xbox mapping, privacy section, troubleshooting FAQ

### Fixed

- Bluetooth full-report upgrade (`feature 0x05`): `HidD_GetFeature` was called without its buffer-length argument, so battery/motion/touchpad never enabled over Bluetooth. They now work (verified live)
- Reader overlapped-I/O teardown and synchronous-completion byte counts
- Close-to-tray lifecycle (including the no-tray fallback and hidden-start case)
- Config load/save failures now surface in the log file instead of vanishing under the GUI subsystem

## [2.1.0] - 2026-12-13

### Added

- Initial public release: live DualSense readout over USB/Bluetooth, per-pad lightbar/player-LED controls, deadzone/vibration/forwarding settings, idle Bluetooth power-off, tray parking, autostart, optional Xbox 360 emulation via ViGEmBus
- Privacy by design: logs/UI only show the last 4 characters of a device id; `config.json` and logs are gitignored
