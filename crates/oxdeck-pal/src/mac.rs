use super::{
    AppCard, Icon, IconExtractor, PalError, ProcessContainer, Result, WindowOrchestrator, command,
    resolve_application, terminal::Terminal,
};
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSApplicationActivationOptions, NSWorkspace};
use objc2_foundation::{NSBundle, NSString};
mod governor;
pub use governor::{FocusHook, Supervisor};
use std::{
    io,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Child,
};

/// Placeholder until windows can be positioned through Accessibility.
pub struct Dock;
impl Dock {
    /// Docking is unavailable, so there is nothing to attach to.
    pub fn new(_: isize) -> Self {
        Self
    }
    /// Report every window as outside.
    pub fn sync(
        &mut self,
        panes: &[(crate::AppWindow, [i32; 4])],
        _: bool,
    ) -> Vec<crate::WindowId> {
        panes.iter().map(|(window, _)| window.id).collect()
    }
    /// The window system already focuses Oxdeck.
    pub fn activate_host(&self) {}
    /// Nothing is ever in motion.
    pub fn moving(&self) -> bool {
        false
    }
    /// Activation goes through the process group instead.
    pub fn activate(&self, _: crate::WindowId) {}
}

/// Separate POSIX process group created before exec.
pub struct MacGroup {
    /// None when a terminal owns the process.
    child: Option<Child>,
    terminal: Option<Terminal>,
    launched: std::time::Instant,
    pgid: libc::pid_t,
    hidden: bool,
    exited: bool,
    cpu: Option<(std::time::Instant, std::collections::HashMap<i32, u64>)>,
    background_pids: std::collections::HashSet<libc::pid_t>,
}

pub(super) fn supported(path: &Path) -> bool {
    if path.is_dir() {
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
    } else {
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
}

fn executable(path: &Path) -> Result<PathBuf> {
    let resolved = resolve_application(path)?;
    if !resolved.is_dir() {
        return Ok(resolved);
    }
    // NSBundle reads CFBundleExecutable from binary and XML property lists.
    let binary = autoreleasepool(|_| {
        NSBundle::bundleWithPath(&NSString::from_str(resolved.to_str()?))
            .and_then(|bundle| bundle.executablePath())
            .map(|p| PathBuf::from(p.to_string()))
    })
    .ok_or_else(|| PalError::Unsupported(resolved.clone()))?;
    let binary = resolve_application(&binary)?;
    if !binary.is_file() || !binary.starts_with(&resolved) {
        return Err(PalError::Unsupported(binary));
    }
    Ok(binary)
}

impl ProcessContainer for MacGroup {
    fn launch(card: &AppCard) -> Result<Self> {
        let binary = executable(&card.executable_path)?;
        let mut pid = 0;
        let (child, terminal) = if card.terminal {
            // The terminal starts its program as leader of a new session and group.
            let terminal = Terminal::start(card, |id| {
                pid = id;
                Ok(())
            })?;
            (None, Some(terminal))
        } else {
            let child = command(card, &binary)?.process_group(0).spawn()?;
            pid = child.id();
            (Some(child), None)
        };
        // A successful spawn returns a positive pid_t, never launchd (PID 1).
        let pgid = pid as libc::pid_t;
        Ok(Self {
            child,
            terminal,
            launched: std::time::Instant::now(),
            pgid,
            hidden: false,
            exited: false,
            cpu: None,
            background_pids: Default::default(),
        })
    }

    fn is_running(&mut self) -> Result<bool> {
        if self.exited {
            return Ok(false);
        }
        if let Some(terminal) = &self.terminal {
            self.exited = terminal.exited();
        } else if let Some(child) = &mut self.child
            && child.try_wait()?.is_some()
        {
            self.exited = !self.signal(0)?;
        }
        Ok(!self.exited)
    }

    fn terminal(&self) -> Option<&Terminal> {
        self.terminal.as_ref()
    }

    fn quit_early(&self) -> bool {
        self.terminal.is_some() && self.launched.elapsed() < std::time::Duration::from_secs(2)
    }

    fn stop(&mut self) -> Result<()> {
        if self.is_running()? {
            // Interactive shells ignore SIGTERM.
            let signal = if self.terminal.is_some() {
                libc::SIGHUP
            } else {
                libc::SIGTERM
            };
            self.signal(signal)?;
        }
        Ok(())
    }
}

impl MacGroup {
    fn signal(&self, signal: libc::c_int) -> Result<bool> {
        if self.pgid <= 1 || self.exited {
            return Ok(false);
        }
        // SAFETY: a negative ID below -1 addresses only the group created by process_group(0).
        if unsafe { libc::kill(-self.pgid, signal) } == 0 {
            return Ok(true);
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::ESRCH) {
            Ok(false)
        } else {
            Err(e.into())
        }
    }

    fn windows(&self, hide: bool, activate: bool) -> Result<()> {
        if self.exited {
            return Err(PalError::NoWindow);
        }
        autoreleasepool(|_| {
            let mut found = false;
            for app in NSWorkspace::sharedWorkspace().runningApplications().iter() {
                let pid = app.processIdentifier();
                // SAFETY: only positive PIDs are queried. Missing processes return -1.
                if pid <= 1 || unsafe { libc::getpgid(pid) } != self.pgid {
                    continue;
                }
                let ok = if hide {
                    app.isHidden() || app.hide()
                } else {
                    (!app.isHidden() || app.unhide())
                        && (!activate
                            || app.activateWithOptions(
                                NSApplicationActivationOptions::ActivateAllWindows,
                            ))
                };
                if !ok {
                    return Err(PalError::WindowDenied);
                }
                found = true;
            }
            if found {
                Ok(())
            } else {
                Err(PalError::NoWindow)
            }
        })
    }
}

impl WindowOrchestrator for MacGroup {
    fn minimize(&mut self) -> Result<()> {
        self.hidden = true;
        self.windows(true, false)
    }
    fn focus(&mut self) -> Result<()> {
        self.windows(false, true)?;
        self.hidden = false;
        Ok(())
    }
}

impl Drop for MacGroup {
    fn drop(&mut self) {
        if let Err(e) = crate::Governor::activate(self) {
            eprintln!("Could not restore process priority: {e}");
        }
        if let Some(terminal) = &self.terminal {
            terminal.shutdown();
        }
        if self.hidden
            && !self.exited
            && let Err(e) = self.windows(false, false)
        {
            eprintln!("Could not unhide application on detach: {e}");
        }
    }
}

impl IconExtractor for MacGroup {
    fn icon(path: &Path) -> Result<Icon> {
        let path = resolve_application(path)?;
        // AppKit resolves the bundle's .icns resource or the CLI file's native icon.
        let data = autoreleasepool(|_| {
            let name = NSString::from_str(path.to_str()?);
            NSWorkspace::sharedWorkspace()
                .iconForFile(&name)
                .TIFFRepresentation()
                .map(|data| data.to_vec())
        })
        .ok_or(PalError::Icon)?;
        let image = image::load_from_memory_with_format(&data, image::ImageFormat::Tiff)
            .map_err(|_| PalError::Icon)?
            .thumbnail(64, 64)
            .into_rgba8();
        Ok(Icon {
            size: [image.width() as usize, image.height() as usize],
            rgba: image.into_raw(),
        })
    }
}
