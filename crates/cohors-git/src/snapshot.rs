//! Build a [`RepoSnapshot`] for one repo.
//!
//! Split per ADR-004: `gix` (pure Rust, primary) reads what the repo *is* —
//! HEAD/branch and the last commit — while `git2` (the `git2-fallback` feature,
//! on by default) fills the gaps gix 0.84 doesn't cover ergonomically yet:
//! worktree status counts, ahead/behind, and stash count. Everything is
//! best-effort: a failure to read one field degrades that field, and a failure
//! to open the repo yields an error snapshot — never a panic.

use camino::Utf8Path;
use cohors_core::{
    Branch, BranchInfo, CommitMeta, LinkedWorktree, RepoOperation, RepoRef, RepoSnapshot, TagInfo,
    Upstream, WorktreeStatus,
};
use gix::bstr::{BStr, ByteSlice};

/// How many trailing weeks of commit activity to record for the sparkline.
const ACTIVITY_WEEKS: usize = 12;

/// Snapshot a single repo. Always returns a snapshot; read failures land in
/// [`RepoSnapshot::error`]. `now` (Unix seconds) buckets the commit-activity
/// sparkline deterministically. This runs once per repo, in parallel across the
/// fleet (the provider walks repos with `rayon`), so the per-repo git walks fan
/// out across cores rather than running serially.
pub fn snapshot_repo(repo_ref: &RepoRef, now: i64) -> RepoSnapshot {
    let Some(path) = repo_ref.path.clone() else {
        return RepoSnapshot::errored(
            repo_ref.id.clone(),
            "(no path)",
            None,
            "repository reference has no local path",
        );
    };

    let name = path
        .file_name()
        .unwrap_or_else(|| path.as_str())
        .to_string();

    let repo = match gix::open(path.as_std_path()) {
        Ok(repo) => repo,
        Err(err) => {
            return RepoSnapshot::errored(
                repo_ref.id.clone(),
                name,
                Some(path),
                format!("could not open repo: {err}"),
            );
        }
    };

    let last_commit = repo.head_commit().ok().and_then(|c| commit_meta(&c));
    let branch = branch_of(&repo, last_commit.as_ref());
    let extras = git2_extras(&path, now);

    RepoSnapshot {
        id: repo_ref.id.clone(),
        name,
        path: Some(path),
        branch,
        upstream: extras.upstream,
        worktree: extras.worktree,
        stash_count: extras.stash_count,
        stash_latest: extras.stash_latest,
        remote_url: extras.remote_url,
        operation: extras.operation,
        default_branch: extras.default_branch,
        last_fetch: extras.last_fetch,
        latest_tag: extras.latest_tag,
        remote: None,
        last_commit,
        error: None,
        activity: extras.activity,
        // Stamped after the scan by the Scanner (it holds the config `[groups]`).
        groups: Vec::new(),
        branches: extras.branches,
        worktrees: extras.worktrees,
        linked: extras.linked,
        local_commits: extras.local_commits,
    }
}

/// Classify HEAD into a [`Branch`]. Reuses the last commit's short id for the
/// detached label when available.
fn branch_of(repo: &gix::Repository, last_commit: Option<&CommitMeta>) -> Branch {
    match repo.head() {
        Ok(head) => match head.kind {
            gix::head::Kind::Symbolic(reference) => {
                Branch::Named(bstr_to_string(reference.name.shorten()))
            }
            gix::head::Kind::Unborn(_) => Branch::Unborn,
            gix::head::Kind::Detached { target, peeled } => {
                let short = last_commit
                    .map(|c| c.short_id.clone())
                    .unwrap_or_else(|| short_hex(peeled.unwrap_or(target)));
                Branch::Detached(short)
            }
        },
        Err(_) => Branch::Unborn,
    }
}

/// Extract commit metadata, tolerating partial decode failures.
fn commit_meta(commit: &gix::Commit<'_>) -> Option<CommitMeta> {
    let short_id = commit.short_id().ok()?.to_string();
    let author = commit
        .author()
        .ok()
        .map(|sig| bstr_to_string(sig.name).trim().to_string())
        .unwrap_or_default();
    let timestamp = commit.time().map(|t| t.seconds).unwrap_or(0);
    let summary = commit
        .message()
        .ok()
        .map(|msg| bstr_to_string(msg.summary().as_ref()))
        .unwrap_or_default();
    Some(CommitMeta {
        short_id,
        author,
        timestamp,
        summary,
    })
}

/// Lossy UTF-8 of a git byte string (branch names, authors, messages).
fn bstr_to_string(bytes: &BStr) -> String {
    bytes.to_str_lossy().into_owned()
}

