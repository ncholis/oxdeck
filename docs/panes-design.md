# Panes: stage 1

Applications appear inside Oxdeck panes that split like tmux, with an explorer on the left and one tab per workspace.

## Why docked windows

Tested on 2026-12-17 with Chrome, VS Code and Character Map.

| Approach | Result |
| --- | --- |
| Reparent with `SetParent` | Typing into Chrome was lost. Killing the host closed Chrome and VS Code. Rejected. |
| Position unowned top-level windows over panes | Typing works and apps survive a crash, but each app floats separately in Alt+Tab. Rejected. |
| Position windows owned by Oxdeck over panes | As above, and only Oxdeck appears in Alt+Tab and the taskbar. Chosen. |
| Build our own browser and editor | Too large, and users want their own apps. Rejected. |

## Rules

- A divider stops at the minimum size of the apps on each side.
- A split without enough room adds the app as a tab instead.
- When the window is too small, the least recently used pane folds into its neighbour as tabs. The active pane never folds. Folding is computed for display and never saved, so panes return when there is room.
- If one app is still larger than its pane, that pane takes the whole area.
- A window that refuses to be positioned stays outside and is marked as such.
- Minimum sizes come from the app. The fallback is 400 x 250 pixels.
- Visible apps are never throttled or frozen. Folded and hidden apps may be.
- Oxdeck menus and dialogs cannot draw over another app's window, so Oxdeck rises above docked windows while one is open.
- Hidden windows are parked off screen under a separate owner, so a frozen app cannot block Oxdeck. The watchdog brings them back if Oxdeck dies.
- If an app hands its launch to an instance that is already running, Oxdeck docks the new window only. It can close that window but never freeze or kill the shared process.

## Terminals

- A terminal is a normal profile with `terminal` set, so jobs, telemetry, freezing and saved layouts apply.
- `alacritty_terminal` provides the pseudo console and screen. Oxdeck draws it and encodes input.
- The shell joins its job right after creation instead of starting suspended, because the library starts it.
- The pseudo console belongs to Oxdeck, so terminals cannot outlive it. tmux-style sessions that survive would need a separate server process.

## Later stages

1. macOS positioning through Accessibility. Until then macOS shows app controls in the pane.
