use super::*;
use hc_proto::watch::{DocKey, Document};
use serde_json::{Value, json};

fn pending(app: &mut App) {
    app.open_attach = Arc::new(|_| Box::pin(std::future::pending()));
    app.pane = pane::Pane::new(app.pane_tx.clone(), app.open_attach.clone());
}

fn publish_focus_doc(app: &mut App, value: Value, version: u64) {
    app.view.documents_mut().insert(
        DocKey {
            machine: None,
            name: FOCUS_DOC_NAME.into(),
        },
        Arc::new(Document {
            value,
            version,
            read: true,
            ..Default::default()
        }),
    );
    app.reconcile_published_view();
}

#[tokio::test]
async fn placeholder_before_first_read_does_not_become_the_baseline() {
    let mut app = app_with_spaces(&[("t1", "acme-shop"), ("t2", "docs")]);
    pending(&mut app);
    app.focused = Some("t1".into());
    app.refresh_projection();

    // The watcher publishes a null, unread placeholder before the first fetch.
    app.view.documents_mut().insert(
        DocKey {
            machine: None,
            name: FOCUS_DOC_NAME.into(),
        },
        Arc::new(Document::default()),
    );
    app.reconcile_published_view();

    // The first real read holds a request written before startup: baseline only.
    publish_focus_doc(
        &mut app,
        json!({"schema": 1, "id": "req-old", "target": {"terminal": "t2"}}),
        4,
    );
    assert_eq!(app.focused.as_deref(), Some("t1"));
}

#[tokio::test]
async fn startup_baseline_is_ignored_and_subsequent_terminal_request_applies_silently() {
    let mut app = app_with_spaces(&[("t1", "acme-shop"), ("t2", "docs")]);
    pending(&mut app);
    app.focused = Some("t1".into());
    app.refresh_projection();

    // Baseline document already present on startup must be recorded, not applied.
    publish_focus_doc(
        &mut app,
        json!({"schema": 1, "id": "req-0", "target": {"terminal": "t2"}}),
        1,
    );
    assert_eq!(app.focused.as_deref(), Some("t1"));
    assert!(app.notice.is_none());

    // A new request ID moves focus silently.
    publish_focus_doc(
        &mut app,
        json!({"schema": 1, "id": "req-1", "target": {"terminal": "t2"}}),
        2,
    );
    assert_eq!(app.focused.as_deref(), Some("t2"));
    assert!(app.notice.is_none());

    // Re-publishing the same ID (e.g. after reconnect) does not replay.
    app.focused = Some("t1".into());
    app.refresh_projection();
    publish_focus_doc(
        &mut app,
        json!({"schema": 1, "id": "req-1", "target": {"terminal": "t2"}}),
        2,
    );
    assert_eq!(app.focused.as_deref(), Some("t1"));
}

#[tokio::test]
async fn focus_request_supports_one_based_index_and_space_tab_names() {
    let mut app = app_with_spaces(&[("t1", "acme-shop"), ("t2", "docs")]);
    pending(&mut app);
    let mut terms = app
        .view
        .inventory
        .terminals()
        .values()
        .cloned()
        .collect::<Vec<_>>();
    for t in &mut terms {
        t.argv = vec!["claude".into()];
        t.status = Some(serde_json::from_value(json!({"state": "idle"})).unwrap());
    }
    app.view.inventory_mut().replace(2, terms);
    app.focused = Some("t1".into());
    app.refresh_projection();
    publish_focus_doc(&mut app, Value::Null, 1);

    // Index 0 is invalid (1-based) and ignored.
    publish_focus_doc(
        &mut app,
        json!({"schema": 1, "id": "req-zero", "target": {"index": 0}}),
        2,
    );
    assert_eq!(app.focused.as_deref(), Some("t1"));

    // Index 2 focuses the second agent.
    publish_focus_doc(
        &mut app,
        json!({"schema": 1, "id": "req-idx-2", "target": {"index": 2}}),
        3,
    );
    assert_eq!(app.focused.as_deref(), Some("t2"));

    // Space name switches back to acme-shop.
    publish_focus_doc(
        &mut app,
        json!({"schema": 1, "id": "req-space", "target": {"space": "acme-shop"}}),
        4,
    );
    assert_eq!(app.focused.as_deref(), Some("t1"));

    // Space + tab name (using tab label "docs" or tab's workspace).
    let docs_tab = app
        .projection
        .snapshot
        .tabs
        .iter()
        .find(|t| {
            app.projection
                .snapshot
                .panes
                .iter()
                .any(|p| p.tab_id == t.tab_id && p.pane_id == "t2")
        })
        .unwrap()
        .label
        .clone();
    publish_focus_doc(
        &mut app,
        json!({"schema": 1, "id": "req-space-tab", "target": {"space": "docs", "tab": docs_tab}}),
        5,
    );
    assert_eq!(app.focused.as_deref(), Some("t2"));
}

