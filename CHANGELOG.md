# Changelog

## [Unreleased]

## [2.9.4] - 2026-12-15

### Changed

- Migrated eframe/egui 0.29 to 0.38 (new logic/ui app split, egui::Panel, CornerRadius, i8-based margins). The tray-park workarounds from 2.9.2/2.9.3 are retained and re-verified on the new framework version with scripts/smoke.ps1

## [2.9.3] - 2026-12-15

### Fixed

- Re-parking after a focused raise could still spin a CPU core when a widget (e.g. a fading scrollbar) requested a repaint on the hide pass; the hide now waits for a pass with no repaint outstanding and skips building the UI on the hide pass

### Added

- `scripts/smoke.ps1`: tray-park regression check (parked/minimized CPU near zero, tray-click and second-launch show) - run it after building, before releasing

### Changed

- Release profile uses thin LTO instead of fat LTO with one codegen unit: much faster, more reliable CI builds for a slightly larger binary

## [2.9.2] - 2026-12-15

### Fixed

- Tray Show/Quit and tray-click show now work while parked in the tray (watcher threads raise the window out-of-band instead of waiting for a UI frame that a hidden window never gets); second-launch Show also takes foreground reliably, with a taskbar-button flash fallback
- Parked-in-tray / minimized app no longer pegs a CPU core: no repaint is scheduled while hidden and a watcher thread keeps one far-future repaint entry alive while parked, which previously left the event loop busy-spinning with the UI frozen (the laggy taskbar/tray menu)
- Idle auto power-off and low-battery warnings now run in the device manager thread, so they fire while parked instead of only while the window is open
- Unfocused window repaints at 4 fps instead of 60 fps when a pad page is open

## [2.9.1] - 2026-12-14

### Added

- `scripts/install.ps1`: installs the release build to `%LOCALAPPDATA%\Programs\DualSenseMini` and repairs the Start Menu/taskbar shortcuts and the autostart path after `cargo clean` or a repo move

### Fixed

- Manual, idle, and Quit Bluetooth power-off now work on pads first enumerated via the HID GUID: their path carries no MAC, so the disconnect address is recovered from the DualSense serial (the BT address) instead of silently failing

## [2.9.0] - 2026-12-13

### Added

- Demo mode ('dualsense-mini.exe --demo') with simulated live input, for trying the interface without a controller handy

## [2.8.0] - 2026-12-13

### Added

- In-app updater (General > About > Check for updates): checks GitHub Releases, downloads the new zip, verifies it against SHA256SUMS, swaps the exe in place (previous build kept as dualsense-mini.old.exe until next launch), and restarts. User-triggered only - see Privacy

### Changed

- Privacy wording: no network activity except update checks you start yourself
- General header now tells you to click a pad to view it live until one is selected

## [2.7.0] - 2026-12-13

### Added

- Light-bar card warns inline when the last output write failed
- Xbox 360 preference is kept after a failed enable, so a transient driver/DLL problem no longer turns it off permanently

### Changed

- Scan skips paths whose inspection failed within the last 10s
- Power-off suppression only applies when the Bluetooth link actually dropped; a pad that failed to power off reappears on the next scan
- Idle auto power-off only targets Bluetooth pads
- Renderer startup failures are written to the log file

## [2.6.0] - 2026-12-13

### Changed

- Manager thread now blocks on its command channel instead of polling every 30ms; idle wakeups drop to the 1s scan cadence
- Scan no longer reopens already-connected pads every second (cached device info is reused)
- Reader idle stop-poll relaxed from 100ms to 500ms (reports still wake it instantly)
- Release binary builds with fat LTO (~10% smaller)

### Removed

- Dead `find_dualsenses` wrapper and unused spacing overrides

## [2.5.0] - 2026-12-13

### Added

- Second launch brings the existing window back, even when parked in the tray
- Embedded app icon and Windows manifest (version info in Explorer/Task Manager); CI runs tests with locked builds, releases include SHA256SUMS.txt
- Quit watchdog: the app closes after 5s even if a Bluetooth call hangs during shutdown
- Power off pad asks for a second press to confirm
- Focus rings on custom controls; release assets now include SHA256SUMS.txt and notes from this changelog

### Changed

- Adaptive repaint: 250ms heartbeat when idle or parked in the tray instead of 60fps forever
- Xbox update failures and output-write transitions now appear in the activity log
- Scan resilience: transient enumeration misses no longer tear down a live pad, failed opens back off for 5s
- Same-pad collections are deduplicated by MAC/serial tokens as well as device id

### Fixed

- Reset to defaults now keeps per-pad settings as labelled
- A corrupt config.json is preserved as config.json.bak instead of being overwritten by defaults
- An unvalidated poll_ms in config.json can no longer freeze Xbox forwarding while the UI shows No cap
- Log file rotates past ~1 MiB and falls back to the temp folder if the exe folder is unwritable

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

- Initial release: live DualSense readout over USB/Bluetooth, per-pad lightbar/LED/Xbox 360 settings, idle Bluetooth power-off, tray parking, autostart, optional Xbox 360 emulation via ViGEmBus
