use super::{
    AppCard, AppWindow, PalError, ProcessContainer, Result, WindowId, WindowOrchestrator, command,
    resolve_application, terminal::Terminal,
};
use std::{
    io,
    mem::size_of,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::{ChildExt, CommandExt},
    },
    process::Child,
};
use windows::{
    Win32::{
        Foundation::{ERROR_MORE_DATA, HANDLE, HWND, LPARAM},
        System::{
            JobObjects::*,
            Threading::{
                CREATE_NEW_CONSOLE, CREATE_SUSPENDED, OpenProcess, PROCESS_SET_QUOTA,
                PROCESS_TERMINATE, ResumeThread,
            },
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_MINIMIZE,
            SW_RESTORE, SetForegroundWindow, ShowWindowAsync,
        },
    },
    core::BOOL,
};

mod audio;
mod dock;
mod focus;
mod governor;
mod icon;
mod recovery;
pub use dock::Dock;
pub use focus::FocusHook;
pub use recovery::{Supervisor, run_watchdog};
#[cfg(test)]
mod tests;

/// A uniquely named job with no kill-on-close limit.
pub struct WinJobContainer {
    job: OwnedHandle,
    minimized: bool,
    id: uuid::Uuid,
    policy: governor::Policy,
    main: Option<AppWindow>,
    handoff: Option<dock::Handoff>,
    claimed: Option<WindowId>,
    terminal: Option<Terminal>,
}

// Only an uncommitted launch is rolled back. Once resumed, the job owns membership.
struct Suspended {
    child: Child,
    committed: bool,
}
impl Drop for Suspended {
    fn drop(&mut self) {
        if !self.committed
            && let Err(error) = self.child.kill()
        {
            eprintln!("Cannot roll back suspended launch: {error}");
        }
    }
}

impl Suspended {
    fn assign_and_start(mut self, job: HANDLE) -> Result<()> {
        // SAFETY: the job and child handles are live and held until assignment finishes.
        unsafe { AssignProcessToJobObject(job, HANDLE(self.child.as_raw_handle()))? };
        let thread = self.child.main_thread_handle();
        // SAFETY: this is the borrowed initial thread of our CREATE_SUSPENDED child.
        if unsafe { ResumeThread(HANDLE(thread.as_raw_handle())) } == u32::MAX {
            return Err(io::Error::last_os_error().into());
        }
        self.committed = true;
        Ok(())
    }
}

impl ProcessContainer for WinJobContainer {
    fn launch(card: &AppCard) -> Result<Self> {
        let binary = resolve_application(&card.executable_path)?;
        let mut cmd = command(card, &binary)?;
        let id = uuid::Uuid::new_v4();
        let name = recovery::job_name(id);
        // SAFETY: the random per-launch name is terminated and remains live for the call.
        let raw = unsafe { CreateJobObjectW(None, &name)? };
        // SAFETY: read immediately after CreateJobObjectW, before any other OS call.
        let collision = unsafe { windows::Win32::Foundation::GetLastError() }
            == windows::Win32::Foundation::ERROR_ALREADY_EXISTS;
        // SAFETY: CreateJobObjectW transferred sole ownership of a valid kernel handle.
        let job = unsafe { OwnedHandle::from_raw_handle(raw.0) };
        if collision {
            return Err(PalError::Policy("Job already exists"));
        }
        let handoff = dock::Handoff::new(&binary);
        let terminal = if card.terminal {
            Some(Terminal::start(card, |pid| contain(raw, pid))?)
        } else {
            let child = Suspended {
                child: cmd
                    .creation_flags((CREATE_SUSPENDED | CREATE_NEW_CONSOLE).0)
                    .spawn()?,
                committed: false,
            };
            child.assign_and_start(raw)?;
            None
        };
        Ok(Self {
            job,
            minimized: false,
            id,
            policy: governor::Policy::default(),
            main: None,
            handoff: Some(handoff),
            claimed: None,
            terminal,
        })
    }

    fn terminal(&self) -> Option<&Terminal> {
        self.terminal.as_ref()
    }

    fn is_running(&mut self) -> Result<bool> {
        if let Some(terminal) = &self.terminal {
            // Closing the console ends anything the shell left behind.
            return Ok(!terminal.exited());
        }
        if let Some(id) = self.claimed {
            return Ok(dock::exists(id));
        }
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: the class, size and writable output refer to the same fixed-size structure.
        unsafe {
            QueryInformationJobObject(
                Some(self.handle()),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                None,
            )?;
        }
        if info.ActiveProcesses > 0 {
            return Ok(true);
        }
        // Browsers and editors pass the launch to a running instance, then exit.
        let Some(handoff) = &mut self.handoff else {
            return Ok(false);
        };
        self.claimed = handoff.claim();
        let waiting = self.claimed.is_some() || handoff.waiting();
        if self.claimed.is_some() {
            self.handoff = None;
        }
        Ok(waiting)
    }

    fn quit_early(&self) -> bool {
        self.handoff.as_ref().is_some_and(|launch| {
            if self.terminal.is_some() {
                launch.age() < std::time::Duration::from_secs(2)
            } else {
                launch.quit_early()
            }
        })
    }

