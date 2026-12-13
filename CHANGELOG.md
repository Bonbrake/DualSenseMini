# Changelog

## [2.4.0] - 2026-12-13

### Added

- Report an issue dialog: pre-filled GitHub issue with auto-attached diagnostics (version, Windows build, connections, recent log) plus a copy-diagnostics button. Nothing is sent until you submit on GitHub; your settings file and full device ids are never included
- Support for up to four controllers (extras are picked up when a slot frees)

## [2.3.0] - 2026-12-13

### Added

- Reset global settings to defaults (two-click confirm)
- Low-battery warning in the activity log (once per pad)
- About card with version and project/release/issue links; Clear button for the activity log
- In-app first-run guidance: numbered steps when no pad is connected, ViGEmBus download link when the driver is missing

### Changed

- Clearer labels (Virtual pad rate cap, Forwarding)

### Fixed

- Battery, motion and touchpad now work over Bluetooth (full-report mode enables correctly)

## [2.1.0] - 2026-12-13

### Added

- Initial release: live DualSense readout over USB/Bluetooth, per-pad lightbar/LED/Xbox settings, idle Bluetooth power-off, tray parking, autostart, optional Xbox 360 emulation via ViGEmBus
