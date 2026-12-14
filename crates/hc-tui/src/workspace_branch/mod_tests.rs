use super::*;
use crate::sidebar::fixture::{agent, term};
use hc_proto::terminal::{Foreground, RepositoryFacts};
use std::time::{Duration, Instant};

fn foreground(pid: i32, cwd: &str) -> Foreground {
    Foreground {
        pid,
        name: "vim".into(),
        argv: vec!["vim".into()],
        cwd: cwd.into(),
    }
}

fn facts() -> RepositoryFacts {
    RepositoryFacts {
        core_id: "id-host-a".into(),
        cwd: "/home/user/proj".into(),
        state: "ready".into(),
        auto_label: None,
        checkout: None,
        branch: Some("main".into()),
        ahead_behind: None,
    }
}

#[test]
fn the_probe_runs_exactly_the_read_only_rev_parse() {
    assert_eq!(
        argv("/home/user/proj"),
        [
            "git",
            "-C",
            "/home/user/proj",
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
            "--abbrev-ref",
            "HEAD"
        ]
    );
}

#[test]
fn the_folder_is_the_foreground_cwd_else_the_terminal_cwd() {
    let mut t = term("t1");
    assert_eq!(folder(&t), Some("/home/user/proj"));
    t.foreground = Some(foreground(200, "/home/user/other"));
    assert_eq!(folder(&t), Some("/home/user/other"));
    t.foreground = Some(foreground(200, ""));
    t.cwd = String::new();
    assert_eq!(folder(&t), None);
}

#[test]
fn the_home_folder_matches_with_or_without_a_trailing_slash() {
    assert!(at_home("/home/user", "/home/user"));
    assert!(at_home("/home/user/", "/home/user"));
    assert!(at_home("/home/user", "/home/user/"));
    assert!(!at_home("/home/user/proj", "/home/user"));
    assert!(!at_home("/home/username", "/home/user"));
    assert!(!at_home("/home", "/home/user"));
}

#[test]
fn only_live_terminals_without_repository_facts_are_probed() {
    let mut t = term("t1");
    assert!(eligible(&t));
    t.repository = Some(facts());
    assert!(!eligible(&t), "the core's facts stay authoritative");
    t.repository = None;
    t.state = "finished".into();
    assert!(!eligible(&t));
}

#[test]
fn a_core_advertising_repository_facts_turns_the_probe_off() {
    assert!(enabled(&[]));
    assert!(enabled(&["os_hostname".to_owned()]));
    assert!(!enabled(&[
        hc_proto::hello::feature::REPOSITORY_FACTS.to_owned()
    ]));
}

#[test]
fn busy_is_a_working_agent_or_a_program_in_front_of_a_shell() {
    let mut shell = term("t1");
    assert!(!busy(&shell), "the shell's prompt");
    shell.foreground = Some(foreground(100, "/home/user/proj"));
    assert!(!busy(&shell), "the shell itself in front");
    shell.foreground = Some(foreground(200, "/home/user/proj"));
    assert!(busy(&shell), "vim in front of the shell");
    let mut working = agent("t2", "working");
    working.foreground = Some(foreground(200, "/home/user/proj"));
    assert!(busy(&working), "an agent's turn");
    let mut idle = agent("t3", "idle");
    idle.foreground = Some(foreground(200, "/home/user/proj"));
    assert!(!busy(&idle), "an agent between turns");
}

#[test]
fn the_answer_is_the_branch_and_detached_head_is_blank() {
    assert_eq!(
        parse(
            0,
            false,
            "/home/user/proj\n/home/user/proj/.git\nfeature-a\n",
            ""
        ),
        Answer {
            branch: Some("feature-a".into()),
            repo: true,
            worktree: Some(WorktreeInfo {
                common_dir: "/home/user/proj/.git".into(),
                repo_name: "proj".into(),
                is_linked_worktree: false,
            }),
        }
    );
    assert_eq!(
        parse(
            0,
            false,
            "/home/user/proj\n/home/user/proj/.git\nHEAD\n",
            ""
        ),
        Answer {
            branch: None,
            repo: true,
            worktree: Some(WorktreeInfo {
                common_dir: "/home/user/proj/.git".into(),
                repo_name: "proj".into(),
                is_linked_worktree: false,
            }),
        }
    );
}

