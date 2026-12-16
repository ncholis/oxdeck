use crate::style::*;
use eframe::egui::{self, Align, Context, Layout, RichText, TextEdit, Ui};
use oxdeck_core::{AppCard, Workspace};
use oxdeck_engine::{Command, Snapshot};
use std::{collections::BTreeMap, path::PathBuf};
use uuid::Uuid;

pub enum Dialog {
    Add(Uuid, String),
    Profile(Box<Profile>),
    Workspace(Workspace),
    Stop(Uuid, String),
    /// Closing Oxdeck would end this many terminals.
    Quit(usize),
    /// Pane key reference.
    Keys,
}

pub enum Action {
    None,
    Cancel,
    Send(Command),
    Quit,
}

pub struct Profile {
    card: AppCard,
    cwd: String,
    env: Vec<(String, String)>,
}

impl Profile {
    fn save(&self) -> Result<AppCard, String> {
        let mut card = self.card.clone();
        card.label = card.label.trim().to_owned();
        card.working_dir = (!self.cwd.is_empty()).then(|| PathBuf::from(&self.cwd));
        let mut vars = BTreeMap::new();
        for (key, val) in &self.env {
            if key.trim().is_empty() || key.contains('=') {
                return Err("Enter a variable name without '='.".into());
            }
            if vars.keys().any(|k: &String| {
                if cfg!(windows) {
                    k.eq_ignore_ascii_case(key)
                } else {
                    k == key
                }
            }) {
                return Err(format!("Duplicate environment variable: {key}"));
            }
            vars.insert(key.clone(), val.clone());
        }
        card.env_vars = vars;
        card.validate().map_err(|e| e.to_string())?;
        Ok(card)
    }

    fn fields(&mut self, ui: &mut Ui) {
        ui.add(
            egui::Label::new(
                RichText::new(self.card.executable_path.display().to_string()).color(INK_2),
            )
            .truncate(),
        )
        .on_hover_text(self.card.executable_path.display().to_string());
        field(ui, "Profile label", &mut self.card.label, "Project name");
        field(
            ui,
            "Working directory",
            &mut self.cwd,
            "Inherit the deck's directory",
        );
        items(ui, "Arguments", &mut self.card.args, |ui, arg| {
            ui.add(
                TextEdit::singleline(arg)
                    .hint_text(hint("One literal argument"))
                    .desired_width(ui.available_width() - 50.),
            );
        });
        items(ui, "Environment", &mut self.env, |ui, (name, value)| {
            let width = ui.available_width() - 60.;
            ui.add(
                TextEdit::singleline(name)
                    .hint_text(hint("NAME"))
                    .desired_width(width * 0.36),
            );
            ui.add(
                TextEdit::singleline(value)
                    .hint_text(hint("Value"))
                    .desired_width(width * 0.64),
            );
        });
        ui.label(
            RichText::new("Values are stored in plain text on this computer.")
                .size(12.)
                .color(INK_2),
        );
    }
}

fn items<T: Default>(
    ui: &mut Ui,
    title: &str,
    entries: &mut Vec<T>,
    render: impl Fn(&mut Ui, &mut T),
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).size(12.).color(INK_2));
        if ui.add(button("+ Add")).clicked() {
            entries.push(T::default());
        }
    });
    let mut remove = None;
    for (index, entry) in entries.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            render(ui, entry);
            if ui.small_button("−").on_hover_text("Remove row").clicked() {
                remove = Some(index);
            }
        });
    }
    if let Some(index) = remove {
        entries.remove(index);
    }
}

/// The theme overrides every text colour, so hints need their own to not read as values.
fn hint(text: &str) -> RichText {
    RichText::new(text).color(INK_3)
}

fn field(ui: &mut Ui, label: &str, text: &mut String, placeholder: &str) {
    ui.label(RichText::new(label).size(12.).color(INK_2));
    ui.add(
        TextEdit::singleline(text)
            .desired_width(f32::INFINITY)
            .hint_text(hint(placeholder)),
    );
}