/// First 7 hex chars of an object id (hex is ASCII, so slicing is safe).
fn short_hex(id: gix::ObjectId) -> String {
    let hex = id.to_string();
    hex[..hex.len().min(7)].to_string()
}

/// The fields filled by the libgit2 fallback.
#[derive(Default)]
struct Extras {
    worktree: WorktreeStatus,
    upstream: Option<Upstream>,
    stash_count: u32,
    stash_latest: Option<i64>,
    remote_url: Option<String>,
    operation: Option<RepoOperation>,
    default_branch: Option<String>,
    last_fetch: Option<i64>,
    latest_tag: Option<TagInfo>,
    activity: Vec<u8>,
    branches: Vec<BranchInfo>,
    worktrees: Vec<LinkedWorktree>,
    linked: Option<cohors_core::LinkedRow>,
    /// Commits on the checked-out branch when the repository has no remote.
    local_commits: u32,
}

/// The history inputs a [`HistoryMemo`] is keyed on. If none of these moved,
/// the commit walk, ahead/behind graph walk, and tag describe would produce the
/// same answers — so they're skipped (see ADR: incremental refresh, promised in
/// v0.2). The worktree status is NOT memoized: dirtiness lives in the working
/// tree, which can change without touching any of these.
#[cfg(feature = "git2-fallback")]
#[derive(PartialEq, Eq, Clone)]
struct HistoryKey {
    head: Option<git2::Oid>,
    /// For a linked worktree, what its main checkout has checked out: its
    /// activity counts only what that does not reach.
    main: Option<git2::Oid>,
    upstream: Option<git2::Oid>,
    /// A new tag can appear without HEAD moving; stamp the tag refs cheaply
    /// (mtimes of `.git/packed-refs` and `.git/refs/tags`, in whole seconds).
    tag_stamp: (Option<i64>, Option<i64>),
    /// Activity buckets shift weekly; roll the memo over with them.
    week: i64,
}

/// Memoized history-derived fields, reused while the [`HistoryKey`] matches.
#[cfg(feature = "git2-fallback")]
#[derive(Clone)]
struct HistoryMemo {
    key: HistoryKey,
    upstream: Option<Upstream>,
    activity: Vec<u8>,
    latest_tag: Option<TagInfo>,
}

/// Process-wide memo store: repo path → last computed history fields. Sized by
/// the fleet (one entry per repo), so no eviction is needed. Long-lived
/// processes (`--watch`, the MCP/web servers) skip the per-repo history walks
/// on every rescan where the repo's refs didn't move — the difference between
/// a free tick and re-walking up to 2,000 commits × N repos every few seconds.
#[cfg(feature = "git2-fallback")]
fn history_memo() -> &'static std::sync::Mutex<std::collections::HashMap<String, HistoryMemo>> {
    use std::sync::{Mutex, OnceLock};
    static MEMO: OnceLock<Mutex<std::collections::HashMap<String, HistoryMemo>>> = OnceLock::new();
    MEMO.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// Build the current [`HistoryKey`] for a repo (cheap: two ref reads + 2 stats).
#[cfg(feature = "git2-fallback")]
fn history_key(repo: &git2::Repository, now: i64) -> HistoryKey {
    let head = repo.head().ok().and_then(|h| h.target());
    let upstream = repo
        .head()
        .ok()
        .filter(|h| h.is_branch())
        .and_then(|h| git2::Branch::wrap(h).upstream().ok())
        .and_then(|u| u.get().target());
    let mtime = |p: std::path::PathBuf| -> Option<i64> {
        std::fs::metadata(p)
            .ok()?
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs() as i64)
    };
    let tag_stamp = (
        mtime(repo.path().join("packed-refs")),
        mtime(repo.path().join("refs/tags")),
    );
    const WEEK: i64 = 7 * 24 * 60 * 60;
    HistoryKey {
        head,
        main: main_head_of_linked(repo),
        upstream,
        tag_stamp,
        week: now / WEEK,
    }
}

