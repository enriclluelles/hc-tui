//! The workspace branch probe end to end on a fake core: the exact
//! `machine.exec` request, the branch in the sidebar, blank on every
//! failure, and no probe wherever the core's `repository_facts` apply.
use super::waiting::waiting_app;
use super::*;
use crate::sidebar::fixture::{machine, term};
use crate::testcore::{self, FakeCore};
use hc_proto::frame::{Frame, Kind};
use hc_proto::terminal::RepositoryFacts;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::mpsc;

/// The hello every probe test advertises, `machine.exec` included.
pub(super) const METHODS: &[&str] = &["machine.exec", "doc.get", "machine.list", "terminal.list"];

pub(super) type Answers = Arc<dyn Fn(&Value) -> Result<Value, Value> + Send + Sync>;

/// Serves every conn the app opens: fixed answers for the watcher-ish
/// reads, `answers` for the rest (`Err` goes out as a JSON-RPC error).
/// Every request lands on `requests`, recorded before it is answered.
pub(super) fn serve(
    mut rpc_rx: mpsc::Receiver<FakeCore>,
    requests: mpsc::Sender<Value>,
    methods: &'static [&'static str],
    answers: Answers,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(mut core) = rpc_rx.recv().await {
            let requests = requests.clone();
            let answers = answers.clone();
            tokio::spawn(async move {
                let _ = requests.send(json!({"method": CONNECT})).await;
                core.read_hello().await;
                core.answer_hello(true, methods, &[]).await;
                while let Some(frame) = core.try_read_frame().await {
                    if frame.channel != 0 || frame.kind != Kind::Data {
                        continue;
                    }
                    let req: Value = serde_json::from_slice(&frame.payload).unwrap();
                    let _ = requests
                        .send(json!({"method": req["method"], "params": req["params"]}))
                        .await;
                    let reply = match req["method"].as_str() {
                        Some("doc.get") => Ok(json!({"value": null, "version": 1})),
                        Some("machine.list") => Ok(json!({"machines": []})),
                        Some("terminal.list") => Ok(json!({"terminals": []})),
                        _ => answers(&req),
                    };
                    if reply == hang() {
                        continue;
                    }
                    let message = match reply {
                        Ok(result) => json!({"jsonrpc": "2.0", "id": req["id"], "result": result}),
                        Err(error) => json!({"jsonrpc": "2.0", "id": req["id"], "error": error}),
                    };
                    let payload = serde_json::to_vec(&message).unwrap();
                    core.send(&Frame::data(0, payload).encode()).await;
                }
            });
        }
    })
}

/// A finished `machine.exec`: code, `timed_out`, stdout and stderr,
/// base64 the way the wire sends them.
pub(super) fn ran(code: i64, timed_out: bool, stdout: &str, stderr: &str) -> Result<Value, Value> {
    Ok(json!({
        "code": code, "signal": null,
        "stdout": crate::selection::base64_encode(stdout.as_bytes()),
        "stderr": crate::selection::base64_encode(stderr.as_bytes()),
        "truncated": false, "timed_out": timed_out, "ms": 1,
    }))
}

/// The home folder in the home-rule tests.
pub(super) const HOME: &str = "/home/user";

/// Recorded on `requests` for every connection the app opens.
pub(super) const CONNECT: &str = "<connect>";

/// A request the fake core reads and never answers (a hung machine).
pub(super) fn hang() -> Result<Value, Value> {
    Err(json!({"hang": true}))
}

/// A JSON-RPC error of `kind`, the way `hc` sends one.
pub(super) fn rpc_error(code: i64, kind: &str) -> Result<Value, Value> {
    Err(json!({"code": code, "message": kind, "data": {"kind": kind}}))
}

fn denied() -> Result<Value, Value> {
    rpc_error(-32000, "denied")
}

