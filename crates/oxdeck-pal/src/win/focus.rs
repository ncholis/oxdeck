use crate::{ActivityHook, Result};
use std::{cell::OnceCell, io, sync::mpsc, thread};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        WindowsAndMessaging::*,
    },
};

type Listener = Box<dyn Fn(u32)>;
thread_local! { static LISTENER: OnceCell<Listener> = const { OnceCell::new() }; }

/// Owns the message pump required by out-of-context WinEvent hooks.
pub struct FocusHook {
    thread_id: u32,
    worker: Option<thread::JoinHandle<()>>,
}

pub(super) fn foreground() -> u32 {
    // SAFETY: User32 returns a borrowed window handle, which may be null.
    pid(unsafe { GetForegroundWindow() })
}

pub(super) fn pid(hwnd: HWND) -> u32 {
    let mut id = 0;
    // SAFETY: output is a live DWORD. An invalid window leaves id at zero.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut id)) };
    id
}

unsafe extern "system" fn event(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    // Never unwind through User32, even if the receiver is shutting down.
    if std::panic::catch_unwind(|| {
        LISTENER.with(|cell| {
            if let Some(send) = cell.get() {
                send(pid(hwnd));
            }
        })
    })
    .is_err()
    {
        eprintln!("Foreground listener panicked");
    }
}

impl ActivityHook for FocusHook {
    fn subscribe(on_focus: impl Fn(u32) + Send + Sync + 'static) -> Result<Self> {
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("oxdeck-focus".into())
            .spawn(move || {
                LISTENER.with(|slot| {
                    slot.get_or_init(|| Box::new(on_focus));
                });
                let mut msg = MSG::default();
                // SAFETY: create this thread's message queue before publishing its ID.
                unsafe {
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                }
                // SAFETY: out-of-context delivery runs on this thread, with a static callback.
                let hook = unsafe {
                    SetWinEventHook(
                        EVENT_SYSTEM_FOREGROUND,
                        EVENT_SYSTEM_FOREGROUND,
                        None,
                        Some(event),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    )
                };
                if hook.is_invalid() {
                    let _ = tx.send(Err(io::Error::last_os_error()));
                    return;
                }
                // SAFETY: this is the thread owning both the hook and the message queue.
                let id = unsafe { GetCurrentThreadId() };
                if tx.send(Ok(id)).is_ok() {
                    LISTENER.with(|slot| {
                        if let Some(send) = slot.get() {
                            send(foreground());
                        }
                    });
                    // SAFETY: only dispatch valid messages returned by this thread's queue.
                    unsafe {
                        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                            DispatchMessageW(&msg);
                        }
                    }
                }
                // SAFETY: teardown occurs on the registering thread before TLS is released.
                unsafe {
                    let _ = UnhookWinEvent(hook);
                }
            })?;
        let thread_id = rx.recv().map_err(io::Error::other)??;
        Ok(Self {
            thread_id,
            worker: Some(worker),
        })
    }
}

impl Drop for FocusHook {
    fn drop(&mut self) {
        // SAFETY: the queue is initialized before subscribe returns. No pointers are sent.
        let result = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if result.is_ok()
            && let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            eprintln!("Foreground thread exited unexpectedly");
        }
    }
}
