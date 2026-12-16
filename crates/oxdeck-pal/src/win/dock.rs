//! Places other applications' top-level windows over panes. They are never reparented:
//! that breaks keyboard input and destroys the windows if Oxdeck dies.
use super::focus;
use crate::{AppWindow, Result, WindowId};
use std::{
    collections::{HashMap, hash_map::Entry},
    ffi::c_void,
    mem::size_of_val,
    os::windows::io::{FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Gdi::ClientToScreen,
        },
        System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
        UI::WindowsAndMessaging::*,
    },
    core::{BOOL, PWSTR, w},
};

const FALLBACK: [i32; 2] = [400, 250];
const FRAME: isize = (WS_CAPTION.0 | WS_THICKFRAME.0) as isize;

fn hwnd(id: WindowId) -> HWND {
    HWND(id.0 as *mut c_void)
}
pub(super) fn id(window: HWND) -> WindowId {
    WindowId(window.0 as isize)
}
pub(super) fn exists(id: WindowId) -> bool {
    // SAFETY: IsWindow accepts any value, including a handle that is no longer valid.
    unsafe { IsWindow(Some(hwnd(id))) }.as_bool()
}

/// Whether the foreground window is this one or a dialog it owns.
pub(super) fn in_front(id: WindowId) -> bool {
    // SAFETY: User32 returns a borrowed handle, which may be null.
    let mut window = unsafe { GetForegroundWindow() };
    loop {
        if self::id(window) == id {
            return true;
        }
        // SAFETY: User32 validates the handle and ends the chain with an error.
        match unsafe { GetWindow(window, GW_OWNER) } {
            Ok(owner) => window = owner,
            Err(_) => return false,
        }
    }
}

pub(super) fn close(id: WindowId) -> Result<()> {
    // SAFETY: WM_CLOSE carries no pointers. The application may ask to save first.
    unsafe { PostMessageW(Some(hwnd(id)), WM_CLOSE, WPARAM(0), LPARAM(0))? };
    Ok(())
}

fn rect(window: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY: r is writable. On failure it stays empty.
    let _ = unsafe { GetWindowRect(window, &mut r) };
    r
}

fn style(window: HWND) -> isize {
    // SAFETY: reading a style validates the handle and returns zero on failure.
    unsafe { GetWindowLongPtrW(window, GWL_STYLE) }
}

/// Send a message without hanging on a suspended or busy application.
fn ask(window: HWND, message: u32, data: LPARAM) -> bool {
    // SAFETY: callers pass a system message whose LPARAM is null or a live structure that
    // User32 marshals. The bounded wait keeps that structure alive long enough.
    unsafe {
        SendMessageTimeoutW(
            window,
            message,
            WPARAM(0),
            data,
            SMTO_ABORTIFHUNG,
            100,
            None,
        )
    }
    .0 != 0
}

fn min_size(window: HWND) -> [i32; 2] {
    // SAFETY: GetSystemMetrics has no preconditions.
    let system = unsafe {
        [
            GetSystemMetrics(SM_CXMINTRACK),
            GetSystemMetrics(SM_CYMINTRACK),
        ]
    };
    let mut info = MINMAXINFO {
        ptMinTrackSize: POINT {
            x: system[0],
            y: system[1],
        },
        ..Default::default()
    };
    let _ = ask(
        window,
        WM_GETMINMAXINFO,
        LPARAM((&raw mut info).expose_provenance() as isize),
    );
    let min = info.ptMinTrackSize;
    [(min.x, 0), (min.y, 1)].map(|(n, i)| {
        if n > system[i] {
            n.min(4096)
        } else {
            FALLBACK[i]
        }
    })
}

/// Refresh a known window, keeping facts that docking itself changes.
pub(super) fn inspect(id: WindowId, known: Option<AppWindow>) -> Option<AppWindow> {
    let window = hwnd(id);
    // SAFETY: User32 validates the handle.
    if !unsafe { IsWindowVisible(window) }.as_bool() {
        // Minimizing Oxdeck hides the windows it docks.
        return known.filter(|k| k.id == id && exists(id));
    }
    let fixed = known.filter(|k| k.id == id).map_or_else(
        || style(window) & WS_THICKFRAME.0 as isize == 0,
        |known| known.fixed,
    );
    let min = match known.filter(|k| k.id == id && k.fixed) {
        Some(known) => known.min,
        None if fixed => {
            let r = rect(window);
            [r.right - r.left, r.bottom - r.top]
        }
        None => min_size(window),
    };
    Some(AppWindow { id, min, fixed })
}

