//! Serial deck owner with a bounded inbox and immutable UI snapshots.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod deck;
pub mod ipc;
mod policy;

use oxdeck_core::{
    AppCard, AppLifecycleState, ConfigError, ConfigStore, DeckConfig, InvalidTransition, Workspace,
    layout::Pane,
};
use oxdeck_pal::terminal::Terminal;
use oxdeck_pal::{
    ActivityHook, AppWindow, FocusHook, Icon, NativeContainer, PalError, WindowOrchestrator,
};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};
use thiserror::Error;
use tokio::{
    runtime::Builder,
    sync::{mpsc, watch},
    time,
};
use uuid::Uuid;

/// Whether application windows can be placed over panes on this platform.
pub const CAN_DOCK: bool = <NativeContainer as WindowOrchestrator>::CAN_DOCK;

/// What the UI currently shows. Only the latest value matters.
#[derive(Clone, Default, PartialEq)]
pub struct Arrangement {
    /// Pane trees by workspace. Workspaces without an entry have no panes.
    pub layouts: HashMap<Uuid, Pane>,
    /// Applications visible in a pane. They are neither throttled nor frozen.
    pub visible: HashSet<Uuid>,
}

/// Commands never accept arbitrary PIDs or handles.
pub enum Command {
    /// Add a batch of dropped files as separate profiles.
    Import(Uuid, Vec<PathBuf>),
    /// Add one complete profile.
    AddProfile(AppCard),
    /// Save a profile for its next launch.
    SaveProfile(AppCard),
    /// Remove a stopped card.
    RemoveProfile(Uuid),
    /// Create or rename a workspace.
    SaveWorkspace(Workspace),
    /// Enable or release all configured shortcuts.
    EnableHotkeys(bool),
    /// Start one stopped profile.
    LaunchApp(Uuid),
    /// Restore application windows.
    FocusApp(Uuid),
    /// Minimize application windows.
    MinimizeApp(Uuid),
    /// Guarded manual suspension or immediate resume.
    ToggleFreeze(Uuid),
    /// Explicitly terminate a running profile and its descendants.
    StopApp(Uuid),
    /// Minimize other workspaces and restore the selected one.
    SwitchWorkspace(Uuid),
}

/// Immutable view published after commands and observed process exits.
#[derive(Clone)]
pub struct Snapshot {
    /// Most recent successfully committed configuration.
    pub config: Arc<DeckConfig>,
    /// Selected workspace.
    pub selected: Uuid,
    /// Only running profiles have entries.
    pub running: HashMap<Uuid, AppLifecycleState>,
    /// Latest complete measurement for each live group.
    pub telemetry: HashMap<Uuid, oxdeck_core::TelemetrySnapshot>,
    /// System physical memory in use, percent. Sampled while any profile runs.
    pub memory_load: Option<u8>,
    /// Main windows that can be placed over panes.
    pub windows: HashMap<Uuid, AppWindow>,
    /// Running built-in terminals.
    pub terminals: HashMap<Uuid, Terminal>,
    /// Application in the foreground, if it belongs to the deck.
    pub focused: Option<Uuid>,
    /// Native icon cache shared across duplicate profiles.
    pub icons: HashMap<PathBuf, Arc<Icon>>,
    /// Number of commands completed, including rejected requests.
    pub completed: u64,
    /// Outcome of the most recent command.
    pub error: Option<String>,
    /// Latest failure while checking the live containers.
    pub monitor_error: Option<String>,
    /// Per-card safety decisions and policy failures.
    pub notices: HashMap<Uuid, String>,
    /// Failure to start the companion endpoint.
    pub ipc_error: Option<String>,
    /// Last global shortcut failure.
    pub shortcut_error: Option<String>,
    /// Persistent focus subscription failure, if any.
    pub hook_error: Option<String>,
}

