#![forbid(unsafe_code)]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod editor;
mod keys;
mod panes;
mod shortcuts;
mod style;
mod terminal;
#[cfg(test)]
mod tests;

use anyhow::{Result, anyhow};
use editor::Dialog;
use eframe::egui::{
    self, Align, Context, FontId, Frame, Layout, Margin, RichText, Sense, TextureHandle, Ui, pos2,
    vec2,
};
use oxdeck_core::{AppCard, ConfigStore, Workspace};
use oxdeck_engine::{Command, Engine, Snapshot};
use oxdeck_pal::{Dock, Icon};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use style::*;
use uuid::Uuid;

fn main() -> Result<()> {
    #[cfg(windows)]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--oxdeck-recovery")
    {
        return Ok(oxdeck_pal::run_watchdog()?);
    }
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(icon)
            .with_inner_size([1280., 800.])
            .with_min_inner_size([680., 460.])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Oxdeck",
        options,
        Box::new(|cc| {
            let ctx = cc.egui_ctx.clone();
            style::apply(&ctx);
            let store = ConfigStore::user()?;
            let path = store.path().to_owned();
            match Engine::start(store, move || ctx.request_repaint()) {
                Ok(engine) => {
                    let mut app = DeckApp::new(engine);
                    app.dock = match cc.window_handle().map(|h| h.as_raw()) {
                        Ok(RawWindowHandle::Win32(h)) => Some(Dock::new(h.hwnd.get())),
                        _ => None,
                    };
                    let summon = Arc::clone(&app.summoned);
                    let ctx = cc.egui_ctx.clone();
                    app.shortcuts.connect(app.engine.shortcuts(), move || {
                        summon.store(true, Ordering::Release);
                        ctx.request_repaint();
                    });
                    Ok(Box::new(app))
                }
                Err(error) => Ok(Box::new(StartupError(format!(
                    "{}\n\n{error}",
                    path.display()
                )))),
            }
        }),
    )
    .map_err(|e| anyhow!("Could not open Oxdeck: {e}"))
}

struct StartupError(String);

impl eframe::App for StartupError {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        egui::CentralPanel::default()
            .frame(Frame::new().fill(GRAPHITE).inner_margin(32))
            .show(ctx, |ui| {
                ui.label(RichText::new("Could not open the deck").size(22.).strong());
                ui.add_space(8.);
                banner(ui, &self.0);
                ui.add_space(8.);
                ui.label(
                    RichText::new("Resolve the problem above, then reopen Oxdeck.").color(INK_2),
                );
            });
    }
}

struct DeckApp {
    shortcuts: shortcuts::Shortcuts,
    // Dropped before the dock, so frozen apps thaw before their windows are restored.
    engine: Engine,
    dock: Option<Dock>,
    textures: HashMap<PathBuf, TextureHandle>,
    dialog: Option<Dialog>,
    error: Option<String>,
    /// Short feedback and when it disappears.
    hint: Option<(String, f64)>,
    pending: Option<u64>,
    /// Profiles that existed before an import, to open the new one when it finishes.
    importing: Option<Vec<Uuid>>,
    /// Where the next new profile opens.
    place_new: panes::Place,
    /// `Ctrl+B` was pressed and a command key is expected.
    prefix: bool,
    /// Set by the global shortcut for the prefix.
    summoned: Arc<AtomicBool>,
    /// The user agreed to end running terminals.
    quitting: bool,
    panes: panes::Panes,
}

impl DeckApp {
    fn new(engine: Engine) -> Self {
        let panes = panes::Panes::new(&engine.snapshot().config);
        Self {
            engine,
            dock: None,
            shortcuts: Default::default(),
            textures: HashMap::new(),
            dialog: None,
            error: None,
            hint: None,
            pending: None,
            importing: None,
            place_new: panes::Place::Open,
            prefix: false,
            summoned: Default::default(),
            quitting: false,
            panes,
        }
    }

