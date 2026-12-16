//! Each helper is another copy of this test executable. No third-party apps are touched.
#![forbid(unsafe_code)]

use oxdeck_core::{AppCard, DeckConfig};
use oxdeck_pal::{NativeContainer, ProcessContainer};
use std::{
    env, fs,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn fixture() -> TestResult {
    let Ok(role) = env::var("OXDECK_TEST_ROLE") else {
        return Ok(());
    };
    if role == "parent" {
        // The parent deliberately exits before the descendant.
        let _child = Command::new(env::current_exe()?)
            .args(["--exact", "fixture"])
            .env("OXDECK_TEST_ROLE", "descendant")
            .spawn()?;
        return Ok(());
    }
    fs::write("ready", role)?;
    let start = Instant::now();
    while !Path::new("release").exists() && start.elapsed() < Duration::from_secs(10) {
        thread::sleep(Duration::from_millis(20));
    }
    fs::write("finished", "ok")?;
    Ok(())
}

fn launch(dir: &Path, role: &str) -> Result<NativeContainer, Box<dyn std::error::Error>> {
    let mut card = AppCard::new(DeckConfig::default().workspaces[0].id, env::current_exe()?);
    card.working_dir = Some(dir.into());
    card.args = vec!["--exact".into(), "fixture".into()];
    card.env_vars.insert("OXDECK_TEST_ROLE".into(), role.into());
    let container = NativeContainer::launch(&card)?;
    wait_for(|| dir.join("ready").exists())?;
    Ok(container)
}

fn wait_for(mut ready: impl FnMut() -> bool) -> TestResult {
    let start = Instant::now();
    while !ready() {
        if start.elapsed() > Duration::from_secs(6) {
            return Err("fixture timeout".into());
        }
        thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

#[test]
fn detach_leaves_child_running() -> TestResult {
    let dir = tempfile::tempdir()?;
    let app = launch(dir.path(), "detached")?;
    drop(app);
    fs::write(dir.path().join("release"), "")?;
    wait_for(|| dir.path().join("finished").exists())
}

#[test]
fn stop_contains_descendants_and_isolates_duplicate_profiles() -> TestResult {
    let a = tempfile::tempdir()?;
    let b = tempfile::tempdir()?;
    let mut group = launch(a.path(), "parent")?;
    let mut separate = launch(b.path(), "other")?;
    assert_eq!(fs::read_to_string(a.path().join("ready"))?, "descendant");
    assert!(group.is_running()?);
    use oxdeck_pal::TelemetryProvider;
    let sample = group.sample()?;
    assert!(sample.process_count >= 2 && sample.ram_bytes > 0);
    assert!(sample.cpu_percent.is_finite());
    group.stop()?;
    wait_for(|| matches!(group.is_running(), Ok(false)))?;
    assert!(separate.is_running()?);
    fs::write(b.path().join("release"), "")?;
    wait_for(|| matches!(separate.is_running(), Ok(false)))?;
    assert!(b.path().join("finished").is_file());
    assert!(!a.path().join("finished").exists());
    Ok(())
}

#[cfg(windows)]
#[test]
fn shell_icon_decodes_to_visible_rgba() -> TestResult {
    use oxdeck_pal::IconExtractor;
    let app = std::path::PathBuf::from(env::var_os("SystemRoot").ok_or("missing SystemRoot")?)
        .join("System32/cmd.exe");
    let icon = NativeContainer::icon(&app)?;
    assert_eq!(icon.rgba.len(), icon.size[0] * icon.size[1] * 4);
    assert!(icon.rgba.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
    Ok(())
}

#[cfg(windows)]
#[test]
fn terminal_runs_commands_inside_the_job() -> TestResult {
    use oxdeck_pal::TelemetryProvider;
    let app = std::path::PathBuf::from(env::var_os("SystemRoot").ok_or("missing SystemRoot")?)
        .join("System32/cmd.exe");
    let ws = DeckConfig::default().workspaces[0].id;
    let mut card = AppCard::new(ws, app);
    card.terminal = true;
    card.args = vec!["/d".into(), "/q".into()];
    let mut group = NativeContainer::launch(&card)?;
    let terminal = group.terminal().ok_or("missing terminal")?.clone();
    terminal.resize(60, 10, [8, 16]);
    terminal.input(b"echo ox%OS%\r".to_vec());
    let shows = |text: &str| {
        let lines = terminal.screen().lines;
        assert!(lines.iter().all(|line| line.len() == lines[0].len()));
        lines.iter().any(|line| {
            let line: String = line.iter().map(|cell| cell.c).collect();
            line.trim_end() == text
        })
    };
    wait_for(|| shows("oxWindows_NT"))?;
    assert_eq!(terminal.screen().lines.len(), 10);
    assert!(group.is_running()? && group.sample()?.process_count >= 1);
    terminal.input(b"exit\r".to_vec());
    wait_for(|| matches!(group.is_running(), Ok(false)))
}
