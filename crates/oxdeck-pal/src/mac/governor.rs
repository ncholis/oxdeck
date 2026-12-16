use super::MacGroup;
use crate::{ActivityHook, Governor, PalError, Result, SafetyInspector};
use block2::RcBlock;
use objc2::{
    rc::{Retained, autoreleasepool},
    runtime::{NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{NSWorkspace, NSWorkspaceDidActivateApplicationNotification};
use objc2_foundation::{NSNotification, NSNotificationCenter};
use std::{io, ptr::NonNull};

/// macOS never suspends applications, so no freeze recovery helper is needed.
#[derive(Default)]
pub struct Supervisor {}

/// Token for the native workspace activation subscription.
pub struct FocusHook {
    center: Retained<NSNotificationCenter>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

fn foreground() -> u32 {
    NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .and_then(|app| u32::try_from(app.processIdentifier()).ok())
        .unwrap_or_default()
}

impl ActivityHook for FocusHook {
    fn subscribe(on_focus: impl Fn(u32) + Send + Sync + 'static) -> Result<Self> {
        autoreleasepool(|_| {
            let center = NSWorkspace::sharedWorkspace().notificationCenter();
            let on_focus = std::sync::Arc::new(on_focus);
            let notify = on_focus.clone();
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| notify(foreground())))
                    .is_err()
                {
                    eprintln!("Activation listener panicked");
                }
            });
            // SAFETY: the notification name is an AppKit constant. The center copies
            // the block, whose captured callback is thread-safe and owns its data.
            let observer = unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSWorkspaceDidActivateApplicationNotification),
                    None,
                    None,
                    &block,
                )
            };
            on_focus(foreground());
            Ok(Self { center, observer })
        })
    }
}

impl Drop for FocusHook {
    fn drop(&mut self) {
        // SAFETY: this token was returned by this exact notification center.
        unsafe { self.center.removeObserver(self.observer.as_ref()) }
    }
}

fn members(group: libc::pid_t) -> Result<Vec<libc::pid_t>> {
    let mut pids = vec![0; 32];
    loop {
        let size = size_of_val(pids.as_slice()) as i32;
        // SAFETY: the writable PID buffer has exactly size bytes. libproc returns a count.
        let count = unsafe { libc::proc_listpgrppids(group, pids.as_mut_ptr().cast(), size) };
        if count < 0 {
            return Err(io::Error::last_os_error().into());
        }
        if (count as usize) < pids.len() {
            pids.truncate(count as usize);
            return Ok(pids);
        }
        pids.resize(pids.len() * 2, 0);
    }
}

fn belongs(pid: i32, group: i32) -> bool {
    // SAFETY: only positive, non-system PIDs are queried. Missing members return -1.
    pid > 1 && group > 1 && unsafe { libc::getpgid(pid) } == group
}

fn priority(pid: i32, value: i32) -> Result<()> {
    let mut bytes = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: proc_pidpath writes at most the supplied buffer length and returns the path length.
    let count = unsafe { libc::proc_pidpath(pid, bytes.as_mut_ptr().cast(), bytes.len() as u32) };
    if count <= 0 {
        return Err(io::Error::last_os_error().into());
    }
    let path = std::str::from_utf8(&bytes[..count as usize])
        .map_err(|_| PalError::Policy("Cannot identify process executable"))?;
    oxdeck_core::check_executable(std::path::Path::new(path.trim_end_matches('\0')))?;
    // SAFETY: the caller verified group membership; this targets one process, never pid 0.
    if unsafe { libc::setpriority(libc::PRIO_DARWIN_PROCESS, pid as libc::id_t, value) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

impl crate::TelemetryProvider for MacGroup {
    fn sample(&mut self) -> Result<oxdeck_core::TelemetrySnapshot> {
        let now = std::time::Instant::now();
        let mut times = std::collections::HashMap::new();
        let mut ticks = 0u64;
        let mut ram_bytes = 0u64;
        for pid in members(self.pgid)? {
            if !belongs(pid, self.pgid) {
                continue;
            }
            let mut data = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
            let size = size_of::<libc::proc_taskinfo>() as i32;
            // SAFETY: PROC_PIDTASKINFO writes at most size bytes into the matching C buffer.
            let n = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTASKINFO,
                    0,
                    data.as_mut_ptr().cast(),
                    size,
                )
            };
            if !belongs(pid, self.pgid) {
                continue;
            }
            if n != size {
                return Err(PalError::Policy("Incomplete task metrics"));
            }
            // SAFETY: proc_pidinfo returned the full initialized proc_taskinfo record.
            let data = unsafe { data.assume_init() };
            let time = data.pti_total_user.saturating_add(data.pti_total_system);
            ram_bytes = ram_bytes.saturating_add(data.pti_resident_size);
            if let Some(old) = self.cpu.as_ref().and_then(|(_, map)| map.get(&pid)) {
                ticks = ticks.saturating_add(time.saturating_sub(*old));
            }
            times.insert(pid, time);
        }
        let mut scale = mach2::mach_time::mach_timebase_info_data_t { numer: 0, denom: 0 };
        // SAFETY: scale is writable and matches the Mach timebase ABI.
        if unsafe { mach2::mach_time::mach_timebase_info(&mut scale) } != 0 || scale.denom == 0 {
            return Err(PalError::Policy("Missing Mach timebase"));
        }
        let process_count = times.len() as u32;
        let cpu_percent = self.cpu.replace((now, times)).map_or(0., |(then, _)| {
            (ticks as f64 * scale.numer as f64
                / scale.denom as f64
                / 1e7
                / now.duration_since(then).as_secs_f64().max(0.001)) as f32
        });
        Ok(oxdeck_core::TelemetrySnapshot {
            process_count,
            ram_bytes,
            cpu_percent,
            ..Default::default()
        })
    }
}

impl SafetyInspector for MacGroup {
    fn sample_activity(&mut self) -> Result<()> {
        Ok(())
    }
    fn safe_to_freeze(&self) -> Result<bool> {
        Ok(false)
    }
}

impl Governor for MacGroup {
    const CAN_FREEZE: bool = false;
    fn contains_pid(&self, pid: u32) -> Result<bool> {
        Ok(!self.exited && belongs(pid as i32, self.pgid))
    }
    fn background(&mut self, _: &mut Supervisor) -> Result<()> {
        if self.exited {
            return Ok(());
        }
        let current = members(self.pgid)?;
        self.background_pids.retain(|p| current.contains(p));
        for pid in current {
            if !self.background_pids.contains(&pid) && belongs(pid, self.pgid) {
                priority(pid, libc::PRIO_DARWIN_BG)?;
                self.background_pids.insert(pid);
            }
        }
        Ok(())
    }
    fn activate(&mut self) -> Result<()> {
        if self.exited {
            return Ok(());
        }
        let mut failure = None;
        self.background_pids.retain(|&pid| {
            if belongs(pid, self.pgid)
                && let Err(e) = priority(pid, 0)
            {
                failure.get_or_insert(e);
                return true;
            }
            false
        });
        failure.map_or(Ok(()), Err)
    }
    fn freeze(&mut self) -> Result<()> {
        Err(PalError::Policy("Suspension disabled on macOS"))
    }
    fn reclaim(&self) -> Result<()> {
        Err(PalError::Policy("Working set trim unavailable on macOS"))
    }
    fn memory_load() -> Result<u8> {
        Err(PalError::Policy("Reclaim unavailable on macOS"))
    }
}