fn top_level(mut visit: impl FnMut(HWND)) {
    unsafe extern "system" fn each(window: HWND, data: LPARAM) -> BOOL {
        // SAFETY: data is the exclusive closure reference passed to this synchronous call.
        let visit = unsafe { &mut *(data.0 as *mut &mut dyn FnMut(HWND)) };
        visit(window);
        BOOL(1)
    }
    let mut visit: &mut dyn FnMut(HWND) = &mut visit;
    // SAFETY: EnumWindows only calls back during this call, while visit is alive.
    let _ = unsafe { EnumWindows(Some(each), LPARAM((&raw mut visit) as isize)) };
}

fn is_main(window: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: User32 and DWM validate the handle. cloaked spans the given size.
    unsafe {
        let _ = DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of_val(&cloaked) as u32,
        );
        IsWindowVisible(window).as_bool()
            && cloaked == 0
            && GetWindow(window, GW_OWNER).is_err()
            && GetWindowLongPtrW(window, GWL_EXSTYLE) & WS_EX_TOOLWINDOW.0 as isize == 0
    }
}

/// Keep the current main window while it is visible, else take the largest one.
pub(super) fn find(pids: &[usize], known: Option<AppWindow>) -> Option<AppWindow> {
    let known = known.filter(|k| pids.contains(&(focus::pid(hwnd(k.id)) as usize)));
    if let Some(known) = known
        // SAFETY: User32 validates the handle.
        && unsafe { IsWindowVisible(hwnd(known.id)) }.as_bool()
    {
        return inspect(known.id, Some(known));
    }
    let mut best = (0, None);
    top_level(|window| {
        if pids.contains(&(focus::pid(window) as usize)) && is_main(window) {
            let r = rect(window);
            let size = i64::from(r.right - r.left) * i64::from(r.bottom - r.top);
            if size > best.0 {
                best = (size, Some(id(window)));
            }
        }
    });
    best.1.and_then(|id| inspect(id, None)).or(known)
}

/// Finds the window that a running instance opens on behalf of our short-lived launch.
pub(super) struct Handoff {
    binary: PathBuf,
    before: Vec<WindowId>,
    launched: Instant,
    exited: Option<Instant>,
}

impl Handoff {
    pub fn new(binary: &Path) -> Self {
        let mut before = Vec::new();
        top_level(|window| before.push(id(window)));
        Self {
            binary: binary.into(),
            before,
            launched: Instant::now(),
            exited: None,
        }
    }

    /// Only a new window of the very same executable qualifies.
    pub fn claim(&self) -> Option<WindowId> {
        let mut found = None;
        top_level(|window| {
            if found.is_none()
                && !self.before.contains(&id(window))
                && is_main(window)
                && image(focus::pid(window)).is_some_and(|path| path == self.binary)
            {
                found = Some(id(window));
            }
        });
        found
    }

    /// An application that ran for a while and then quit was not handed off.
    pub fn waiting(&mut self) -> bool {
        let exited = *self.exited.get_or_insert_with(Instant::now);
        self.quit_early() && exited.elapsed() < Duration::from_secs(3)
    }

    pub fn age(&self) -> Duration {
        self.launched.elapsed()
    }

    pub fn quit_early(&self) -> bool {
        self.exited
            .is_some_and(|exited| exited.duration_since(self.launched) < Duration::from_secs(15))
    }
}

fn image(pid: u32) -> Option<PathBuf> {
    // SAFETY: OpenProcess accepts any PID and reports failure.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    // SAFETY: the successful open transferred a fresh handle, closed exactly once.
    let _owned = unsafe { OwnedHandle::from_raw_handle(raw.0) };
    let mut name = [0u16; 32768];
    let mut len = name.len() as u32;
    // SAFETY: the writable buffer contains len UTF-16 code units.
    unsafe {
        QueryFullProcessImageNameW(raw, PROCESS_NAME_WIN32, PWSTR(name.as_mut_ptr()), &mut len)
    }
    .ok()?;
    // Match the canonical form stored at launch.
    PathBuf::from(String::from_utf16_lossy(&name[..len as usize]))
        .canonicalize()
        .ok()
}

struct Docked {
    /// Frame bits removed from a standard window.
    frame: isize,
    original: RECT,
    /// Last requested position, to allow the application time to apply it.
    asked: Option<([i32; 4], Instant)>,
    parked: bool,
    owner: Option<HWND>,
}

/// Keeps application windows aligned with the panes of one host window.
///
/// Docked windows are owned by the host. Windows then keeps them above it, minimizes them
/// together and lists only the host in Alt+Tab and the taskbar.
///
/// An owner shares its input queue with the windows it owns, so a suspended application
/// could block it. Parked windows therefore belong to a window on a thread of its own.
pub struct Dock {
    host: HWND,
    parking: Option<HWND>,
    windows: HashMap<WindowId, Docked>,
    covered: bool,
    moving: bool,
}