/// Publishes `terms` (plus `features` on the core's hello) and runs the
/// reconcile path a watcher publish takes.
pub(super) fn publish(app: &mut App, terms: Vec<hc_proto::terminal::Terminal>, features: &[&str]) {
    app.view = crate::sidebar::fixture::view(terms, vec![machine("host-a", "connected")]);
    app.view.features = features.iter().map(|f| (*f).to_owned()).collect();
    app.reconcile_published_view();
}

/// The next answer the worker sends back, applied like the runtime does.
pub(super) async fn next_reply(app: &mut App) -> crate::app::branch_probe::Reply {
    let reply = tokio::time::timeout(testcore::DEADLINE, app.branch.rx.recv())
        .await
        .expect("probe never answered")
        .expect("probe worker stopped");
    app.on_branch_reply(reply.clone());
    reply
}

/// Every `machine.exec` recorded so far, each checked to be the probe's
/// one command: the branch probe never sends anything but git.
pub(super) fn execs(recorded: &mut mpsc::Receiver<Value>) -> Vec<Value> {
    let execs: Vec<Value> = std::iter::from_fn(|| recorded.try_recv().ok())
        .filter(|req| req["method"] == "machine.exec")
        .map(|req| req["params"].clone())
        .collect();
    for exec in &execs {
        let argv = exec["argv"].as_array().expect("argv");
        let cwd = argv[2].as_str().expect("cwd");
        assert_eq!(
            exec["argv"],
            json!(crate::workspace_branch::argv(cwd)),
            "{exec}"
        );
    }
    execs
}

/// A record carrying the core's own `repository` facts, branch `main`.
fn fork_term() -> hc_proto::terminal::Terminal {
    let mut fork = term("t1");
    fork.repository = Some(RepositoryFacts {
        core_id: "id-host-b".into(),
        cwd: "/home/user/proj".into(),
        state: "ready".into(),
        auto_label: None,
        checkout: None,
        branch: Some("main".into()),
        ahead_behind: None,
    });
    fork
}

pub(super) fn local_branch(app: &App) -> Option<String> {
    app.projection.snapshot.workspaces[0].branch.clone()
}

/// One local shell in `/home/user/proj` answered by `answer`: the
/// workspace branch the sidebar ends up with.
async fn branch_for(answer: Result<Value, Value>) -> Option<String> {
    let (mut app, rpc_rx) = waiting_app();
    let (requests, _recorded) = mpsc::channel(64);
    let serve = serve(rpc_rx, requests, METHODS, Arc::new(move |_| answer.clone()));
    publish(&mut app, vec![term("t1")], &[]);
    next_reply(&mut app).await;
    serve.abort();
    local_branch(&app)
}

#[tokio::test]
async fn a_local_repo_shows_its_branch_without_repository_facts() {
    let (mut app, rpc_rx) = waiting_app();
    let (requests, mut recorded) = mpsc::channel(64);
    let answers: Answers = Arc::new(|_| {
        ran(
            0,
            false,
            "/home/user/proj\n/home/user/proj/.git\nfeature-a\n",
            "",
        )
    });
    let serve = serve(rpc_rx, requests, METHODS, answers);
    publish(&mut app, vec![term("t1")], &[]);
    assert_eq!(local_branch(&app), None, "blank until git answers");
    next_reply(&mut app).await;
    assert_eq!(local_branch(&app).as_deref(), Some("feature-a"));
    let screen = screen_lines(&draw_to(&mut app, 100, 20)).join("\n");
    assert!(screen.contains("feature-a"), "branch not drawn:\n{screen}");
    // Exactly the read-only rev-parse, on the core's own machine.
    assert_eq!(
        execs(&mut recorded),
        vec![json!({
            "argv": ["git", "-C", "/home/user/proj", "rev-parse",
                     "--path-format=absolute", "--show-toplevel",
                     "--git-common-dir", "--abbrev-ref", "HEAD"],
            "on": null,
            "timeout": 5.0,
        })]
    );
    serve.abort();
}

