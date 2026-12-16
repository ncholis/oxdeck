//! Control the local deck.
#![forbid(unsafe_code)]
use anyhow::Result;
use clap::{Parser, Subcommand};
use oxdeck_core::ConfigStore;
use oxdeck_engine::ipc::{Request, request};

#[derive(Parser)]
#[command(version, about = "Oxdeck workspace companion")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print the current user's deck location without modifying it.
    ConfigPath,
    /// Show current workspaces, profiles and live metrics.
    Status,
    /// Activate a workspace by name or UUID.
    Switch { workspace: String },
    /// Freeze eligible profiles without resuming already frozen ones.
    Freeze { workspace: String },
}

fn main() -> Result<()> {
    let command = Cli::parse().command;
    let store = ConfigStore::user()?;
    let cmd = match command {
        Command::ConfigPath => {
            println!("{}", store.path().display());
            return Ok(());
        }
        Command::Status => Request::Status,
        Command::Switch { workspace } => Request::Switch(workspace),
        Command::Freeze { workspace } => Request::Freeze(workspace),
    };
    let response = request(&store, cmd).map_err(|e| {
        if matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
        ) {
            anyhow::Error::new(e).context("Open oxdeck-ui first")
        } else {
            anyhow::Error::new(e)
        }
    })?;
    println!("{response}");
    Ok(())
}
