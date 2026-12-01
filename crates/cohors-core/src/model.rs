//! Data models shared by every front-end.
//!
//! These are plain, serializable values with no behavior that touches the
//! outside world. A [`RepoSnapshot`] is the unit the dashboard renders, sorts,
//! and filters; the git/GitHub adapters produce them and `cohors-core` arranges
//! them.

use std::collections::HashMap;

use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};

use crate::detail::BranchInfo;

/// Stable identity for a repo.
///
/// For local repos this is the canonical filesystem path; for remote repos
/// (v0.2) it will be the remote URL. Used as the cache key and to keep the
/// selection pinned to the same repo across refreshes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RepoId(pub String);

impl RepoId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RepoId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A lightweight handle to a repo, produced by [`crate::RepoProvider::list`]
/// before any expensive status work. [`crate::RepoProvider::snapshot`] turns one
/// into a full [`RepoSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRef {
    pub id: RepoId,
    /// Local filesystem path, if this repo lives on disk. `None` for
    /// purely-remote repos (the web front-end).
    pub path: Option<Utf8PathBuf>,
}

/// Which branch (if any) `HEAD` points at.
//
// Serialized as an adjacently-tagged object (`{"kind":"named","value":"main"}`)
// so the `cohors scan` JSON is uniform and easy to consume from scripts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "value")]
pub enum Branch {
    /// A normal named branch, e.g. `main`.
    Named(String),
    /// Detached `HEAD` at the given short commit id, e.g. `a1b2c3d`.
    Detached(String),
    /// A brand-new repo with no commits yet.
    Unborn,
}

impl Branch {
    /// Human-facing label for the branch column.
    ///
    /// Presentation-neutral (no color or glyphs) so the TUI and web render it
    /// identically: `main`, `@a1b2c3d (detached)`, or `(no commits)`.
    pub fn label(&self) -> String {
        match self {
            Branch::Named(name) => name.clone(),
            Branch::Detached(short) => format!("@{short} (detached)"),
            Branch::Unborn => "(no commits)".to_string(),
        }
    }
}

/// Upstream tracking branch and how far the local branch has drifted from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upstream {
    /// e.g. `origin/main`.
    pub name: String,
    /// Local commits not yet on the upstream.
    pub ahead: u32,
    /// Upstream commits not yet pulled.
    pub behind: u32,
}

/// Working-tree status counts. `is_dirty` is *derived*, never stored, so it can
/// never drift from the counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeStatus {
    /// Staged changes (in the index).
    pub staged: u32,
    /// Unstaged changes to tracked files.
    pub modified: u32,
    /// Untracked files.
    pub untracked: u32,
    /// Unmerged (conflicted) files. Surfaced separately from `modified` because
    /// "you have conflicts" is a distinct, more urgent state than a dirty tree —
    /// it usually means a merge/rebase/cherry-pick is mid-flight. `#[serde(default)]`
    /// so snapshots cached before this field existed still deserialize as 0.
    #[serde(default)]
    pub conflicted: u32,
}

impl WorktreeStatus {
    /// Any uncommitted change at all?
    pub fn is_dirty(&self) -> bool {
        self.staged > 0 || self.modified > 0 || self.untracked > 0 || self.conflicted > 0
    }

    /// Total number of changed entries.
    pub fn total(&self) -> u32 {
        self.staged + self.modified + self.untracked + self.conflicted
    }

    /// Whether any file is in an unmerged/conflicted state.
    pub fn has_conflicts(&self) -> bool {
        self.conflicted > 0
    }
}