impl Snapshot {
    /// Sum complete samples only, never present a partial workspace as the total.
    pub fn total(&self, id: Uuid) -> Option<oxdeck_core::TelemetrySnapshot> {
        self.config
            .cards
            .iter()
            .filter(|c| c.workspace_id == id && self.running.contains_key(&c.id))
            .try_fold(oxdeck_core::TelemetrySnapshot::default(), |mut sum, c| {
                let s = self.telemetry.get(&c.id)?;
                sum.ram_bytes = sum.ram_bytes.saturating_add(s.ram_bytes);
                sum.cpu_percent += s.cpu_percent;
                sum.process_count = sum.process_count.saturating_add(s.process_count);
                sum.is_audio_active |= s.is_audio_active;
                Some(sum)
            })
    }
}

/// Orchestration or transport failure.
#[derive(Debug, Error)]
pub enum EngineError {
    /// OS operation failed.
    #[error(transparent)]
    Native(#[from] PalError),
    /// Durable configuration could not be loaded or saved.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// Invalid state transition.
    #[error(transparent)]
    Transition(#[from] InvalidTransition),
    /// Invalid action in the current deck.
    #[error("{0}")]
    Action(&'static str),
    /// Background worker could not start.
    #[error("Could not start the engine: {0}")]
    Startup(#[from] io::Error),
}

/// UI endpoint. Sending never waits for native calls, disk or the command queue.
pub struct Engine {
    sender: Option<mpsc::Sender<Command>>,
    updates: watch::Receiver<Arc<Snapshot>>,
    shortcut: watch::Sender<u8>,
    arrangement: watch::Sender<Arrangement>,
    worker: Option<thread::JoinHandle<()>>,
    // Released after Drop has joined the worker and its last save.
    _lock: File,
}

/// Two decks on one file would overwrite each other's saves. The OS frees the lock on a crash.
fn lock(path: &Path) -> Result<File, EngineError> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(EngineError::Action("Oxdeck is already open.")),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

enum Event {
    Remote(ipc::Message),
    Shortcut(u8),
    Request(Command),
    CheckProcesses,
    Focus(u32),
    Arrange,
    Sample,
    Idle,
}

impl Engine {
    /// Load the deck, then run OS work on a dedicated thread. Wake the UI on changes.
    pub fn start(
        store: ConfigStore,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, EngineError> {
        let path = store.path().to_owned();
        let lock = lock(&path)?;
        let mut deck = deck::Deck::<NativeContainer>::load(store)?;
        let runtime = Builder::new_current_thread().enable_all().build()?;
        let (shortcut, mut shortcuts) = watch::channel(0);
        let (arrangement, mut arranged) = watch::channel(Arrangement::default());
        let (client, mut requests) = mpsc::channel(4);
        let (sender, mut commands) = mpsc::channel(32);
        let (publish, updates) = watch::channel(Arc::new(deck.view.clone()));
        let worker = thread::Builder::new()
            .name("oxdeck-engine".into())
            .spawn(move || {
                let _guard=runtime.enter();
                deck.view.ipc_error=ipc::listen(&path,client).err().map(|e|format!("CLI unavailable: {e}"));
                drop(_guard);
                let (focused, mut focus) = watch::channel(0u32);
                let hook = FocusHook::subscribe(move |pid| { focused.send_replace(pid); });
                deck.view.hook_error = hook.as_ref().err().map(|e| format!("Automatic focus unavailable: {e}"));
                let mut listening = hook.is_ok();
                deck.refresh_icons();
                publish.send_replace(Arc::new(deck.view.clone()));
                wake();
                let mut timer =
                    runtime.block_on(async { time::interval(Duration::from_millis(500)) });
                timer.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
                let mut sample = runtime.block_on(async { time::interval(Duration::from_secs(2)) });
                sample.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
                loop {
                    // Only waits run on Tokio. Synchronous OS and file calls run outside
                    // block_on so neither the renderer nor a Tokio executor is blocked.
                    let deadline = deck.deadlines.values().min().copied();
                    let event = runtime.block_on(async {
                        tokio::select! {
                            Some(message)=requests.recv()=>Some(Event::Remote(message)),
                            Ok(())=shortcuts.changed()=>Some(Event::Shortcut(*shortcuts.borrow_and_update())),
                            command = commands.recv() => command.map(Event::Request),
                            Ok(()) = arranged.changed() => Some(Event::Arrange),
                            changed = focus.changed(), if listening => {
                                listening = changed.is_ok();
                                Some(Event::Focus(if listening { *focus.borrow_and_update() } else { 0 }))
                            },
                            _ = sample.tick(), if !deck.view.running.is_empty() => Some(Event::Sample),
                            _ = time::sleep_until(deadline.unwrap_or_else(time::Instant::now)), if deadline.is_some() => Some(Event::Idle),
                            _ = timer.tick(), if !deck.view.running.is_empty() => Some(Event::CheckProcesses),
                        }
                    });
                    match event {
                        None => {
                            // The last divider or tab change may still be waiting.
                            if arranged.has_changed().is_ok_and(|changed| changed)
                                && let Err(e) = deck.arrange(arranged.borrow().clone())
                            {
                                eprintln!("Could not save the layout: {e}");
                            }
                            break;
                        }
                        Some(Event::Arrange) => {
                            let next = arranged.borrow_and_update().clone();
                            deck.view.error = deck.arrange(next).err().map(|e| e.to_string());
                        }
                        Some(Event::Remote((request,reply)))=>{
                            if reply.is_closed(){continue}
                            let response=deck.remote(request);
                            publish.send_replace(Arc::new(deck.view.clone()));
                            wake();
                            let _=reply.send(response);
                            continue
                        }
                        Some(Event::Shortcut(slot))=>{
                            let config=&deck.view.config;
                            if !config.global_hotkeys{continue}
                            let Some(id)=config.workspaces.iter().find(|w|w.hotkey_slot==Some(slot)).map(|w|w.id) else {continue};
                            deck.view.shortcut_error=deck.execute(Command::SwitchWorkspace(id)).err().map(|e|e.to_string());
                        }
                        Some(Event::Request(command)) => {
                            deck.view.error = deck.execute(command).err().map(|e| e.to_string());
                            deck.view.completed += 1;
                        }
                        Some(Event::CheckProcesses) if !deck.reap() => continue,
                        Some(Event::CheckProcesses) => {}
                        Some(Event::Focus(pid)) => {
                            if !listening { deck.view.hook_error = Some("Focus monitoring stopped".into()); }
                            if !deck.on_focus(pid) && listening { continue; }
                        }
                        Some(Event::Sample) => { if !deck.sample() { continue; } }
                        Some(Event::Idle) => deck.idle(),
                    }
                    publish.send_replace(Arc::new(deck.view.clone()));
                    wake();
                }
            })?;
        Ok(Self {
            sender: Some(sender),
            shortcut,
            arrangement,
            updates,
            worker: Some(worker),
            _lock: lock,
        })
    }

    /// Forward the latest global shortcut without waiting for the UI to redraw.
    pub fn shortcuts(&self) -> impl Fn(u8) + Send + Sync + 'static + use<> {
        let tx = self.shortcut.clone();
        move |slot| {
            tx.send_replace(slot);
        }
    }

    /// Publish the visible panes. Saves changed layouts without blocking the UI.
    pub fn arrange(&self, next: Arrangement) {
        self.arrangement.send_replace(next);
    }

    /// Queue a request, reporting backpressure instead of dropping it silently.
    pub fn send(&self, cmd: Command) -> Result<(), EngineError> {
        let closed = EngineError::Action("Engine disconnected");
        self.sender
            .as_ref()
            .ok_or(closed)?
            .try_send(cmd)
            .map_err(|e| match e {
                mpsc::error::TrySendError::Closed(_) => EngineError::Action("Engine disconnected"),
                mpsc::error::TrySendError::Full(_) => {
                    EngineError::Action("Engine busy. Try again.")
                }
            })
    }

    /// Borrow the latest value only long enough to clone its shared pointer.
    pub fn snapshot(&self) -> Arc<Snapshot> {
        Arc::clone(&self.updates.borrow())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // Drain acknowledged UI requests and release all native guards before exit.
        self.sender.take();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            eprintln!("Oxdeck engine stopped unexpectedly");
        }
    }
}