#[cfg(feature = "git2-fallback")]
fn git2_extras(path: &Utf8Path, now: i64) -> Extras {
    let mut extras = Extras::default();
    let mut repo = match git2::Repository::open(path.as_std_path()) {
        Ok(repo) => repo,
        Err(err) => {
            tracing::debug!(%path, error = %err, "git2 open failed; status/ahead-behind/stash unavailable");
            return extras;
        }
    };

    // Always fresh: the worktree can change without any ref moving.
    extras.worktree = worktree_status(&repo);
    extras.operation = repo_operation(&repo);
    extras.default_branch = default_branch(&repo);
    extras.last_fetch = last_fetch_time(&repo);

    // History-derived fields: reuse the memo while the refs haven't moved.
    let key = history_key(&repo, now);
    let cached = history_memo()
        .lock()
        .ok()
        .and_then(|m| m.get(path.as_str()).filter(|memo| memo.key == key).cloned());
    match cached {
        Some(memo) => {
            extras.upstream = memo.upstream;
            extras.activity = memo.activity;
            extras.latest_tag = memo.latest_tag;
        }
        None => {
            extras.upstream = upstream_info(&repo);
            extras.activity = commit_activity(&repo, now);
            extras.latest_tag = tag_info(&repo);
            if let Ok(mut m) = history_memo().lock() {
                m.insert(
                    path.as_str().to_string(),
                    HistoryMemo {
                        key,
                        upstream: extras.upstream.clone(),
                        activity: extras.activity.clone(),
                        latest_tag: extras.latest_tag.clone(),
                    },
                );
            }
        }
    }
    // The remote URL is local git data; cohors-github resolves it to a repo.
    // Prefer `origin`, but fall back to the first configured remote (sorted,
    // for determinism) — a fork tracking only `upstream` still enriches and
    // still counts as backed-up for the attention layer.
    extras.remote_url = remote_url(&repo);

    // With no remote at all, every commit on this branch exists only on this
    // machine, and the options and the leftovers list say how many. Walked
    // fresh (a thousand commits at most, and only for a repository nothing
    // else backs up), so it never goes stale behind the history memo.
    //
    // Counted from the tip with nothing hidden: this is the number of commits
    // the branch HOLDS, all of which exist only here. A linked worktree opened
    // as a root must not hide its main checkout's head the way the unpushed
    // counts do (those say what the worktree adds), or its row would read
    // "1 commit" for a branch that holds six.
    if extras.remote_url.is_none()
        && extras.upstream.is_none()
        && let Some(tip) = repo.head().ok().and_then(|head| head.target())
    {
        extras.local_commits = unpushed_commits(&repo, tip, None, &[]);
    }

    // Local branches with per-branch sync + tip commit, current-first. Computed
    // fresh (not memoized): any branch's tip can move without HEAD's ref moving,
    // which is all the history memo keys on.
    let current = repo
        .head()
        .ok()
        .filter(|h| h.is_branch())
        .and_then(|h| h.shorthand().ok().map(String::from));
    extras.branches = crate::detail::local_branches(&repo, current.as_deref());

    // Linked worktrees, each read like a small repo of its own. Fresh every
    // scan, like the main checkout's status: files change without a ref moving.
    extras.worktrees = linked_worktrees(&repo, extras.remote_url.is_some());
    // And when this checkout is itself a linked worktree: where it belongs.
    extras.linked = linked_row(
        &repo,
        extras.remote_url.is_some(),
        extras.worktree.is_dirty(),
    );

    // `stash_foreach` needs `&mut`, so do it last after the shared borrows end.
    // Index 0 is the most recent stash; capture its oid to time it afterward.
    let mut stash_count = 0u32;
    let mut newest_stash: Option<git2::Oid> = None;
    // Stashes belong to the repository, not to a checkout: every linked
    // worktree lists the same ones. The main checkout's row reports them, so
    // a worktree's row does not report them again.
    if extras.linked.is_none() {
        let _ = repo.stash_foreach(|index, _, oid| {
            stash_count += 1;
            if index == 0 {
                newest_stash = Some(*oid);
            }
            true
        });
    }
    extras.stash_count = stash_count;
    extras.stash_latest = newest_stash
        .and_then(|oid| repo.find_commit(oid).ok())
        .map(|commit| commit.time().seconds());

    extras
}

/// The URL cohors-github should resolve: `origin`'s if configured, else the
/// first remote in sorted order (deterministic across scans), else `None`.
#[cfg(feature = "git2-fallback")]
fn remote_url(repo: &git2::Repository) -> Option<String> {
    if let Some(url) = repo
        .find_remote("origin")
        .ok()
        .and_then(|r| r.url().ok().map(str::to_string))
    {
        return Some(url);
    }
    let names = repo.remotes().ok()?;
    let mut sorted: Vec<&str> = (0..names.len())
        .filter_map(|i| names.get(i).ok().flatten())
        .collect();
    sorted.sort_unstable();
    let first = sorted.first()?;
    repo.find_remote(first)
        .ok()
        .and_then(|r| r.url().ok().map(str::to_string))
}

