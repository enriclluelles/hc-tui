// Derived from herdr-app src/window.rs (`folder_info`, `recheck`, `busy`)
// (Apache-2.0).
//! The workspace branch fallback for cores without `repository_facts`
//! (official `hc`): the Herdr app's own folder probe. The rules here are
//! pure: which terminals are asked, the exact read-only command, how its
//! answer reads and when to ask again. The cadence tick and the sidebar
//! overlay live in `app/branch_probe.rs`, the per-machine worker in
//! `app/branch_probe_worker.rs`, the `machine.exec` call in
//! `app/branch_probe_wire.rs`. Wherever the core
//! advertises `repository_facts`, or a terminal carries its own
//! `repository`, the core's facts stay authoritative and nothing probes.

use hc_proto::hello::feature;
use hc_proto::terminal::Terminal;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long a repo's answer stands before it is asked again with nothing
/// else changed (the Herdr app's `FOLDER_FALLBACK`).
pub(crate) const FALLBACK: Duration = Duration::from_secs(60);

/// The one command the probe ever runs: read-only, nothing written to the
/// checkout. It prints the checkout's top folder, common git directory,
/// and the branch (`HEAD` when detached), matching the Herdr app's
/// `git rev-parse` worktree check.
pub(crate) fn argv(cwd: &str) -> Vec<String> {
    [
        "git",
        "-C",
        cwd,
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-common-dir",
        "--abbrev-ref",
        "HEAD",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The folder asked about: the core's live folder of what runs there,
/// else the terminal's own cwd.
pub(crate) fn folder(term: &Terminal) -> Option<&str> {
    term.foreground
        .as_ref()
        .map(|fg| fg.cwd.as_str())
        .filter(|cwd| !cwd.is_empty())
        .or_else(|| Some(term.cwd.as_str()).filter(|cwd| !cwd.is_empty()))
}

/// Whether `cwd` is the machine's home folder. The Herdr app shows no
/// branch for a local terminal there (`folder_info`), so a home kept
/// under Git (dotfiles) does not label every new shell with its branch.
pub(crate) fn at_home(cwd: &str, home: &str) -> bool {
    cwd.trim_end_matches('/') == home.trim_end_matches('/')
}

/// A live terminal without the core's own repository observation. A
/// record that carries `repository` (a fork core, local or behind an
/// official one) is never probed.
pub(crate) fn eligible(term: &Terminal) -> bool {
    term.state == "live" && term.repository.is_none()
}

/// Whether the connected core leaves the branch to the client: a core
/// that advertises `repository_facts` turns the probe off entirely.
pub(crate) fn enabled(features: &[String]) -> bool {
    !features.iter().any(|f| f == feature::REPOSITORY_FACTS)
}

/// An agent working, or a program other than the shell in front (an
/// agent between turns isn't, even started from a shell). A finished
/// command or turn is when a checkout or commit can have moved the
/// branch.
pub(crate) fn busy(term: &Terminal) -> bool {
    if term.reported || term.status.is_some() || !term.records.is_empty() {
        return crate::project::effective_status(term)
            .is_some_and(|status| status.state == "working");
    }
    match (&term.foreground, term.pid) {
        (Some(fg), Some(shell)) => u32::try_from(fg.pid).ok() != Some(shell),
        _ => false,
    }
}

/// Worktree identity derived from `--show-toplevel` and `--git-common-dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorktreeInfo {
    pub common_dir: String,
    pub repo_name: String,
    pub is_linked_worktree: bool,
}

/// What one probe said about a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Answer {
    /// The branch; `None` when detached, not a repo, or on any failure.
    pub branch: Option<String>,
    /// A repo, or git couldn't say: worth the fallback re-ask. Only git's
    /// own "not a git repository" clears it.
    pub repo: bool,
    /// Present when `--git-common-dir` parsed cleanly.
    pub worktree: Option<WorktreeInfo>,
}

impl Answer {
    /// A failure that may pass (a timeout, a dropped connection): blank,
    /// asked again on the fallback.
    pub(crate) const UNKNOWN: Answer = Answer {
        branch: None,
        repo: true,
        worktree: None,
    };
    /// Nothing more to learn here (no repo, exec denied or not offered):
    /// blank, never re-asked on the fallback.
    pub(crate) const NONE: Answer = Answer {
        branch: None,
        repo: false,
        worktree: None,
    };
}

/// Repository display name from `--git-common-dir` (matches herdr-app's `repoName`).
fn repo_name_from_common_dir(common: &str) -> String {
    fn base(path: &str) -> &str {
        path.rsplit('/').next().unwrap_or(path)
    }
    let trimmed = common.trim_end_matches('/');
    if let Some(prefix) = trimmed.strip_suffix("/.git") {
        return base(prefix).to_owned();
    }
    let own = base(trimmed);
    if own == ".bare" {
        let parent = trimmed.strip_suffix("/.bare").unwrap_or(trimmed);
        return base(parent).to_owned();
    }
    own.strip_suffix(".git").unwrap_or(own).to_owned()
}

/// Reads a finished `git rev-parse`: exit code, whether it was stopped
/// for time, its stdout and stderr. Stderr only tells "no repo" from
/// other failures; neither stream is kept or shown.
pub(crate) fn parse(code: i64, timed_out: bool, stdout: &str, stderr: &str) -> Answer {
    if timed_out {
        return Answer::UNKNOWN;
    }
    if code != 0 {
        let no_repo = stderr.to_lowercase().contains("not a git repository");
        return if no_repo {
            Answer::NONE
        } else {
            Answer::UNKNOWN
        };
    }
    let lines: Vec<&str> = stdout.lines().collect();
    let [top, common, head] = lines.as_slice() else {
        return Answer::UNKNOWN;
    };
    let head = head.trim();
    let top_trimmed = top.trim_end_matches('/');
    let worktree = (!common.is_empty() && !top.is_empty()).then(|| WorktreeInfo {
        is_linked_worktree: *common != format!("{top_trimmed}/.git"),
        repo_name: crate::sidebar::clean(&repo_name_from_common_dir(common)),
        common_dir: (*common).to_owned(),
    });
    Answer {
        branch: (head != "HEAD" && !head.is_empty()).then(|| head.to_owned()),
        repo: true,
        worktree,
    }
}

/// The last time a terminal's folder was asked about.
#[derive(Debug, Clone)]
pub(crate) struct Check {
    /// The folder asked about.
    pub cwd: String,
    /// Whether it was busy then, and since (updated on every tick).
    pub busy: bool,
    /// Its `turn` then, and since (updated on every tick).
    pub turn: u64,
    /// When the ask was queued: the fallback counts from it.
    pub at: Instant,
    /// The last answer said repo, or couldn't say.
    pub repo: bool,
}

/// Whether to ask a terminal's folder again: only when the answer could
/// have changed. It moved, a command or an agent's turn just ended there
/// (a checkout, a commit), or a repo's fallback is due. `(busy, turn)` is
/// the terminal now.
pub(crate) fn recheck(
    last: Option<&Check>,
    cwd: &str,
    (busy, turn): (bool, u64),
    now: Instant,
) -> bool {
    let Some(last) = last else {
        return true;
    };
    last.cwd != cwd
        || (last.busy && !busy)
        || turn > last.turn
        || (last.repo && now.saturating_duration_since(last.at) >= FALLBACK)
}

/// The soonest fallback re-ask across the checks, `None` when no repo
/// waits on one.
pub(crate) fn next_due(checks: &HashMap<String, Check>) -> Option<Instant> {
    checks
        .values()
        .filter(|check| check.repo)
        .map(|check| check.at + FALLBACK)
        .min()
}

#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;
