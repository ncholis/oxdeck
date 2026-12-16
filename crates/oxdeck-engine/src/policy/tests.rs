use super::*;
use crate::Command;
use oxdeck_core::{AppCard, ConfigStore};
use oxdeck_pal::Result as NativeResult;
use oxdeck_pal::{
    Icon, PalError, ProcessContainer, SafetyInspector, Supervisor, WindowOrchestrator,
};
use std::path::Path;

#[derive(Default)]
struct Fake {
    safe: bool,
    frozen: bool,
    eco: bool,
    lost: bool,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.frozen = false;
        self.eco = false;
    }
}

impl IconExtractor for Fake {
    fn icon(_: &Path) -> NativeResult<Icon> {
        Err(PalError::Icon)
    }
}
impl WindowOrchestrator for Fake {
    fn focus(&mut self) -> NativeResult<()> {
        assert!(!self.frozen);
        Ok(())
    }
    fn minimize(&mut self) -> NativeResult<()> {
        Ok(())
    }
}
impl ProcessContainer for Fake {
    fn launch(_: &AppCard) -> NativeResult<Self> {
        Ok(Self::default())
    }
    fn is_running(&mut self) -> NativeResult<bool> {
        Ok(true)
    }
    fn stop(&mut self) -> NativeResult<()> {
        Ok(())
    }
}
impl SafetyInspector for Fake {
    fn sample_activity(&mut self) -> NativeResult<()> {
        Ok(())
    }
    fn safe_to_freeze(&self) -> NativeResult<bool> {
        Ok(self.safe)
    }
}
impl oxdeck_pal::TelemetryProvider for Fake {
    fn sample(&mut self) -> NativeResult<oxdeck_core::TelemetrySnapshot> {
        Ok(oxdeck_core::TelemetrySnapshot {
            ram_bytes: 256,
            process_count: 2,
            cpu_percent: 3.5,
            ..Default::default()
        })
    }
}
impl Governor for Fake {
    const CAN_FREEZE: bool = true;
    fn contains_pid(&self, pid: u32) -> NativeResult<bool> {
        Ok(pid == 42)
    }
    fn background(&mut self, _: &mut Supervisor) -> NativeResult<()> {
        self.eco = true;
        Ok(())
    }
    fn activate(&mut self) -> NativeResult<()> {
        self.eco = false;
        self.frozen = false;
        Ok(())
    }
    fn freeze(&mut self) -> NativeResult<()> {
        assert!(self.eco && self.safe);
        self.frozen = true;
        Ok(())
    }
    fn reclaim(&self) -> NativeResult<()> {
        assert!(self.frozen);
        Ok(())
    }
    fn memory_load() -> NativeResult<u8> {
        Ok(85)
    }
    fn recovery_alive(&self) -> bool {
        !self.lost
    }
}

#[test]
fn idle_guard_pressure_and_focus_are_ordered() -> std::result::Result<(), Box<dyn std::error::Error>>
{
    let dir = tempfile::tempdir()?;
    let mut deck = Deck::<Fake>::load(ConfigStore::at(dir.path().join("deck.json")))?;
    let ws = deck.view.selected;
    let exe = std::env::current_exe()?;
    deck.execute(Command::Import(ws, vec![exe.clone(), exe]))?;
    let mut card = deck.view.config.cards[0].clone();
    let id = card.id;
    card.auto_freeze_enabled = true;
    deck.execute(Command::SaveProfile(card))?;
    let other = deck.view.config.cards[1].id;
    deck.execute(Command::LaunchApp(id))?;
    deck.execute(Command::LaunchApp(other))?;
    deck.arrange(crate::Arrangement {
        visible: [id, other].into(),
        ..Default::default()
    })?;
    deck.on_focus(77);
    assert_eq!(deck.view.running[&id], State::Active);
    assert!(deck.execute(Command::ToggleFreeze(id)).is_err());
    deck.arrange(Default::default())?;
    assert_eq!(deck.view.running[&id], State::Background);
    assert!(deck.deadlines.contains_key(&id) && !deck.deadlines.contains_key(&other));
    deck.deadlines.insert(id, Instant::now());
    deck.idle();
    assert_eq!(deck.view.running[&id], State::Background);
    assert!(deck.view.notices.contains_key(&id));
    deck.containers.get_mut(&id).ok_or("missing profile")?.safe = true;
    deck.deadlines.insert(id, Instant::now());
    deck.idle();
    assert_eq!(deck.view.running[&id], State::Frozen);
    assert!(
        deck.remote(crate::ipc::Request::Freeze("Main".into()))
            .is_err()
    );
    assert_eq!(deck.view.running[&id], State::Frozen);
    let config = Arc::make_mut(&mut deck.view.config);
    config.workspaces[0].policy.allow_reclaim = true;
    deck.sample();
    assert_eq!(
        deck.view.total(deck.view.selected).map(|s| s.ram_bytes),
        Some(512)
    );
    assert_eq!(deck.view.running[&id], State::Frozen);
    Arc::make_mut(&mut deck.view.config).ram_pressure_percent = 84;
    deck.sample();
    assert_eq!(deck.view.running[&id], State::Reclaimed);
    deck.on_focus(42);
    assert!(!deck.containers[&id].frozen && !deck.containers[&id].eco);
    deck.execute(Command::ToggleFreeze(id))?;
    deck.containers.get_mut(&id).ok_or("missing profile")?.lost = true;
    deck.reap();
    assert!(!deck.containers[&id].frozen);
    Ok(())
}
