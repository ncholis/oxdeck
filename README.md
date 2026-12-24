![Project banner](assets/banner.svg)

[![CI](https://img.shields.io/github/actions/workflow/status/oxcorp-id/oxdeck/ci.yml?branch=main&style=flat&label=CI)](https://github.com/oxcorp-id/oxdeck/actions/workflows/ci.yml) [![MIT license](https://img.shields.io/badge/license-MIT-E3A008?style=flat)](LICENSE)

# oxdeck

A native Rust workspace deck for Windows and macOS. Profiles share a single deck by default.

## Run

Use Rust 1.100 or newer with a native linker. Windows supports the GNU toolchain with MinGW-w64 or MSVC with Visual Studio C++ Build Tools. On macOS install Xcode Command Line Tools.

From the workspace root run

```sh
cargo run --locked -p oxdeck-ui
```

Click **+** in the explorer to add an application by absolute path, or drop an `.exe` on Windows or an `.app` bundle or executable on macOS. It opens in the active pane. Adding the same application again creates an independent profile. Right-click it in the explorer to edit its label, working directory, literal arguments (one per row) and environment overrides. Changes to running profiles apply on the next launch.

## Panes

Each tab across the top is a workspace with its own pane layout, saved automatically. Right-click a tab for its settings. In a pane header, split right or below, maximize, or hide the pane. Drag the space between panes to resize them. Drag an app from the explorer or a pane header onto another pane: the edges split it and the middle adds a tab.

On Windows, application windows appear inside panes. They stay separate processes that keep running if Oxdeck closes or crashes, and only Oxdeck appears in Alt+Tab. Panes respect each app's minimum size. When the window is too small, the least recently used pane folds into its neighbour as a tab and returns when there is room. Apps running as administrator cannot be docked. On macOS, panes currently hold app controls instead of windows.

If an app passes the launch to an instance that is already running, as browsers do, Oxdeck docks the new window only. It cannot freeze or measure that app. If the running instance opens no new window, close it first or give the profile its own data directory, for example `--user-data-dir` for Chrome and VS Code.

## Terminals

Click **>_** in the explorer, or press `Ctrl+B` then `%`, to open a shell inside a pane. It uses PowerShell 7 if installed, else Windows PowerShell, or your login shell on macOS. Console programs you add run in a built-in terminal too. Change this per profile with **Run in a built-in terminal**.

Press `Ctrl+B`, release it, then press a key:

| Key | Action |
| --- | --- |
| `%` `"` | New terminal to the right or below |
| `c` | New terminal tab |
| Arrows, `o` | Move between panes |
| `Ctrl`+arrows | Resize the pane |
| `n` `p` | Next or previous tab |
| `z` `x` | Maximize or close the pane |
| `1`-`9` | Switch workspace |
| `Ctrl+B` | Send `Ctrl+B` to the terminal |
| `?` | Show these keys |

While another app's pane has the keyboard, use `Ctrl+Alt+B` as the prefix (`Ctrl+Option+B` on macOS). This needs **Shortcuts** to be on. `Ctrl+B` itself stays free for apps such as VS Code.

Drag to select, `Ctrl+C` or right-click to copy, `Ctrl+V` or right-click to paste. Without a selection `Ctrl+C` interrupts. Hold Shift to select in programs that use the mouse. Programs cannot read or write the clipboard themselves. Chinese, Japanese and Korean characters are not displayed yet.

Terminals end when Oxdeck closes, unlike other apps, so it asks first. `exit` closes the pane and removes a terminal you did not customize. Hidden terminals run at reduced priority like other hidden apps.

See [docs/panes-design.md](docs/panes-design.md) for the reasoning.

## Stopping

**Stop** requests confirmation. Windows terminates the job, while macOS sends SIGTERM to the process group. Save work first. Closing the deck detaches without stopping applications, except built-in terminals. On restart, the deck loads profiles and does not adopt previously launched processes.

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

Apps visible in a pane run normally. Foreground events from WinEvent or NSWorkspace move hidden profiles to **ECO**. Windows applies below-normal priority and EcoQoS. macOS requests Darwin background scheduling and uses hide/unhide on workspace changes. Host policy determines CPU placement. A CLI running in an external terminal might not own the foreground window.

Windows **Freeze** and optional per-profile auto-freeze share the same checks. The default delay is 300 seconds. Edit a workspace to override it. Visible panes never freeze. Oxdeck keeps the job running while audio is active, the job is in front, measurements are unavailable, writes reach 64 KiB/s or CPU reaches 1% of a core. Job I/O counters aggregate writes and do not identify every network transfer. Leave auto-freeze off for background tasks that must continue.

**Resume** thaws without showing the app. Opening its pane also thaws it. A separate Windows watchdog holds a handle before throttling and restores registered jobs if the deck exits unexpectedly. The private NT freeze operation can be unavailable on some Windows versions. There is no thread-by-thread fallback. Killing both the app and its watchdog defeats crash recovery.

Enable memory trimming in the workspace editor. Every two seconds, only frozen jobs in opted-in workspaces are eligible when system memory usage exceeds `ram_pressure_percent` (85 by default). **RECLAIMED** means Windows accepted a working-set trim, with no fixed amount of memory guaranteed. macOS does not suspend or trim applications.

## Live controls

The initial workspace is **Main**. Use **+** beside the workspace tabs for additional groups. Workspace settings assign a digit to the current workspace. Enable **Shortcuts** at the bottom of the explorer to register assigned Alt+1–9 (Windows) or Option+1–9 (macOS) even when the deck is minimized. Unassigned digits remain available to other applications.

Running profiles and their workspace show private memory, CPU and process counts every two seconds. CPU uses 100% per logical core. Memory counts private pages only, like Task Manager, so it excludes pages that processes share. Incomplete samples are excluded until the whole group can be measured.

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

## Community

[Contribute](CONTRIBUTING.md) · [Code of conduct](CODE_OF_CONDUCT.md) · [Security](SECURITY.md) · [Changes](CHANGELOG.md)

[Support](SUPPORT.md) · [Ko-fi](https://ko-fi.com/ncholis) · [Saweria](https://saweria.co/ncholis)

## Trademarks and forks

[Branding and independent builds](TRADEMARK.md)

[MIT license](LICENSE)
