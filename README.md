# Oxdeck

A native Rust workspace deck for Windows and macOS. Profiles share a single deck by default.

## Run

Use Rust 1.100 or newer with a native linker. Windows supports the GNU toolchain with MinGW-w64 or MSVC with Visual Studio C++ Build Tools. On macOS install Xcode Command Line Tools.

From the workspace root run

```sh
cargo run --locked -p oxdeck-ui
```

Drop an `.exe` on Windows or an `.app` bundle or executable on macOS. **Add app** also accepts an absolute path. Dropping the same application again creates an independent profile. Use **Edit** on each card to set a label, working directory, literal arguments (one per row) and environment overrides. Changes to running profiles apply on the next launch.

**Launch** creates an isolated job or process group. Selecting a workspace in the sidebar minimizes or hides other workspaces and requests activation for the selected workspace. **Focus** and **Minimize** need a window owned by the group. External terminal hosts, headless tools and apps that forward launches to an existing instance may have no controllable window. Oxdeck never attaches to that other instance.

**Stop** requests confirmation. Windows terminates the job, while macOS sends SIGTERM to the process group. Save work first. Closing the deck detaches without stopping applications. On restart, the deck loads profiles and does not adopt previously launched processes.

## Storage

The default JSON file lives under `%APPDATA%\oxdeck\deck.json` on Windows or `~/Library/Application Support/oxdeck/deck.json` on macOS. To print its location run

```sh
cargo run --locked -p oxdeck-cli -- config-path
```

Set `OXDECK_CONFIG` to an absolute file path to use a separate deck, for example for testing. Set it for the CLI too. Only one Oxdeck window can open a given deck at a time.

Each accepted edit is written to a temporary file in the same directory, flushed and atomically persisted. Environment overrides are stored as plain text. Use the inherited environment for secrets. If the configuration is invalid, the app reports the error and leaves the file intact.

## Architecture

| Crate | Responsibility |
| --- | --- |
| `oxdeck-core` | Models, lifecycle validation, protected names and JSON storage |
| `oxdeck-pal` | Platform traits, native process and window guards, icon decoding and all FFI |
| `oxdeck-engine` | One worker owns containers, receives bounded Tokio commands and publishes shared snapshots via watch |
| `oxdeck-ui` | Native eframe/egui deck, profile editing and process controls |
| `oxdeck-cli` | Clap companion for local status, switch, freeze and config-path |

## Resource policies

Foreground events from WinEvent or NSWorkspace restore the focused group and move other profiles to **ECO**. Windows applies below-normal priority and EcoQoS. macOS requests Darwin background scheduling and uses hide/unhide on workspace changes. Host policy determines CPU placement. A CLI running in an external terminal might not own the foreground window.

Windows **Freeze** and optional per-profile auto-freeze share the same checks. The default delay is 300 seconds. Edit a workspace to override it. Oxdeck keeps the job running while audio is active, the job is in front, measurements are unavailable, writes reach 64 KiB/s or CPU reaches 1% of a core. Job I/O counters aggregate writes and do not identify every network transfer. Leave auto-freeze off for background tasks that must continue.

**Resume** thaws without raising windows. **Focus** also requests activation. A separate Windows watchdog holds a handle before throttling and restores registered jobs if the deck exits unexpectedly. The private NT freeze operation can be unavailable on some Windows versions. There is no thread-by-thread fallback. Killing both the app and its watchdog defeats crash recovery.

Enable memory trimming in the workspace editor. Every two seconds, only frozen jobs in opted-in workspaces are eligible when system memory usage exceeds `ram_pressure_percent` (85 by default). **RECLAIMED** means Windows accepted a working-set trim, with no fixed amount of memory guaranteed. macOS does not suspend or trim applications.

## Live controls

The initial workspace is **Main**. Use **+** in the sidebar for additional groups. **Settings** assigns a digit to the current workspace. Enable **Shortcuts** at the bottom of the sidebar to register assigned Alt+1–9 (Windows) or Option+1–9 (macOS) even when the deck is minimized. Unassigned digits remain available to other applications.

Running profiles and their workspace show resident memory, CPU and process counts every two seconds. CPU uses 100% per logical core. Summed working sets can count shared pages more than once. Incomplete samples are excluded until the whole group can be measured.

With the UI open, run these in a separate terminal. Replace Main with a workspace name or UUID from status.

```sh
cargo run --locked -p oxdeck-cli -- status
cargo run --locked -p oxdeck-cli -- switch Main
cargo run --locked -p oxdeck-cli -- freeze Main
```

The companion uses a Windows named pipe or macOS Unix socket and a local key alongside the deck. Keep the key private. Status omits paths, arguments and environment variables. Freeze skips stopped and already suspended profiles. It returns a nonzero exit code on a safety refusal or unsupported platform. Switch restores the selected workspace.

## Release

Pushing a `v*` tag that matches the workspace version runs `.github/workflows/release.yml`. It publishes a Windows installer and portable zip, plus an `Oxdeck.app` archive for each macOS architecture. Builds are not signed with a paid certificate, so SmartScreen and Gatekeeper warn on first launch.

To build the Windows installer locally, install Inno Setup 6 and run

```powershell
cargo build --release --locked
& "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe" /DVersion=0.1.0 packaging\oxdeck.iss
```

## Verify

```sh
cargo fmt --all -- --check
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
```

The native tests launch copies of the test executable in temporary directories. Windows tests also create an off-screen window and decode an icon from a system executable. Run on a native desktop for window tests. A cross-target check verifies types but cannot exercise OS behavior.
