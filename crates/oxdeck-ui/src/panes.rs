//! Explorer and tiled panes. Application windows are positioned over the pane bodies.
use super::{DeckApp, pressure};
use crate::{editor::Dialog, style::*};
use eframe::egui::{
    self, Align, Align2, Context, CursorIcon, DragAndDrop, FontId, Layout, Rect, RichText, Sense,
    Ui, UiBuilder, pos2, vec2,
};
use oxdeck_core::{
    AppCard, AppLifecycleState as State, DeckConfig, Workspace,
    layout::{Area, Axis, Divider, Leaf, Pane, Side, Slot},
};
use oxdeck_engine::{Arrangement, CAN_DOCK, Command, Snapshot};
use oxdeck_pal::{AppWindow, WindowId};
use std::{collections::HashMap, time::Duration};
use uuid::Uuid;

const HEADER: f32 = 28.;
/// Assumed until an application reports its own minimum, in physical pixels.
const UNKNOWN: [f32; 2] = [400., 250.];

/// Application being dragged.
struct Dragged(Uuid);

/// An application window and its pane body in physical pixels.
pub type Docked = (Uuid, AppWindow, [i32; 4]);

#[derive(Clone, Copy)]
pub enum Place {
    /// Where it already is, else a tab in the active pane.
    Open,
    /// A tab in this pane.
    Into(Uuid),
    /// A new pane beside this one.
    Beside(Uuid, Side),
}

/// Runtime pane state. Trees are saved by the engine.
pub struct Panes {
    layouts: HashMap<Uuid, Pane>,
    /// Pane IDs, the active one last.
    recent: Vec<Uuid>,
    zoom: Option<Uuid>,
    /// Space for panes in the last frame.
    size: [f32; 2],
    /// Application to receive the keyboard once its window is placed.
    pub raise: Option<Uuid>,
    /// Panes and dividers drawn in the last frame.
    pub slots: Vec<(Uuid, Rect)>,
    pub dividers: Vec<Divider>,
    /// Terminals drawn in this frame, and those that were running in the last one.
    drawn: Vec<Uuid>,
    running: Vec<Uuid>,
    focused: Option<Uuid>,
    outside: Vec<WindowId>,
    sent: Arrangement,
}

impl Panes {
    pub fn new(config: &DeckConfig) -> Self {
        Self {
            layouts: config
                .workspaces
                .iter()
                .filter_map(|ws| Some((ws.id, ws.layout.clone()?)))
                .collect(),
            recent: Vec::new(),
            zoom: None,
            size: [0.; 2],
            raise: None,
            slots: Vec::new(),
            dividers: Vec::new(),
            drawn: Vec::new(),
            running: Vec::new(),
            focused: None,
            outside: Vec::new(),
            sent: Arrangement::default(),
        }
    }

    /// Drop removed applications and follow focus changes made outside Oxdeck's own UI.
    pub fn refresh(&mut self, view: &Snapshot) {
        self.layouts = std::mem::take(&mut self.layouts)
            .into_iter()
            .filter_map(|(ws, tree)| {
                let keep = |app| {
                    let mut cards = view.config.cards.iter();
                    cards.any(|c| c.id == app && c.workspace_id == ws)
                };
                Some((ws, tree.retain_apps(&keep)?))
            })
            .collect();
        if self.focused != view.focused {
            self.focused = view.focused;
            if let Some(app) = view.focused {
                self.select(view.selected, app);
            }
        }
    }

    /// Show an application in its own pane, which may be folded into another right now.
    fn select(&mut self, ws: Uuid, app: Uuid) {
        if let Some(tree) = self.layouts.get_mut(&ws)
            && let Some(leaf) = tree.leaf_of(app)
        {
            tree.add_tab(leaf, app);
            self.activate(leaf);
        }
    }

    /// Active pane and its position, if it was drawn.
    pub fn current(&self, ws: Uuid) -> Option<(Uuid, Rect)> {
        let active = self.active(self.layouts.get(&ws)?)?;
        self.slots.iter().find(|(id, _)| *id == active).copied()
    }

    /// Selected application of a pane.
    pub fn shown(&self, ws: Uuid, leaf: Uuid) -> Option<Uuid> {
        let leaves = self.layouts.get(&ws)?.leaves();
        leaves.into_iter().find(|l| l.id == leaf)?.shown()
    }

