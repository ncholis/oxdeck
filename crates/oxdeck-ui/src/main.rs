#![forbid(unsafe_code)]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod editor;
mod shortcuts;
mod style;
#[cfg(test)]
mod tests;

use anyhow::{Result, anyhow};
use editor::Dialog;
use eframe::egui::{
    self, Align, Align2, Context, FontId, Frame, Layout, Margin, Rect, RichText, Sense,
    TextureHandle, Ui, pos2, vec2,
};
use oxdeck_core::{AppCard, AppLifecycleState as State, ConfigStore, Workspace};
use oxdeck_engine::{Command, Engine, Snapshot};
use oxdeck_pal::Icon;
use std::{collections::HashMap, path::PathBuf};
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
            .with_inner_size([980., 660.])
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
                    let app = DeckApp::new(engine);
                    app.shortcuts.connect(app.engine.shortcuts());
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
    engine: Engine,
    textures: HashMap<PathBuf, TextureHandle>,
    dialog: Option<Dialog>,
    error: Option<String>,
    pending: Option<u64>,
}

impl DeckApp {
    fn new(engine: Engine) -> Self {
        Self {
            engine,
            shortcuts: Default::default(),
            textures: HashMap::new(),
            dialog: None,
            error: None,
            pending: None,
        }
    }