#[tokio::test]
async fn detached_head_non_repos_and_failures_stay_blank() {
    let detached = ran(
        0,
        false,
        "/home/user/proj\n/home/user/proj/.git\nHEAD\n",
        "",
    );
    let not_repo = ran(128, false, "", "fatal: not a git repository\n");
    let timed_out = ran(0, true, "/home/user/proj\n/home/user/proj/.git\nmain\n", "");
    let unborn = ran(128, false, "/home/user/proj\nHEAD\n", "fatal: ambiguous\n");
    for (what, answer) in [
        ("detached", detached),
        ("not a repo", not_repo),
        ("timed out", timed_out),
        ("no commits", unborn),
        ("exec denied", denied()),
        ("machine unknown", rpc_error(-32000, "machine_unknown")),
    ] {
        assert_eq!(branch_for(answer).await, None, "{what}");
    }
}

#[tokio::test]
async fn a_core_without_exec_gets_no_request_and_stays_blank() {
    let (mut app, rpc_rx) = waiting_app();
    let (requests, mut recorded) = mpsc::channel(64);
    let methods: &'static [&'static str] = &["doc.get", "machine.list", "terminal.list"];
    let serve = serve(rpc_rx, requests, methods, Arc::new(|_| denied()));
    publish(&mut app, vec![term("t1")], &[]);
    let reply = next_reply(&mut app).await;
    assert_eq!(reply.answer, crate::workspace_branch::Answer::NONE);
    assert_eq!(local_branch(&app), None);
    assert!(
        execs(&mut recorded).is_empty(),
        "exec sent to a core without it"
    );
    serve.abort();
}

#[tokio::test]
async fn repository_facts_keep_the_probe_off() {
    let (mut app, rpc_rx) = waiting_app();
    let (requests, mut recorded) = mpsc::channel(64);
    let answers: Answers = Arc::new(|_| {
        ran(
            0,
            false,
            "/home/user/proj\n/home/user/proj/.git\nprobed\n",
            "",
        )
    });
    let serve = serve(rpc_rx, requests, METHODS, answers);
    // A core that advertises the feature: nothing is asked at all.
    publish(
        &mut app,
        vec![term("t1")],
        &[hc_proto::hello::feature::REPOSITORY_FACTS],
    );
    assert!(app.branch.checks.is_empty() && app.branch.due.is_none());
    // A record carrying the core's own facts (a fork behind an official
    // core): never asked, and its workspace keeps the core's value.
    publish(&mut app, vec![fork_term()], &[]);
    assert!(app.branch.checks.is_empty());
    assert_eq!(local_branch(&app).as_deref(), Some("main"));
    // The sentinel: the same harness does see a probe once facts go.
    publish(&mut app, vec![term("t1")], &[]);
    next_reply(&mut app).await;
    assert_eq!(local_branch(&app).as_deref(), Some("probed"));
    assert_eq!(execs(&mut recorded).len(), 1);
    serve.abort();
}

#[tokio::test]
async fn a_refused_machine_is_not_asked_again_while_others_are() {
    // Exec denied to this client, a machine whose core has no exec, and
    // params it rejects: each holds for the connection's life.
    for kind in ["denied", "unknown_method", "invalid_params"] {
        let code = match kind {
            "unknown_method" => -32601,
            "invalid_params" => -32602,
            _ => -32000,
        };
        refused_machine_is_not_asked_again(kind, rpc_error(code, kind)).await;
    }
}

