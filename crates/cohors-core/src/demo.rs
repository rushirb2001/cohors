//! A privacy-safe, deterministic sample fleet for the `cohors demo` command and
//! the future web playground.
//!
//! This lives in the pure core (no I/O, no clock) so every front-end can show
//! the same instant, zero-config dashboard: the caller injects `now` and gets a
//! varied set of [`RepoSnapshot`]s exercising every state the UI renders —
//! ahead/behind, dirty, stashed, CI pass/fail/pending, open PRs, a detached
//! HEAD, an off-remote repo, one unreadable repo, and one repo with work left
//! in linked worktrees, the way coding agents leave it.

use std::collections::HashMap;

use camino::Utf8PathBuf;

use crate::detail::{BranchInfo, ChangedFile, RepoDetail};
use crate::model::{
    Branch, CiStatus, CommitMeta, LinkedWorktree, RemoteInfo, RepoId, RepoSnapshot, TagInfo,
    Upstream, WorktreeStatus,
};
use crate::standup::StandupCommit;

const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;

/// One row in the demo fleet, kept terse so the table below reads like data.
struct Spec {
    name: &'static str,
    branch: Branch,
    /// `(ahead, behind)` vs upstream; `None` means no upstream is configured.
    upstream: Option<(u32, u32)>,
    /// `(staged, modified, untracked)` working-tree counts.
    worktree: (u32, u32, u32),
    stash: u32,
    /// `(open_prs, ci)` when the repo is on a remote; `None` when it isn't.
    remote: Option<(u32, CiStatus)>,
    /// Age of the last commit, in seconds before `now`.
    age: i64,
    summary: &'static str,
    /// Set for the one repo that fails to read, to exercise the error row.
    error: Option<&'static str>,
}

/// Build the demo fleet, with commit ages relative to `now` (Unix seconds).
pub fn fleet(now: i64) -> Vec<RepoSnapshot> {
    // Import only the variants we use; a glob would pull in `CiStatus::None`,
    // which shadows `Option::None` and breaks every `error: None` below.
    use CiStatus::{Failing, Passing, Pending};
    let specs = [
        Spec {
            name: "payments",
            branch: Branch::Named("main".into()),
            upstream: Some((2, 0)),
            worktree: (1, 2, 0),
            stash: 0,
            remote: Some((2, Passing)),
            age: 2 * HOUR,
            summary: "fix: retry charge on 5xx from processor",
            error: None,
        },
        Spec {
            name: "web-app",
            branch: Branch::Named("feat/checkout".into()),
            upstream: Some((0, 5)),
            worktree: (0, 6, 1),
            stash: 0,
            remote: Some((1, Pending)),
            age: 20 * 60,
            summary: "wip: cart drawer animation",
            error: None,
        },
        Spec {
            name: "auth-service",
            branch: Branch::Named("main".into()),
            upstream: Some((0, 0)),
            worktree: (0, 0, 0),
            stash: 0,
            remote: Some((0, Passing)),
            age: 3 * DAY,
            summary: "chore: bump jsonwebtoken to 9.3",
            error: None,
        },
        Spec {
            name: "design-system",
            branch: Branch::Named("main".into()),
            upstream: Some((1, 0)),
            worktree: (0, 0, 0),
            stash: 1,
            remote: Some((1, Passing)),
            age: 6 * HOUR,
            summary: "feat: dark-mode tokens",
            error: None,
        },
        Spec {
            name: "data-pipeline",
            branch: Branch::Named("main".into()),
            upstream: Some((0, 3)),
            worktree: (0, 0, 0),
            stash: 0,
            remote: Some((0, Failing)),
            age: 5 * HOUR,
            summary: "fix: backfill job off-by-one window",
            error: None,
        },
        Spec {
            name: "mobile-app",
            branch: Branch::Named("release/2.0".into()),
            upstream: Some((4, 1)),
            worktree: (3, 1, 0),
            stash: 0,
            remote: Some((3, Pending)),
            age: 9 * HOUR,
            summary: "feat: biometric unlock",
            error: None,
        },
        Spec {
            name: "infra",
            branch: Branch::Detached("a1b2c3d".into()),
            upstream: None,
            worktree: (0, 2, 2),
            stash: 0,
            remote: None,
            age: 8 * DAY,
            summary: "build: pin terraform provider versions",
            error: None,
        },
        Spec {
            name: "analytics",
            branch: Branch::Named("main".into()),
            upstream: Some((1, 0)),
            worktree: (0, 0, 0),
            stash: 2,
            remote: Some((0, Passing)),
            age: 4 * DAY,
            summary: "perf: precompute funnel rollups",
            error: None,
        },
        Spec {
            name: "cli-tools",
            branch: Branch::Named("main".into()),
            upstream: Some((0, 0)),
            worktree: (0, 0, 1),
            stash: 0,
            remote: Some((0, Passing)),
            age: 12 * HOUR,
            summary: "docs: add shell-completion install notes",
            error: None,
        },
        Spec {
            name: "marketing-site",
            branch: Branch::Named("main".into()),
            upstream: Some((0, 0)),
            worktree: (0, 0, 0),
            stash: 0,
            remote: None,
            age: 30 * DAY,
            summary: "content: Q2 launch landing page",
            error: None,
        },
        Spec {
            name: "experiments",
            branch: Branch::Detached("9f8e7d6".into()),
            upstream: None,
            worktree: (0, 4, 3),
            stash: 0,
            remote: None,
            age: 400 * DAY,
            summary: "spike: try wgpu for the renderer",
            error: None,
        },
        Spec {
            name: "legacy-billing",
            branch: Branch::Unborn,
            upstream: None,
            worktree: (0, 0, 0),
            stash: 0,
            remote: None,
            age: 0,
            summary: "",
            error: Some("could not read .git (permission denied)"),
        },
    ];

    specs.into_iter().map(|s| build(s, now)).collect()
}