/// A linked worktree of a repo (`git worktree add`): a second checkout that
/// shares the repo's history but has its own `HEAD`, index and files.
///
/// Coding agents work in these (Claude Code under `<repo>/.claude/worktrees/`,
/// others elsewhere on disk), so finished work can sit in one, uncommitted or
/// never pushed, where the main checkout does not show it. A linked worktree
/// belongs to its repo: it is listed here, not as a repo of its own (ADR-071).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedWorktree {
    /// Git's name for it (the folder under `.git/worktrees/`).
    pub name: String,
    /// Where it is checked out.
    pub path: Utf8PathBuf,
    /// What it has checked out.
    pub branch: Branch,
    /// Its own uncommitted changes (a linked worktree has its own index).
    #[serde(default)]
    pub status: WorktreeStatus,
    /// Commits reachable from its `HEAD` that are on no remote-tracking
    /// branch and not in the main checkout: work that exists only in this
    /// worktree, on this machine. Always 0 when the repo has no remote, which
    /// is local on purpose (as with an unpublished branch).
    #[serde(default)]
    pub unpushed: u32,
    /// Of `unpushed`, the commits that no worktree listed before this one
    /// also holds. Worktrees often share history (one agent's branch cut
    /// from another's), so adding up `unpushed` over a repo counts those
    /// commits once per worktree. Adding up this field counts each once:
    /// see [`LinkedWorktree::unpushed_across`].
    #[serde(default)]
    pub unpushed_unique: u32,
    /// The commit it has checked out.
    #[serde(default)]
    pub last_commit: Option<CommitMeta>,
    /// When its uncommitted files were last changed (Unix seconds): the newest
    /// modification time among them. `None` when it has none, or when the
    /// times could not be read. Together with `last_commit` it tells work
    /// someone is in the middle of from work that was left behind.
    #[serde(default)]
    pub touched: Option<i64>,
    /// Locked with `git worktree lock`, so git will not prune or remove it.
    #[serde(default)]
    pub locked: bool,
    /// Git still lists it but its folder is gone (`git worktree prune` clears
    /// the entry). The other fields then hold what little is known.
    #[serde(default)]
    pub missing: bool,
    /// The remote branch its branch tracks (`origin/fix-login`). `None` when
    /// it tracks nothing, which is a branch that was never pushed: a push
    /// then publishes it as a new branch instead of adding to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
}

impl LinkedWorktree {
    /// Whether `key` names it: its name, its folder's name, its full path or
    /// its branch. How a person (or an agent) points at one worktree.
    pub fn answers_to(&self, key: &str) -> bool {
        let key = key.trim().trim_end_matches('/');
        self.name == key
            || self.path.as_str() == key
            || self.path.file_name() == Some(key)
            || matches!(&self.branch, Branch::Named(b) if b == key)
    }

    /// Whether it holds anything that is not safely on a remote: uncommitted
    /// files, or commits that were never pushed.
    pub fn holds_work(&self) -> bool {
        self.status.is_dirty() || self.unpushed > 0
    }

    /// How many unpushed commits these worktrees of one repo hold, each
    /// counted once however many of them it is checked out in.
    ///
    /// Over all of a repo's worktrees this is exact. Over some of them it is
    /// the least it can be (a commit shared with a worktree left out is
    /// credited to that one), and never less than the most any single
    /// worktree holds: it may say too few, never too many.
    pub fn unpushed_across<'a>(worktrees: impl IntoIterator<Item = &'a LinkedWorktree>) -> u32 {
        let (mut unique, mut most) = (0u32, 0u32);
        for worktree in worktrees {
            unique = unique.saturating_add(worktree.unpushed_unique);
            most = most.max(worktree.unpushed);
        }
        unique.max(most)
    }
}

/// Metadata about the most recent commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitMeta {
    /// Short commit hash, e.g. `a1b2c3d`.
    pub short_id: String,
    /// Author name.
    pub author: String,
    /// Commit time in seconds since the Unix epoch (UTC). Kept as a raw
    /// timestamp so sorting needs no clock and [`crate::time::relative`] can
    /// render it against an injected "now".
    pub timestamp: i64,
    /// First line of the commit message.
    pub summary: String,
}

/// CI / checks status for a repo's default branch (v0.2). `None` means no checks
/// configured (or not fetched yet).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CiStatus {
    Passing,
    Failing,
    Pending,
    None,
}

/// A multi-step git operation that is paused mid-flight in the working tree — the
/// repo is in a special state until you finish or abort it. Surfaced because it's
/// urgent context (often paired with conflicts) that a plain dirty/ahead view hides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoOperation {
    Merge,
    Rebase,
    CherryPick,
    Revert,
    Bisect,
    /// `git am` — applying a mailbox of patches.
    Mailbox,
}

impl RepoOperation {
    /// A short, stable label for status lines (e.g. "rebase in progress").
    pub fn label(self) -> &'static str {
        match self {
            RepoOperation::Merge => "merge",
            RepoOperation::Rebase => "rebase",
            RepoOperation::CherryPick => "cherry-pick",
            RepoOperation::Revert => "revert",
            RepoOperation::Bisect => "bisect",
            RepoOperation::Mailbox => "am",
        }
    }
}

/// The repo's most recent tag (by `git describe`) and how far HEAD has moved
/// past it — "v1.4.0 +5" tells a release-aware project it has unshipped work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagInfo {
    pub name: String,
    /// Commits on HEAD since the tag (0 = HEAD is exactly the tag).
    pub commits_since: u32,
}