#[test]
fn every_failure_is_blank_and_only_git_s_own_no_stops_the_fallback() {
    let not_repo = parse(
        128,
        false,
        "",
        "fatal: not a git repository (or any of the parent directories): .git\n",
    );
    assert_eq!(
        not_repo,
        Answer {
            branch: None,
            repo: false,
            worktree: None,
        }
    );
    // A repo without commits prints the top and `HEAD`, then fails.
    let unborn = parse(128, false, "/home/user/proj\nHEAD\n", "fatal: ambiguous");
    assert_eq!(
        unborn,
        Answer {
            branch: None,
            repo: true,
            worktree: None,
        }
    );
    let timed_out = parse(0, true, "/home/user/proj\n/home/user/proj/.git\nmain\n", "");
    assert_eq!(timed_out.branch, None);
    assert!(timed_out.repo);
    assert_eq!(timed_out.worktree, None);
    assert_eq!(parse(0, false, "one line\n", ""), Answer::UNKNOWN);
    assert_eq!(parse(0, false, "a\nb\n", ""), Answer::UNKNOWN);
    assert_eq!(parse(0, false, "a\nb\nc\nd\n", ""), Answer::UNKNOWN);
}

fn check(at: Instant, repo: bool) -> Check {
    Check {
        cwd: "/home/user/proj".into(),
        busy: false,
        turn: 1,
        at,
        repo,
    }
}

#[test]
fn recheck_follows_the_folder_the_turn_end_and_the_fallback() {
    let now = Instant::now();
    let same = |last: &Check| recheck(Some(last), "/home/user/proj", (false, 1), now);
    assert!(
        recheck(None, "/home/user/proj", (false, 0), now),
        "never asked"
    );
    assert!(!same(&check(now, true)), "nothing changed");
    assert!(
        recheck(Some(&check(now, true)), "/home/user/other", (false, 1), now),
        "moved"
    );
    let mut was_busy = check(now, true);
    was_busy.busy = true;
    assert!(same(&was_busy), "a command ended");
    assert!(
        !recheck(Some(&was_busy), "/home/user/proj", (true, 1), now),
        "still running"
    );
    assert!(
        recheck(Some(&check(now, true)), "/home/user/proj", (false, 2), now),
        "an agent's turn ended"
    );
    let old = now.checked_sub(FALLBACK + Duration::from_secs(1)).unwrap();
    assert!(same(&check(old, true)), "a repo's fallback is due");
    assert!(!same(&check(old, false)), "git said no repo: no fallback");
}

#[test]
fn the_next_deadline_is_the_soonest_repo_fallback() {
    let now = Instant::now();
    let later = now + Duration::from_secs(5);
    let checks = std::collections::HashMap::from([
        ("t1".to_owned(), check(later, true)),
        ("t2".to_owned(), check(now, false)),
        ("t3".to_owned(), check(now, true)),
    ]);
    assert_eq!(next_due(&checks), Some(now + FALLBACK));
    let quiet = std::collections::HashMap::from([("t2".to_owned(), check(now, false))]);
    assert_eq!(next_due(&quiet), None);
}

#[test]
fn worktree_probe_parses_main_linked_bare_and_detached_checkouts() {
    let main = parse(
        0,
        false,
        "/home/user/acme-shop\n/home/user/acme-shop/.git\nmain\n",
        "",
    );
    assert_eq!(
        main,
        Answer {
            branch: Some("main".into()),
            repo: true,
            worktree: Some(WorktreeInfo {
                common_dir: "/home/user/acme-shop/.git".into(),
                repo_name: "acme-shop".into(),
                is_linked_worktree: false,
            }),
        }
    );

    let linked = parse(
        0,
        false,
        "/home/user/.herdr/worktrees/acme-shop/feat-x\n/home/user/acme-shop/.git\nfeat-x\n",
        "",
    );
    assert_eq!(
        linked,
        Answer {
            branch: Some("feat-x".into()),
            repo: true,
            worktree: Some(WorktreeInfo {
                common_dir: "/home/user/acme-shop/.git".into(),
                repo_name: "acme-shop".into(),
                is_linked_worktree: true,
            }),
        }
    );

    let bare = parse(
        0,
        false,
        "/home/user/acme-shop/feat-x\n/home/user/acme-shop/.bare\nHEAD\n",
        "",
    );
    assert_eq!(
        bare,
        Answer {
            branch: None,
            repo: true,
            worktree: Some(WorktreeInfo {
                common_dir: "/home/user/acme-shop/.bare".into(),
                repo_name: "acme-shop".into(),
                is_linked_worktree: true,
            }),
        }
    );

    let spaced = parse(
        0,
        false,
        "/home/user/ acme-shop \n/home/user/ acme-shop /.git\nmain\n",
        "",
    );
    assert_eq!(
        spaced,
        Answer {
            branch: Some("main".into()),
            repo: true,
            worktree: Some(WorktreeInfo {
                common_dir: "/home/user/ acme-shop /.git".into(),
                repo_name: " acme-shop ".into(),
                is_linked_worktree: false,
            }),
        }
    );

    let root = parse(0, false, "/\n/.git\nmain\n", "");
    assert_eq!(
        root,
        Answer {
            branch: Some("main".into()),
            repo: true,
            worktree: Some(WorktreeInfo {
                common_dir: "/.git".into(),
                repo_name: "".into(),
                is_linked_worktree: false,
            }),
        }
    );
}
