//! Pane commands after the `Ctrl+B` prefix, as in tmux.
use crate::{DeckApp, editor::Dialog, panes::Place};
use eframe::egui::{Context, Event, Key, Modifiers, Rect};
use oxdeck_core::{
    AppCard,
    layout::{Axis, Side},
};
use oxdeck_engine::{Command, Snapshot};
use oxdeck_pal::terminal::default_shell;
use uuid::Uuid;

/// Shown in the help dialog.
pub const HELP: [(&str, &str); 12] = [
    ("%", "New terminal to the right"),
    ("\"", "New terminal below"),
    ("c", "New terminal tab"),
    ("Arrows", "Move between panes"),
    ("Ctrl+Arrows", "Resize the pane"),
    ("o", "Next pane"),
    ("n  p", "Next or previous tab"),
    ("z", "Maximize or restore the pane"),
    ("x", "Close the pane"),
    ("1-9", "Switch workspace"),
    ("Ctrl+B", "Send Ctrl+B to the terminal"),
    ("?", "Show these keys"),
];

enum Press {
    Char(char),
    Arrow(Side, bool),
    Prefix,
    Cancel,
}

fn is_prefix(event: &Event) -> bool {
    matches!(event, Event::Key { key: Key::B, pressed: true, modifiers, .. }
        if modifiers.ctrl && !modifiers.alt && !modifiers.shift)
}

/// Find the command among this frame's events. Text wins, as it reflects the layout.
fn press(events: &[Event]) -> Option<Press> {
    let text = events.iter().find_map(|event| match event {
        Event::Text(text) => text.chars().next().map(Press::Char),
        _ => None,
    });
    text.or_else(|| {
        events.iter().find_map(|event| {
            if is_prefix(event) {
                return Some(Press::Prefix);
            }
            let Event::Key {
                key,
                pressed: true,
                modifiers: Modifiers { ctrl, .. },
                ..
            } = event
            else {
                return None;
            };
            let side = match key {
                Key::ArrowLeft => Side::Left,
                Key::ArrowRight => Side::Right,
                Key::ArrowUp => Side::Above,
                Key::ArrowDown => Side::Below,
                Key::Escape => return Some(Press::Cancel),
                _ => return None,
            };
            Some(Press::Arrow(side, *ctrl))
        })
    })
}

/// Closest pane on one side that shares part of the edge.
fn neighbour(panes: &[(Uuid, Rect)], from: Rect, side: Side) -> Option<Uuid> {
    panes
        .iter()
        .filter_map(|(id, rect)| {
            let (distance, overlap) = match side {
                Side::Left => (
                    from.left() - rect.right(),
                    from.y_range().intersects(rect.y_range()),
                ),
                Side::Right => (
                    rect.left() - from.right(),
                    from.y_range().intersects(rect.y_range()),
                ),
                Side::Above => (
                    from.top() - rect.bottom(),
                    from.x_range().intersects(rect.x_range()),
                ),
                Side::Below => (
                    rect.top() - from.bottom(),
                    from.x_range().intersects(rect.x_range()),
                ),
            };
            (overlap && distance >= 0.).then_some((distance, *id))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, id)| id)
}

impl DeckApp {
    /// Handle the prefix before any widget sees the keyboard.
    pub fn prefix_keys(&mut self, ctx: &Context, view: &Snapshot) {
        if self.dialog.is_some() {
            self.prefix = false;
            return;
        }
        if !self.prefix {
            self.prefix = ctx.input_mut(|i| {
                let before = i.events.len();
                i.events.retain(|event| !is_prefix(event));
                i.events.len() != before
            });
            return;
        }
        let Some(press) = ctx.input_mut(|i| {
            let press = press(&i.events);
            i.events
                .retain(|event| !matches!(event, Event::Key { .. } | Event::Text(_)));
            press
        }) else {
            return;
        };
        self.prefix = false;
        let Some((leaf, rect)) = self.panes.current(view.selected) else {
            // An empty workspace only has room for a first terminal.
            if matches!(press, Press::Char('c' | '%' | '"' | '|' | '-')) {
                self.new_terminal(view, Place::Open);
            }
            return;
        };
        match press {
            Press::Cancel => {}
            Press::Prefix => {
                if let Some(terminal) = self
                    .panes
                    .shown(view.selected, leaf)
                    .and_then(|app| view.terminals.get(&app))
                {
                    terminal.input(vec![2]);
                }
            }
            Press::Arrow(side, false) => {
                if let Some(next) = neighbour(&self.panes.slots, rect, side) {
                    self.go_to(view, next);
                }
            }
            Press::Arrow(side, true) => self.grow(view, rect, side),
            Press::Char(c) => self.pane_command(view, leaf, c),
        }
    }

    fn pane_command(&mut self, view: &Snapshot, leaf: Uuid, c: char) {
        match c {
            '%' | '|' => self.new_terminal(view, Place::Beside(leaf, Side::Right)),
            '"' | '-' => self.new_terminal(view, Place::Beside(leaf, Side::Below)),
            'c' => self.new_terminal(view, Place::Into(leaf)),
            'o' => {
                let slots = &self.panes.slots;
                let at = slots.iter().position(|(id, _)| *id == leaf).unwrap_or(0);
                if let Some((next, _)) = slots.get((at + 1) % slots.len().max(1)) {
                    self.go_to(view, *next);
                }
            }
            'n' => self.panes.cycle_tab(view.selected, leaf, true),
            'p' => self.panes.cycle_tab(view.selected, leaf, false),
            'z' => self.panes.toggle_zoom(leaf),
            'x' => self.close_pane(view, leaf),
            '1'..='9' => {
                let index = c as usize - '1' as usize;
                if let Some(ws) = view.config.workspaces.get(index) {
                    self.submit(view, Command::SwitchWorkspace(ws.id));
                }
            }
            '?' => self.dialog = Some(Dialog::Keys),
            _ => {}
        }
    }

