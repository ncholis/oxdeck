use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use oxdeck_core::DeckConfig;

const DIGITS: [Code; 9] = [
    Code::Digit1,
    Code::Digit2,
    Code::Digit3,
    Code::Digit4,
    Code::Digit5,
    Code::Digit6,
    Code::Digit7,
    Code::Digit8,
    Code::Digit9,
];
fn key(code: Code) -> HotKey {
    HotKey::new(Some(Modifiers::ALT), code)
}
/// Reaches pane keys while another application has the keyboard.
fn prefix() -> HotKey {
    HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyB)
}

// Native registrations must live on the window event loop thread.
#[derive(Default)]
pub struct Shortcuts {
    manager: Option<GlobalHotKeyManager>,
    registered: Vec<HotKey>,
    /// Bit 0 is the pane prefix, the others are workspace digits.
    slots: u16,
    pub error: Option<String>,
}
impl Shortcuts {
    pub fn connect(
        &self,
        dispatch: impl Fn(u8) + Send + Sync + 'static,
        summon: impl Fn() + Send + Sync + 'static,
    ) {
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state != HotKeyState::Pressed {
                return;
            }
            if event.id == prefix().id() {
                summon();
            } else if let Some(i) = DIGITS.iter().position(|&code| key(code).id() == event.id) {
                dispatch(i as u8 + 1);
            }
        }));
    }
    pub fn sync(&mut self, config: &DeckConfig) {
        let slots = if config.global_hotkeys {
            config
                .workspaces
                .iter()
                .filter_map(|w| w.hotkey_slot)
                .fold(1u16, |bits, n| bits | (1 << n))
        } else {
            0
        };
        if slots == self.slots {
            return;
        }
        self.slots = slots;
        self.error = None;
        if self.manager.is_none() {
            match GlobalHotKeyManager::new() {
                Ok(manager) => self.manager = Some(manager),
                Err(e) => {
                    self.error = Some(e.to_string());
                    return;
                }
            }
        }
        let Some(manager) = &self.manager else { return };
        let digits = DIGITS.into_iter().enumerate().map(|(i, code)| {
            let label = format!("{}+{}", crate::style::modifier(), i + 1);
            (i + 1, key(code), label)
        });
        let summon = format!("Ctrl+{}+B", crate::style::modifier());
        for (bit, k, label) in digits.chain([(0, prefix(), summon)]) {
            let enabled = slots & (1 << bit) != 0;
            if self.registered.contains(&k) == enabled {
                continue;
            }
            let result = if enabled {
                manager.register(k)
            } else {
                manager.unregister(k)
            };
            match result {
                Ok(()) if enabled => self.registered.push(k),
                Ok(()) => self.registered.retain(|old| *old != k),
                Err(e) => {
                    self.error = Some(format!("{label} unavailable: {e}"));
                }
            }
        }
    }
}
impl Drop for Shortcuts {
    fn drop(&mut self) {
        if let Some(manager) = &self.manager {
            let _ = manager.unregister_all(&self.registered);
        }
    }
}