/// Remote (GitHub) info for a repo, populated by `cohors-github` (v0.2). `None`
/// on a snapshot means "not a GitHub repo, or not fetched yet".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteInfo {
    /// e.g. `github.com`.
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub default_branch: String,
    /// Open pull requests on the repo.
    pub open_prs: u32,
    /// Open PRs grouped by the branch they target (base `ref` → count), so the
    /// dashboard can show each PR count on the branch it lands on. Sums to
    /// `open_prs` for PRs whose base was captured.
    #[serde(default)]
    pub open_prs_by_base: HashMap<String, u32>,
    /// PRs requesting the current user's review.
    pub prs_awaiting_review: u32,
    /// CI/checks status of the default branch's latest commit.
    pub ci: CiStatus,
    /// CI/checks status per local branch (branch name → status), populated only
    /// for repos with several local branches so each branch row can show its own
    /// checks. CI is keyed by ref, not the worktree, so this is a real per-branch
    /// fetch. Empty for single-branch repos (their `ci` above suffices) and older
    /// cached snapshots.
    #[serde(default)]
    pub ci_by_branch: HashMap<String, CiStatus>,
    /// The repo's GitHub description, if set — a human label for what it does.
    /// All identity/popularity fields below are parsed from the same `GET /repos`
    /// call the enrich pass already makes (zero extra requests) and default so
    /// older cached snapshots still deserialize.
    #[serde(default)]
    pub description: Option<String>,
    /// GitHub topics (e.g. `["cli", "rust"]`) — future filter/group fodder.
    #[serde(default)]
    pub topics: Vec<String>,
    #[serde(default)]
    pub stars: u32,
    #[serde(default)]
    pub forks: u32,
    /// Subscribers ("watching"), not the legacy `watchers_count` stars alias.
    #[serde(default)]
    pub watchers: u32,
}

/// An open pull request, for the detail pane (populated by `cohors-github`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    pub number: u32,
    pub title: String,
    pub author: String,
    pub draft: bool,
    pub branch: String,
    pub url: String,
    /// Logins the PR is waiting on for review — "who is blocking this". Parsed
    /// from the same list-PRs response (zero extra requests). Note the *true*
    /// mergeable state is NOT available on the list endpoint (only per-PR, at
    /// +1 request each), so readiness here = not-draft + who's asked to review.
    #[serde(default)]
    pub requested_reviewers: Vec<String>,
}

/// A repository contributor, by commit count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contributor {
    pub login: String,
    pub contributions: u32,
}

/// Remote (GitHub) drill-in detail for one repo: open PRs + top contributors.
/// Fetched on demand when the detail pane opens — so the per-repo extras below
/// cost network requests only for the one repo being inspected, never in the
/// fleet-wide enrich pass (rate-limit discipline).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDetail {
    pub prs: Vec<PullRequest>,
    pub contributors: Vec<Contributor>,
    /// Open issues (excluding PRs).
    pub open_issues: u32,
    /// Latest release tag, if the repo has one.
    pub latest_release: Option<String>,
    /// Open issues assigned to the current user.
    #[serde(default)]
    pub assigned_issues: u32,
    /// Whether the default branch has protection rules. `None` = unknown
    /// (fetch failed or insufficient permissions).
    #[serde(default)]
    pub default_branch_protected: Option<bool>,
    /// The most recent GitHub Actions workflow run's outcome (any branch,
    /// including PRs) — complements `RemoteInfo.ci`, which is the default
    /// branch's checks only. `None` = no runs or not fetched.
    #[serde(default)]
    pub latest_run: Option<CiStatus>,
}

/// String round-trips for the status enums, so adapters, plugins, and text
/// surfaces (CLI flags, MCP args, log lines) can speak them without JSON.
/// `Display` matches the serde `snake_case` wire form; `FromStr` accepts it
/// back (case-insensitive).
macro_rules! string_roundtrip {
    ($ty:ty { $($variant:path => $text:literal),+ $(,)? }) => {
        impl std::fmt::Display for $ty {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(match self { $($variant => $text),+ })
            }
        }
        impl std::str::FromStr for $ty {
            type Err = String;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s.to_ascii_lowercase().as_str() {
                    $($text => Ok($variant),)+
                    other => Err(format!(
                        concat!("unknown ", stringify!($ty), " `{}`"), other
                    )),
                }
            }
        }
    };
}

