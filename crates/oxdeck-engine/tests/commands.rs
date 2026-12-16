#![forbid(unsafe_code)]
use oxdeck_core::ConfigStore;
use oxdeck_engine::{Command, Engine};
use std::{env, sync::mpsc, time::Duration};

#[test]
fn submitted_changes_publish_only_after_commit_and_survive_shutdown()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("deck.json");
    let (notify, wake) = mpsc::channel();
    let engine = Engine::start(ConfigStore::at(&path), move || {
        let _ = notify.send(());
    })?;
    assert!(Engine::start(ConfigStore::at(&path), || {}).is_err());
    let selected = engine.snapshot().selected;
    let exe = env::current_exe()?;
    engine.send(Command::Import(selected, vec![exe.clone(), exe]))?;
    while engine.snapshot().completed < 1 {
        wake.recv_timeout(Duration::from_secs(5))?;
    }
    let view = engine.snapshot();
    assert!(view.error.is_none(), "{:?}", view.error);
    assert_eq!(view.config.cards.len(), 2);
    assert_ne!(view.config.cards[0].id, view.config.cards[1].id);
    let mut profile = view.config.cards[1].clone();
    profile.label.clear();
    engine.send(Command::SaveProfile(profile.clone()))?;
    while engine.snapshot().completed < 2 {
        wake.recv_timeout(Duration::from_secs(5))?;
    }
    assert!(engine.snapshot().error.is_some());
    assert!(engine.snapshot().config == view.config);
    profile.label = "Independent".into();
    engine.send(Command::SaveProfile(profile.clone()))?;
    drop(engine);
    let saved = ConfigStore::at(&path).load()?;
    assert!(saved.cards[0] == view.config.cards[0]);
    assert!(saved.cards[1] == profile);
    Ok(())
}

#[test]
fn cli_and_hotkeys_share_selection_without_acknowledging_ui_commands()
-> Result<(), Box<dyn std::error::Error>> {
    use oxdeck_engine::ipc::{Request, request};
    let root = tempfile::tempdir()?;
    let path = root.path().join("deck.json");
    let store = ConfigStore::at(&path);
    let mut config = store.load()?;
    config.global_hotkeys = true;
    config.workspaces[0].hotkey_slot = Some(9);
    config
        .workspaces
        .push(oxdeck_core::Workspace::new("Second space", "#F74C00"));
    store.save(&config)?;
    let (tx, rx) = mpsc::channel();
    let engine = Engine::start(ConfigStore::at(&path), move || {
        let _ = tx.send(());
    })?;
    rx.recv_timeout(Duration::from_secs(5))?;
    assert_eq!(engine.snapshot().ipc_error, None);
    assert!(request(&store, Request::Status)?.contains("* Main"));
    request(&store, Request::Switch("second space".into()))?;
    assert_eq!(engine.snapshot().selected, config.workspaces[1].id);
    assert!(request(&store, Request::Switch("missing".into())).is_err());
    if cfg!(windows) {
        assert_eq!(request(&store, Request::Freeze("Main".into()))?, "Frozen 0");
    }
    engine.shortcuts()(9);
    while engine.snapshot().selected != config.workspaces[0].id {
        rx.recv_timeout(Duration::from_secs(5))?;
    }
    assert_eq!(engine.snapshot().completed, 0);
    drop(engine);
    assert!(request(&store, Request::Status).is_err());
    Ok(())
}