fn build(s: Spec, now: i64) -> RepoSnapshot {
    let on_remote = s.remote.is_some();
    let remote = s.remote.map(|(open_prs, ci)| RemoteInfo {
        host: "github.com".into(),
        owner: "acme".into(),
        repo: s.name.into(),
        default_branch: "main".into(),
        open_prs,
        // Demo PRs all target the default branch.
        open_prs_by_base: if open_prs > 0 {
            HashMap::from([("main".to_string(), open_prs)])
        } else {
            HashMap::new()
        },
        prs_awaiting_review: 0,
        ci,
        // The multi-branch demo repo carries per-branch CI so `cohors demo` shows
        // the per-branch checks column; only its pushed branch (main) has a remote,
        // hence CI — the local-only feature branch renders "local".
        ci_by_branch: if s.name == "payments" {
            HashMap::from([("main".to_string(), ci)])
        } else {
            HashMap::new()
        },
        description: Some(format!("demo repo — {}", s.summary)),
        topics: Vec::new(),
        // Deterministic (clock-free) but varied, derived from the name.
        stars: s.name.len() as u32 * 7,
        forks: s.name.len() as u32 / 2,
        watchers: s.name.len() as u32,
    });
    RepoSnapshot {
        id: RepoId(format!("demo/{}", s.name)),
        name: s.name.to_string(),
        path: Some(Utf8PathBuf::from(format!("~/code/{}", s.name))),
        branch: s.branch,
        upstream: s.upstream.map(|(ahead, behind)| Upstream {
            name: "origin/main".into(),
            ahead,
            behind,
        }),
        worktree: WorktreeStatus {
            staged: s.worktree.0,
            modified: s.worktree.1,
            untracked: s.worktree.2,
            conflicted: 0,
        },
        stash_count: s.stash,
        stash_latest: None,
        remote_url: on_remote.then(|| format!("git@github.com:acme/{}.git", s.name)),
        operation: None,
        default_branch: Some("main".into()),
        last_fetch: None,
        // Deterministic tag flavor: remoted repos show a release + drift.
        latest_tag: on_remote.then(|| TagInfo {
            name: "v1.4.0".into(),
            commits_since: (s.name.len() % 7) as u32,
        }),
        remote,
        last_commit: (s.error.is_none()).then(|| CommitMeta {
            short_id: "abc1234".into(),
            author: "you".into(),
            timestamp: now - s.age,
            summary: s.summary.to_string(),
        }),
        error: s.error.map(|e| e.to_string()),
        activity: demo_activity(s.name, s.error.is_some()),
        groups: Vec::new(),
        branches: demo_branches(s.name, now),
        worktrees: demo_worktrees(s.name, now),
        linked: None,
        // A repo with no remote holds commits nothing else has; deterministic
        // (clock-free) and small, derived from the name like the stars.
        local_commits: if on_remote {
            0
        } else {
            s.name.len() as u32 % 9 + 3
        },
    }
}