string_roundtrip!(CiStatus {
    CiStatus::Passing => "passing",
    CiStatus::Failing => "failing",
    CiStatus::Pending => "pending",
    CiStatus::None => "none",
});

string_roundtrip!(RepoOperation {
    RepoOperation::Merge => "merge",
    RepoOperation::Rebase => "rebase",
    RepoOperation::CherryPick => "cherry_pick",
    RepoOperation::Revert => "revert",
    RepoOperation::Bisect => "bisect",
    RepoOperation::Mailbox => "mailbox",
});

string_roundtrip!(RemoteKind {
    RemoteKind::GitHub => "github",
    RemoteKind::GitLab => "gitlab",
    RemoteKind::Bitbucket => "bitbucket",
    RemoteKind::Other => "other",
});

/// A full point-in-time view of one repo — the unit the dashboard renders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoSnapshot {
    pub id: RepoId,
    /// Alias (if configured) or the repo directory name.
    pub name: String,
    /// Canonical absolute path. `None` for purely-remote repos.
    pub path: Option<Utf8PathBuf>,
    pub branch: Branch,
    /// Tracking branch + ahead/behind, if the current branch has an upstream.
    pub upstream: Option<Upstream>,
    #[serde(default)]
    pub worktree: WorktreeStatus,
    #[serde(default)]
    pub stash_count: u32,
    /// Commit time (Unix seconds) of the newest stash, if any — lets the
    /// attention layer flag a *stale* stash you've forgotten about.
    #[serde(default)]
    pub stash_latest: Option<i64>,
    pub last_commit: Option<CommitMeta>,
    /// The `origin` remote URL (local git data), if any — feeds GitHub
    /// resolution in `cohors-github`.
    #[serde(default)]
    pub remote_url: Option<String>,
    /// A multi-step git operation paused in the working tree (merge/rebase/…), if
    /// any. `None` is the normal "clean state". Urgent context the dashboard flags.
    #[serde(default)]
    pub operation: Option<RepoOperation>,
    /// The repo's default branch (e.g. `main`), detected locally from
    /// `refs/remotes/origin/HEAD`. `None` when there's no origin or it isn't set.
    /// Lets a surface flag "you're on a non-default branch" without a network call.
    #[serde(default)]
    pub default_branch: Option<String>,
    /// When the repo last fetched from its remote (Unix seconds), from the mtime
    /// of `FETCH_HEAD`. `None` if it has never fetched. Feeds a "stale remote"
    /// (haven't fetched in a while) signal without touching the network.
    #[serde(default)]
    pub last_fetch: Option<i64>,
    /// The newest tag reachable from HEAD + commits since it (`git describe`).
    /// `None` when the repo has no tags (or the git2 walk is unavailable).
    #[serde(default)]
    pub latest_tag: Option<TagInfo>,
    /// GitHub-derived info (v0.2), filled asynchronously after the local scan;
    /// `None` until fetched (or for non-GitHub repos).
    #[serde(default)]
    pub remote: Option<RemoteInfo>,
    /// Set when the repo couldn't be read; the other fields then hold
    /// best-effort defaults. One bad repo must never crash the dashboard, so
    /// adapters record the reason here instead of failing the whole scan.
    #[serde(default)]
    pub error: Option<String>,
    /// Recent commit activity: one count per week, oldest first, ending with the
    /// current week — for a sparkline. Empty when unknown (old caches, repos read
    /// without the git2 walk). Counts are capped at `u8::MAX`.
    #[serde(default)]
    pub activity: Vec<u8>,
    /// Config-defined groups this repo belongs to (e.g. `["payments"]`), stamped
    /// after the scan from the `[groups]` table. Empty when ungrouped. Lets a
    /// surface reason about a repo *cluster* as a fact rather than guessing from
    /// names.
    #[serde(default)]
    pub groups: Vec<String>,
    /// All local branches, current-first — so the dashboard can list each branch
    /// (with its own sync + last commit) beneath the repo, not just HEAD. Empty
    /// for remote-only repos and old caches; the checked-out branch is also
    /// carried in `branch`, and its worktree state lives in `worktree`.
    #[serde(default)]
    pub branches: Vec<BranchInfo>,
    /// The repo's linked worktrees (`git worktree add`), each with its own
    /// uncommitted and unpushed state. Empty for a repo that has none, for a
    /// snapshot of a linked worktree itself (only the main checkout lists
    /// them), and for old caches.
    #[serde(default)]
    pub worktrees: Vec<LinkedWorktree>,
    /// Set when this row is itself a linked worktree, listed as a row of its
    /// own, rather than a repository's main checkout: see [`LinkedRow`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked: Option<LinkedRow>,
    /// How many commits the checked-out branch holds when the repository has
    /// no remote at all: every one of them exists only on this machine. 0 when
    /// there is a remote (what a push would send is then counted against the
    /// upstream), when the repository has no commits, and when it is not
    /// known (a cache written before this field). Capped like the unpushed
    /// counts, so a long history is read as "at least this many".
    #[serde(default, skip_serializing_if = "is_zero")]
    pub local_commits: u32,
}

