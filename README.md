# PPTClock

A lightweight desktop presentation timer with a floating clock, adjustable opacity, and countdown controls.

## Downloads

Download the executable for your platform from [GitHub Releases](../../releases). The Windows version includes a system tray; the macOS version provides the main window.

## Build locally

Install Rust 1.100.0 and the native build tools for your platform, then run:

```sh
cargo build --release
```

Settings are saved in the current user's application configuration directory.

## Releases

Push a tag such as `v0.1.0` to run GitHub Actions. Tests run on Windows and macOS first; if they pass, the workflow builds both platform executables and attaches them to a GitHub Release.
