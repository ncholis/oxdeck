use crate::{DeckConfig, ValidationError};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use thiserror::Error;

/// Failures are surfaced to the caller instead of resetting a damaged deck.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// No writable per-user config location was reported.
    #[error("No user configuration directory available")]
    NoDirectory,
    /// Filesystem operation failed.
    #[error("Configuration I/O failed: {0}")]
    Io(#[from] io::Error),
    /// Invalid or unrepresentable JSON.
    #[error("Invalid configuration: {0}")]
    Json(#[from] serde_json::Error),
    /// A deck invariant failed.
    #[error(transparent)]
    Validation(#[from] ValidationError),
}

/// JSON store with same-directory atomic replacement.
pub struct ConfigStore(PathBuf);

impl ConfigStore {
    /// Use `OXDECK_CONFIG` when set, else the current user's OS configuration directory.
    pub fn user() -> Result<Self, ConfigError> {
        if let Some(path) = std::env::var_os("OXDECK_CONFIG").filter(|p| !p.is_empty()) {
            return Ok(Self(std::path::absolute(path)?));
        }
        Ok(Self(
            dirs::config_dir()
                .ok_or(ConfigError::NoDirectory)?
                .join("oxdeck")
                .join("deck.json"),
        ))
    }

    /// Use an explicit path, for example in an isolated test directory.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    /// Location of the deck on disk.
    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Initialize on first run only. Never overwrite unreadable data.
    pub fn load(&self) -> Result<DeckConfig, ConfigError> {
        match fs::read(&self.0) {
            Ok(bytes) => {
                let mut config: DeckConfig = serde_json::from_slice(&bytes)?;
                config.validate()?;
                // Only retire the original, untouched starter set. Preserve grouped profiles.
                let starter = [
                    ("Coding", "#7CE3BD"),
                    ("Research", "#90B7FF"),
                    ("Meetings", "#F7BD80"),
                ];
                if config.workspaces.len() >= starter.len()
                    && config
                        .workspaces
                        .iter()
                        .zip(starter)
                        .all(|(ws, (name, color))| {
                            ws.name == name
                                && ws.color_hex == color
                                && ws.hotkey_slot.is_none()
                                && ws.policy == Default::default()
                        })
                {
                    let mut custom = config.workspaces.split_off(starter.len());
                    config
                        .workspaces
                        .retain(|ws| config.cards.iter().any(|c| c.workspace_id == ws.id));
                    if custom.is_empty() && config.workspaces.len() <= 1 {
                        let main = config.workspaces.first_mut();
                        if let Some(ws) = main {
                            ws.name = "Main".into();
                        } else {
                            config
                                .workspaces
                                .push(crate::Workspace::new("Main", "#F74C00"));
                        }
                    }
                    for ws in &mut config.workspaces {
                        ws.color_hex = "#F74C00".into();
                    }
                    config.workspaces.append(&mut custom);
                    self.save(&config)?;
                }
                Ok(config)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let config = DeckConfig::default();
                self.save(&config)?;
                Ok(config)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Validate and flush the complete document before replacing the old one.
    pub fn save(&self, config: &DeckConfig) -> Result<(), ConfigError> {
        config.validate()?;
        let parent = self.0.parent().ok_or(ConfigError::NoDirectory)?;
        fs::create_dir_all(parent)?;
        let mut tmp = NamedTempFile::new_in(parent)?;
        tmp.write_all(&serde_json::to_vec_pretty(config)?)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.0).map_err(|e| e.error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppCard, check_executable};

    #[test]
    fn independent_profiles_survive_replace_and_failed_save() -> Result<(), ConfigError> {
        let dir = tempfile::tempdir()?;
        let store = ConfigStore::at(dir.path().join("deck.json"));
        let mut config = store.load()?;
        let ws = config.workspaces[0].id;
        let path = dir.path().join("agent.exe");
        let mut agent = AppCard::new(ws, path.clone());
        agent.args = vec!["--title".into(), "two words".into(), String::new()];
        agent.working_dir = Some(dir.path().into());
        agent.env_vars.insert("TEST".into(), "a=b".into());
        config.cards = vec![agent, AppCard::new(ws, path)];
        store.save(&config)?;
        let mut invalid = config.clone();
        invalid.cards[0].id = invalid.cards[1].id;
        assert!(store.save(&invalid).is_err());
        assert!(store.load()? == config);
        Ok(())
    }

    #[test]
    fn retire_empty_starters_preserving_profiles() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let store = ConfigStore::at(root.path().join("deck.json"));
        let mut config = store.load()?;
        assert_eq!(config.workspaces.len(), 1);
        config.workspaces = [
            ("Coding", "#7CE3BD"),
            ("Research", "#90B7FF"),
            ("Meetings", "#F7BD80"),
        ]
        .map(|(n, c)| crate::Workspace::new(n, c))
        .into();
        let id = config.workspaces[1].id;
        config
            .cards
            .push(AppCard::new(id, root.path().join("tool.exe")));
        store.save(&config)?;
        let after = store.load()?;
        assert_eq!(after.workspaces.len(), 1);
        assert_eq!(after.workspaces[0].id, id);
        assert!(after.cards == config.cards);
        assert!(store.load()? == after);
        Ok(())
    }

    #[test]
    fn corrupt_file_is_preserved() -> Result<(), io::Error> {
        let dir = tempfile::tempdir()?;
        let store = ConfigStore::at(dir.path().join("deck.json"));
        fs::write(store.path(), b"{")?;
        assert!(store.load().is_err());
        assert_eq!(fs::read(store.path())?, b"{");
        Ok(())
    }

    #[test]
    fn rejects_system_processes_including_bundles_and_mixed_case() {
        for name in [
            "Explorer.EXE",
            "dwm.exe.",
            "csrss.exe",
            "SVCHOST.exe",
            "WindowServer",
            "launchd",
            "Finder.app",
            "Dock",
        ] {
            assert!(check_executable(Path::new(name)).is_err(), "{name}");
        }
        assert!(check_executable(Path::new("my-explorer.exe")).is_ok());
    }
}