/// Demo worktrees: `web-app` has two that coding agents worked in and left,
/// where Claude Code puts them (`.claude/worktrees/`). One holds commits that
/// were never pushed, the other commits and files that were never committed.
/// Its main checkout is only behind with a few uncommitted files, so
/// `cohors demo` shows the point of reading worktrees: a repo that looks
/// like it needs a pull is the one holding work that could be lost.
fn demo_worktrees(name: &str, now: i64) -> Vec<LinkedWorktree> {
    if name != "web-app" {
        return Vec::new();
    }
    // (name, commits not pushed, uncommitted files, days since it was touched)
    let left = [
        ("cart-drawer", 4, 0, 3, "feat: slide the cart drawer in"),
        ("empty-cart", 2, 3, 2, "wip: empty-cart illustration"),
    ];
    left.into_iter()
        .map(|(worktree, commits, files, days, summary)| LinkedWorktree {
            name: worktree.to_string(),
            path: Utf8PathBuf::from(format!("~/code/{name}/.claude/worktrees/{worktree}")),
            branch: Branch::Named(format!("worktree-{worktree}")),
            status: WorktreeStatus {
                staged: 0,
                modified: files,
                untracked: 0,
                conflicted: 0,
            },
            unpushed: commits,
            // The two branches share nothing, so every commit is counted.
            unpushed_unique: commits,
            last_commit: Some(CommitMeta {
                short_id: "abc1234".into(),
                author: "you".into(),
                timestamp: now - days * DAY,
                summary: summary.to_string(),
            }),
            touched: (files > 0).then_some(now - days * DAY + HOUR),
            locked: false,
            missing: false,
            upstream: None,
        })
        .collect()
}

/// Demo branches for the showcase: most repos are single-branch (an empty list
/// renders inline), but `payments` carries a couple so the multi-branch layout is
/// visible in `cohors demo`. The demo's open PRs all target `main`, so `main` is
/// where the count lands.
fn demo_branches(name: &str, now: i64) -> Vec<BranchInfo> {
    if name != "payments" {
        return Vec::new();
    }
    let commit = |ts: i64, summary: &str| {
        Some(CommitMeta {
            short_id: "abc1234".into(),
            author: "you".into(),
            timestamp: ts,
            summary: summary.into(),
        })
    };
    vec![
        BranchInfo {
            name: "main".into(),
            ahead: 2,
            behind: 0,
            has_upstream: true,
            is_current: true,
            last_commit: commit(now - 7200, "fix: retry on 5xx"),
        },
        BranchInfo {
            name: "feat/idempotency-keys".into(),
            ahead: 6,
            behind: 1,
            has_upstream: false,
            is_current: false,
            last_commit: commit(now - 86_400, "wip: idempotency"),
        },
    ]
}

/// A deterministic, varied-looking 12-week commit sparkline for a demo repo, so
/// the dashboard's activity column has something lively to render. Derived from
/// the name (clock-free, so snapshots stay stable); unreadable repos get none.
fn demo_activity(name: &str, errored: bool) -> Vec<u8> {
    if errored {
        return Vec::new();
    }
    let seed = name
        .bytes()
        .fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    (0..12u32)
        .map(|w| {
            let x = seed
                .wrapping_mul(2_654_435_761)
                .wrapping_add(w.wrapping_mul(40_503));
            ((x >> 13) % 9) as u8 // 0..=8 commits that week
        })
        .collect()
}

/// Demo commits for the standup view: a week of work across a few repos.
pub fn standup(now: i64) -> Vec<StandupCommit> {
    let rows: [(&str, &str, i64); 12] = [
        (
            "payments",
            "fix: retry charge on 5xx from processor",
            2 * HOUR,
        ),
        ("payments", "test: cover partial-refund path", 5 * HOUR),
        ("payments", "refactor: extract processor client", 26 * HOUR),
        ("web-app", "wip: cart drawer animation", 20 * 60),
        ("web-app", "feat: empty-cart illustration", 28 * HOUR),
        ("web-app", "fix: checkout button focus ring", 2 * DAY),
        ("design-system", "feat: dark-mode tokens", 6 * HOUR),
        ("design-system", "docs: usage for <Banner/>", 3 * DAY),
        ("mobile-app", "feat: biometric unlock", 9 * HOUR),
        ("mobile-app", "chore: bump kotlin to 2.0", 4 * DAY),
        ("analytics", "perf: precompute funnel rollups", 4 * DAY),
        (
            "data-pipeline",
            "fix: backfill job off-by-one window",
            5 * HOUR,
        ),
    ];
    rows.into_iter()
        .enumerate()
        .map(|(i, (repo, summary, age))| StandupCommit {
            repo: repo.to_string(),
            short_id: format!("c{i:06x}"),
            summary: summary.to_string(),
            timestamp: now - age,
        })
        .collect()
}