/// Map libgit2's repository state to a paused [`RepoOperation`], if any. `Clean`
/// (and any future state) reads as `None`.
#[cfg(feature = "git2-fallback")]
fn repo_operation(repo: &git2::Repository) -> Option<RepoOperation> {
    use git2::RepositoryState as S;
    match repo.state() {
        S::Merge => Some(RepoOperation::Merge),
        S::Revert | S::RevertSequence => Some(RepoOperation::Revert),
        S::CherryPick | S::CherryPickSequence => Some(RepoOperation::CherryPick),
        S::Bisect => Some(RepoOperation::Bisect),
        S::Rebase | S::RebaseInteractive | S::RebaseMerge => Some(RepoOperation::Rebase),
        S::ApplyMailbox | S::ApplyMailboxOrRebase => Some(RepoOperation::Mailbox),
        _ => None,
    }
}

/// The repo's default branch, read locally from `refs/remotes/origin/HEAD`
/// (e.g. `refs/remotes/origin/main` → `main`). `None` if origin or its HEAD
/// symref isn't set — no network call.
#[cfg(feature = "git2-fallback")]
fn default_branch(repo: &git2::Repository) -> Option<String> {
    let head = repo.find_reference("refs/remotes/origin/HEAD").ok()?;
    head.symbolic_target()
        .ok()
        .flatten()
        .and_then(|t| t.rsplit('/').next())
        .map(str::to_string)
}

/// The newest tag reachable from HEAD, via `git describe --tags --long`
/// ("<tag>-<N>-g<hash>"). The tag name may itself contain `-`, so the suffix is
/// parsed from the right. `None` when the repo has no tags.
#[cfg(feature = "git2-fallback")]
fn tag_info(repo: &git2::Repository) -> Option<TagInfo> {
    let mut opts = git2::DescribeOptions::new();
    opts.describe_tags();
    let describe = repo.describe(&opts).ok()?;
    let mut fmt = git2::DescribeFormatOptions::new();
    fmt.always_use_long_format(true);
    let formatted = describe.format(Some(&fmt)).ok()?;
    let (rest, _hash) = formatted.rsplit_once('-')?;
    let (tag, since) = rest.rsplit_once('-')?;
    Some(TagInfo {
        name: tag.to_string(),
        commits_since: since.parse().ok()?,
    })
}

/// When the repo last fetched, from the mtime of `FETCH_HEAD` (Unix seconds).
/// `None` if it has never fetched.
#[cfg(feature = "git2-fallback")]
fn last_fetch_time(repo: &git2::Repository) -> Option<i64> {
    let stamp = |dir: &std::path::Path| -> Option<i64> {
        let meta = std::fs::metadata(dir.join("FETCH_HEAD")).ok()?;
        let secs = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        Some(secs as i64)
    };
    // Git keeps a `FETCH_HEAD` per checkout, but what a fetch brings in is
    // shared by all of them. So a linked worktree is as fresh as the newest
    // fetch in its own folder or in its repository's: without the second it
    // reads "never fetched" beside a main checkout fetched a minute ago.
    stamp(repo.path()).max(stamp(repo.commondir()))
}

#[cfg(feature = "git2-fallback")]
/// Just the worktree's state (staged, modified, untracked, conflicted), for
/// a caller that already knows nothing under `.git` moved and only needs to
/// learn whether a file was edited. Much cheaper than [`snapshot_repo`]: one
/// open and one status walk, no history, branches or stashes. `None` when
/// the repository cannot be opened.
pub fn worktree_state(path: &Utf8Path) -> Option<WorktreeStatus> {
    let repo = git2::Repository::open(path.as_std_path()).ok()?;
    Some(worktree_status(&repo))
}

fn worktree_status(repo: &git2::Repository) -> WorktreeStatus {
    use git2::Status;
    let mut opts = git2::StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false);

    let Ok(statuses) = repo.statuses(Some(&mut opts)) else {
        return WorktreeStatus::default();
    };

    let staged_flags = Status::INDEX_NEW
        | Status::INDEX_MODIFIED
        | Status::INDEX_DELETED
        | Status::INDEX_RENAMED
        | Status::INDEX_TYPECHANGE;
    let modified_flags =
        Status::WT_MODIFIED | Status::WT_DELETED | Status::WT_RENAMED | Status::WT_TYPECHANGE;

    // A linked worktree checked out inside this one (an agent's, under
    // `.claude/worktrees/`) shows up here as an untracked folder. It is not a
    // file someone forgot to commit: what it holds is reported as that
    // worktree's own state, so counting the folder too would say it twice.
    let nested = nested_worktree_dirs(repo);

    let mut status = WorktreeStatus::default();
    for entry in statuses.iter() {
        let s = entry.status();
        if s.contains(Status::WT_NEW)
            && entry
                .path()
                .is_ok_and(|path| nested.iter().any(|dir| dir == path.trim_end_matches('/')))
        {
            continue;
        }
        // An unmerged path is *only* counted as conflicted — it carries WT_/INDEX_
        // flags too, but folding it into modified/staged would hide the conflict.
        if s.contains(Status::CONFLICTED) {
            status.conflicted += 1;
            continue;
        }
        if s.intersects(staged_flags) {
            status.staged += 1;
        }
        if s.contains(Status::WT_NEW) {
            status.untracked += 1;
        } else if s.intersects(modified_flags) {
            status.modified += 1;
        }
    }
    status
}