    fn submit(&mut self, view: &Snapshot, cmd: Command) {
        if self.pending.is_some() {
            self.error = Some("Please wait for the current action to finish.".into());
            return;
        }
        match self.engine.send(cmd) {
            Ok(()) => {
                self.pending = Some(view.completed + 1);
                self.error = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn sidebar(&mut self, ui: &mut Ui, view: &Snapshot) {
        egui::TopBottomPanel::bottom("gauges")
            .frame(Frame::new().fill(GRAPHITE))
            .show_separator_line(false)
            .show_inside(ui, |ui| {
                pressure(ui, view);
                ui.add_space(12.);
                let mut enabled = view.config.global_hotkeys;
                if ui
                    .checkbox(
                        &mut enabled,
                        RichText::new(format!("Shortcuts  {}+1-9", modifier())).color(INK_2),
                    )
                    .on_hover_text("Switch workspaces from any app")
                    .changed()
                {
                    self.submit(view, Command::EnableHotkeys(enabled));
                }
            });
        ui.horizontal(|ui| {
            logo(ui);
            ui.add_space(2.);
            ui.spacing_mut().item_spacing.x = 0.;
            ui.label(RichText::new("ox").strong().size(18.));
            ui.label(RichText::new("deck").strong().size(18.).color(EMBER));
        });
        ui.add_space(26.);
        ui.horizontal(|ui| {
            ui.label(caption("WORKSPACES"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(ghost("+").min_size(vec2(24., 22.)))
                    .on_hover_text("New workspace")
                    .clicked()
                {
                    self.dialog = Some(Dialog::workspace(Workspace::new("", "#F74C00")));
                }
            });
        });
        ui.add_space(2.);
        egui::ScrollArea::vertical()
            .id_salt("rail")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.;
                for ws in &view.config.workspaces {
                    self.rail_row(ui, view, ws);
                }
            });
    }

    fn rail_row(&mut self, ui: &mut Ui, view: &Snapshot, ws: &Workspace) {
        let (total, running) = view
            .config
            .cards
            .iter()
            .filter(|c| c.workspace_id == ws.id)
            .fold((0, 0), |(t, r), c| {
                (t + 1, r + usize::from(view.running.contains_key(&c.id)))
            });
        let selected = view.selected == ws.id;
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 44.), Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, &ws.name)
        });
        let p = ui.painter();
        if selected {
            p.rect_filled(rect, 7, MODULE_LIT);
            p.rect_filled(
                Rect::from_min_size(rect.left_top() + vec2(0., 11.), vec2(2.5, 22.)),
                1,
                color(ws),
            );
        } else if response.hovered() {
            p.rect_filled(rect, 7, MODULE);
        }
        let mid = rect.top() + 16.;
        p.circle_filled(pos2(rect.left() + 15., mid), 3.5, color(ws));
        let galley = p.layout_job(clipped(
            &ws.name,
            FontId::proportional(13.5),
            if selected { INK } else { INK_2 },
            rect.width() - 28. - 46.,
        ));
        p.galley(
            pos2(rect.left() + 27., mid - galley.size().y / 2.),
            galley,
            INK,
        );
        let meta = match (total, running) {
            (0, _) => "Empty".to_owned(),
            (1, 0) => "1 app, stopped".to_owned(),
            (t, 0) => format!("{t} apps, all stopped"),
            (t, r) => format!("{r} of {t} running"),
        };
        p.text(
            pos2(rect.left() + 27., rect.top() + 32.),
            Align2::LEFT_CENTER,
            meta,
            FontId::proportional(11.),
            INK_3,
        );
        if let Some(slot) = ws.hotkey_slot.filter(|_| view.config.global_hotkeys) {
            let key = if cfg!(target_os = "macos") {
                "Opt"
            } else {
                "Alt"
            };
            p.text(
                pos2(rect.right() - 10., mid),
                Align2::RIGHT_CENTER,
                format!("{key} {slot}"),
                FontId::monospace(11.),
                INK_3,
            );
        }
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        if response.clicked() {
            self.submit(view, Command::SwitchWorkspace(ws.id));
        }
        response.context_menu(|ui| {
            if ui.button("Workspace settings").clicked() {
                ui.close();
                self.dialog = Some(Dialog::workspace(ws.clone()));
            }
        });
    }

    fn workspace(&mut self, ui: &mut Ui, view: &Snapshot, ws: &Workspace, hovering: bool) {
        let profiles: Vec<_> = view
            .config
            .cards
            .iter()
            .filter(|c| c.workspace_id == ws.id)
            .collect();
        let running = profiles
            .iter()
            .filter(|c| view.running.contains_key(&c.id))
            .count();
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(
                vec2((ui.available_width() - 290.).max(120.), 40.),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&ws.name)
                                .size(26.)
                                .strong()
                                .extra_letter_spacing(-0.3),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&ws.name);
                },
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(primary("Add app")).clicked() {
                    self.dialog = Some(Dialog::Add(ws.id, String::new()));
                }
                if ui.add(ghost("Settings")).clicked() {
                    self.dialog = Some(Dialog::workspace(ws.clone()));
                }
                if running > 0 && ui.add(ghost("Minimize all")).clicked() {
                    self.submit(view, Command::MinimizeWorkspace(ws.id));
                }
            });
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 16.;
            let summary = if profiles.is_empty() {
                "No apps docked yet".to_owned()
            } else {
                format!("{running} of {} running", profiles.len())
            };
            ui.label(RichText::new(summary).color(INK_2));
            if running > 0 {
                match view.total(ws.id) {
                    Some(t) => {
                        let (ram, unit) = bytes(t.ram_bytes);
                        stat(ui, &ram, unit);
                        stat(ui, &format!("{:.1}", t.cpu_percent), "% CPU");
                        stat(ui, &t.process_count.to_string(), "proc");
                    }
                    None => {
                        ui.label(RichText::new("Measuring…").color(INK_3));
                    }
                }
            }
        });
        ui.add_space(18.);
        let heaviest = profiles
            .iter()
            .filter_map(|c| view.telemetry.get(&c.id))
            .map(|s| s.ram_bytes)
            .max()
            .unwrap_or(0);
        egui::ScrollArea::vertical()
            .id_salt(ws.id)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for card in &profiles {
                    ui.push_id(card.id, |ui| self.card(ui, view, card, heaviest));
                    ui.add_space(8.);
                }
                if slot(ui, profiles.is_empty(), hovering).clicked() {
                    self.dialog = Some(Dialog::Add(ws.id, String::new()));
                }
            });
    }

    fn card(&mut self, ui: &mut Ui, view: &Snapshot, card: &AppCard, heaviest: u64) {
        let state = view.running.get(&card.id).copied().unwrap_or_default();
        let running = state != State::Stopped;
        let suspended = matches!(state, State::Frozen | State::Reclaimed);
        let (_, tone) = thermal(state);
        let icon = view.icons.get(&card.executable_path).map(|icon| {
            self.textures
                .entry(card.executable_path.clone())
                .or_insert_with(|| texture(ui.ctx(), card.id, icon))
                .id()
        });
        let mut module = Frame::new()
            .fill(MODULE)
            .stroke((1., SEAM))
            .corner_radius(10)
            .inner_margin(Margin {
                left: 20,
                right: 16,
                top: 14,
                bottom: 12,
            })
            .begin(ui);
        {
            let ui = &mut module.content_ui;
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if let Some(id) = icon {
                    ui.image((id, vec2(36., 36.)));
                } else {
                    monogram(ui, &card.label, 36.);
                }
                ui.add_space(4.);
                let width = (ui.available_width() - 160.).max(60.);
                ui.vertical(|ui| {
                    ui.set_width(width);
                    ui.spacing_mut().item_spacing.y = 2.;
                    ui.add(
                        egui::Label::new(
                            RichText::new(&card.label)
                                .size(15.)
                                .strong()
                                .color(if running { INK } else { INK_2 }),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&card.label);
                    let mut detail = card
                        .working_dir
                        .as_ref()
                        .unwrap_or(&card.executable_path)
                        .display()
                        .to_string();
                    if !card.args.is_empty() {
                        detail = format!("{detail}  ·  {}", card.args.join(" "));
                    }
                    ui.add(
                        egui::Label::new(RichText::new(&detail).size(12.).color(INK_3)).truncate(),
                    )
                    .on_hover_text(detail);
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    gear(ui, state);
                });
            });
            if running {
                ui.add_space(8.);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 14.;
                    match view.telemetry.get(&card.id) {
                        Some(s) => {
                            let width = (ui.available_width() * 0.28).clamp(60., 200.);
                            let share = if heaviest > 0 {
                                s.ram_bytes as f32 / heaviest as f32
                            } else {
                                0.
                            };
                            meter(ui, width, share, tone)
                                .on_hover_text("Memory compared with the heaviest app here");
                            let (ram, unit) = bytes(s.ram_bytes);
                            stat(ui, &ram, unit);
                            stat(ui, &format!("{:.1}", s.cpu_percent), "% CPU");
                            stat(ui, &s.process_count.to_string(), "proc");
                            if s.is_audio_active {
                                ui.label(RichText::new("AUDIO").monospace().size(11.).color(AMBER))
                                    .on_hover_text("Playing audio, so it will not be frozen");
                            }
                        }
                        None => {
                            ui.label(RichText::new("Measuring…").size(12.).color(INK_3));
                        }
                    }
                });
            }
            if let Some(message) = view.notices.get(&card.id) {
                ui.add_space(4.);
                ui.label(RichText::new(message).size(12.).color(AMBER));
            }
            ui.add_space(10.);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.;
                let (label, cmd) = if !running {
                    ("Launch", Command::LaunchApp(card.id))
                } else if suspended {
                    ("Resume", Command::ToggleFreeze(card.id))
                } else {
                    ("Focus", Command::FocusApp(card.id))
                };
                let lead = if running {
                    button(label)
                } else {
                    egui::Button::new(RichText::new(label).strong().color(EMBER))
                        .min_size(vec2(76., 28.))
                };
                if ui.add(lead).clicked() {
                    self.submit(view, cmd);
                }
                if running && !suspended {
                    if ui.add(ghost("Minimize")).clicked() {
                        self.submit(view, Command::MinimizeApp(card.id));
                    }
                    if cfg!(windows)
                        && ui
                            .add_enabled(view.hook_error.is_none(), ghost("Freeze"))
                            .on_hover_text("Suspend every process of this app")
                            .on_disabled_hover_text("Needs focus monitoring")
                            .clicked()
                    {
                        self.submit(view, Command::ToggleFreeze(card.id));
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if running && ui.add(ghost("Stop")).clicked() {
                        self.dialog = Some(Dialog::Stop(card.id, card.label.clone()));
                    }
                    if ui.add(ghost("Edit")).clicked() {
                        self.dialog = Some(Dialog::profile(card));
                    }
                });
            });
        }
        let bounds = module.content_ui.min_rect().expand(14.);
        if ui.rect_contains_pointer(bounds) {
            module.frame.fill = MODULE_LIT;
        }
        let r = module.end(ui).rect;
        // Heat strip on the module's left edge, with a faint glow while it runs.
        let strip = Rect::from_min_max(
            pos2(r.left() + 1., r.top() + 12.),
            pos2(r.left() + 4., r.bottom() - 12.),
        );
        if running {
            ui.painter().rect_filled(
                Rect::from_min_max(strip.min, pos2(r.left() + 12., strip.max.y)),
                2,
                tone.gamma_multiply(0.08),
            );
        }
        ui.painter()
            .rect_filled(strip, 1.5, if running { tone } else { SEAM_STRONG });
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
            if self.error.is_none() {
                self.dialog = None;
            }
        }
        self.textures
            .retain(|path, _| view.icons.contains_key(path));
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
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
        egui::SidePanel::left("rack")
            .exact_width(224.)
            .resizable(false)
            .frame(Frame::new().fill(GRAPHITE).inner_margin(Margin {
                left: 14,
                right: 14,
                top: 18,
                bottom: 16,
            }))
            .show(ctx, |ui| {
                ui.add_enabled_ui(self.pending.is_none(), |ui| self.sidebar(ui, &view));
            });
        egui::CentralPanel::default()
            .frame(Frame::new().fill(GRAPHITE).inner_margin(Margin {
                left: 28,
                right: 28,
                top: 20,
                bottom: 16,
            }))
            .show(ctx, |ui| {
                if self.dialog.is_none()
                    && let Some(message) = self
                        .error
                        .as_ref()
                        .or(self.shortcuts.error.as_ref())
                        .or(view.shortcut_error.as_ref())
                        .or(view.ipc_error.as_ref())
                        .or(view.monitor_error.as_ref())
                        .or(view.hook_error.as_ref())
                {
                    banner(ui, message);
                    ui.add_space(12.);
                }
                if let Some(ws) = view
                    .config
                    .workspaces
                    .iter()
                    .find(|w| w.id == view.selected)
                {
                    ui.add_enabled_ui(self.pending.is_none(), |ui| {
                        self.workspace(ui, &view, ws, hovering)
                    });
                }
            });
        if let Some(dialog) = &mut self.dialog {
            let result = dialog.show(ctx, &view, &mut self.error, self.pending.is_some());
            match result {
                editor::Action::Cancel => {
                    self.dialog = None;
                    self.error = None;
                }
                editor::Action::Send(cmd) => self.submit(&view, cmd),
                editor::Action::None => {}
            }
        }
    }
}