    pub fn cycle_tab(&mut self, ws: Uuid, leaf: Uuid, forward: bool) {
        if let Some(leaf) = self.layouts.get_mut(&ws).and_then(|t| t.leaf_mut(leaf))
            && let Some(shown) = leaf.shown()
        {
            let count = leaf.tabs.len();
            let at = leaf.tabs.iter().position(|id| *id == shown).unwrap_or(0);
            let next = leaf.tabs[(at + if forward { 1 } else { count - 1 }) % count];
            leaf.active = Some(next);
            self.raise = Some(next);
        }
    }

    pub fn toggle_zoom(&mut self, leaf: Uuid) {
        let zoom = self.zoom.is_none().then_some(leaf);
        self.activate(leaf);
        self.zoom = zoom;
    }

    /// Remove a pane. Its applications keep running.
    pub fn hide(&mut self, ws: Uuid, leaf: Uuid) {
        if let Some(tree) = self.layouts.remove(&ws)
            && let Some(tree) = tree.without_leaf(leaf)
        {
            self.layouts.insert(ws, tree);
        }
    }

    pub fn move_divider(&mut self, ws: Uuid, divider: &Divider, length: f32) {
        if let Some(tree) = self.layouts.get_mut(&ws)
            && divider.extent > 0.
        {
            let [low, high] = divider.limits;
            let share = length.clamp(low, high) / divider.extent * 1000.;
            tree.set_share(divider.split, share as u16);
        }
    }

    pub fn activate(&mut self, leaf: Uuid) {
        self.recent.retain(|id| *id != leaf);
        self.recent.push(leaf);
        if self.zoom.is_some_and(|zoom| zoom != leaf) {
            self.zoom = None;
        }
    }

    /// Most recently used pane of a tree.
    fn active(&self, tree: &Pane) -> Option<Uuid> {
        tree.leaves()
            .iter()
            .max_by_key(|leaf| self.recent.iter().position(|id| *id == leaf.id))
            .map(|leaf| leaf.id)
    }
}

/// Minimum pane size in points, including the header.
fn min_size(view: &Snapshot, scale: f32, app: Option<Uuid>) -> [f32; 2] {
    match app.and_then(|app| view.windows.get(&app)) {
        Some(window) => [
            window.min[0] as f32 / scale + 2.,
            window.min[1] as f32 / scale + HEADER + 1.,
        ],
        None => [200., 140.],
    }
}

fn to_rect(area: Area) -> Rect {
    Rect::from_min_size(area.pos.into(), area.size.into())
}

impl DeckApp {
    fn say(&mut self, ctx: &Context, text: &str) {
        self.hint = Some((text.to_owned(), ctx.input(|i| i.time) + 4.));
        ctx.request_repaint_after(Duration::from_millis(4100));
    }

    pub fn open(&mut self, ctx: &Context, view: &Snapshot, card: &AppCard, place: Place) {
        let (app, ws) = (card.id, card.workspace_id);
        if ws != view.selected {
            self.submit(view, Command::SwitchWorkspace(ws));
        }
        let tree = self.panes.layouts.remove(&ws);
        let home = tree.as_ref().and_then(|tree| tree.leaf_of(app));
        let alone = tree.as_ref().is_some_and(|tree| {
            let mut leaves = tree.leaves().into_iter();
            leaves.any(|leaf| Some(leaf.id) == home && leaf.tabs.len() == 1)
        });
        // Moving within its own pane changes nothing unless other tabs stay behind.
        let place = match place {
            Place::Into(leaf) if Some(leaf) == home => Place::Open,
            Place::Beside(leaf, _) if Some(leaf) == home && alone => Place::Open,
            place => place,
        };
        let tree = match place {
            Place::Open => tree,
            _ => tree.and_then(|tree| tree.retain_apps(&|id| id != app)),
        };
        let mut crowded = false;
        let mut tree = tree.unwrap_or_else(|| Pane::Leaf(Leaf::new(None)));
        let leaf = match place {
            Place::Open => home.or_else(|| self.panes.active(&tree)),
            Place::Into(leaf) => Some(leaf),
            Place::Beside(target, side) => {
                let new = Leaf::new(Some(app));
                let id = new.id;
                let mut next = tree.clone();
                let scale = ctx.pixels_per_point();
                let min = |tab: Option<Uuid>| {
                    if tab == Some(app) && !card.terminal && !view.windows.contains_key(&app) {
                        UNKNOWN.map(|n| n / scale)
                    } else {
                        min_size(view, scale, tab)
                    }
                };
                if next.split(target, side, new) && next.fits(self.panes.size, &min) {
                    tree = next;
                    Some(id)
                } else {
                    crowded = true;
                    Some(target)
                }
            }
        };
        if let Some(leaf) = leaf {
            tree.add_tab(leaf, app);
            self.panes.activate(leaf);
        }
        self.panes.layouts.insert(ws, tree);
        self.panes.raise = Some(app);
        if !view.running.contains_key(&app) {
            self.submit(view, Command::LaunchApp(app));
        }
        if crowded {
            self.say(ctx, "Not enough room to split here. Opened as a tab.");
        }
    }