/// The most commits any count of commits walks: past it a count reads "at
/// least this many" (`1000+`), so a very long history is never walked whole on
/// every scan.
pub const COMMIT_COUNT_CAP: u32 = 1000;

/// For `skip_serializing_if`: a count of 0 is the field's absence.
fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// What a row that is a linked worktree knows about where it belongs.
///
/// A linked worktree is a row in two cases: it is kept under a root beside
/// its repository, where discovery finds it (ADR-058), or its repository is
/// the only one cohors is looking at, where its worktrees are the rows worth
/// seeing (ADR-077).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedRow {
    /// The main checkout of the repository it belongs to.
    pub main: Utf8PathBuf,
    /// Commits its `HEAD` reaches that are on no remote-tracking branch and
    /// not in the main checkout: what a [`LinkedWorktree`] counts as
    /// `unpushed`. An agent's branch usually has no upstream, so "ahead of
    /// upstream" would say nothing about it; this says how much is in it.
    #[serde(default)]
    pub unpushed: u32,
    /// Of `unpushed`, the commits no sibling worktree listed before this one
    /// also holds (see [`LinkedWorktree::unpushed_unique`]). A total over the
    /// rows adds this up, so a commit two worktrees share is counted once.
    /// Equal to `unpushed` until the row's repository is read beside it.
    #[serde(default)]
    pub unpushed_unique: u32,
    /// When its uncommitted files were last changed (Unix seconds), as
    /// [`LinkedWorktree::touched`] says it for a worktree listed under its
    /// repository. A row has to carry it too: it is how a write layer that is
    /// handed only the row can tell an agent writing right now from one that
    /// left. `None` when it has no uncommitted files, or the times could not
    /// be read (a write layer then treats a dirty row as possibly in use).
    #[serde(default)]
    pub touched: Option<i64>,
    /// Locked with `git worktree lock`, so git will not remove it.
    #[serde(default)]
    pub locked: bool,
}

/// The repository every row belongs to, when the rows are one repository's
/// checkouts: its main checkout and its linked worktrees, at least one of
/// them. `None` for a fleet of several repositories (and for a single
/// repository with no worktree row, which is just a repository).
pub fn lone_repository(rows: &[RepoSnapshot]) -> Option<&Utf8Path> {
    let first = rows.first()?.main_checkout()?;
    let same = rows.iter().all(|row| row.main_checkout() == Some(first));
    (same && rows.iter().any(|row| row.linked.is_some())).then_some(first)
}

impl RepoSnapshot {
    /// The main checkout of the repository this row belongs to: its own
    /// folder, or, for a row that is a linked worktree, its repository's.
    pub fn main_checkout(&self) -> Option<&Utf8Path> {
        match &self.linked {
            Some(linked) => Some(linked.main.as_path()),
            None => self.path.as_deref(),
        }
    }

    /// This row as the linked worktree it is, when it is one (a lone
    /// repository's worktrees, or one kept beside its repository, are rows).
    ///
    /// Everything that acts on or judges "a linked worktree" (the guards, the
    /// removal rule, the options engine) is written against
    /// [`LinkedWorktree`], so a row is turned into one here rather than each of
    /// them re-reading the row's fields its own way. The name is the folder's,
    /// which is what a person types. `None` for a main checkout or a row with
    /// no folder.
    pub fn as_linked_worktree(&self) -> Option<LinkedWorktree> {
        let linked = self.linked.as_ref()?;
        let path = self.path.clone()?;
        Some(LinkedWorktree {
            name: path.file_name().unwrap_or(&self.name).to_string(),
            path,
            branch: self.branch.clone(),
            status: self.worktree,
            unpushed: linked.unpushed,
            unpushed_unique: linked.unpushed_unique,
            last_commit: self.last_commit.clone(),
            touched: linked.touched,
            locked: linked.locked,
            missing: false,
            upstream: self.upstream.as_ref().map(|u| u.name.clone()),
        })
    }

