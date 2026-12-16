use super::{Arrangement, Command, EngineError, Snapshot};
use oxdeck_core::{AppCard, AppLifecycleState as State, ConfigStore, DeckConfig};
use oxdeck_pal::{
    Governor, IconExtractor, PalError, Supervisor, resolve_application, terminal::is_console,
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use uuid::Uuid;

type Result<T> = std::result::Result<T, EngineError>;

pub(super) struct Deck<C> {
    store: ConfigStore,
    pub(super) containers: HashMap<Uuid, C>,
    pub(super) supervisor: Supervisor,
    pub(super) deadlines: HashMap<Uuid, tokio::time::Instant>,
    pub(super) visible: HashSet<Uuid>,
    pub view: Snapshot,
}

impl<C: Governor + IconExtractor> Deck<C> {
    pub fn load(store: ConfigStore) -> Result<Self> {
        let config = store.load()?;
        let selected = config
            .workspaces
            .first()
            .ok_or(EngineError::Action("No workspace"))?
            .id;
        Ok(Self {
            store,
            containers: HashMap::new(),
            supervisor: Supervisor::default(),
            deadlines: HashMap::new(),
            visible: HashSet::new(),
            view: Snapshot {
                config: Arc::new(config),
                selected,
                running: HashMap::new(),
                telemetry: HashMap::new(),
                memory_load: None,
                windows: HashMap::new(),
                terminals: HashMap::new(),
                focused: None,
                ipc_error: None,
                shortcut_error: None,
                icons: HashMap::new(),
                completed: 0,
                error: None,
                monitor_error: None,
                notices: HashMap::new(),
                hook_error: None,
            },
        })
    }

    pub fn refresh_icons(&mut self) {
        let cards = &self.view.config.cards;
        self.view
            .icons
            .retain(|path, _| cards.iter().any(|c| c.executable_path == *path));
        for card in cards {
            let path = &card.executable_path;
            // Executables without embedded icons use a monogram in the UI.
            if !self.view.icons.contains_key(path)
                && let Ok(icon) = C::icon(path)
            {
                self.view.icons.insert(path.clone(), Arc::new(icon));
            }
        }
    }

    fn commit(&mut self, config: DeckConfig) -> Result<()> {
        self.store.save(&config)?;
        self.view.config = Arc::new(config);
        self.refresh_icons();
        Ok(())
    }

    pub fn execute(&mut self, cmd: Command) -> Result<()> {
        use Command::*;
        let config = &self.view.config;
        match cmd {
            Import(ws, paths) => {
                let mut next = (**config).clone();
                for path in paths {
                    resolve_application(&path)?;
                    let terminal = is_console(&path);
                    next.cards.push(AppCard {
                        terminal,
                        ..AppCard::new(ws, path)
                    });
                }
                self.commit(next)
            }
            AddProfile(card) => {
                resolve_application(&card.executable_path)?;
                let mut next = (**config).clone();
                next.cards.push(card);
                self.commit(next)
            }
            SaveProfile(card) => {
                let id = card.id;
                let mut next = (**config).clone();
                let entry = next
                    .cards
                    .iter_mut()
                    .find(|c| c.id == card.id && c.workspace_id == card.workspace_id)
                    .ok_or(EngineError::Action("Unknown profile"))?;
                if entry.executable_path != card.executable_path {
                    return Err(EngineError::Action(
                        "Drop a new application to change the executable",
                    ));
                }
                *entry = card;
                self.commit(next)?;
                self.reset_idle(id);
                Ok(())
            }
            RemoveProfile(id) => {
                if self.containers.contains_key(&id) {
                    return Err(EngineError::Action("Stop the profile before removing it"));
                }
                let mut next = (**config).clone();
                next.cards.retain(|c| c.id != id);
                for ws in &mut next.workspaces {
                    ws.layout = ws
                        .layout
                        .take()
                        .and_then(|l| l.retain_apps(&|app| app != id));
                }
                self.commit(next)
            }
            EnableHotkeys(enabled) => {
                let mut next = (**config).clone();
                next.global_hotkeys = enabled;
                self.commit(next)
            }
            SaveWorkspace(mut ws) => {
                let mut next = (**config).clone();
                let id = ws.id;
                let creating = !next.workspaces.iter().any(|w| w.id == id);
                if let Some(entry) = next.workspaces.iter_mut().find(|w| w.id == id) {
                    // The dialog may hold an older pane tree.
                    ws.layout = entry.layout.take();
                    *entry = ws;
                } else {
                    next.workspaces.push(ws);
                }
                self.commit(next)?;
                if creating {
                    self.view.selected = id;
                }
                let config = Arc::clone(&self.view.config);
                for card in config.cards.iter().filter(|c| c.workspace_id == id) {
                    self.reset_idle(card.id);
                }
                Ok(())
            }
            LaunchApp(id) => {
                if self.containers.contains_key(&id) {
                    return Err(EngineError::Action("This profile is already running"));
                }
                let card = config
                    .cards
                    .iter()
                    .find(|c| c.id == id)
                    .ok_or(EngineError::Action("Unknown profile"))?;
                let mut state = State::Stopped;
                state.transition(State::Active)?;
                self.view.notices.remove(&id);
                let mut container = C::launch(card)?;
                if C::CAN_FREEZE
                    && let Err(e) = container.sample_activity()
                {
                    self.view.notices.insert(id, e.to_string());
                }
                // Prime the CPU counter so the first published interval has a baseline.
                let _ = container.sample();
                if let Some(terminal) = container.terminal() {
                    self.view.terminals.insert(id, terminal.clone());
                }
                self.containers.insert(id, container);
                self.view.running.insert(id, state);
                Ok(())
            }
            StopApp(id) => {
                self.foreground(id)?;
                self.containers
                    .get_mut(&id)
                    .ok_or(EngineError::Action("Profile is stopped"))?
                    .stop()?;
                self.reap();
                Ok(())
            }
            FocusApp(id) => self.window(id, true),
            MinimizeApp(id) => self.window(id, false),
            ToggleFreeze(id) => self.toggle(id),
            SwitchWorkspace(ws) => {
                if !config.workspaces.iter().any(|w| w.id == ws) {
                    return Err(EngineError::Action("Unknown workspace"));
                }
                self.view.selected = ws;
                if C::CAN_DOCK {
                    // The UI places and parks docked windows itself.
                    return Ok(());
                }
                let cards = Arc::clone(config);
                let mut failure = None;
                // Hide old windows before raising the new workspace.
                for focus in [false, true] {
                    for card in &cards.cards {
                        let target = card.workspace_id == ws;
                        if target != focus || !self.containers.contains_key(&card.id) {
                            continue;
                        }
                        match self.window(card.id, focus) {
                            Ok(()) | Err(EngineError::Native(PalError::NoWindow)) => {}
                            Err(e) => {
                                failure.get_or_insert(e);
                            }
                        }
                    }
                }
                failure.map_or(Ok(()), Err)
            }
        }
    }

    fn window(&mut self, id: Uuid, focus: bool) -> Result<()> {
        if focus {
            self.foreground(id)?;
        } else {
            self.background(id)?;
            if self.suspended(id) {
                return Ok(());
            }
        }
        let app = self
            .containers
            .get_mut(&id)
            .ok_or(EngineError::Action("Profile is stopped"))?;
        if focus {
            app.focus()?;
        } else {
            app.minimize()?;
        }
        Ok(())
    }

    pub fn reap(&mut self) -> bool {
        let mut error = None;
        let before = self.containers.len();
        self.containers.retain(|id, app| match app.is_running() {
            Ok(true) => true,
            Ok(false) => {
                self.deadlines.remove(id);
                self.view.telemetry.remove(id);
                self.view.windows.remove(id);
                let terminal = self.view.terminals.remove(id).is_some();
                self.view.notices.remove(id);
                if app.quit_early() {
                    self.view.notices.insert(
                        *id,
                        if terminal {
                            "The command ended right away. Check its path and arguments."
                        } else {
                            "Closed right away. If it is already open outside Oxdeck, close it there first."
                        }
                        .into(),
                    );
                }
                if let Some(mut state) = self.view.running.remove(id)
                    && let Err(e) = state.transition(State::Stopped)
                {
                    error = Some(e.to_string());
                }
                false
            }
            Err(e) => {
                error = Some(e.to_string());
                true
            }
        });
        let changed = error != self.view.monitor_error || before != self.containers.len();
        self.view.monitor_error = error;
        changed | self.find_windows(false) | self.check_recovery()
    }

    /// Look for missing main windows, or refresh all of them.
    pub(super) fn find_windows(&mut self, refresh: bool) -> bool {
        if !C::CAN_DOCK {
            return false;
        }
        let mut changed = false;
        for (id, app) in &mut self.containers {
            if !refresh && self.view.windows.contains_key(id) {
                continue;
            }
            // A failed lookup is retried on the next tick.
            let window = app.window().unwrap_or(None);
            if self.view.windows.get(id) != window.as_ref() {
                changed = true;
                match window {
                    Some(window) => self.view.windows.insert(*id, window),
                    None => self.view.windows.remove(id),
                };
            }
        }
        changed
    }

    pub fn arrange(&mut self, next: Arrangement) -> Result<()> {
        let before = std::mem::replace(&mut self.visible, next.visible);
        let ids: Vec<_> = self.containers.keys().copied().collect();
        let mut result = Ok(());
        for id in ids {
            let change = match (before.contains(&id), self.visible.contains(&id)) {
                (false, true) => self.foreground(id),
                (true, false) if self.view.focused != Some(id) => self.background(id),
                _ => Ok(()),
            };
            result = result.and(change);
        }
        let mut config = (*self.view.config).clone();
        for ws in &mut config.workspaces {
            ws.layout = next.layouts.get(&ws.id).cloned();
        }
        if config != *self.view.config {
            self.commit(config)?;
        }
        result
    }
}
