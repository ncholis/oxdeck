//! Local, authenticated control of the running deck. No arbitrary launch or PID commands.
use super::{Command, Snapshot, deck::Deck};
use interprocess::local_socket::{
    ListenerOptions, Name,
    tokio::{Stream, prelude::*},
};
use oxdeck_core::{ConfigStore, TelemetrySnapshot};
use oxdeck_pal::{Governor, IconExtractor};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Write},
    path::Path,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot},
    time::timeout,
};
use uuid::Uuid;

/// Operations exposed by the CLI.
#[derive(Serialize, Deserialize)]
pub enum Request {
    /// Display workspace and profile states.
    Status,
    /// Select a workspace by name or ID.
    Switch(String),
    /// Request guarded suspension, never toggle back to active.
    Freeze(String),
}
type Reply = Result<String, String>;
pub(super) type Message = (Request, oneshot::Sender<Reply>);
const LIMIT: usize = 1024 * 1024;

fn key(path: &Path, create: bool) -> io::Result<Uuid> {
    let file = path.with_extension("key");
    if create && !file.exists() {
        let mut tmp =
            tempfile::NamedTempFile::new_in(file.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        tmp.write_all(Uuid::new_v4().as_bytes())?;
        if let Err(e) = tmp.persist_noclobber(&file)
            && e.error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e.error);
        }
    }
    Uuid::from_slice(&std::fs::read(file)?).map_err(io::Error::other)
}

#[cfg(windows)]
fn name(path: &Path) -> io::Result<Name<'static>> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    path.hash(&mut h);
    format!("oxdeck-{:016x}", h.finish())
        .to_ns_name::<interprocess::local_socket::GenericNamespaced>()
}
#[cfg(unix)]
fn name(path: &Path) -> io::Result<Name<'static>> {
    path.with_extension("sock")
        .to_fs_name::<interprocess::local_socket::GenericFilePath>()
}

async fn send(stream: &mut Stream, value: impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(&value)?;
    if bytes.len() > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    stream.write_u32(bytes.len() as u32).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await
}
async fn receive<T: serde::de::DeserializeOwned>(
    stream: &mut Stream,
    limit: usize,
) -> io::Result<T> {
    let n = stream.read_u32().await? as usize;
    if n > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; n];
    stream.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// Blocking client entry point for the CLI only.
pub fn request(store: &ConfigStore, cmd: Request) -> io::Result<String> {
    let secret = key(store.path(), false)?;
    let address = name(store.path())?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            timeout(Duration::from_secs(8), async {
                let mut stream = Stream::connect(address).await?;
                send(&mut stream, (secret, cmd)).await?;
                receive::<Reply>(&mut stream, LIMIT)
                    .await?
                    .map_err(io::Error::other)
            })
            .await
            .map_err(|_| io::ErrorKind::TimedOut)?
        })
}

async fn handle(mut stream: Stream, secret: Uuid, tx: &mpsc::Sender<Message>) -> io::Result<()> {
    let (token, cmd): (Uuid, Request) = receive(&mut stream, 8192).await?;
    if token != secret {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let (reply, rx) = oneshot::channel();
    tx.send((cmd, reply))
        .await
        .map_err(|_| io::ErrorKind::BrokenPipe)?;
    send(
        &mut stream,
        rx.await.map_err(|_| io::ErrorKind::BrokenPipe)?,
    )
    .await
}

pub(super) fn listen(path: &Path, tx: mpsc::Sender<Message>) -> io::Result<()> {
    let secret = key(path, true)?;
    let listener = ListenerOptions::new()
        .name(name(path)?)
        .try_overwrite(true)
        .create_tokio()?;
    tokio::spawn(async move {
        while let Ok(stream) = listener.accept().await {
            // One bounded frame and a deadline per connection, including stalled peers.
            let _ = timeout(Duration::from_secs(6), handle(stream, secret, &tx)).await;
        }
    });
    Ok(())
}

fn usage(sample: Option<TelemetrySnapshot>) -> String {
    sample.map_or_else(
        || "pending".into(),
        |s| {
            format!(
                "{:.1} MiB  {:.1}% CPU  {} proc",
                s.ram_bytes as f64 / 1048576.,
                s.cpu_percent,
                s.process_count
            )
        },
    )
}
fn status(view: &Snapshot) -> String {
    let mut lines = Vec::new();
    for ws in &view.config.workspaces {
        let marker = if ws.id == view.selected { "*" } else { " " };
        lines.push(format!(
            "{marker} {}  {}  {}",
            ws.name,
            ws.id,
            usage(view.total(ws.id))
        ));
        for card in view.config.cards.iter().filter(|c| c.workspace_id == ws.id) {
            let state = view.running.get(&card.id).copied().unwrap_or_default();
            let metrics = if view.running.contains_key(&card.id) {
                usage(view.telemetry.get(&card.id).copied())
            } else {
                String::new()
            };
            lines.push(format!("  {}  {state:?}  {metrics}", card.label));
        }
    }
    lines.join("\n")
}

impl<C: Governor + IconExtractor> Deck<C> {
    pub(super) fn remote(&mut self, request: Request) -> Reply {
        let query = match &request {
            Request::Status => return Ok(status(&self.view)),
            Request::Switch(s) | Request::Freeze(s) => s,
        };
        let mut matches = self
            .view
            .config
            .workspaces
            .iter()
            .filter(|w| w.name.eq_ignore_ascii_case(query) || w.id.to_string() == *query);
        let id = matches.next().ok_or("Unknown workspace")?.id;
        if matches.next().is_some() {
            return Err("Ambiguous workspace. Use its UUID.".into());
        }
        if matches!(request, Request::Switch(_)) {
            self.execute(Command::SwitchWorkspace(id))
                .map_err(|e| e.to_string())?;
            return Ok(format!("Selected {query}"));
        }
        if !C::CAN_FREEZE {
            return Err("Safe freeze unavailable on this platform".into());
        }
        let config = self.view.config.clone();
        let mut errors = Vec::new();
        let mut count = 0;
        for card in config.cards.iter().filter(|c| c.workspace_id == id) {
            if !self.view.running.contains_key(&card.id) || self.suspended(card.id) {
                continue;
            }
            match self.toggle(card.id) {
                Ok(()) => count += 1,
                Err(e) => errors.push(format!("{}: {e}", card.label)),
            }
        }
        if errors.is_empty() {
            Ok(format!("Frozen {count}"))
        } else {
            Err(format!("Frozen {count}\n{}", errors.join("\n")))
        }
    }
}
