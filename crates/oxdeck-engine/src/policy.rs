use super::{EngineError, deck::Deck};
use oxdeck_core::AppLifecycleState as State;
use oxdeck_pal::{Governor, IconExtractor};
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, EngineError>;

impl<C: Governor + IconExtractor> Deck<C> {
    pub(super) fn suspended(&self, id: Uuid) -> bool {
        matches!(
            self.view.running.get(&id),
            Some(State::Frozen | State::Reclaimed)
        )
    }

    pub(super) fn reset_idle(&mut self, id: Uuid) {
        self.deadlines.remove(&id);
        if !C::CAN_FREEZE
            || self.view.hook_error.is_some()
            || self.view.running.get(&id) != Some(&State::Background)
        {
            return;
        }
        let config = &self.view.config;
        let Some(card) = config
            .cards
            .iter()
            .find(|c| c.id == id && c.auto_freeze_enabled)
        else {
            return;
        };
        let seconds = config
            .workspaces
            .iter()
            .find(|w| w.id == card.workspace_id)
            .and_then(|w| w.policy.idle_timeout_secs)
            .unwrap_or(config.idle_timeout_secs);
        if let Some(deadline) = Instant::now().checked_add(Duration::from_secs(seconds)) {
            self.deadlines.insert(id, deadline);
        }
    }

    pub(super) fn foreground(&mut self, id: Uuid) -> Result<()> {
        let app = self
            .containers
            .get_mut(&id)
            .ok_or(EngineError::Action("Profile is stopped"))?;
        app.activate()?;
        let state = self
            .view
            .running
            .get_mut(&id)
            .ok_or(EngineError::Action("Missing runtime state"))?;
        if *state != State::Active {
            state.transition(State::Active)?;
        }
        self.deadlines.remove(&id);
        self.view.notices.remove(&id);
        Ok(())
    }

    pub(super) fn background(&mut self, id: Uuid) -> Result<()> {
        if self.suspended(id) {
            return Ok(());
        }
        let app = self
            .containers
            .get_mut(&id)
            .ok_or(EngineError::Action("Profile is stopped"))?;
        if let Err(e) = app.background(&mut self.supervisor) {
            self.foreground(id)?;
            return Err(e.into());
        }
        let state = self
            .view
            .running
            .get_mut(&id)
            .ok_or(EngineError::Action("Missing runtime state"))?;
        if *state == State::Active {
            state.transition(State::Background)?;
            self.view.notices.remove(&id);
            self.reset_idle(id);
        }
        Ok(())
    }

    pub(super) fn on_focus(&mut self, pid: u32) -> bool {
        if pid == 0 {
            return self.restore_suspended();
        }
        let mut changed = false;
        let mut focused = None;
        let config = Arc::clone(&self.view.config);
        for card in &config.cards {
            let id = card.id;
            let Some(app) = self.containers.get(&id) else {
                continue;
            };
            let result = match app.contains_pid(pid) {
                Ok(true) => {
                    focused = Some(id);
                    self.foreground(id)
                }
                Ok(false)
                    if self.view.running.get(&id) == Some(&State::Active)
                        && !self.visible.contains(&id) =>
                {
                    self.background(id)
                }
                Ok(false) => continue,
                Err(e) => self.foreground(id).and(Err(e.into())),
            };
            if let Err(e) = result {
                self.view.notices.insert(id, e.to_string());
            }
            changed = true;
        }
        changed |= self.view.focused != focused;
        self.view.focused = focused;
        changed
    }

    pub(super) fn toggle(&mut self, id: Uuid) -> Result<()> {
        if self.suspended(id) {
            return self.foreground(id);
        }
        if !C::CAN_FREEZE || self.view.hook_error.is_some() {
            return Err(EngineError::Action("Safe freeze is unavailable"));
        }
        if self.visible.contains(&id) {
            return Err(EngineError::Action("Hide its pane before freezing"));
        }
        self.background(id)?;
        let app = self
            .containers
            .get_mut(&id)
            .ok_or(EngineError::Action("Profile is stopped"))?;
        if !app.safe_to_freeze()? {
            return Err(EngineError::Action(
                "Kept in Eco. Waiting for idle CPU, quiet I/O, no audio and background focus.",
            ));
        }
        app.freeze()?;
        self.view
            .running
            .get_mut(&id)
            .ok_or(EngineError::Action("Missing runtime state"))?
            .transition(State::Frozen)?;
        self.deadlines.remove(&id);
        self.view.notices.remove(&id);
        Ok(())
    }