    /// Convenience constructor for a repo that couldn't be read. The branch is
    /// a placeholder (`Unborn`) since the real state is unknown — the TUI shows
    /// the [`error`](Self::error) instead of the normal columns.
    pub fn errored(
        id: RepoId,
        name: impl Into<String>,
        path: Option<Utf8PathBuf>,
        error: impl Into<String>,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            path,
            branch: Branch::Unborn,
            upstream: None,
            worktree: WorktreeStatus::default(),
            stash_count: 0,
            stash_latest: None,
            last_commit: None,
            remote_url: None,
            operation: None,
            default_branch: None,
            last_fetch: None,
            latest_tag: None,
            remote: None,
            error: Some(error.into()),
            activity: Vec::new(),
            groups: Vec::new(),
            branches: Vec::new(),
            worktrees: Vec::new(),
            linked: None,
            local_commits: 0,
        }
    }

    /// Whether the working tree has uncommitted changes.
    pub fn is_dirty(&self) -> bool {
        self.worktree.is_dirty()
    }

    /// Commits ahead of upstream (0 if no upstream).
    pub fn ahead(&self) -> u32 {
        self.upstream.as_ref().map_or(0, |u| u.ahead)
    }

    /// Commits this checkout holds that a push would send: ahead of its
    /// upstream, or, for a row that is a linked worktree, on no remote at all
    /// (an agent's branch usually has no upstream to be ahead of).
    pub fn unpushed(&self) -> u32 {
        match &self.linked {
            Some(linked) => linked.unpushed,
            None => self.ahead(),
        }
    }

    /// Commits behind upstream (0 if no upstream).
    pub fn behind(&self) -> u32 {
        self.upstream.as_ref().map_or(0, |u| u.behind)
    }

    /// Total divergence from upstream — the key for the ahead/behind sort.
    pub fn divergence(&self) -> u32 {
        self.ahead() + self.behind()
    }

    /// Recency key for sorting: the last commit's timestamp, or `None` if
    /// unknown (empty or unreadable repo).
    pub fn last_commit_time(&self) -> Option<i64> {
        self.last_commit.as_ref().map(|c| c.timestamp)
    }

    /// Whether this snapshot represents a repo that failed to read.
    pub fn has_error(&self) -> bool {
        self.error.is_some()
    }

    /// Which forge the repo's remote points at, derived from `remote_url` on
    /// demand (never stored — see [`classify_remote`]).
    pub fn remote_kind(&self) -> Option<RemoteKind> {
        self.remote_url.as_deref().and_then(classify_remote)
    }

    /// Whether HEAD is on the repo's known default branch. `None` when the current
    /// branch or the default branch is unknown (detached, unborn, or no origin).
    pub fn on_default_branch(&self) -> Option<bool> {
        match (&self.branch, &self.default_branch) {
            (Branch::Named(b), Some(default)) => Some(b == default),
            _ => None,
        }
    }
}