#[tokio::test]
async fn focus_request_ignored_when_locked_non_normal_or_modal_open() {
    let mut app = app_with_spaces(&[("t1", "acme-shop"), ("t2", "docs")]);
    pending(&mut app);
    app.focused = Some("t1".into());
    app.refresh_projection();
    publish_focus_doc(&mut app, Value::Null, 1);

    app.keyboard_locked = true;
    publish_focus_doc(
        &mut app,
        json!({"schema": 1, "id": "req-locked", "target": {"terminal": "t2"}}),
        2,
    );
    assert_eq!(app.focused.as_deref(), Some("t1"));
    app.keyboard_locked = false;

    // Unlocking must not replay the ignored request.
    publish_focus_doc(
        &mut app,
        json!({"schema": 1, "id": "req-locked", "target": {"terminal": "t2"}}),
        2,
    );
    assert_eq!(app.focused.as_deref(), Some("t1"));

    app.mode = Mode::Copy;
    publish_focus_doc(
        &mut app,
        json!({"schema": 1, "id": "req-copy", "target": {"terminal": "t2"}}),
        3,
    );
    assert_eq!(app.focused.as_deref(), Some("t1"));
    app.mode = Mode::Normal;

    app.help = true;
    publish_focus_doc(
        &mut app,
        json!({"schema": 1, "id": "req-help", "target": {"terminal": "t2"}}),
        4,
    );
    assert_eq!(app.focused.as_deref(), Some("t1"));
    app.help = false;

    // Invalid schema / empty id are ignored.
    publish_focus_doc(
        &mut app,
        json!({"schema": 2, "id": "req-bad-schema", "target": {"terminal": "t2"}}),
        5,
    );
    publish_focus_doc(
        &mut app,
        json!({"schema": 1, "id": "  ", "target": {"terminal": "t2"}}),
        6,
    );
    assert_eq!(app.focused.as_deref(), Some("t1"));
}

#[tokio::test]
async fn focus_request_supports_remote_machine_terminal() {
    let mut app = app_with_spaces(&[("t1", "acme-shop")]);
    pending(&mut app);
    app.focused = Some("t1".into());

    let mut remote_t7 = crate::sidebar::fixture::term("host-b/t7");
    remote_t7.cwd = "/home/user/acme-shop".into();
    remote_t7.labels.insert("herdr.space".into(), "sp-b".into());
    remote_t7.labels.insert("herdr.tab".into(), "tb-b".into());
    let mut terms = app
        .view
        .inventory
        .terminals()
        .values()
        .cloned()
        .collect::<Vec<_>>();
    terms.push(remote_t7);
    let machine: hc_proto::machine::MachineView = serde_json::from_value(json!({
        "name": "host-b",
        "target": "host-b",
        "id": "id-host-b",
        "host": "host-b",
        "version": "0.1.23",
        "state": "connected"
    }))
    .unwrap();
    app.view.machines = Some(vec![machine]);
    app.view.inventory_mut().replace(2, terms);
    app.refresh_projection();
    publish_focus_doc(&mut app, Value::Null, 1);

    publish_focus_doc(
        &mut app,
        json!({"schema": 1, "id": "req-remote", "machine": "host-b", "target": {"terminal": "t7"}}),
        2,
    );
    assert_eq!(app.focused.as_deref(), Some("host-b/t7"));

    // `machine` beside the terminal inside `target` works the same way.
    app.focused = Some("t1".into());
    app.refresh_projection();
    publish_focus_doc(
        &mut app,
        json!({"schema": 1, "id": "req-remote-2", "target": {"machine": "host-b", "terminal": "t7"}}),
        3,
    );
    assert_eq!(app.focused.as_deref(), Some("host-b/t7"));
}
