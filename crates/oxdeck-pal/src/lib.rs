//! Native process ownership. Only newly launched apps can become containers.
#![deny(missing_docs)]
pub mod terminal;
#[cfg(target_os = "windows")]
mod win;
#[cfg(target_os = "windows")]
pub use win::{Dock, FocusHook, Supervisor, WinJobContainer as NativeContainer, run_watchdog};
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::{Dock, FocusHook, MacGroup as NativeContainer, Supervisor};

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
compile_error!("Oxdeck currently supports Windows and macOS");

use oxdeck_core::{AppCard, TelemetrySnapshot, ValidationError, check_executable};
use std::{
    io,
    path::{Path, PathBuf},
    process::Command,
};
use thiserror::Error;

/// Platform errors suitable for display by the engine.
#[derive(Debug, Error)]
pub enum PalError {
    /// A launch profile violated the safety policy.
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    /// A file or process operation failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// A native Windows API call failed.
    #[cfg(windows)]
    #[error(transparent)]
    Windows(#[from] windows::core::Error),
    /// Not an application on this platform.
    #[error("Not a supported executable or application: {0}")]
    Unsupported(PathBuf),
    /// No controllable visible window in this container.
    #[error("No controllable window. The app may be starting or running without a window.")]
    NoWindow,
    /// The OS declined an activation request.
    #[error("The operating system denied the window request")]
    WindowDenied,
    /// No usable application icon.
    #[error("Could not read the application icon")]
    Icon,
    /// A protective check or recovery mechanism prevented an operation.
    #[error("{0}")]
    Policy(&'static str),
}

/// Native operations return typed failures.
pub type Result<T> = std::result::Result<T, PalError>;

/// Opaque native window identity. Never dereferenced, and checked by the OS on each use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowId(pub(crate) isize);

/// An application window that can be placed over a pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppWindow {
    /// Native identity.
    pub id: WindowId,
    /// Smallest usable size in physical pixels.
    pub min: [i32; 2],
    /// The application does not support resizing.
    pub fixed: bool,
}

/// Control windows belonging to this container only.
pub trait WindowOrchestrator {
    /// Restore visible windows and request foreground activation.
    fn focus(&mut self) -> Result<()>;
    /// Minimize or hide the application's windows.
    fn minimize(&mut self) -> Result<()>;
    /// Whether [`Dock`] can place this platform's windows over panes.
    const CAN_DOCK: bool = false;
    /// Find the application's main window without waiting for it to appear.
    fn window(&mut self) -> Result<Option<AppWindow>> {
        Ok(None)
    }
}

/// An owned job or process group. Dropping detaches without killing the app.
pub trait ProcessContainer: WindowOrchestrator + Sized {
    /// Spawn a validated profile inside a new container.
    fn launch(card: &AppCard) -> Result<Self>;
    /// Check the whole container, including surviving descendants.
    fn is_running(&mut self) -> Result<bool>;
    /// Explicitly terminate the contained application tree.
    fn stop(&mut self) -> Result<()>;
    /// The launch ended almost at once, perhaps because another instance took it over.
    fn quit_early(&self) -> bool {
        false
    }
    /// Built-in terminal running this profile, if it uses one.
    fn terminal(&self) -> Option<&terminal::Terminal> {
        None
    }
}

/// Unpremultiplied RGBA8 pixels in row-major order.
pub struct Icon {
    /// Width and height.
    pub size: [usize; 2],
    /// Four bytes per pixel.
    pub rgba: Vec<u8>,
}

/// Read native icons independently of running processes.
pub trait IconExtractor {
    /// Extract an icon for a file or bundle.
    fn icon(path: &Path) -> Result<Icon>;
}

/// Platform focus subscription. Its lifetime owns the registration.
pub trait ActivityHook: Sized {
    /// Deliver active process IDs without polling.
    fn subscribe(on_focus: impl Fn(u32) + Send + Sync + 'static) -> Result<Self>;
}

/// A failed or inconclusive inspection must never authorize suspension.
pub trait SafetyInspector {
    /// Update the rolling I/O baseline without blocking on a sampling delay.
    fn sample_activity(&mut self) -> Result<()>;
    /// Return true only if both audio and write activity are idle.
    fn safe_to_freeze(&self) -> Result<bool>;
}

/// Native resource control, restricted to a deck-owned container.
pub trait Governor: ProcessContainer + SafetyInspector + TelemetryProvider {
    /// Atomic suspension is only available on supported platforms.
    const CAN_FREEZE: bool;
    /// Match a foreground PID against live membership.
    fn contains_pid(&self, pid: u32) -> Result<bool>;
    /// Apply background scheduling, including newly spawned members.
    fn background(&mut self, supervisor: &mut Supervisor) -> Result<()>;
    /// Thaw first, then reset scheduling without raising windows.
    fn activate(&mut self) -> Result<()>;
    /// Suspend a background group after safety inspection.
    fn freeze(&mut self) -> Result<()>;
    /// Trim resident pages only for a frozen group.
    fn reclaim(&self) -> Result<()>;
    /// Percentage of physical memory currently in use.
    fn memory_load() -> Result<u8>;
    /// Whether the independent recovery process is still available.
    fn recovery_alive(&self) -> bool {
        true
    }
}

/// Per-container resource accounting.
pub trait TelemetryProvider {
    /// Sample the entire group.
    fn sample(&mut self) -> Result<TelemetrySnapshot>;
}

/// Check both the supplied filename and the final symlink target.
pub fn resolve_application(path: &Path) -> Result<PathBuf> {
    check_executable(path)?;
    if !path.is_absolute() {
        return Err(PalError::Unsupported(path.into()));
    }
    let resolved = path.canonicalize()?;
    check_executable(&resolved)?;
    #[cfg(windows)]
    let supported = resolved.is_file()
        && resolved
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("exe"));
    #[cfg(target_os = "macos")]
    let supported = mac::supported(&resolved);
    if !supported {
        return Err(PalError::Unsupported(path.into()));
    }
    Ok(resolved)
}

fn command(card: &AppCard, binary: &Path) -> Result<Command> {
    card.validate()?;
    check_executable(binary)?;
    let mut cmd = Command::new(binary);
    cmd.args(&card.args).envs(&card.env_vars);
    if let Some(cwd) = &card.working_dir {
        cmd.current_dir(cwd);
    }
    Ok(cmd)
}