/// The repository's linked worktrees that are checked out inside this
/// checkout, as paths relative to its root (`.claude/worktrees/agent-a`), the
/// form a status entry has. Empty for a bare repo, and when there are none,
/// which costs one directory listing.
pub(crate) fn nested_worktree_dirs(repo: &git2::Repository) -> Vec<String> {
    let Some(root) = repo.workdir().and_then(|dir| dir.canonicalize().ok()) else {
        return Vec::new();
    };
    let Ok(names) = repo.worktrees() else {
        return Vec::new();
    };
    names
        .iter()
        .flatten()
        .flatten()
        .filter_map(|name| repo.find_worktree(name).ok())
        .filter_map(|worktree| worktree.path().canonicalize().ok())
        .filter_map(|path| {
            let inside = path.strip_prefix(&root).ok()?;
            // Git's own separator, on every platform.
            Some(inside.to_str()?.replace('\\', "/"))
        })
        .filter(|inside| !inside.is_empty())
        .collect()
}

/// How many linked worktrees of one repo are read. Each costs a status walk,
/// so a repo with hundreds of leftover worktrees cannot stall the scan; the
/// first [`MAX_WORKTREES`] by name are read and the rest are left out.
#[cfg(feature = "git2-fallback")]
const MAX_WORKTREES: usize = 64;

/// Where counting a worktree's unpushed commits stops. Past this the exact
/// number tells nobody anything more.
#[cfg(feature = "git2-fallback")]
const UNPUSHED_CAP: usize = cohors_core::model::COMMIT_COUNT_CAP as usize;

/// The repo's linked worktrees (`git worktree add`), wherever they are on
/// disk, each with its own uncommitted and unpushed state (ADR-071).
///
/// Only the main checkout lists them: opened from inside a linked worktree,
/// git reports the same list again, which would repeat every sibling under
/// each of them. `has_remote` says whether "not pushed" means anything here
/// (a repo with no remote is local on purpose, so nothing in it is unpushed).
#[cfg(feature = "git2-fallback")]
fn linked_worktrees(repo: &git2::Repository, has_remote: bool) -> Vec<LinkedWorktree> {
    if repo.is_worktree() {
        return Vec::new();
    }
    let Ok(names) = repo.worktrees() else {
        return Vec::new();
    };
    // Each entry is `Result<Option<&str>>`: a name that is not UTF-8 is skipped.
    let mut names: Vec<&str> = names.iter().flatten().flatten().collect();
    names.sort_unstable();
    // What the main checkout has checked out. Commits it reaches are its own
    // to report (as "ahead"), so no worktree counts them a second time.
    let main_head = repo.head().ok().and_then(|head| head.target());
    // The tips already counted. Worktrees often share history (one agent's
    // branch cut from another's); a later worktree hides these to find the
    // commits that are new with it, so a total counts each commit once.
    let mut counted: Vec<git2::Oid> = Vec::new();
    let mut found = Vec::new();
    for name in names.into_iter().take(MAX_WORKTREES) {
        if let Some(worktree) = linked_worktree(repo, name, has_remote, main_head, &mut counted) {
            found.push(worktree);
        }
    }
    found
}

/// The main checkout of the repository `repo` is a linked worktree of (or the
/// bare repository itself). `None` when `repo` is not a linked worktree.
#[cfg(feature = "git2-fallback")]
fn main_checkout_of(repo: &git2::Repository) -> Option<&std::path::Path> {
    if !repo.is_worktree() {
        return None;
    }
    // A linked worktree's git folder is `<common>/worktrees/<name>`; the
    // common folder is the main checkout's `.git` (or a bare repository).
    let common = repo.commondir();
    if common.file_name().is_some_and(|dir| dir == ".git") {
        common.parent()
    } else {
        Some(common)
    }
}