impl Dialog {
    pub fn workspace(ws: Workspace) -> Self {
        Self::Workspace(ws)
    }

    pub fn profile(card: &AppCard) -> Self {
        Self::Profile(Box::new(Profile {
            cwd: card
                .working_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            env: card
                .env_vars
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            card: card.clone(),
        }))
    }

    pub fn show(
        &mut self,
        ctx: &Context,
        view: &Snapshot,
        error: &mut Option<String>,
        pending: bool,
    ) -> Action {
        let mut action = Action::None;
        let response = egui::Modal::new(egui::Id::new("editor"))
            .frame(surface())
            .show(ctx, |ui| {
                ui.set_width((ctx.screen_rect().width() - 72.).min(476.));
                ui.add_enabled_ui(!pending, |ui| {
                    let (heading, confirm) = match self {
                        Self::Add(..) => ("Add application", "Add profile"),
                        Self::Workspace(_) => ("Workspace", "Save"),
                        Self::Stop(..) => ("Stop application?", "Stop"),
                        Self::Profile(_) => ("Edit profile", "Save changes"),
                        Self::Quit(_) => ("Close Oxdeck?", "Close"),
                        Self::Keys => ("Pane keys", ""),
                    };
                    ui.label(RichText::new(heading).strong().size(19.));
                    egui::ScrollArea::vertical()
                        .max_height((ctx.screen_rect().height() - 210.).max(120.))
                        .show(ui, |ui| self.fields(ui, view));
                    if let Some(message) = error.as_ref() {
                        ui.colored_label(WARN, message);
                    }
                    ui.separator();
                    // One row high, else it fills the height left by a taller dialog.
                    let row = egui::vec2(ui.available_width(), 30.);
                    ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
                        if matches!(self, Self::Keys) {
                            if ui.add(button("Close")).clicked() {
                                action = Action::Cancel;
                            }
                            return;
                        }
                        let submit = if matches!(self, Self::Stop(..) | Self::Quit(_)) {
                            primary(confirm).fill(WARN)
                        } else {
                            primary(confirm)
                        };
                        if ui.add(submit).clicked() {
                            match self.command() {
                                Ok(result) => action = result,
                                Err(e) => *error = Some(e),
                            }
                        }
                        if ui.add(button("Cancel")).clicked() {
                            action = Action::Cancel;
                        }
                        if let Self::Profile(profile) = self
                            && !view.running.contains_key(&profile.card.id)
                            && ui
                                .add(button("Remove"))
                                .on_hover_text("Remove this profile from the deck")
                                .clicked()
                        {
                            action = Action::Send(Command::RemoveProfile(profile.card.id));
                        }
                    });
                });
            });
        if !pending && response.should_close() {
            Action::Cancel
        } else {
            action
        }
    }

    fn fields(&mut self, ui: &mut Ui, view: &Snapshot) {
        match self {
            Self::Add(_, path) => field(
                ui,
                "Application path",
                path,
                "Absolute path to an application",
            ),
            Self::Workspace(ws) => {
                field(ui, "Name", &mut ws.name, "Workspace name");
                ui.horizontal(|ui| {
                    ui.label("Global shortcut");
                    egui::ComboBox::from_id_salt("shortcut")
                        .selected_text(
                            ws.hotkey_slot
                                .map_or_else(|| "None".into(), |n| format!("{}+{n}", modifier())),
                        )
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut ws.hotkey_slot, None, "None");
                            for n in 1..=9 {
                                if !view
                                    .config
                                    .workspaces
                                    .iter()
                                    .any(|w| w.id != ws.id && w.hotkey_slot == Some(n))
                                {
                                    ui.selectable_value(
                                        &mut ws.hotkey_slot,
                                        Some(n),
                                        format!("{}+{n}", modifier()),
                                    );
                                }
                            }
                        });
                });
                if !view.config.global_hotkeys && ws.hotkey_slot.is_some() {
                    ui.colored_label(INK_2, "Turn on Shortcuts at the bottom of the sidebar.");
                }
                if cfg!(windows) {
                    ui.horizontal(|ui| {
                        ui.label("Auto-freeze delay");
                        let mut seconds = ws
                            .policy
                            .idle_timeout_secs
                            .unwrap_or(view.config.idle_timeout_secs);
                        if ui
                            .add(
                                egui::DragValue::new(&mut seconds)
                                    .range(1..=86400)
                                    .suffix(" s"),
                            )
                            .changed()
                        {
                            ws.policy.idle_timeout_secs = Some(seconds);
                        }
                        if ui.small_button("Use default").clicked() {
                            ws.policy.idle_timeout_secs = None;
                        }
                    });
                    ui.checkbox(
                        &mut ws.policy.allow_reclaim,
                        format!(
                            "Trim frozen apps above {}% system RAM usage",
                            view.config.ram_pressure_percent
                        ),
                    );
                }
                ui.horizontal(|ui| {
                    ui.label("Accent");
                    for hex in ["#F74C00", "#D97706", "#E3A008", "#8A94A6", "#E6EDF3"] {
                        let swatch = egui::Button::new("")
                            .fill(egui::Color32::from_hex(hex).unwrap_or(INK_2))
                            .min_size(egui::vec2(32., 32.));
                        let swatch = ui.add(swatch).on_hover_text(hex);
                        if ws.color_hex == hex {
                            ui.painter()
                                .circle_filled(swatch.rect.center(), 5., GRAPHITE);
                        }
                        if swatch.clicked() {
                            ws.color_hex = hex.into();
                        }
                    }
                });
            }
            Self::Profile(profile) => {
                if cfg!(windows) {
                    ui.checkbox(
                        &mut profile.card.auto_freeze_enabled,
                        "Auto-freeze when idle in the background",
                    );
                }
                ui.checkbox(&mut profile.card.terminal, "Run in a built-in terminal");
                profile.fields(ui);
                if view.running.contains_key(&profile.card.id) {
                    ui.label(
                        "Launch arguments, directory and environment apply on the next launch.",
                    );
                }
            }
            Self::Quit(count) => {
                let what = if *count == 1 {
                    "1 terminal".to_owned()
                } else {
                    format!("{count} terminals")
                };
                ui.label(format!(
                    "This ends {what} and everything running inside. Other apps stay open."
                ));
            }
            Self::Keys => {
                ui.label(RichText::new("Press Ctrl+B, release it, then press:").color(INK_2));
                egui::Grid::new("keys").spacing([24., 6.]).show(ui, |ui| {
                    for (key, action) in crate::keys::HELP {
                        ui.label(RichText::new(key).monospace().color(AMBER));
                        ui.label(action);
                        ui.end_row();
                    }
                });
                ui.add_space(4.);
                let chord = format!("Ctrl+{}+B", modifier());
                ui.label(
                    RichText::new(format!(
                        "From another app, press {chord} instead. It needs Shortcuts to be on."
                    ))
                    .size(12.)
                    .color(INK_2),
                );
            }
            Self::Stop(_, name) => {
                ui.label(format!(
                    "Stop {name} and its child processes? Unsaved work may be lost."
                ));
            }
        }
    }

    fn command(&self) -> Result<Action, String> {
        Ok(Action::Send(match self {
            Self::Quit(_) => return Ok(Action::Quit),
            Self::Keys => return Ok(Action::Cancel),
            Self::Add(ws, path) => Command::Import(*ws, vec![path.trim().trim_matches('"').into()]),
            Self::Profile(profile) => Command::SaveProfile(profile.save()?),
            Self::Workspace(ws) => {
                let mut ws = ws.clone();
                ws.name = ws.name.trim().to_owned();
                if ws.name.is_empty() {
                    return Err("Give this workspace a name.".into());
                }
                Command::SaveWorkspace(ws)
            }
            Self::Stop(id, _) => Command::StopApp(*id),
        }))
    }
}
