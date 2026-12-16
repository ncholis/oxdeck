use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
};
use thiserror::Error;
use uuid::Uuid;

/// Invalid user input or incompatible configuration.
#[derive(Debug, Error)]
pub enum ValidationError {
    /// A field or relationship violates a deck invariant.
    #[error("{0}")]
    Invalid(&'static str),
    /// The target is an operating system component.
    #[error("Protected system application: {0}")]
    Protected(PathBuf),
}

/// Reject protected names on import and again after resolving aliases at launch.
pub fn check_executable(path: &Path) -> Result<(), ValidationError> {
    const BLOCKED: &[&str] = &[
        "explorer",
        "dwm",
        "csrss",
        "svchost",
        "windowserver",
        "launchd",
        "finder",
        "dock",
    ];
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(ValidationError::Invalid("Invalid application name"))?
        .trim_end_matches(['.', ' '])
        .to_ascii_lowercase();
    let stem = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".app"))
        .unwrap_or(&name);
    if BLOCKED.contains(&stem) {
        return Err(ValidationError::Protected(path.into()));
    }
    Ok(())
}

/// Per-workspace overrides. None inherits the deck setting.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourcePolicy {
    /// Delay before idle handling, in seconds.
    pub idle_timeout_secs: Option<u64>,
    /// Whether memory may be trimmed under pressure.
    pub allow_reclaim: bool,
}

/// A named group of independent launch profiles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    /// Persistent identity.
    pub id: Uuid,
    /// Workspace name.
    pub name: String,
    /// RGB accent in #RRGGBB format.
    pub color_hex: String,
    /// Optional global shortcut digit.
    pub hotkey_slot: Option<u8>,
    /// Resource overrides.
    pub policy: ResourcePolicy,
    /// Pane tree. None until the first app is opened.
    #[serde(default)]
    pub layout: Option<crate::layout::Pane>,
}

impl Workspace {
    /// Create a workspace without binding a shortcut.
    pub fn new(name: impl Into<String>, color: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            color_hex: color.into(),
            hotkey_slot: None,
            policy: ResourcePolicy::default(),
            layout: None,
        }
    }
}

/// One launch profile. Multiple profiles can share the same binary.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppCard {
    /// Independent runtime identity.
    pub id: Uuid,
    /// Owning workspace.
    pub workspace_id: Uuid,
    /// User-defined display name.
    pub label: String,
    /// Absolute executable or bundle path.
    pub executable_path: PathBuf,
    /// Literal arguments, without shell expansion.
    pub args: Vec<String>,
    /// Optional absolute starting directory.
    pub working_dir: Option<PathBuf>,
    /// Overrides applied to the inherited environment.
    pub env_vars: BTreeMap<String, String>,
    /// Opt-in for idle suspension.
    pub auto_freeze_enabled: bool,
    /// Run inside a built-in terminal instead of its own window.
    #[serde(default)]
    pub terminal: bool,
}

impl AppCard {
    /// Build a new, unsaved profile with a fresh ID.
    pub fn new(workspace_id: Uuid, path: PathBuf) -> Self {
        let label = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        Self {
            id: Uuid::new_v4(),
            workspace_id,
            label,
            executable_path: path,
            args: Vec::new(),
            working_dir: None,
            env_vars: BTreeMap::new(),
            auto_freeze_enabled: false,
            terminal: false,
        }
    }

    /// Validate without probing the filesystem, which may be offline.
    pub fn validate(&self) -> Result<(), ValidationError> {
        use ValidationError::Invalid;
        check_executable(&self.executable_path)?;
        if self.label.trim().is_empty() || !self.executable_path.is_absolute() {
            return Err(Invalid("Provide a label and an absolute application path"));
        }
        if self.working_dir.as_ref().is_some_and(|p| !p.is_absolute()) {
            return Err(Invalid("Working directory must be absolute"));
        }
        if self.args.iter().any(|arg| arg.contains('\0'))
            || self
                .env_vars
                .iter()
                .any(|(k, v)| k.is_empty() || k.contains(['=', '\0']) || v.contains('\0'))
        {
            return Err(Invalid("Invalid argument or environment entry"));
        }
        Ok(())
    }
}

/// Complete configuration committed as a single document.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeckConfig {
    /// Default idle delay.
    pub idle_timeout_secs: u64,
    /// System memory pressure threshold, from 1 to 100.
    pub ram_pressure_percent: u8,
    /// Master switch for workspace shortcuts.
    pub global_hotkeys: bool,
    /// Ordered tabs, always nonempty after validation.
    pub workspaces: Vec<Workspace>,
    /// Ordered application profiles.
    pub cards: Vec<AppCard>,
}

impl Default for DeckConfig {
    fn default() -> Self {
        Self {
            idle_timeout_secs: 300,
            ram_pressure_percent: 85,
            global_hotkeys: false,
            workspaces: vec![Workspace::new("Main", "#F74C00")],
            cards: Vec::new(),
        }
    }
}

impl DeckConfig {
    /// Enforce referential integrity before loading or replacing a deck.
    pub fn validate(&self) -> Result<(), ValidationError> {
        use ValidationError::Invalid;
        if self.workspaces.is_empty()
            || !(1..=100).contains(&self.ram_pressure_percent)
            || self.idle_timeout_secs == 0
        {
            return Err(Invalid("Invalid deck settings or empty workspace list"));
        }
        let mut ids = HashSet::new();
        let mut slots = HashSet::new();
        for ws in &self.workspaces {
            if ws.name.trim().is_empty()
                || !ids.insert(ws.id)
                || ws.policy.idle_timeout_secs == Some(0)
                || ws
                    .hotkey_slot
                    .is_some_and(|s| !(1..=9).contains(&s) || !slots.insert(s))
                || !ws
                    .color_hex
                    .strip_prefix('#')
                    .is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err(Invalid(
                    "Invalid workspace name, ID, policy, shortcut or color",
                ));
            }
        }
        let mut profiles = HashSet::new();
        for card in &self.cards {
            if !ids.contains(&card.workspace_id) || !profiles.insert(card.id) {
                return Err(Invalid("Orphaned or duplicate profile ID"));
            }
            card.validate()?;
        }
        Ok(())
    }
}