/// What the main checkout has checked out, when `repo` is a linked worktree.
///
/// A linked worktree shares its repository's whole history, so anything that
/// walks back from its `HEAD` (commits this week, the standup) would list the
/// main checkout's commits again under every worktree's row. Those walks stop
/// here instead: a worktree's row counts what its main checkout does not
/// already have.
#[cfg(feature = "git2-fallback")]
pub(crate) fn main_head_of_linked(repo: &git2::Repository) -> Option<git2::Oid> {
    let main = git2::Repository::open(main_checkout_of(repo)?).ok()?;
    main.head().ok()?.target()
}

/// When `repo` is a linked worktree read as a row of its own: its
/// repository's main checkout, and the commits it holds that are on no remote
/// (the same count its repository's own list gives it, see
/// [`unpushed_commits`]). `None` for a main checkout.
///
/// `dirty` says it has uncommitted files, whose newest change time the row
/// carries (what tells a write layer that an agent is working in it right now,
/// as [`linked_worktree`] reads it for the repository's own list).
#[cfg(feature = "git2-fallback")]
fn linked_row(
    repo: &git2::Repository,
    has_remote: bool,
    dirty: bool,
) -> Option<cohors_core::LinkedRow> {
    if !repo.is_worktree() {
        return None;
    }
    let main_dir = main_checkout_of(repo)?;
    let main = camino::Utf8PathBuf::from_path_buf(main_dir.canonicalize().ok()?).ok()?;
    let mut unpushed = 0;
    if has_remote && let Some(tip) = repo.head().ok().and_then(|head| head.peel_to_commit().ok()) {
        // What the main checkout has checked out is its own to report.
        unpushed = unpushed_commits(repo, tip.id(), main_head_of_linked(repo), &[]);
    }
    Some(cohors_core::LinkedRow {
        main,
        unpushed,
        // Only its repository's own list knows what its siblings share; the
        // scanner copies that in when it reads the two together.
        unpushed_unique: unpushed,
        touched: if dirty { newest_change(repo) } else { None },
        // A linked worktree's own git folder (`<common>/worktrees/<name>/`)
        // holds the `locked` file that `git worktree lock` writes.
        locked: repo.path().join("locked").exists(),
    })
}

/// The folders of `path`'s linked worktrees that are still on disk, in name
/// order. Empty when `path` is itself a linked worktree (only a main checkout
/// lists them) or has none. A worktree whose folder is gone is left out: it
/// cannot be a row, and its repository reports it as missing.
#[cfg(feature = "git2-fallback")]
pub fn linked_worktree_paths(path: &Utf8Path) -> Vec<camino::Utf8PathBuf> {
    let Ok(repo) = git2::Repository::open(path.as_std_path()) else {
        return Vec::new();
    };
    if repo.is_worktree() {
        return Vec::new();
    }
    let Ok(names) = repo.worktrees() else {
        return Vec::new();
    };
    let mut names: Vec<&str> = names.iter().flatten().flatten().collect();
    names.sort_unstable();
    names
        .into_iter()
        .take(MAX_WORKTREES)
        .filter_map(|name| {
            let folder = repo.find_worktree(name).ok()?.path().canonicalize().ok()?;
            camino::Utf8PathBuf::from_path_buf(folder).ok()
        })
        .collect()
}

/// Without libgit2 linked worktrees are not read at all.
#[cfg(not(feature = "git2-fallback"))]
pub fn linked_worktree_paths(_path: &Utf8Path) -> Vec<camino::Utf8PathBuf> {
    Vec::new()
}

