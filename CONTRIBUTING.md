# Contributing

Thanks for taking a look. DualSenseMini is deliberately small - focused
changes that match the existing style are the easiest to merge.

## Building

Requires a stable Rust toolchain on Windows:

```
cargo build --release
```

The release exe lands in `target\release\`. `ViGEmClient.dll` in the repo
root is picked up automatically during `cargo run`.

## Guidelines

- Keep the diff focused: one change per pull request, no drive-by
  reformatting.
- Match the surrounding code's naming, error handling and comment density.
  Comments should explain why, not narrate what.
- No stubs, placeholders or dead flags.
- `cargo build --release` must pass without warnings.
- Never commit personal data: `config.json`, `*.log` files and anything
  from `target\` are gitignored for a reason. Logs only ever show the
  last 4 characters of a device id - keep it that way.
- Test with a real DualSense over USB and Bluetooth if you touch HID code.

## Reporting bugs

Use the bug report template on the Issues tab. Please don't attach
`config.json` (it contains your controller's full Bluetooth MAC/serial).