    fn stop(&mut self) -> Result<()> {
        // The user ended it, so an empty job is not a hand-off.
        self.handoff = None;
        if let Some(id) = self.claimed {
            return dock::close(id);
        }
        // SAFETY: only this card's job is targeted, on an explicit stop command.
        unsafe { TerminateJobObject(self.handle(), 1)? };
        Ok(())
    }
}

impl WinJobContainer {
    fn handle(&self) -> HANDLE {
        HANDLE(self.job.as_raw_handle())
    }

    fn pids(&self) -> Result<Vec<usize>> {
        let mut capacity = 32;
        loop {
            // The variable-length array follows two DWORDs and is pointer aligned.
            let header = 8 / size_of::<usize>();
            let mut words = vec![0usize; header + capacity];
            let len = u32::try_from(size_of_val(words.as_slice()))
                .map_err(|_| io::Error::other("Job PID list too large"))?;
            // SAFETY: words is aligned for ULONG_PTR, includes the header, and spans len bytes.
            let result = unsafe {
                QueryInformationJobObject(
                    Some(self.handle()),
                    JobObjectBasicProcessIdList,
                    words.as_mut_ptr().cast(),
                    len,
                    None,
                )
            };
            match result {
                Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => {
                    capacity *= 2;
                }
                Err(e) => return Err(e.into()),
                Ok(()) => {
                    // SAFETY: a successful query initialized the header in this aligned buffer.
                    let info =
                        unsafe { &*words.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
                    let count = info.NumberOfProcessIdsInList as usize;
                    if count < info.NumberOfAssignedProcesses as usize {
                        capacity *= 2;
                        continue;
                    }
                    words.truncate(header + count);
                    words.drain(..header);
                    return Ok(words);
                }
            }
        }
    }

    fn windows(&self, minimize: bool, activate: bool) -> Result<()> {
        let pids = self.pids()?;
        let mut visit = Visit {
            pids: &pids,
            claimed: self.claimed,
            minimize,
            first: None,
        };
        // SAFETY: EnumWindows calls visit_window synchronously with this stack pointer.
        unsafe { EnumWindows(Some(visit_window), LPARAM((&raw mut visit) as isize))? };
        let first = visit.first.ok_or(PalError::NoWindow)?;
        // SAFETY: this HWND was enumerated from our job. Stale handles fail in User32.
        if activate && !unsafe { SetForegroundWindow(first) }.as_bool() {
            return Err(PalError::WindowDenied);
        }
        Ok(())
    }
}

struct Visit<'a> {
    pids: &'a [usize],
    claimed: Option<WindowId>,
    minimize: bool,
    first: Option<HWND>,
}

unsafe extern "system" fn visit_window(hwnd: HWND, data: LPARAM) -> BOOL {
    // SAFETY: windows() passes an exclusive Visit for this synchronous enumeration.
    let visit = unsafe { &mut *(data.0 as *mut Visit<'_>) };
    let mut pid = 0;
    // SAFETY: the enumerated window is borrowed and pid is writable for the call.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let ours = visit.pids.contains(&(pid as usize)) || visit.claimed == Some(dock::id(hwnd));
    // SAFETY: User32 validates the supplied window handle.
    if ours && unsafe { IsWindowVisible(hwnd) }.as_bool() {
        // SAFETY: only visible windows belonging to this job receive a show command.
        let shown = unsafe {
            if visit.minimize {
                ShowWindowAsync(hwnd, SW_MINIMIZE).as_bool()
            } else {
                !IsIconic(hwnd).as_bool() || ShowWindowAsync(hwnd, SW_RESTORE).as_bool()
            }
        };
        if shown && visit.first.is_none() {
            visit.first = Some(hwnd);
        }
    }
    BOOL(1)
}

impl WindowOrchestrator for WinJobContainer {
    const CAN_DOCK: bool = true;
    fn window(&mut self) -> Result<Option<AppWindow>> {
        // A suspended process cannot answer size queries. Windows that programs open from a
        // terminal stay independent of its pane.
        if !self.policy.frozen && self.terminal.is_none() {
            self.main = match self.claimed {
                Some(id) => dock::inspect(id, self.main),
                None => dock::find(&self.pids()?, self.main),
            };
        }
        Ok(self.main)
    }

    fn focus(&mut self) -> Result<()> {
        self.windows(false, true)?;
        self.minimized = false;
        Ok(())
    }

    fn minimize(&mut self) -> Result<()> {
        self.windows(true, false)?;
        self.minimized = true;
        Ok(())
    }
}

/// The pseudo console starts its program directly, so it joins the job right afterwards.
fn contain(job: HANDLE, pid: u32) -> Result<()> {
    // SAFETY: the PID belongs to the child that the caller still holds open.
    let process = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid)? };
    // SAFETY: the successful open transferred a fresh handle, closed exactly once.
    let _owned = unsafe { OwnedHandle::from_raw_handle(process.0) };
    // SAFETY: both handles are live for the call.
    unsafe { AssignProcessToJobObject(job, process)? };
    Ok(())
}

impl Drop for WinJobContainer {
    fn drop(&mut self) {
        if let Err(e) = crate::Governor::activate(self) {
            eprintln!("Could not restore job on detach: {e}");
        }
        if let Some(terminal) = &self.terminal {
            terminal.shutdown();
        }
        if self.minimized
            && let Err(e) = self.windows(false, false)
        {
            eprintln!("Could not restore job windows on detach: {e}");
        }
    }
}