/// Read one linked worktree. `None` only when git cannot find it by the name
/// it just listed; a worktree whose folder is gone still comes back, marked
/// [`missing`](LinkedWorktree::missing), so the stale entry can be reported.
#[cfg(feature = "git2-fallback")]
fn linked_worktree(
    repo: &git2::Repository,
    name: &str,
    has_remote: bool,
    main_head: Option<git2::Oid>,
    counted: &mut Vec<git2::Oid>,
) -> Option<LinkedWorktree> {
    let worktree = repo.find_worktree(name).ok()?;
    let raw = worktree.path();
    // Canonical when the folder exists, the spelling discovery uses, so a
    // worktree that is also a row of the fleet can be matched to that row.
    let path = raw
        .canonicalize()
        .ok()
        .and_then(|p| camino::Utf8PathBuf::from_path_buf(p).ok())
        .or_else(|| camino::Utf8PathBuf::from_path_buf(raw.to_path_buf()).ok())?;
    let mut found = LinkedWorktree {
        name: name.to_string(),
        path,
        branch: Branch::Unborn,
        status: WorktreeStatus::default(),
        unpushed: 0,
        unpushed_unique: 0,
        last_commit: None,
        touched: None,
        locked: matches!(
            worktree.is_locked(),
            Ok(git2::WorktreeLockStatus::Locked(_))
        ),
        missing: false,
        upstream: None,
    };

    // Git keeps listing a worktree after its folder is deleted, until
    // `git worktree prune`. Nothing can be read from it then.
    let Ok(checkout) = git2::Repository::open_from_worktree(&worktree) else {
        found.missing = true;
        return Some(found);
    };
    found.status = worktree_status(&checkout);
    if found.status.is_dirty() {
        found.touched = newest_change(&checkout);
    }
    if let Ok(head) = checkout.head() {
        let commit = head.peel_to_commit().ok();
        found.last_commit = commit.as_ref().map(crate::detail::commit_meta_of);
        found.upstream = head
            .shorthand()
            .ok()
            .filter(|_| head.is_branch())
            .and_then(|branch| upstream_name(&checkout, branch));
        found.branch = match head.shorthand().ok().filter(|_| head.is_branch()) {
            Some(branch) => Branch::Named(branch.to_string()),
            None => Branch::Detached(
                found
                    .last_commit
                    .as_ref()
                    .map(|c| c.short_id.clone())
                    .unwrap_or_default(),
            ),
        };
        if has_remote && let Some(commit) = &commit {
            let tip = commit.id();
            found.unpushed = unpushed_commits(repo, tip, main_head, &[]);
            // The same walk again, stopping at what earlier worktrees hold.
            // Skipped when there is nothing it could take away.
            found.unpushed_unique = if found.unpushed == 0 || counted.is_empty() {
                found.unpushed
            } else {
                unpushed_commits(repo, tip, main_head, counted)
            };
            if found.unpushed > 0 {
                counted.push(tip);
            }
        }
    }
    Some(found)
}

/// When the checkout's uncommitted files were last changed: the newest
/// modification time among them (Unix seconds). It is what tells files an
/// agent is writing right now from files left weeks ago, which the commit
/// the worktree was made from cannot. Looks at the first [`CHANGES_TIMED`]
/// and skips what cannot be read (a deleted file has no time).
#[cfg(feature = "git2-fallback")]
fn newest_change(checkout: &git2::Repository) -> Option<i64> {
    const CHANGES_TIMED: usize = 200;
    let root = checkout.workdir()?;
    let mut opts = git2::StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false);
    let statuses = checkout.statuses(Some(&mut opts)).ok()?;
    statuses
        .iter()
        .take(CHANGES_TIMED)
        .filter_map(|entry| entry.path().ok().map(|path| root.join(path)))
        .filter_map(|file| std::fs::metadata(file).ok()?.modified().ok())
        .filter_map(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since| since.as_secs() as i64)
        .max()
}

/// The repository that owns whatever checkout `path` is in, and the name of
/// the linked worktree when `path` is inside one.
///
/// A coding agent's session starts in a folder, often a linked worktree. What
/// matters to it is the whole repository: the main checkout and every other
/// worktree. This finds that repository from any folder inside any of them.
/// The first value is the main checkout (or the git folder itself, for a bare
/// repository). `None` when `path` is not inside a git repository.
#[cfg(feature = "git2-fallback")]
pub fn owning_repo(path: &Utf8Path) -> Option<(camino::Utf8PathBuf, Option<String>)> {
    let repo = git2::Repository::discover(path.as_std_path()).ok()?;
    let canonical =
        |dir: &std::path::Path| camino::Utf8PathBuf::from_path_buf(dir.canonicalize().ok()?).ok();
    if !repo.is_worktree() {
        return Some((
            canonical(repo.workdir().unwrap_or_else(|| repo.path()))?,
            None,
        ));
    }
    // A linked worktree's own git folder is `<common>/worktrees/<name>`, and
    // the common folder is the main checkout's `.git` (or a bare repository).
    let name = repo.path().file_name()?.to_str()?.to_string();
    let common = repo.commondir();
    let main = if common.file_name().is_some_and(|dir| dir == ".git") {
        common.parent()?
    } else {
        common
    };
    Some((canonical(main)?, Some(name)))
}

/// Without libgit2 there is no way to resolve a linked worktree to its owner.
#[cfg(not(feature = "git2-fallback"))]
pub fn owning_repo(_path: &Utf8Path) -> Option<(camino::Utf8PathBuf, Option<String>)> {
    None
}