const KEEP: SET_WINDOW_POS_FLAGS =
    SET_WINDOW_POS_FLAGS(SWP_NOACTIVATE.0 | SWP_NOMOVE.0 | SWP_NOSIZE.0 | SWP_ASYNCWINDOWPOS.0);

impl Dock {
    /// Attach to a native window handle owned by the calling thread.
    pub fn new(host: isize) -> Self {
        Self {
            host: hwnd(WindowId(host)),
            parking: parking().map(hwnd),
            windows: HashMap::new(),
            covered: false,
            moving: false,
        }
    }

    /// Whether the last sync requested changes that the next one should verify.
    pub fn moving(&self) -> bool {
        self.moving
    }

    /// Give Oxdeck the keyboard.
    pub fn activate_host(&self) {
        self.activate(id(self.host));
    }

    /// Bring a docked window to the front and give it the keyboard.
    pub fn activate(&self, id: WindowId) {
        // SAFETY: User32 validates the handle. Refusal leaves focus where it is.
        let _ = unsafe { SetForegroundWindow(hwnd(id)) };
    }

    /// Place windows at client-relative physical rectangles (x, y, width, height) and
    /// park the others out of sight. `cover` raises the host, for menus and dialogs.
    /// Returns windows that refused. Call from the host's thread whenever anything may
    /// have moved.
    pub fn sync(&mut self, panes: &[(AppWindow, [i32; 4])], cover: bool) -> Vec<WindowId> {
        self.windows.retain(|id, _| exists(*id));
        self.moving = false;
        // SAFETY: the host outlives this dock's calls.
        if unsafe { IsIconic(self.host) }.as_bool() {
            return Vec::new();
        }
        for (id, docked) in &mut self.windows {
            if !docked.parked && !panes.iter().any(|(window, _)| window.id == *id) {
                if !responds(hwnd(*id)) {
                    self.moving = true;
                    continue;
                }
                docked.parked = true;
                docked.asked = None;
                let r = rect(hwnd(*id));
                let size = [r.right - r.left, r.bottom - r.top];
                // Minimized owned windows would leave a stub on the desktop.
                position(hwnd(*id), [PARKED, PARKED, size[0], size[1]]);
            }
        }
        let mut origin = POINT::default();
        // SAFETY: the host is live and origin is writable.
        let _ = unsafe { ClientToScreen(self.host, &mut origin) };
        let mut refused = Vec::new();
        for (window, area) in panes {
            if !self.place(window, [origin.x, origin.y], *area) {
                refused.push(window.id);
            }
        }
        self.cover(cover);
        refused
    }

    /// An owner can never be above its windows, so release them while the host is on top.
    fn cover(&mut self, cover: bool) {
        for (id, docked) in &mut self.windows {
            let owner = match (docked.parked, cover) {
                (true, _) => self.parking,
                (false, true) => None,
                (false, false) => Some(self.host),
            };
            if docked.owner != owner {
                if !responds(hwnd(*id)) {
                    self.moving = true;
                    continue;
                }
                docked.owner = owner;
                link(hwnd(*id), owner);
                if !docked.parked && !cover {
                    raise(hwnd(*id));
                }
            }
        }
        if cover && !self.covered {
            raise(self.host);
        }
        self.covered = cover;
    }

    fn place(&mut self, window: &AppWindow, origin: [i32; 2], area: [i32; 4]) -> bool {
        let handle = hwnd(window.id);
        let docked = match self.windows.entry(window.id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                // Changing a style waits for the application, so check that it responds.
                if !responds(handle) {
                    self.moving = true;
                    return true;
                }
                entry.insert(adopt(handle))
            }
        };
        docked.parked = false;
        // SAFETY: User32 validates the handle.
        if unsafe { IsIconic(handle) }.as_bool() {
            self.moving = true;
            docked.asked = None;
            // SAFETY: asynchronous show commands never wait for the application.
            let _ = unsafe { ShowWindowAsync(handle, SW_SHOWNOACTIVATE) };
            return true;
        }
        let now = rect(handle);
        let [x, y, w, h] = area;
        let (x, y) = (x + origin[0], y + origin[1]);
        let target = if window.fixed {
            let size = [now.right - now.left, now.bottom - now.top];
            [
                x + ((w - size[0]) / 2).max(0),
                y + ((h - size[1]) / 2).max(0),
                size[0],
                size[1],
            ]
        } else {
            // Resizable windows have invisible borders outside the visible frame.
            let mut seen = now;
            // SAFETY: the attribute writes one RECT of the given size.
            let bounds = unsafe {
                DwmGetWindowAttribute(
                    handle,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    (&raw mut seen).cast(),
                    size_of_val(&seen) as u32,
                )
            };
            if bounds.is_err() {
                seen = now;
            }
            let (l, t) = (seen.left - now.left, seen.top - now.top);
            let (r, b) = (now.right - seen.right, now.bottom - seen.bottom);
            [x - l, y - t, w + l + r, h + t + b]
        };
        if [
            now.left,
            now.top,
            now.right - now.left,
            now.bottom - now.top,
        ] == target
        {
            return true;
        }
        self.moving = true;
        if docked
            .asked
            .is_some_and(|(old, at)| old == target && at.elapsed() < Duration::from_millis(200))
        {
            return true;
        }
        // Requests to owned windows are synchronous, even with ASYNCWINDOWPOS.
        if !responds(handle) {
            return true;
        }
        docked.asked = Some((target, Instant::now()));
        position(handle, target)
    }
}