/// Build a minimal snapshot for tests in this crate. Kept here (compiled only
/// under `cfg(test)`) so the sort/fuzzy/view tests can share it.
#[cfg(test)]
pub(crate) fn sample(
    id: &str,
    name: &str,
    dirty: bool,
    ahead: u32,
    stash: u32,
    commit_ts: Option<i64>,
) -> RepoSnapshot {
    RepoSnapshot {
        id: RepoId(id.to_string()),
        name: name.to_string(),
        path: Some(Utf8PathBuf::from(format!("/repos/{id}"))),
        branch: Branch::Named("main".to_string()),
        upstream: (ahead > 0).then(|| Upstream {
            name: "origin/main".to_string(),
            ahead,
            behind: 0,
        }),
        worktree: if dirty {
            WorktreeStatus {
                staged: 0,
                modified: 1,
                untracked: 0,
                conflicted: 0,
            }
        } else {
            WorktreeStatus::default()
        },
        stash_count: stash,
        stash_latest: None,
        remote_url: None,
        operation: None,
        default_branch: Some("main".to_string()),
        last_fetch: None,
        latest_tag: None,
        remote: None,
        last_commit: commit_ts.map(|t| CommitMeta {
            short_id: "abc1234".to_string(),
            author: "Dev".to_string(),
            timestamp: t,
            summary: "msg".to_string(),
        }),
        error: None,
        activity: Vec::new(),
        groups: Vec::new(),
        branches: Vec::new(),
        worktrees: Vec::new(),
        linked: None,
        local_commits: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A linked worktree holding `unpushed` commits, `unique` of them in no
    /// worktree listed before it.
    fn holding(unpushed: u32, unique: u32) -> LinkedWorktree {
        LinkedWorktree {
            name: "agent".into(),
            path: Utf8PathBuf::from("/code/repo/.claude/worktrees/agent"),
            branch: Branch::Named("agent".into()),
            status: WorktreeStatus::default(),
            unpushed,
            unpushed_unique: unique,
            last_commit: None,
            touched: None,
            locked: false,
            missing: false,
            upstream: None,
        }
    }

    #[test]
    fn commits_two_worktrees_share_are_counted_once() {
        // Three worktrees: 38, 37 and 41 commits, most of them the same ones.
        let all = [holding(38, 38), holding(37, 4), holding(41, 16)];
        assert_eq!(LinkedWorktree::unpushed_across(&all), 58);
        // Some of them: a commit shared with one left out is credited to that
        // one, so the count is the least it can be, never less than the most
        // one worktree holds, and never the plain sum.
        assert_eq!(LinkedWorktree::unpushed_across(&all[1..]), 41);
        assert_eq!(LinkedWorktree::unpushed_across(&all[..2]), 42);
        // A snapshot saved before the once-each count existed reads as 0
        // there; the total is then the most one worktree holds, not zero.
        let old = [holding(38, 0), holding(37, 0)];
        assert_eq!(LinkedWorktree::unpushed_across(&old), 38);
        assert_eq!(LinkedWorktree::unpushed_across(&[]), 0);
    }

    #[test]
    fn worktree_is_dirty_only_when_counts_present() {
        assert!(!WorktreeStatus::default().is_dirty());
        assert!(
            WorktreeStatus {
                modified: 1,
                ..Default::default()
            }
            .is_dirty()
        );
        assert_eq!(
            WorktreeStatus {
                staged: 2,
                modified: 3,
                untracked: 1,
                conflicted: 2,
            }
            .total(),
            8
        );
        assert!(
            WorktreeStatus {
                conflicted: 1,
                ..Default::default()
            }
            .has_conflicts()
        );
    }

    #[test]
    fn ahead_behind_default_to_zero_without_upstream() {
        let s = sample("a", "a", false, 0, 0, Some(1));
        assert_eq!(s.ahead(), 0);
        assert_eq!(s.behind(), 0);
        assert_eq!(s.divergence(), 0);
    }

    #[test]
    fn branch_labels_render_each_variant() {
        assert_eq!(Branch::Named("main".into()).label(), "main");
        assert_eq!(
            Branch::Detached("a1b2c3d".into()).label(),
            "@a1b2c3d (detached)"
        );
        assert_eq!(Branch::Unborn.label(), "(no commits)");
    }

    #[test]
    fn errored_snapshot_carries_reason() {
        let s = RepoSnapshot::errored(RepoId("x".into()), "x", None, "permission denied");
        assert!(s.has_error());
        assert_eq!(s.error.as_deref(), Some("permission denied"));
    }

    #[test]
    fn status_enums_round_trip_as_strings() {
        for (s, v) in [("passing", CiStatus::Passing), ("none", CiStatus::None)] {
            assert_eq!(v.to_string(), s);
            assert_eq!(s.parse::<CiStatus>().unwrap(), v);
        }
        assert_eq!(
            "REBASE".parse::<RepoOperation>().unwrap(),
            RepoOperation::Rebase
        );
        assert_eq!(RemoteKind::GitLab.to_string(), "gitlab");
        assert!("sparkly".parse::<CiStatus>().is_err());
        // Display matches the serde snake_case wire form exactly.
        for v in [RepoOperation::CherryPick, RepoOperation::Mailbox] {
            let wire = serde_json::to_string(&v).unwrap();
            assert_eq!(wire.trim_matches('"'), v.to_string());
        }
    }

    #[test]
    fn snapshot_round_trips_through_json() {
        let s = sample("payments", "payments", true, 2, 1, Some(1_700_000_000));
        let json = serde_json::to_string(&s).expect("serialize");
        let back: RepoSnapshot = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(s, back);
    }

    #[test]
    fn branch_fields_round_trip_and_stay_backward_compatible() {
        let mut s = sample("r", "r", true, 0, 0, Some(1_700_000_000));
        s.branches = vec![BranchInfo {
            name: "main".to_string(),
            ahead: 0,
            behind: 2,
            has_upstream: true,
            is_current: true,
            last_commit: None,
        }];
        s.remote = Some(RemoteInfo {
            host: "github.com".to_string(),
            owner: "o".to_string(),
            repo: "r".to_string(),
            default_branch: "main".to_string(),
            open_prs: 5,
            open_prs_by_base: HashMap::from([("main".to_string(), 5)]),
            ci_by_branch: HashMap::new(),
            prs_awaiting_review: 0,
            ci: CiStatus::Passing,
            description: None,
            topics: Vec::new(),
            stars: 0,
            forks: 0,
            watchers: 0,
        });
        let back: RepoSnapshot = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(s, back);

        // An old cache written before these fields still deserializes: the new
        // fields fall back to their empty defaults rather than erroring.
        let legacy = r#"{"id":"r","name":"r","branch":{"kind":"named","value":"main"}}"#;
        let old: RepoSnapshot = serde_json::from_str(legacy).expect("legacy cache loads");
        assert!(old.branches.is_empty());
        assert!(old.remote.is_none());
    }
}

// ── Remote-host classification ───────────────────────────────────────────────
// Pure parsing of a remote URL into "which forge is this" — derived on demand
// from `remote_url`, never stored, so it costs nothing in serialization and can
// never go stale. Lets a surface offer host-appropriate affordances (a PR link,
// a GitLab MR label) or a future remote adapter pick the right API.

/// Which hosting service a remote URL points at, by hostname. `Other` covers
/// self-hosted forges (a self-hosted GitLab still classifies as `GitLab` only
/// when its hostname says so — detection is by name, not by probing).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteKind {
    GitHub,
    GitLab,
    Bitbucket,
    Other,
}