/// How many commits reachable from `tip` are on no remote-tracking branch
/// and not in the main checkout either: the commits that exist only in this
/// worktree, on this machine. Counted this way, rather than against the
/// branch's own upstream, so it also covers a branch that was never pushed
/// and a detached `HEAD`, which is what an agent's worktree usually is.
/// Stops at [`UNPUSHED_CAP`]. `counted` are tips whose commits are counted
/// already (earlier worktrees of the same repo) and are left out here.
///
/// It cannot tell that a commit's changes reached the remote some other way
/// (a squash merge, a rebase): those commits still count, since git has no
/// record that they are the same work.
#[cfg(feature = "git2-fallback")]
fn unpushed_commits(
    repo: &git2::Repository,
    tip: git2::Oid,
    main_head: Option<git2::Oid>,
    counted: &[git2::Oid],
) -> u32 {
    let Ok(mut walk) = repo.revwalk() else {
        return 0;
    };
    if walk.push(tip).is_err() {
        return 0;
    }
    if let Some(main_head) = main_head {
        let _ = walk.hide(main_head);
    }
    for earlier in counted {
        let _ = walk.hide(*earlier);
    }
    // Everything a remote-tracking branch reaches is on a remote already. No
    // such branch (a remote added but never fetched or pushed to) hides
    // nothing, and then every commit counts, which is the truth.
    let _ = walk.hide_glob("refs/remotes/*");
    walk.take(UNPUSHED_CAP).count() as u32
}

/// The remote branch the local branch `branch` tracks (`origin/fix-login`),
/// or `None` when it tracks nothing (never pushed, or its upstream is gone).
#[cfg(feature = "git2-fallback")]
fn upstream_name(repo: &git2::Repository, branch: &str) -> Option<String> {
    let local = repo.find_branch(branch, git2::BranchType::Local).ok()?;
    let upstream = local.upstream().ok()?;
    upstream.name().ok().flatten().map(str::to_string)
}

#[cfg(feature = "git2-fallback")]
fn upstream_info(repo: &git2::Repository) -> Option<Upstream> {
    let head = repo.head().ok()?;
    if !head.is_branch() {
        return None;
    }
    let local_oid = head.target()?;

    let branch = git2::Branch::wrap(head);
    let upstream = branch.upstream().ok()?; // Err when no upstream is configured
    let upstream_ref = upstream.get();
    let upstream_oid = upstream_ref.target()?;
    let name = upstream_ref.shorthand().unwrap_or_default().to_string();

    let (ahead, behind) = repo.graph_ahead_behind(local_oid, upstream_oid).ok()?;
    Some(Upstream {
        name,
        ahead: ahead as u32,
        behind: behind as u32,
    })
}

/// Recent commit activity as weekly counts (oldest first, ending with the current
/// week) for the sparkline. Walks newest-first by commit time and stops once it
/// leaves the window, so an inactive repo costs ~one lookup; a hard cap bounds
/// huge or merge-tangled histories. Best-effort: any failure yields empty.
#[cfg(feature = "git2-fallback")]
fn commit_activity(repo: &git2::Repository, now: i64) -> Vec<u8> {
    const WEEK: i64 = 7 * 24 * 60 * 60;
    const CAP: usize = 2000;
    let window_start = now - (ACTIVITY_WEEKS as i64) * WEEK;
    let mut buckets = vec![0u8; ACTIVITY_WEEKS];

    let Ok(mut walk) = repo.revwalk() else {
        return buckets;
    };
    if walk.push_head().is_err() {
        return buckets; // unborn HEAD / empty repo
    }
    // A linked worktree counts only what its main checkout does not have.
    if let Some(main) = main_head_of_linked(repo) {
        let _ = walk.hide(main);
    }
    let _ = walk.set_sorting(git2::Sort::TIME); // newest commit first

    for (i, oid) in walk.enumerate() {
        if i >= CAP {
            break;
        }
        let Ok(oid) = oid else { continue };
        let Ok(commit) = repo.find_commit(oid) else {
            continue;
        };
        let ts = commit.time().seconds();
        if ts < window_start {
            break; // time-sorted newest-first ⇒ everything remaining is older
        }
        let weeks_ago = ((now - ts) / WEEK).max(0) as usize;
        if weeks_ago < ACTIVITY_WEEKS {
            let idx = ACTIVITY_WEEKS - 1 - weeks_ago; // oldest first, current week last
            buckets[idx] = buckets[idx].saturating_add(1);
        }
    }
    buckets
}

#[cfg(not(feature = "git2-fallback"))]
fn git2_extras(_path: &Utf8Path, _now: i64) -> Extras {
    // Without libgit2 these fields are unavailable; degrade to empty rather than
    // failing. (Migration target: implement via gix — see ADR-004.)
    Extras::default()
}