/// Create the owner of parked windows. It lives until the process exits.
fn parking() -> Option<WindowId> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("oxdeck-parking".into())
        .spawn(move || {
            // SAFETY: STATIC is a built-in class and no pointers are passed. This thread owns
            // the window and dispatches only messages from its own queue.
            unsafe {
                let window = CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    w!("Oxdeck parking"),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    None,
                    None,
                );
                let _ = tx.send(window.ok().map(id));
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    DispatchMessageW(&msg);
                }
            }
        })
        .ok()?;
    rx.recv().ok()?
}

/// Outside every monitor, yet not where Windows puts minimized windows.
const PARKED: i32 = -20000;

fn responds(window: HWND) -> bool {
    ask(window, WM_NULL, LPARAM(0))
}

fn position(window: HWND, [x, y, w, h]: [i32; 4]) -> bool {
    let flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_ASYNCWINDOWPOS;
    // SAFETY: this only requests a position. ASYNC avoids waiting for the application.
    unsafe { SetWindowPos(window, None, x, y, w, h, flags) }.is_ok()
}

fn raise(window: HWND) {
    // SAFETY: this only changes z-order, for a validated handle and without activation.
    let _ = unsafe { SetWindowPos(window, Some(HWND_TOP), 0, 0, 0, 0, KEEP) };
}

fn link(window: HWND, owner: Option<HWND>) {
    let owner = owner.map_or(0, |owner| owner.0 as isize);
    // SAFETY: GWLP_HWNDPARENT on a top-level window sets its owner, not a parent. Windows
    // clears the link if the owner goes away, and the owned window survives.
    unsafe { SetWindowLongPtrW(window, GWLP_HWNDPARENT, owner) };
}

/// Bring back windows parked by a deck that died.
pub(super) fn unpark(pids: &[usize]) {
    top_level(|window| {
        let r = rect(window);
        if r.left == PARKED && r.top == PARKED && pids.contains(&(focus::pid(window) as usize)) {
            position(window, [80, 80, r.right - r.left, r.bottom - r.top]);
        }
    });
}

fn adopt(window: HWND) -> Docked {
    // SAFETY: User32 validates the handle.
    if unsafe { IsZoomed(window) }.as_bool() {
        // SAFETY: asynchronous show commands never wait for the application.
        let _ = unsafe { ShowWindowAsync(window, SW_RESTORE) };
    }
    let original = rect(window);
    let mut top = POINT::default();
    // SAFETY: top is writable. On failure it stays at the origin.
    let _ = unsafe { ClientToScreen(window, &mut top) };
    // Browsers and editors draw their own title bar, starting near the window's top edge.
    let standard =
        style(window) & WS_CAPTION.0 as isize == WS_CAPTION.0 as isize && top.y - original.top > 16;
    let frame = if standard { style(window) & FRAME } else { 0 };
    if frame != 0 {
        restyle(window, style(window) & !frame);
    }
    Docked {
        frame,
        original,
        asked: None,
        parked: false,
        owner: None,
    }
}

// shortcut: a crash leaves standard windows without a title bar until they restart.
// Move frame restoration into the watchdog if that happens in practice.
fn restyle(window: HWND, style: isize) {
    // SAFETY: style bits contain no pointers, and the caller checked that the window responds.
    unsafe {
        SetWindowLongPtrW(window, GWL_STYLE, style);
        let _ = SetWindowPos(
            window,
            None,
            0,
            0,
            0,
            0,
            KEEP | SWP_NOZORDER | SWP_FRAMECHANGED,
        );
    }
}

impl Drop for Dock {
    fn drop(&mut self) {
        for (id, docked) in &self.windows {
            let window = hwnd(*id);
            if responds(window) {
                if docked.owner.is_some() {
                    link(window, None);
                }
                if docked.frame != 0 {
                    restyle(window, style(window) | docked.frame);
                }
            }
            let r = docked.original;
            position(window, [r.left, r.top, r.right - r.left, r.bottom - r.top]);
        }
    }
}
