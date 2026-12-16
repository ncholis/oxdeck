use super::*;
use std::{env, sync::mpsc, time::Duration};

#[test]
fn dropping_same_binary_twice_creates_two_profiles_on_selected_workspace() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = ConfigStore::at(root.path().join("deck.json"));
    let mut config = store.load()?;
    config.workspaces.push(Workspace::new("Second", "#F74C00"));
    store.save(&config)?;
    let (tx, rx) = mpsc::channel();
    let engine = Engine::start(store, move || {
        let _ = tx.send(());
    })?;
    let mut app = DeckApp::new(engine);
    let ctx = Context::default();
    let tab = app.engine.snapshot().config.workspaces[1].id;
    app.engine.send(Command::SwitchWorkspace(tab))?;
    while app.engine.snapshot().completed < 1 {
        rx.recv_timeout(Duration::from_secs(5))?;
    }
    let file = egui::DroppedFile {
        path: Some(env::current_exe()?),
        ..Default::default()
    };
    let input = egui::RawInput {
        dropped_files: vec![file.clone(), file],
        ..Default::default()
    };
    let _output = ctx.run(input, |ctx| app.draw(ctx));
    while app.engine.snapshot().completed < 2 {
        rx.recv_timeout(Duration::from_secs(5))?;
    }
    let view = app.engine.snapshot();
    assert!(view.error.is_none(), "{:?}", view.error);
    assert_eq!(view.config.cards.len(), 2);
    assert!(view.config.cards.iter().all(|c| c.workspace_id == tab));
    assert_ne!(view.config.cards[0].id, view.config.cards[1].id);
    Ok(())
}