    pub(super) fn idle(&mut self) {
        let now = Instant::now();
        let due: Vec<_> = self
            .deadlines
            .iter()
            .filter_map(|(&id, &time)| (time <= now).then_some(id))
            .collect();
        for id in due {
            self.deadlines.remove(&id);
            if let Err(e) = self.toggle(id) {
                self.view.notices.insert(id, e.to_string());
                if self.view.running.get(&id) == Some(&State::Background)
                    && self.view.hook_error.is_none()
                {
                    self.deadlines
                        .insert(id, Instant::now() + Duration::from_secs(2));
                }
            }
        }
    }

    pub(super) fn sample(&mut self) -> bool {
        let config = Arc::clone(&self.view.config);
        let load = C::memory_load();
        self.view.memory_load = load.as_ref().ok().copied();
        let pressure = (C::CAN_FREEZE
            && self
                .view
                .running
                .values()
                .any(|state| *state == State::Frozen))
        .then_some(load);
        let mut changed = self.find_windows(true);
        for card in &config.cards {
            let id = card.id;
            let Some(&state) = self.view.running.get(&id) else {
                continue;
            };
            if let Some(app) = self.containers.get_mut(&id) {
                match app.sample() {
                    Ok(s) => {
                        self.view.telemetry.insert(id, s);
                    }
                    Err(_) => {
                        self.view.telemetry.remove(&id);
                    }
                }
                changed = true;
            }
            let result = match state {
                State::Active | State::Background => {
                    let result = if state == State::Background {
                        self.background(id)
                    } else {
                        Ok(())
                    };
                    result.and_then(|()| {
                        if C::CAN_FREEZE
                            && let Some(app) = self.containers.get_mut(&id)
                        {
                            app.sample_activity()?;
                        }
                        Ok(())
                    })
                }
                State::Frozen
                    if config
                        .workspaces
                        .iter()
                        .any(|w| w.id == card.workspace_id && w.policy.allow_reclaim) =>
                {
                    match &pressure {
                        Some(Ok(load)) if *load > config.ram_pressure_percent => self.trim(id),
                        Some(Err(e)) => {
                            self.view.notices.insert(id, e.to_string());
                            changed = true;
                            continue;
                        }
                        _ => continue,
                    }
                }
                State::Stopped | State::Frozen | State::Reclaimed => continue,
            };
            if let Err(e) = result {
                self.view.notices.insert(id, e.to_string());
                changed = true;
            }
            changed |= self.view.running.get(&id) != Some(&state);
        }
        changed
    }

    fn trim(&mut self, id: Uuid) -> Result<()> {
        let app = self
            .containers
            .get(&id)
            .ok_or(EngineError::Action("Profile is stopped"))?;
        app.reclaim()?;
        self.view
            .running
            .get_mut(&id)
            .ok_or(EngineError::Action("Missing runtime state"))?
            .transition(State::Reclaimed)?;
        self.view.notices.remove(&id);
        Ok(())
    }

    fn restore_suspended(&mut self) -> bool {
        let mut changed = false;
        for card in &Arc::clone(&self.view.config).cards {
            if self.suspended(card.id) {
                if let Err(e) = self.foreground(card.id) {
                    self.view.notices.insert(card.id, e.to_string());
                }
                changed = true;
            }
        }
        changed
    }

    pub(super) fn check_recovery(&mut self) -> bool {
        let mut changed = false;
        for card in &Arc::clone(&self.view.config).cards {
            let id = card.id;
            if self
                .containers
                .get(&id)
                .is_some_and(|app| !app.recovery_alive())
            {
                let message = match self.foreground(id) {
                    Ok(()) => "Watchdog exited. Restored normal scheduling.".into(),
                    Err(e) => e.to_string(),
                };
                self.view.notices.insert(id, message);
                changed = true;
            }
        }
        changed
    }
}