async fn refused_machine_is_not_asked_again(kind: &str, refusal: Result<Value, Value>) {
    let (mut app, rpc_rx) = waiting_app();
    let (requests, mut recorded) = mpsc::channel(64);
    let answers: Answers = Arc::new(move |req| {
        if req["params"]["on"] == "host-a" {
            refusal.clone()
        } else {
            ran(
                0,
                false,
                "/home/user/proj\n/home/user/proj/.git\nmain\n",
                "",
            )
        }
    });
    let serve = serve(rpc_rx, requests, METHODS, answers);
    let remote = term("host-a/t2");
    publish(&mut app, vec![term("t1"), remote.clone()], &[]);
    next_reply(&mut app).await;
    next_reply(&mut app).await;
    let first = execs(&mut recorded);
    assert_eq!(first.len(), 2, "{kind}: one exec per machine: {first:?}");
    assert!(first.iter().any(|exec| exec["on"] == "host-a"), "{first:?}");
    // Both folders move: local asks again, host-a is answered blank
    // without a request.
    let mut local = term("t1");
    local.cwd = "/home/user/other".into();
    let mut moved = remote;
    moved.cwd = "/home/user/other".into();
    publish(&mut app, vec![local, moved], &[]);
    let replies = [next_reply(&mut app).await, next_reply(&mut app).await];
    let reply = replies
        .iter()
        .find(|reply| reply.ask.machine.as_deref() == Some("host-a"))
        .expect("host-a answered");
    assert_eq!(
        reply.answer,
        crate::workspace_branch::Answer::NONE,
        "{kind}"
    );
    let second = execs(&mut recorded);
    assert_eq!(second.len(), 1, "{kind}: host-a asked again: {second:?}");
    assert_eq!(second[0]["on"], Value::Null);
    serve.abort();
}

#[tokio::test]
async fn the_probe_reasks_on_a_turn_end_or_the_fallback_only() {
    let (mut app, rpc_rx) = waiting_app();
    let (requests, mut recorded) = mpsc::channel(64);
    let answers: Answers = Arc::new(|_| {
        ran(
            0,
            false,
            "/home/user/proj\n/home/user/proj/.git\nmain\n",
            "",
        )
    });
    let serve = serve(rpc_rx, requests, METHODS, answers);
    publish(&mut app, vec![term("t1")], &[]);
    next_reply(&mut app).await;
    let asked = app.branch.checks["t1"].at;
    assert_eq!(
        app.branch.due,
        Some(asked + crate::workspace_branch::FALLBACK)
    );
    // Nothing changed: a publish asks nothing.
    publish(&mut app, vec![term("t1")], &[]);
    assert_eq!(app.branch.checks["t1"].at, asked);
    // A turn ended: asked again.
    let mut turned = term("t1");
    turned.turn = 1;
    publish(&mut app, vec![turned], &[]);
    next_reply(&mut app).await;
    // The fallback deadline: asked again with nothing else changed.
    let at = app.branch.checks["t1"].at;
    app.tick_branch(at + crate::workspace_branch::FALLBACK);
    next_reply(&mut app).await;
    assert_eq!(execs(&mut recorded).len(), 3);
    serve.abort();
}

/// The local workspace row's context menu labels, as a right-click opens it.
fn workspace_menu(app: &mut App) -> Vec<&'static str> {
    draw_to(app, 120, 40);
    let hit = app
        .hit_map
        .workspaces
        .iter()
        .find(|h| h.endpoint_id == ClientEndpointId::Local)
        .expect("a local workspace row")
        .clone();
    app.context_menu_press((hit.rect.x, hit.rect.y));
    let menu = app.menu.take().expect("the workspace row opens a menu");
    menu.items().iter().map(|item| item.label).collect()
}

#[tokio::test]
async fn only_the_cores_branch_offers_the_worktree_items() {
    let (mut app, rpc_rx) = waiting_app();
    let (requests, _recorded) = mpsc::channel(64);
    let answers: Answers = Arc::new(|_| {
        ran(
            0,
            false,
            "/home/user/proj\n/home/user/proj/.git\nmain\n",
            "",
        )
    });
    let serve = serve(rpc_rx, requests, METHODS, answers);
    // Official `hc`: the probe's branch shows, the menu stays as before.
    publish(&mut app, vec![term("t1")], &[]);
    next_reply(&mut app).await;
    assert_eq!(local_branch(&app).as_deref(), Some("main"));
    assert_eq!(workspace_menu(&mut app), ["Rename", "Close"]);
    // The core's own facts, advertised or on a fork record behind an
    // official core: the worktree items as before.
    let git = ["Rename", "Close", "New worktree", "Open worktree..."];
    let fork = hc_proto::hello::feature::REPOSITORY_FACTS;
    for features in [&[fork][..], &[]] {
        publish(&mut app, vec![fork_term()], features);
        assert_eq!(local_branch(&app).as_deref(), Some("main"), "{features:?}");
        assert_eq!(workspace_menu(&mut app), git, "{features:?}");
    }
    serve.abort();
}

