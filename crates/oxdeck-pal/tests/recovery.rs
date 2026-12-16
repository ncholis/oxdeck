//! Exercise real process death using only a temporary controller and its own fixture.
#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use oxdeck_core::{AppCard, DeckConfig};
    use oxdeck_pal::{Governor, NativeContainer, ProcessContainer, SafetyInspector, Supervisor};
    use std::{
        env, fs,
        path::Path,
        process::Command,
        thread,
        time::{Duration, Instant},
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetPriorityClass, NORMAL_PRIORITY_CLASS,
    };

    fn wait(path: &Path) -> std::io::Result<()> {
        let start = Instant::now();
        while !path.exists() {
            if start.elapsed() > Duration::from_secs(12) {
                return Err(std::io::Error::other(format!(
                    "Timeout waiting for {}",
                    path.display()
                )));
            }
            thread::sleep(Duration::from_millis(25));
        }
        Ok(())
    }

    let executable = env::current_exe()?;
    match env::args().nth(1).as_deref() {
        Some("--oxdeck-recovery") => oxdeck_pal::run_watchdog()?,
        Some("fixture") => {
            fs::write("ready", "")?;
            wait(Path::new("release"))?;
            fs::write("resumed", "")?;
            let start = Instant::now();
            loop {
                // SAFETY: this pseudo-handle always identifies the current fixture process.
                if unsafe { GetPriorityClass(GetCurrentProcess()) } == NORMAL_PRIORITY_CLASS.0 {
                    fs::write("restored", "")?;
                    break;
                }
                if start.elapsed() > Duration::from_secs(3) {
                    return Err("priority not restored".into());
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
        Some("controller") => {
            let mut card = AppCard::new(DeckConfig::default().workspaces[0].id, executable);
            card.args.push("fixture".into());
            let mut supervisor = Supervisor::default();
            let mut job = NativeContainer::launch(&card)?;
            wait(Path::new("ready"))?;
            job.background(&mut supervisor)?;
            job.sample_activity()?;
            thread::sleep(Duration::from_secs(1));
            if job.safe_to_freeze()? {
                job.freeze()?;
                fs::write("frozen", "")?;
            } else {
                eprintln!("No safe freeze on this desktop. Checking Eco recovery only.");
            }
            fs::write("armed", "")?;
            thread::sleep(Duration::from_secs(12));
        }
        _ => {
            let temp = tempfile::tempdir()?;
            let root = temp.path();
            let mut controller = Command::new(executable)
                .arg("controller")
                .current_dir(root)
                .spawn()?;
            wait(&root.join("armed"))?;
            let frozen = root.join("frozen").exists();
            if frozen {
                fs::write(root.join("release"), "")?;
                thread::sleep(Duration::from_millis(250));
                assert!(!root.join("resumed").exists());
            }
            controller.kill()?;
            controller.wait()?;
            if !frozen {
                fs::write(root.join("release"), "")?;
            }
            wait(&root.join("restored"))?;
            println!("Watchdog restored priority after hard kill. Tested suspended job: {frozen}");
        }
    }
    Ok(())
}
