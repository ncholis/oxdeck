//! One recovery process per deck. Only randomly named Oxdeck jobs can be registered.
//! The pipe closes even on TerminateProcess, when Rust destructors cannot run.
use super::{WinJobContainer, governor::Policy};
use crate::{PalError, Result};
use std::{
    collections::HashMap,
    io::{self, Read, Write},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;
use windows::{
    Win32::{
        Foundation::{HANDLE, WAIT_TIMEOUT},
        System::{
            JobObjects::OpenJobObjectW,
            Pipes::PeekNamedPipe,
            Threading::{CREATE_NO_WINDOW, WaitForSingleObject},
        },
    },
    core::HSTRING,
};

pub(super) fn job_name(id: Uuid) -> HSTRING {
    HSTRING::from(format!(r"Local\oxdeck-{id}"))
}

struct Session {
    input: ChildStdin,
    child: Child,
}

impl Session {
    fn alive(&self) -> bool {
        // SAFETY: Child owns the process handle throughout the zero-time wait.
        unsafe { WaitForSingleObject(HANDLE(self.child.as_raw_handle()), 0) == WAIT_TIMEOUT }
    }

    fn send(&self, op: u8, id: Uuid) -> io::Result<()> {
        let mut bytes = [op; 17];
        bytes[1..].copy_from_slice(id.as_bytes());
        (&self.input).write_all(&bytes)
    }
}

/// Lazy shared watchdog. All protocol writes happen on the engine thread.
#[derive(Default)]
pub struct Supervisor(Option<(Arc<Session>, ChildStdout)>);

pub(super) struct Lease {
    session: Arc<Session>,
    id: Uuid,
    restored: bool,
}

impl Lease {
    pub fn alive(&self) -> bool {
        self.session.alive()
    }
    pub fn disarm(mut self) {
        self.restored = true;
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // A failed local restore asks the independent owner to retry.
        if let Err(e) = self
            .session
            .send(if self.restored { b'-' } else { b'!' }, self.id)
        {
            eprintln!("Watchdog disconnected: {e}");
        }
    }
}

impl Supervisor {
    fn start() -> Result<(Arc<Session>, ChildStdout)> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--oxdeck-recovery")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()?;
        let input = child
            .stdin
            .take()
            .ok_or(PalError::Policy("Missing watchdog pipe"))?;
        let output = child
            .stdout
            .take()
            .ok_or(PalError::Policy("Missing watchdog acknowledgement pipe"))?;
        Ok((Arc::new(Session { input, child }), output))
    }

    pub(super) fn arm(&mut self, id: Uuid) -> Result<Lease> {
        if self.0.as_ref().is_none_or(|(session, _)| !session.alive()) {
            self.0 = Some(Self::start()?);
        }
        let (session, output) = self
            .0
            .as_mut()
            .ok_or(PalError::Policy("Watchdog unavailable"))?;
        session.send(b'+', id)?;
        let start = Instant::now();
        loop {
            let mut available = 0;
            // SAFETY: the pipe is open and only the byte count is requested.
            unsafe {
                PeekNamedPipe(
                    HANDLE(output.as_raw_handle()),
                    None,
                    0,
                    None,
                    Some(&mut available),
                    None,
                )?;
            }
            if available >= 16 {
                break;
            }
            if start.elapsed() >= Duration::from_secs(3) {
                self.0 = None;
                return Err(PalError::Policy("Watchdog timed out"));
            }
            thread::sleep(Duration::from_millis(5));
        }
        let mut ack = [0; 16];
        output.read_exact(&mut ack)?;
        if ack != *id.as_bytes() {
            return Err(PalError::Policy("Watchdog could not protect this job"));
        }
        Ok(Lease {
            session: Arc::clone(session),
            id,
            restored: false,
        })
    }
}

fn open(id: Uuid) -> Result<WinJobContainer> {
    let name = job_name(id);
    // JOB_OBJECT_SET_ATTRIBUTES | JOB_OBJECT_QUERY. No termination permission.
    // SAFETY: the name is terminated and scoped to the user's local session.
    let raw = unsafe { OpenJobObjectW(0x0002 | 0x0004, false, &name)? };
    // SAFETY: this successful open transfers a fresh handle, closed exactly once.
    let job = unsafe { OwnedHandle::from_raw_handle(raw.0) };
    Ok(WinJobContainer {
        job,
        id,
        minimized: false,
        policy: Policy::default(),
        main: None,
        handoff: None,
        claimed: None,
        terminal: None,
    })
}

/// Internal entry point for the recovery subprocess. EOF triggers recovery.
pub fn run_watchdog() -> io::Result<()> {
    let mut jobs = HashMap::new();
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut frame = [0; 17];
    while input.read_exact(&mut frame).is_ok() {
        let Ok(id) = Uuid::from_slice(&frame[1..]) else {
            break;
        };
        match frame[0] {
            b'+' => {
                let ack = match open(id) {
                    Ok(job) => {
                        jobs.insert(id, job);
                        id
                    }
                    Err(_) => Uuid::nil(),
                };
                if output
                    .write_all(ack.as_bytes())
                    .and_then(|()| output.flush())
                    .is_err()
                {
                    break;
                }
            }
            b'-' => {
                jobs.remove(&id);
            }
            b'!' => {
                if let Some(job) = jobs.remove(&id) {
                    job.rescue();
                }
            }
            _ => break,
        }
    }
    for job in jobs.into_values() {
        job.rescue();
    }
    Ok(())
}