    pub fn explorer(&mut self, ui: &mut Ui, view: &Snapshot) {
        egui::TopBottomPanel::bottom("gauges")
            .frame(egui::Frame::new().fill(GRAPHITE))
            .show_separator_line(false)
            .show_inside(ui, |ui| {
                pressure(ui, view);
                ui.add_space(8.);
                let mut enabled = view.config.global_hotkeys;
                let label = RichText::new(format!("Shortcuts  {}+1-9", modifier())).color(INK_2);
                if ui
                    .checkbox(&mut enabled, label)
                    .on_hover_text("Switch workspaces from any app")
                    .changed()
                {
                    self.submit(view, Command::EnableHotkeys(enabled));
                }
            });
        ui.horizontal(|ui| {
            ui.label(caption("EXPLORER"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if glyph(ui, Glyph::Plus, "Add app").clicked() {
                    self.dialog = Some(Dialog::Add(view.selected, String::new()));
                }
                if glyph(ui, Glyph::Terminal, "New terminal").clicked() {
                    self.new_terminal(view, Place::Open);
                }
            });
        });
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.;
                for ws in &view.config.workspaces {
                    self.group(ui, view, ws);
                }
            });
    }

    fn group(&mut self, ui: &mut Ui, view: &Snapshot, ws: &Workspace) {
        egui::CollapsingHeader::new(RichText::new(&ws.name).color(INK_2))
            .id_salt(ws.id)
            .default_open(true)
            .show_unindented(ui, |ui| {
                let mut empty = true;
                for card in view.config.cards.iter().filter(|c| c.workspace_id == ws.id) {
                    empty = false;
                    ui.push_id(card.id, |ui| self.row(ui, view, card));
                }
                if empty {
                    ui.label(RichText::new("No apps yet").size(12.).color(INK_3));
                }
            });
    }

    fn row(&mut self, ui: &mut Ui, view: &Snapshot, card: &AppCard) {
        let state = view.running.get(&card.id).copied().unwrap_or_default();
        let running = state != State::Stopped;
        let (name, tone) = thermal(state);
        let here = card.workspace_id == view.selected;
        let shown = self.panes.sent.visible.contains(&card.id);
        let size = vec2(ui.available_width(), 28.);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &card.label));
        if shown || response.hovered() || response.has_focus() {
            let fill = if shown { MODULE_LIT } else { MODULE };
            ui.painter().rect_filled(rect, 5, fill);
        }
        let sample = view.telemetry.get(&card.id);
        let memory = sample.filter(|s| s.process_count > 0).map(|s| {
            let (n, unit) = bytes(s.ram_bytes);
            format!("{n} {unit}")
        });
        let memory = ui.painter().text(
            rect.right_center() - vec2(8., 0.),
            Align2::RIGHT_CENTER,
            memory.unwrap_or_default(),
            FontId::monospace(10.5),
            INK_3,
        );
        let name_area = Rect::from_min_max(
            rect.min + vec2(16., 0.),
            pos2(memory.left() - 6., rect.bottom()),
        );
        let mut inner = ui.new_child(
            UiBuilder::new()
                .max_rect(name_area)
                .layout(Layout::left_to_right(Align::Center)),
        );
        self.show_icon(&mut inner, view, card, 16.);
        let ink = if running { INK } else { INK_2 };
        inner.add(
            egui::Label::new(RichText::new(&card.label).color(ink))
                .selectable(false)
                .truncate(),
        );
        if running {
            let dot = pos2(rect.left() + 7., rect.center().y);
            ui.painter().circle_filled(dot, 3., tone);
        }
        if here {
            response.dnd_set_drag_payload(Dragged(card.id));
        }
        let mut tip = match sample {
            Some(s) if s.process_count > 0 => {
                format!(
                    "{name}, {:.1}% CPU, {} proc",
                    s.cpu_percent, s.process_count
                )
            }
            Some(_) => format!("{name}, window of an app that was already running"),
            None => name.to_owned(),
        };
        if let Some(notice) = view.notices.get(&card.id) {
            tip = format!("{tip}\n{notice}");
        }
        let response = response
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(tip);
        if response.clicked() {
            self.open(ui.ctx(), view, card, Place::Open);
        }
        response.context_menu(|ui| self.menu(ui, view, card, state));
    }

    fn menu(&mut self, ui: &mut Ui, view: &Snapshot, card: &AppCard, state: State) {
        let running = state != State::Stopped;
        let target = self
            .panes
            .layouts
            .get(&view.selected)
            .filter(|_| card.workspace_id == view.selected)
            .and_then(|tree| self.panes.active(tree));
        let mut place = None;
        if ui.button("Open").clicked() {
            place = Some(Place::Open);
        }
        if let Some(target) = target {
            if ui.button("Open to the right").clicked() {
                place = Some(Place::Beside(target, Side::Right));
            }
            if ui.button("Open below").clicked() {
                place = Some(Place::Beside(target, Side::Below));
            }
        }
        if let Some(place) = place {
            self.open(ui.ctx(), view, card, place);
            ui.close();
        }
        ui.separator();
        if running && cfg!(windows) {
            let frozen = matches!(state, State::Frozen | State::Reclaimed);
            let shown = self.panes.sent.visible.contains(&card.id);
            let label = if frozen { "Resume" } else { "Freeze" };
            if ui
                .add_enabled(frozen || !shown, egui::Button::new(label))
                .on_disabled_hover_text("Hide its pane first")
                .clicked()
            {
                self.submit(view, Command::ToggleFreeze(card.id));
                ui.close();
            }
        }
        if ui.button("Edit").clicked() {
            self.dialog = Some(Dialog::profile(card));
            ui.close();
        }
        if running && ui.button("Stop").clicked() {
            self.dialog = Some(Dialog::Stop(card.id, card.label.clone()));
            ui.close();
        }
    }

    /// Draw the selected workspace and return the windows to place.
    pub fn workspace(&mut self, ui: &mut Ui, view: &Snapshot) -> Vec<Docked> {
        let rect = ui.available_rect_before_wrap();
        self.panes.size = rect.size().into();
        self.panes.drawn.clear();
        self.panes.slots.clear();
        self.panes.dividers.clear();
        let Some(tree) = self.panes.layouts.get(&view.selected).cloned() else {
            self.empty(ui, view, rect, None);
            self.drop_target(ui, view, rect, None);
            return Vec::new();
        };
        let scale = ui.ctx().pixels_per_point();
        let area = Area {
            pos: rect.min.into(),
            size: rect.size().into(),
        };
        let zoomed = self
            .panes
            .zoom
            .and_then(|id| tree.leaves().into_iter().find(|l| l.id == id).cloned());
        let (slots, dividers) = match zoomed {
            Some(leaf) => (vec![Slot { leaf, area }], Vec::new()),
            None => tree.arrange(area, &|app| min_size(view, scale, app), &self.panes.recent),
        };
        for divider in &dividers {
            self.divider(ui, view, divider);
        }
        self.panes.dividers = dividers;
        let active = self.panes.active(&tree);
        let mut docked = Vec::new();
        for slot in &slots {
            let rect = to_rect(slot.area);
            let body = Rect::from_min_max(rect.min + vec2(1., HEADER), rect.max - vec2(1., 1.));
            let focused = active == Some(slot.leaf.id);
            self.panes.slots.push((slot.leaf.id, rect));
            ui.painter().rect_filled(rect, 4, MODULE);
            self.header(ui, view, slot, focused, &tree);
            let shown = slot.leaf.shown();
            match view.config.cards.iter().find(|c| Some(c.id) == shown) {
                None => self.empty(ui, view, body, Some(slot.leaf.id)),
                Some(card) => {
                    if let Some(window) = self.body(ui, view, body, card, slot.leaf.id, focused) {
                        let px = |n: f32| (n * scale).round() as i32;
                        let (x, y) = (px(body.left()), px(body.top()));
                        let area = [x, y, px(body.right()) - x, px(body.bottom()) - y];
                        docked.push((card.id, window, area));
                    }
                }
            }
            let edge = if focused { EMBER } else { SEAM_STRONG };
            ui.painter()
                .rect_stroke(rect, 4, (1., edge), egui::StrokeKind::Inside);
            self.drop_target(ui, view, rect, Some(slot.leaf.id));
        }
        docked
    }

    fn divider(&mut self, ui: &mut Ui, view: &Snapshot, divider: &Divider) {
        let rect = to_rect(divider.area);
        let response = ui.interact(rect, ui.id().with(divider.split), Sense::drag());
        let (axis, cursor) = match divider.axis {
            Axis::Horizontal => (0, CursorIcon::ResizeHorizontal),
            Axis::Vertical => (1, CursorIcon::ResizeVertical),
        };
        if response.hovered() || response.dragged() {
            ui.painter().rect_filled(rect.shrink(2.), 1, EMBER);
            ui.ctx().set_cursor_icon(cursor);
        }
        if response.dragged()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let length = pointer[axis] - divider.origin;
            self.panes.move_divider(view.selected, divider, length);
        }
    }

    fn header(&mut self, ui: &mut Ui, view: &Snapshot, slot: &Slot, focused: bool, tree: &Pane) {
        let rect = to_rect(slot.area);
        let bar = Rect::from_min_size(rect.min, vec2(rect.width(), HEADER));
        ui.painter().rect_filled(bar, 4, MODULE_LIT);
        let mut ui = ui.new_child(
            UiBuilder::new()
                .id_salt(slot.leaf.id)
                .max_rect(bar.shrink2(vec2(6., 2.)))
                .layout(Layout::right_to_left(Align::Center)),
        );
        let ui = &mut ui;
        ui.spacing_mut().item_spacing.x = 1.;
        let leaf = slot.leaf.id;
        let is_terminal = slot
            .leaf
            .shown()
            .is_some_and(|app| view.terminals.contains_key(&app));
        let label = if is_terminal {
            "Close terminal"
        } else {
            "Hide pane. Its apps keep running"
        };
        if glyph(ui, Glyph::Close, label).clicked() {
            self.close_pane(view, leaf);
        }
        if tree.leaves().len() > 1 {
            let label = match self.panes.zoom {
                None => "Maximize pane",
                Some(_) => "Show all panes",
            };
            if glyph(ui, Glyph::Zoom, label).clicked() {
                self.panes.toggle_zoom(leaf);
            }
        }
        for (kind, side, label) in [
            (Glyph::Below, Side::Below, "Split below"),
            (Glyph::Right, Side::Right, "Split right"),
        ] {
            if glyph(ui, kind, label).clicked() {
                let mut next = tree.clone();
                let new = Leaf::new(None);
                let id = new.id;
                let scale = ui.ctx().pixels_per_point();
                let min = |app: Option<Uuid>| min_size(view, scale, app);
                if next.split(leaf, side, new) && next.fits(self.panes.size, &min) {
                    self.panes.layouts.insert(view.selected, next);
                    self.panes.activate(id);
                } else {
                    self.say(ui.ctx(), "Not enough room to split this pane.");
                }
            }
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            if slot.leaf.tabs.is_empty() {
                ui.label(RichText::new("Empty pane").size(12.).color(INK_3));
            }
            let width = (ui.available_width() / slot.leaf.tabs.len().max(1) as f32).min(180.);
            for app in &slot.leaf.tabs {
                if let Some(card) = view.config.cards.iter().find(|c| c.id == *app) {
                    self.pane_tab(ui, view, slot, card, width, focused);
                }
            }
        });
    }

    fn pane_tab(
        &mut self,
        ui: &mut Ui,
        view: &Snapshot,
        slot: &Slot,
        card: &AppCard,
        width: f32,
        focused: bool,
    ) {
        let shown = slot.leaf.shown() == Some(card.id);
        let (rect, response) =
            ui.allocate_exact_size(vec2(width, HEADER - 4.), Sense::click_and_drag());
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::Button, true, shown, &card.label)
        });
        if slot.leaf.tabs.len() > 1 && (shown || response.hovered()) {
            let fill = if shown { GRAPHITE } else { MODULE };
            ui.painter().rect_filled(rect, 4, fill);
        }
        let mut inner = ui.new_child(
            UiBuilder::new()
                .id_salt(card.id)
                .max_rect(rect.shrink2(vec2(6., 0.)))
                .layout(Layout::left_to_right(Align::Center)),
        );
        inner.spacing_mut().item_spacing.x = 6.;
        self.show_icon(&mut inner, view, card, 14.);
        let ink = if shown && focused { INK } else { INK_2 };
        inner.add(
            egui::Label::new(RichText::new(&card.label).size(12.).color(ink))
                .selectable(false)
                .truncate(),
        );
        response.dnd_set_drag_payload(Dragged(card.id));
        if response.clicked() {
            self.panes.select(view.selected, card.id);
            self.panes.raise = Some(card.id);
        }
    }

    /// Content behind the application window, seen while it is absent or covered.
    fn body(
        &mut self,
        ui: &mut Ui,
        view: &Snapshot,
        rect: Rect,
        card: &AppCard,
        leaf: Uuid,
        focused: bool,
    ) -> Option<AppWindow> {
        if let Some(terminal) = view.terminals.get(&card.id) {
            self.panes.drawn.push(card.id);
            let id = egui::Id::new(("terminal", card.id));
            let active = focused && self.dialog.is_none() && !egui::Popup::is_any_open(ui.ctx());
            let response = crate::terminal::show(ui, terminal, rect, id, active);
            if response.is_pointer_button_down_on() {
                self.panes.activate(leaf);
            }
            return None;
        }
        let window = view.windows.get(&card.id).copied();
        let outside = window.is_some_and(|w| self.panes.outside.contains(&w.id));
        let size = vec2(rect.width() - 16., rect.height().min(160.));
        let mut ui = ui.new_child(
            UiBuilder::new()
                .id_salt(("body", card.id))
                .max_rect(Rect::from_center_size(rect.center(), size))
                .layout(Layout::top_down(Align::Center)),
        );
        ui.set_clip_rect(rect);
        self.show_icon(&mut ui, view, card, 40.);
        ui.label(RichText::new(&card.label).size(15.).strong());
        if !view.running.contains_key(&card.id) {
            if let Some(notice) = view.notices.get(&card.id) {
                ui.label(RichText::new(notice).size(12.).color(AMBER));
            }
            let idle = self.pending.is_none();
            if ui.add_enabled(idle, primary("Launch")).clicked() {
                self.panes.raise = Some(card.id);
                self.submit(view, Command::LaunchApp(card.id));
            }
            return None;
        }
        let note = if outside {
            "This app does not allow docking, so it runs outside."
        } else if !CAN_DOCK {
            "Runs in its own window on this platform."
        } else if window.is_none() {
            "Waiting for its window…"
        } else {
            ""
        };
        ui.label(RichText::new(note).size(12.).color(INK_2));
        if outside || !CAN_DOCK {
            if ui.add(button("Focus")).clicked() {
                self.submit(view, Command::FocusApp(card.id));
            }
            if ui.add(ghost("Minimize")).clicked() {
                self.submit(view, Command::MinimizeApp(card.id));
            }
        }
        window
    }

    /// App picker for a pane, or a whole workspace, without an application.
    fn empty(&mut self, ui: &mut Ui, view: &Snapshot, rect: Rect, leaf: Option<Uuid>) {
        let tree = self.panes.layouts.get(&view.selected);
        let cards: Vec<_> = view
            .config
            .cards
            .iter()
            .filter(|c| c.workspace_id == view.selected)
            .filter(|c| tree.is_none_or(|tree| tree.leaf_of(c.id).is_none()))
            .collect();
        let height = (116. + 36. * cards.len() as f32).min(rect.height());
        let size = vec2((rect.width() - 16.).min(260.), height);
        let mut ui = ui.new_child(
            UiBuilder::new()
                .id_salt(("empty", leaf))
                .max_rect(Rect::from_center_size(rect.center(), size))
                .layout(Layout::top_down(Align::Center)),
        );
        ui.set_clip_rect(rect);
        let title = if cards.is_empty() {
            "Add an app to this pane"
        } else {
            "Open in this pane"
        };
        ui.label(RichText::new(title).size(15.).strong());
        egui::ScrollArea::vertical().show(&mut ui, |ui| {
            for card in cards {
                let size = vec2(ui.available_width(), 30.);
                if ui.add(button(&card.label).min_size(size)).clicked() {
                    let place = leaf.map_or(Place::Open, Place::Into);
                    self.open(ui.ctx(), view, card, place);
                }
            }
            let size = vec2(ui.available_width(), 30.);
            if ui.add(button("New terminal").min_size(size)).clicked() {
                self.new_terminal(view, leaf.map_or(Place::Open, Place::Into));
            }
            if ui.add(ghost("Add app")).clicked() {
                self.dialog = Some(Dialog::Add(view.selected, String::new()));
            }
        });
    }

    /// Accept a dragged application: edges split, the middle adds a tab.
    fn drop_target(&mut self, ui: &mut Ui, view: &Snapshot, rect: Rect, leaf: Option<Uuid>) {
        let Some(dragged) = DragAndDrop::payload::<Dragged>(ui.ctx()) else {
            return;
        };
        let pointer = ui.ctx().pointer_latest_pos();
        let Some(pointer) = pointer.filter(|pos| rect.contains(*pos)) else {
            return;
        };
        let at = (pointer - rect.min) / rect.size();
        let (left, right) = rect.split_left_right_at_fraction(0.5);
        let (top, bottom) = rect.split_top_bottom_at_fraction(0.5);
        let (side, zone) = [
            (Side::Left, at.x, left),
            (Side::Right, 1. - at.x, right),
            (Side::Above, at.y, top),
            (Side::Below, 1. - at.y, bottom),
        ]
        .into_iter()
        .filter(|(_, distance, _)| *distance < 0.25 && leaf.is_some())
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or((None, rect), |(side, _, zone)| (Some(side), zone));
        ui.painter()
            .rect_filled(zone, 4, EMBER.gamma_multiply(0.18));
        if ui.input(|i| i.pointer.any_released())
            && let Some(card) = view.config.cards.iter().find(|c| c.id == dragged.0)
        {
            let place = match (leaf, side) {
                (Some(leaf), Some(side)) => Place::Beside(leaf, side),
                (Some(leaf), None) => Place::Into(leaf),
                (None, _) => Place::Open,
            };
            self.open(ui.ctx(), view, card, place);
        }
    }

    /// Close panes of terminals whose program has ended, unless there is an error to read.
    pub fn ended_terminals(&mut self, view: &Snapshot) {
        let before = std::mem::take(&mut self.panes.running);
        self.panes.running = view.terminals.keys().copied().collect();
        for app in before {
            if view.terminals.contains_key(&app) || view.notices.contains_key(&app) {
                continue;
            }
            let Some(card) = view.config.cards.iter().find(|c| c.id == app) else {
                continue;
            };
            if let Some(tree) = self.panes.layouts.remove(&card.workspace_id)
                && let Some(tree) = tree.retain_apps(&|id| id != app)
            {
                self.panes.layouts.insert(card.workspace_id, tree);
            }
            if crate::keys::disposable(card) {
                self.submit(view, Command::RemoveProfile(app));
            }
        }
    }

    /// Move application windows over their panes and tell the engine what is visible.
    pub fn place(&mut self, ctx: &Context, docked: &[Docked]) {
        // Nothing Oxdeck draws can appear above another application's window.
        let cover = self.dialog.is_some()
            || egui::Popup::is_any_open(ctx)
            || DragAndDrop::has_any_payload(ctx);
        let windows: Vec<_> = docked.iter().map(|(_, w, area)| (*w, *area)).collect();
        if let Some(dock) = &mut self.dock {
            self.panes.outside = dock.sync(&windows, cover);
            if let Some(app) = self.panes.raise
                && !cover
                && let Some((_, window, _)) = docked.iter().find(|(id, ..)| *id == app)
            {
                dock.activate(window.id);
                self.panes.raise = None;
            }
            // Applications can move themselves, so check now and then.
            if !docked.is_empty() {
                let wait = if dock.moving() { 30 } else { 500 };
                ctx.request_repaint_after(Duration::from_millis(wait));
            }
        }
        let minimized = ctx.input(|i| i.viewport().minimized).unwrap_or(false);
        let next = Arrangement {
            layouts: self.panes.layouts.clone(),
            visible: docked
                .iter()
                .filter(|(_, window, _)| !minimized && !self.panes.outside.contains(&window.id))
                .map(|(id, ..)| *id)
                .chain(self.panes.drawn.iter().copied().filter(|_| !minimized))
                .collect(),
        };
        // Save a divider once it is released, not on every step.
        if next != self.panes.sent && !ctx.input(|i| i.pointer.any_down()) {
            self.engine.arrange(next.clone());
            self.panes.sent = next;
        }
    }
}