    fn submit(&mut self, view: &Snapshot, cmd: Command) {
        if let Command::Import(..) | Command::AddProfile(_) = cmd {
            self.importing = Some(view.config.cards.iter().map(|c| c.id).collect());
        }
        match self.engine.send(cmd) {
            Ok(()) => {
                self.pending = Some(self.pending.unwrap_or(view.completed) + 1);
                self.error = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn show_icon(&mut self, ui: &mut Ui, view: &Snapshot, card: &AppCard, size: f32) {
        let path = &card.executable_path;
        let Some(icon) = view.icons.get(path) else {
            return monogram(ui, &card.label, size);
        };
        let texture = self
            .textures
            .entry(path.clone())
            .or_insert_with(|| texture(ui.ctx(), card.id, icon));
        ui.image((texture.id(), vec2(size, size)));
    }

    /// Workspace tabs across the top.
    fn tabs(&mut self, ui: &mut Ui, view: &Snapshot) {
        ui.horizontal_centered(|ui| {
            logo(ui);
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = 0.;
                ui.label(RichText::new("ox").strong().size(16.));
                ui.label(RichText::new("deck").strong().size(16.).color(EMBER));
            });
            ui.add_space(16.);
            ui.spacing_mut().item_spacing.x = 2.;
            for ws in &view.config.workspaces {
                self.tab(ui, view, ws);
            }
            if glyph(ui, Glyph::Plus, "New workspace").clicked() {
                self.dialog = Some(Dialog::workspace(Workspace::new("", "#F74C00")));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (text, ink) = if self.prefix {
                    (
                        "Ctrl+B   %  \"  split   arrows move   z zoom   x close   ? help",
                        AMBER,
                    )
                } else {
                    ("Ctrl+B ? for keys", INK_3)
                };
                let label = egui::Label::new(RichText::new(text).size(11.5).color(ink));
                if ui.add(label.sense(Sense::click())).clicked() {
                    self.dialog = Some(Dialog::Keys);
                }
            });
        });
    }

    fn tab(&mut self, ui: &mut Ui, view: &Snapshot, ws: &Workspace) {
        let selected = view.selected == ws.id;
        let ink = if selected { INK } else { INK_2 };
        let font = FontId::proportional(13.);
        let name = ui.painter().layout_job(clipped(&ws.name, font, ink, 160.));
        let size = vec2(name.size().x + 38., 30.);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, &ws.name)
        });
        let p = ui.painter();
        if selected || response.hovered() || response.has_focus() {
            p.rect_filled(rect, 6, if selected { MODULE_LIT } else { MODULE });
        }
        p.circle_filled(pos2(rect.left() + 14., rect.center().y), 3.5, color(ws));
        let at = pos2(rect.left() + 25., rect.center().y - name.size().y / 2.);
        p.galley(at, name, INK);
        let tip = match ws.hotkey_slot.filter(|_| view.config.global_hotkeys) {
            Some(slot) => format!("{}+{slot}. Right-click for settings", modifier()),
            None => "Right-click for settings".to_owned(),
        };
        let response = response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(tip);
        if response.clicked() && !selected {
            self.submit(view, Command::SwitchWorkspace(ws.id));
        }
        if response.secondary_clicked() {
            self.dialog = Some(Dialog::workspace(ws.clone()));
        }
    }
}

fn pressure(ui: &mut Ui, view: &Snapshot) {
    let limit = view.config.ram_pressure_percent;
    ui.vertical(|ui| {
        ui.horizontal(|ui| {
            ui.label(caption("SYSTEM MEMORY"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let value = view
                    .memory_load
                    .map_or_else(|| "--".to_owned(), |l| format!("{l}%"));
                ui.label(RichText::new(value).monospace().color(INK));
            });
        });
        let load = view.memory_load.unwrap_or(0);
        let tone = if load > limit {
            EMBER
        } else if load + 10 > limit {
            AMBER
        } else {
            INK_2
        };
        let width = ui.available_width();
        let r = meter(ui, width, f32::from(load) / 100., tone).rect;
        let x = r.left() + width * f32::from(limit) / 100.;
        ui.painter().line_segment(
            [pos2(x, r.top() + 2.), pos2(x, r.bottom() - 2.)],
            (1.5, INK_3),
        );
        let note = if view.memory_load.is_some() {
            format!("Reclaim threshold {limit}%")
        } else {
            "Sampled while apps run".to_owned()
        };
        ui.label(RichText::new(note).size(11.).color(INK_3));
    });
}