#[tokio::test]
async fn group_worktrees_on_official_core_nests_linked_worktree_under_main() {
    let (mut app, rpc_rx) = waiting_app();
    let (requests, mut recorded) = mpsc::channel(64);
    let answers: Answers = Arc::new(|req| {
        let cwd = req["params"]["argv"][2].as_str().unwrap_or("");
        if cwd == "/home/user/acme-shop" {
            ran(
                0,
                false,
                "/home/user/acme-shop\n/home/user/acme-shop/.git\nmain\n",
                "",
            )
        } else {
            ran(
                0,
                false,
                "/home/user/.herdr/worktrees/acme-shop/feat-x\n/home/user/acme-shop/.git\nfeat-x\n",
                "",
            )
        }
    });
    let serve = serve(rpc_rx, requests, METHODS, answers);
    let mut main_t = term("t1");
    main_t.cwd = "/home/user/acme-shop".into();
    let mut linked_t = term("t2");
    linked_t.cwd = "/home/user/.herdr/worktrees/acme-shop/feat-x".into();
    publish(&mut app, vec![main_t, linked_t], &[]);
    next_reply(&mut app).await;
    next_reply(&mut app).await;

    let expanded = screen_lines(&draw_to(&mut app, 120, 40)).join("\n");
    assert!(
        expanded.contains("acme-shop") && expanded.contains("main") && expanded.contains("feat-x"),
        "expected grouped spaces in expanded sidebar:\n{expanded}"
    );
    assert_eq!(workspace_menu(&mut app), ["Rename", "Close", "Collapse"]);
    // Linked child row on official `hc` does not expose core-only delete stub.
    let child_hit = app.hit_map.workspaces[1].clone();
    app.context_menu_press((child_hit.rect.x, child_hit.rect.y));
    let child_labels: Vec<_> = app
        .menu
        .take()
        .expect("child workspace opens a menu")
        .items()
        .iter()
        .map(|item| item.label)
        .collect();
    assert_eq!(child_labels, ["Rename", "Close"]);

    // Activating "Collapse" in the parent's menu actually collapses the group.
    let parent_hit = app.hit_map.workspaces[0].clone();
    app.context_menu_press((parent_hit.rect.x, parent_hit.rect.y));
    let down = term_key(
        hc_vt::Key::ArrowDown,
        hc_vt::Mods::NONE,
        hc_vt::Action::Press,
    );
    let enter = term_key(hc_vt::Key::Enter, hc_vt::Mods::NONE, hc_vt::Action::Press);
    app.menu_key(&down);
    app.menu_key(&down);
    app.menu_key(&enter);
    assert!(
        app.notice.is_none(),
        "unexpected notice: {:?}",
        app.notice.as_ref().map(|n| &n.title)
    );
    assert!(!app.shell_state.collapsed_groups.is_empty());
    assert_eq!(workspace_menu(&mut app), ["Rename", "Close", "Expand"]);

    // Expanding it back restores the grouped child in the compact sidebar.
    app.context_menu_press((parent_hit.rect.x, parent_hit.rect.y));
    app.menu_key(&down);
    app.menu_key(&down);
    app.menu_key(&enter);
    assert!(app.shell_state.collapsed_groups.is_empty());

    app.shell.compact_sidebar = true;
    let compact = screen_lines(&draw_to(&mut app, 120, 40)).join("\n");
    assert!(
        compact.contains("└ feat-x"),
        "linked worktree should render tree connector in compact sidebar:\n{compact}"
    );
    assert_eq!(execs(&mut recorded).len(), 2);
    serve.abort();
}