    fn go_to(&mut self, view: &Snapshot, leaf: Uuid) {
        self.panes.activate(leaf);
        self.panes.raise = self.panes.shown(view.selected, leaf);
    }

    /// Move the nearest divider of the active pane by a twentieth.
    fn grow(&mut self, view: &Snapshot, rect: Rect, side: Side) {
        let (axis, i, step) = match side {
            Side::Left => (Axis::Horizontal, 0, -0.05),
            Side::Right => (Axis::Horizontal, 0, 0.05),
            Side::Above => (Axis::Vertical, 1, -0.05),
            Side::Below => (Axis::Vertical, 1, 0.05),
        };
        // Prefer the divider after the pane, so that arrows move what they point at.
        let divider = self
            .panes
            .dividers
            .iter()
            .filter(|d| d.axis == axis && d.extent > 0.)
            .filter(|d| {
                let other = 1 - i;
                let (start, end) = (d.area.pos[other], d.area.pos[other] + d.area.size[other]);
                start < rect.max[other] && end > rect.min[other]
            })
            .min_by(|a, b| {
                let gap = |d: &oxdeck_core::layout::Divider| {
                    let after = (d.area.pos[i] - rect.max[i]).abs();
                    let before = (d.area.pos[i] + d.area.size[i] - rect.min[i]).abs();
                    after.min(before + 1.)
                };
                gap(a).total_cmp(&gap(b))
            })
            .cloned();
        if let Some(divider) = divider {
            let length = divider.area.pos[i] - divider.origin + step * divider.extent;
            self.panes.move_divider(view.selected, &divider, length);
        }
    }

    /// Hide an application's pane, or ask before ending a terminal.
    pub fn close_pane(&mut self, view: &Snapshot, leaf: Uuid) {
        let app = self.panes.shown(view.selected, leaf);
        match app.filter(|app| view.terminals.contains_key(app)) {
            Some(app) => {
                let cards = &view.config.cards;
                let label = cards.iter().find(|c| c.id == app).map(|c| c.label.clone());
                self.dialog = Some(Dialog::Stop(app, label.unwrap_or_default()));
            }
            None => self.panes.hide(view.selected, leaf),
        }
    }

    /// Add a shell profile. It opens at `place` once it is saved.
    pub fn new_terminal(&mut self, view: &Snapshot, place: Place) {
        let Some(shell) = default_shell() else {
            self.error = Some("No command shell found.".into());
            return;
        };
        let label = (1..)
            .map(|n| format!("Terminal {n}"))
            .find(|name| view.config.cards.iter().all(|c| c.label != *name));
        let card = AppCard {
            label: label.unwrap_or_default(),
            terminal: true,
            ..AppCard::new(view.selected, shell)
        };
        self.place_new = place;
        self.submit(view, Command::AddProfile(card));
    }
}

/// A default shell that was never customized leaves nothing worth keeping behind.
pub fn disposable(card: &AppCard) -> bool {
    card.terminal
        && card.label.starts_with("Terminal ")
        && card.args.is_empty()
        && card.env_vars.is_empty()
        && card.working_dir.is_none()
        && default_shell().is_some_and(|shell| shell == card.executable_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    #[test]
    fn arrows_pick_the_adjacent_pane() {
        let rect = |x0, y0, x1, y1| Rect::from_min_max(pos2(x0, y0), pos2(x1, y1));
        let panes = [
            (Uuid::new_v4(), rect(0., 0., 100., 200.)),
            (Uuid::new_v4(), rect(106., 0., 200., 97.)),
            (Uuid::new_v4(), rect(106., 103., 200., 200.)),
        ];
        let go = |from: usize, side| neighbour(&panes, panes[from].1, side);
        assert_eq!(go(1, Side::Left), Some(panes[0].0));
        assert_eq!(go(1, Side::Below), Some(panes[2].0));
        assert_eq!(go(2, Side::Above), Some(panes[1].0));
        assert_eq!(go(0, Side::Right), Some(panes[1].0));
        assert_eq!(go(0, Side::Left), None);
    }

    #[test]
    fn text_decides_the_command() {
        let key = |key, modifiers| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        assert!(is_prefix(&key(Key::B, Modifiers::CTRL)));
        assert!(!is_prefix(&key(Key::B, Modifiers::NONE)));
        let events = [key(Key::Num5, Modifiers::SHIFT), Event::Text("%".into())];
        assert!(matches!(press(&events), Some(Press::Char('%'))));
        let events = [key(Key::ArrowUp, Modifiers::CTRL)];
        assert!(matches!(
            press(&events),
            Some(Press::Arrow(Side::Above, true))
        ));
        assert!(press(&[key(Key::Num5, Modifiers::SHIFT)]).is_none());
    }
}