/// A sample [`RepoDetail`] for the `cohors demo` drill-in pane.
pub fn detail(now: i64) -> RepoDetail {
    let commit = |short_id: &str, age: i64, summary: &str| CommitMeta {
        short_id: short_id.to_string(),
        author: "you".to_string(),
        timestamp: now - age,
        summary: summary.to_string(),
    };
    RepoDetail {
        current_branch: Some("main".to_string()),
        recent_commits: vec![
            commit(
                "a1b2c3d",
                2 * HOUR,
                "fix: retry charge on 5xx from processor",
            ),
            commit("b2c3d4e", 5 * HOUR, "test: cover partial-refund path"),
            commit("c3d4e5f", 26 * HOUR, "refactor: extract processor client"),
            commit("d4e5f60", 3 * DAY, "feat: idempotency keys on charge"),
            commit("e5f6071", 4 * DAY, "chore: bump stripe sdk to 12.1"),
        ],
        changed_files: vec![
            ChangedFile {
                status: " M".to_string(),
                path: "src/charge.rs".to_string(),
            },
            ChangedFile {
                status: " M".to_string(),
                path: "src/refund.rs".to_string(),
            },
            ChangedFile {
                status: "??".to_string(),
                path: "notes.md".to_string(),
            },
        ],
        branches: vec![
            BranchInfo {
                name: "main".to_string(),
                ahead: 2,
                behind: 0,
                has_upstream: true,
                is_current: true,
                last_commit: None,
            },
            BranchInfo {
                name: "feat/idempotency".to_string(),
                ahead: 3,
                behind: 1,
                has_upstream: true,
                is_current: false,
                last_commit: None,
            },
            BranchInfo {
                name: "spike/webhooks".to_string(),
                ..BranchInfo::default()
            },
        ],
        stashes: vec!["WIP on main: dashboard tweaks".to_string()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fleet_exercises_every_state() {
        let now = 1_700_000_000;
        let f = fleet(now);
        assert!(f.len() >= 10);
        // At least one of each interesting state the UI renders.
        assert!(f.iter().any(|r| r.error.is_some()));
        assert!(f.iter().any(|r| matches!(r.branch, Branch::Detached(_))));
        assert!(f.iter().any(|r| r.remote.is_none()));
        assert!(f.iter().any(|r| r.stash_count > 0));
        assert!(
            f.iter()
                .any(|r| r.upstream.as_ref().is_some_and(|u| u.ahead > 0))
        );
        assert!(
            f.iter()
                .any(|r| r.upstream.as_ref().is_some_and(|u| u.behind > 0))
        );
        assert!(
            f.iter()
                .any(|r| r.remote.as_ref().is_some_and(|m| m.ci == CiStatus::Failing))
        );
        // Commit ages are relative to the injected now (no clock in core).
        let p = f.iter().find(|r| r.name == "payments").unwrap();
        assert_eq!(p.last_commit.as_ref().unwrap().timestamp, now - 2 * HOUR);
    }

    /// The demo shows what a main checkout hides: work left in worktrees.
    #[test]
    fn the_demo_fleet_has_work_left_in_agent_worktrees() {
        let now = 1_700_000_000;
        let fleet = fleet(now);
        let holding: Vec<_> = fleet
            .iter()
            .flat_map(|r| &r.worktrees)
            .filter(|w| w.holds_work())
            .collect();
        assert_eq!(holding.len(), 2);
        assert!(
            holding
                .iter()
                .all(|w| w.path.as_str().contains(".claude/worktrees/"))
        );
        let o = crate::overview(&fleet, &[], &Default::default(), now);
        let step = o
            .actions
            .iter()
            .find(|a| a.kind == crate::ActionKind::Worktrees)
            .expect("the overview has a step for the worktrees");
        assert_eq!(
            step.title,
            "Back up 6 commits and 3 uncommitted files sitting in 2 worktrees"
        );
        assert_eq!(
            (o.figures.worktree_commits, o.figures.worktree_files),
            (6, 3)
        );
    }

    #[test]
    fn standup_has_multiple_repos() {
        let commits = standup(1_700_000_000);
        let repos: std::collections::HashSet<_> = commits.iter().map(|c| &c.repo).collect();
        assert!(repos.len() >= 4);
    }
}