/// Extract the hostname from the git remote URL shapes in the wild:
/// `git@host:path`, `ssh://[user@]host/path`, `http(s)://[user@]host/path`.
/// Returns `None` for local/file remotes and anything unrecognizable.
pub fn remote_host(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = if let Some(scp) = url.strip_prefix("git@") {
        // scp-like: host and path are separated by a colon.
        scp.split(':').next().unwrap_or(scp).to_string()
    } else {
        let after = url
            .strip_prefix("ssh://")
            .or_else(|| url.strip_prefix("https://"))
            .or_else(|| url.strip_prefix("http://"))?;
        // Drop `user@`, then take up to the first `/`, then drop `:port`.
        let host_port = after
            .rsplit_once('@')
            .map(|(_, h)| h)
            .unwrap_or(after)
            .split('/')
            .next()
            .unwrap_or("");
        host_port.split(':').next().unwrap_or(host_port).to_string()
    };
    let rest = rest.to_ascii_lowercase();
    (!rest.is_empty()).then_some(rest)
}

/// Classify a remote URL by its hostname. `None` when no host can be parsed.
pub fn classify_remote(url: &str) -> Option<RemoteKind> {
    let host = remote_host(url)?;
    Some(if host == "github.com" {
        RemoteKind::GitHub
    } else if host == "gitlab.com" || host.starts_with("gitlab.") {
        RemoteKind::GitLab
    } else if host == "bitbucket.org" {
        RemoteKind::Bitbucket
    } else {
        RemoteKind::Other
    })
}

#[cfg(test)]
mod remote_kind_tests {
    use super::*;

    #[test]
    fn classifies_the_common_url_shapes() {
        for url in [
            "git@github.com:acme/pay.git",
            "https://github.com/acme/pay",
            "ssh://git@github.com/acme/pay.git",
            "https://user@github.com:443/acme/pay",
        ] {
            assert_eq!(classify_remote(url), Some(RemoteKind::GitHub), "{url}");
        }
        assert_eq!(
            classify_remote("git@gitlab.example.io:g/r.git"),
            Some(RemoteKind::GitLab),
            "self-hosted gitlab.* hostnames classify as GitLab"
        );
        assert_eq!(
            classify_remote("git@git.example.io:g/r.git"),
            Some(RemoteKind::Other),
            "an unrecognized hostname is Other"
        );
        assert_eq!(
            classify_remote("https://gitlab.acme.dev/g/r"),
            Some(RemoteKind::GitLab)
        );
        assert_eq!(
            classify_remote("git@bitbucket.org:t/r.git"),
            Some(RemoteKind::Bitbucket)
        );
        assert_eq!(classify_remote("/local/bare.git"), None);
    }

    #[test]
    fn snapshot_helper_derives_from_remote_url() {
        let mut s = sample("a", "a", false, 0, 0, None);
        assert_eq!(s.remote_kind(), None);
        s.remote_url = Some("git@github.com:acme/a.git".into());
        assert_eq!(s.remote_kind(), Some(RemoteKind::GitHub));
    }
}