fn texture(ctx: &Context, id: Uuid, icon: &Icon) -> TextureHandle {
    ctx.load_texture(
        id.to_string(),
        egui::ColorImage::from_rgba_unmultiplied(icon.size, &icon.rgba),
        egui::TextureOptions::LINEAR,
    )
}

impl eframe::App for DeckApp {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.draw(ctx);
    }
}

impl DeckApp {
    fn draw(&mut self, ctx: &Context) {
        let view = self.engine.snapshot();
        self.shortcuts.sync(&view.config);
        if self.pending.is_some_and(|seq| view.completed >= seq) {
            self.pending = None;
            self.error.clone_from(&view.error);
            let before = self.importing.take();
            let place = std::mem::replace(&mut self.place_new, panes::Place::Open);
            if self.error.is_none() {
                self.dialog = None;
                let mut cards = view.config.cards.iter();
                if let Some(before) = before
                    && let Some(card) = cards.rfind(|c| !before.contains(&c.id))
                {
                    self.open(ctx, &view, card, place);
                }
            }
        }
        let now = ctx.input(|i| i.time);
        self.hint = self.hint.take().filter(|(_, until)| now <= *until);
        self.textures
            .retain(|path, _| view.icons.contains_key(path));
        self.panes.refresh(&view);
        self.ended_terminals(&view);
        if self.summoned.swap(false, Ordering::Acquire) {
            if let Some(dock) = &self.dock {
                dock.activate_host();
            }
            self.prefix = true;
        } else {
            self.prefix_keys(ctx, &view);
        }
        let running = view.terminals.len();
        if running > 0 && !self.quitting && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.dialog = Some(Dialog::Quit(running));
        }
        let files = ctx.input_mut(|i| {
            i.raw
                .dropped_files
                .drain(..)
                .filter_map(|f| f.path)
                .collect::<Vec<_>>()
        });
        if !files.is_empty() && self.dialog.is_none() {
            self.submit(&view, Command::Import(view.selected, files));
        }
        let frame = Frame::new().fill(GRAPHITE);
        egui::TopBottomPanel::top("tabs")
            .exact_height(42.)
            .frame(frame.inner_margin(Margin::symmetric(12, 0)))
            .show(ctx, |ui| self.tabs(ui, &view));
        egui::SidePanel::left("explorer")
            .default_width(210.)
            .width_range(160.0..=360.)
            .frame(frame.inner_margin(Margin::symmetric(10, 12)))
            .show(ctx, |ui| self.explorer(ui, &view));
        let mut docked = Vec::new();
        egui::CentralPanel::default()
            .frame(frame.inner_margin(6))
            .show(ctx, |ui| {
                let hint = self.hint.as_ref().map(|(text, _)| text);
                let message = hint
                    .or(self.error.as_ref())
                    .or(self.shortcuts.error.as_ref())
                    .or(view.shortcut_error.as_ref())
                    .or(view.ipc_error.as_ref())
                    .or(view.monitor_error.as_ref())
                    .or(view.hook_error.as_ref());
                if let Some(message) = message.filter(|_| self.dialog.is_none()) {
                    banner(ui, message);
                    ui.add_space(6.);
                }
                docked = self.workspace(ui, &view);
            });
        if let Some(dialog) = &mut self.dialog {
            let result = dialog.show(ctx, &view, &mut self.error, self.pending.is_some());
            match result {
                editor::Action::Cancel => {
                    self.dialog = None;
                    self.error = None;
                }
                editor::Action::Send(cmd) => self.submit(&view, cmd),
                editor::Action::Quit => {
                    self.quitting = true;
                    self.dialog = None;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                editor::Action::None => {}
            }
        }
        self.place(ctx, &docked);
    }
}
