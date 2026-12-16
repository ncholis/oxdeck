use super::*;
use oxdeck_core::DeckConfig;
use std::{
    env, fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
        WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    },
    core::w,
};

#[test]
fn window_fixture() -> Result<()> {
    if env::var_os("OXDECK_WINDOW_FIXTURE").is_none() {
        return Ok(());
    }
    // SAFETY: STATIC is a built-in class, both strings are static, and there is
    // no custom window procedure or user data. This thread owns the test window.
    let window = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("Oxdeck test"),
            WS_VISIBLE | WS_OVERLAPPEDWINDOW,
            -10000,
            -10000,
            120,
            80,
            None,
            None,
            None,
            None,
        )?
    };
    fs::write("ready", "")?;
    let start = Instant::now();
    let mut minimized = false;
    while start.elapsed() < Duration::from_secs(10) {
        let mut msg = MSG::default();
        // SAFETY: PeekMessageW writes to local MSG and DispatchMessageW receives only
        // messages removed from this thread's own queue by the immediately prior call.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        // SAFETY: this thread owns window and has not destroyed it.
        if unsafe { IsIconic(window) }.as_bool() {
            if !minimized {
                fs::write("minimized", "")?;
            }
            minimized = true;
        } else if minimized {
            fs::write("restored", "")?;
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    // SAFETY: the window is destroyed exactly once by its creating thread.
    unsafe { DestroyWindow(window)? };
    Ok(())
}

fn wait_for(path: &Path) -> Result<()> {
    let start = Instant::now();
    while !path.is_file() {
        if start.elapsed() > Duration::from_secs(3) {
            return Err(io::Error::other(format!("Missing marker: {}", path.display())).into());
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

#[test]
fn job_windows_minimize_and_restore() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut card = AppCard::new(DeckConfig::default().workspaces[0].id, env::current_exe()?);
    card.working_dir = Some(dir.path().into());
    card.args = vec!["--exact".into(), "win::tests::window_fixture".into()];
    card.env_vars
        .insert("OXDECK_WINDOW_FIXTURE".into(), "1".into());
    let mut job = WinJobContainer::launch(&card)?;
    wait_for(&dir.path().join("ready"))?;
    job.minimize()?;
    wait_for(&dir.path().join("minimized"))?;
    // Windows may refuse foreground privilege to a background test runner.
    match job.focus() {
        Ok(()) | Err(PalError::WindowDenied) => {}
        Err(e) => return Err(e),
    }
    wait_for(&dir.path().join("restored"))
}
