//! Build a [`RepoDetail`] for one repo: the "drill-in" view the TUI's detail
//! pane renders (current branch, recent commits, working-tree changes, local
//! branches, stashes).
//!
//! Like the snapshot and standup paths, this runs on `git2` (libgit2) behind the
//! `git2-fallback` feature (on by default); without it every section degrades to
//! empty rather than failing to compile. See ADR-004. Everything is best-effort:
//! any section that can't be read is left empty and we continue — never a panic.

use camino::Utf8Path;
use cohors_core::{
    BranchInfo, ChangedFile, CheckoutChanges, CommitMeta, FileChange, RepoChanges, RepoDetail,
};

/// Number of recent commits to surface in the detail view, newest first.
const RECENT_COMMITS_LIMIT: usize = 15;

/// Read the detail view for the repo at `path`. Always returns a [`RepoDetail`];
/// any unreadable section is simply left empty.
#[cfg(feature = "git2-fallback")]
pub fn repo_detail(path: &Utf8Path) -> RepoDetail {
    let mut repo = match git2::Repository::open(path.as_std_path()) {
        Ok(repo) => repo,
        Err(err) => {
            tracing::debug!(%path, error = %err, "git2 open failed; empty repo detail");
            return RepoDetail::default();
        }
    };

    // Order matters for the borrow checker: the stash list needs `&mut repo`, so
    // gather everything that only needs `&repo` first, then take the stashes.
    let current_branch = current_branch(&repo);
    let recent_commits = recent_commits(&repo);
    let changed_files = changed_files(&repo);
    let branches = local_branches(&repo, current_branch.as_deref());
    let stashes = stashes(&mut repo);

    RepoDetail {
        current_branch,
        recent_commits,
        changed_files,
        branches,
        stashes,
    }
}

/// Read what is uncommitted in the repo at `path`: the changed-file list and,
/// when `include_patch` is set, a unified diff of the working tree vs. `HEAD`
/// capped at `max_patch_bytes`. Always returns a [`RepoChanges`]; an unreadable
/// repo (or one with no changes) yields an empty/near-empty one. Best-effort —
/// never panics.
#[cfg(feature = "git2-fallback")]
pub fn repo_changes(path: &Utf8Path, include_patch: bool, max_patch_bytes: usize) -> RepoChanges {
    let Ok(repo) = git2::Repository::open(path.as_std_path()) else {
        return RepoChanges::default();
    };
    let files = changed_files(&repo);
    // Only bother diffing when asked and there's actually something changed.
    let (patch, truncated) = if include_patch && !files.is_empty() {
        let (text, cut) = worktree_patch(&repo, max_patch_bytes);
        (Some(text), cut)
    } else {
        (None, false)
    };
    RepoChanges {
        files,
        patch,
        truncated,
    }
}

/// The capped working-tree patch alone, for callers that already hold the
/// changed-file list (the drill-in bundle reads [`repo_detail`] first) and
/// shouldn't pay for a second status walk. `(None, false)` when the repo can't
/// be opened.
#[cfg(feature = "git2-fallback")]
pub fn working_tree_patch(path: &Utf8Path, max_bytes: usize) -> (Option<String>, bool) {
    let Ok(repo) = git2::Repository::open(path.as_std_path()) else {
        return (None, false);
    };
    let (text, truncated) = worktree_patch(&repo, max_bytes);
    (Some(text), truncated)
}

/// A unified diff of the working tree (staged + unstaged + untracked) against
/// `HEAD`, rendered as text and capped at `max_bytes`. Returns `(patch, truncated)`.
/// Best-effort: an unreadable diff yields an empty string.
#[cfg(feature = "git2-fallback")]
fn worktree_patch(repo: &git2::Repository, max_bytes: usize) -> (String, bool) {
    patch_of(repo, max_bytes, None)
}

/// [`worktree_patch`], narrowed to one path when `only` names one. The path is
/// matched literally (a file called `a[1].txt` is that file, not a pattern).
#[cfg(feature = "git2-fallback")]
fn patch_of(repo: &git2::Repository, max_bytes: usize, only: Option<&str>) -> (String, bool) {
    let mut opts = git2::DiffOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .show_untracked_content(true)
        .include_ignored(false);
    if let Some(path) = only {
        opts.pathspec(path).disable_pathspec_match(true);
    }

    // Diff HEAD's tree against the working directory (index in between), so the
    // patch covers everything not yet committed. An unborn HEAD → `None`, which
    // diffs against an empty tree (every file shows as added).
    let head_tree = repo.head().ok().and_then(|h| h.peel_to_tree().ok());
    let Ok(diff) = repo.diff_tree_to_workdir_with_index(head_tree.as_ref(), Some(&mut opts)) else {
        return (String::new(), false);
    };

    let mut out = String::new();
    let mut truncated = false;
    let _ = diff.print(git2::DiffFormat::Patch, |delta, _hunk, line| {
        if out.len() >= max_bytes {
            truncated = true;
            return false; // abort printing — we've hit the cap
        }
        // The *contents* of sensitive files (a dirty `.env`, key material) must
        // never ride out in a patch — this text reaches agents over MCP and the
        // web drawer. The changed-file *list* still names the path; only its
        // diff is withheld (core's `is_sensitive_path` rule).
        let sensitive = delta
            .new_file()
            .path()
            .or_else(|| delta.old_file().path())
            .and_then(|p| p.to_str())
            .is_some_and(cohors_core::is_sensitive_path);
        if sensitive {
            return true; // skip this delta's lines, keep printing the rest
        }
        // `+`/`-`/` ` lines carry their origin marker apart from the content;
        // file/hunk headers already include their own leading text.
        if matches!(line.origin(), '+' | '-' | ' ') {
            out.push(line.origin());
        }
        out.push_str(&String::from_utf8_lossy(line.content()));
        true
    });
    // The line that crossed the cap may have pushed us past it; trim back to a
    // char boundary so we never split a multi-byte sequence (`truncate` panics
    // otherwise).
    if out.len() > max_bytes {
        let mut end = max_bytes;
        while end > 0 && !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        truncated = true;
    }
    (out, truncated)
}

/// How many commits the changes view lists; the rest are counted.
const COMMITS_SHOWN: usize = 50;
/// Where counting a checkout's commits stops (the same bound the snapshot uses).
const COMMITS_COUNTED: usize = 1000;
/// How many uncommitted files the changes view reads line counts for; the
/// rest are counted. Each costs a patch, so a checkout with thousands of
/// changed files cannot stall the screen.
const FILES_SHOWN: usize = 200;

/// What the checkout at `path` (a main checkout or a linked worktree) holds
/// that exists nowhere else: the commits no remote has, and the uncommitted
/// files with their line counts.
///
/// `has_remote` says whether "not pushed" means anything for this repository.
/// Without a remote every commit is only here, so the newest are listed
/// instead, flagged `no_remote`. The commits are counted the way the snapshot
/// counts a worktree's `unpushed` (everything a remote-tracking branch reaches
/// is hidden, and so is what the main checkout has checked out), so the list
/// is the very commits the screen's count was about. Best-effort: anything
/// that cannot be read is left empty, never a panic.
#[cfg(feature = "git2-fallback")]
pub fn checkout_changes(path: &Utf8Path, has_remote: bool) -> CheckoutChanges {
    let Ok(repo) = git2::Repository::open(path.as_std_path()) else {
        return CheckoutChanges::default();
    };
    let (commits, more_commits) = if has_remote {
        unpushed_list(&repo)
    } else {
        // Nothing to compare against: the latest commits, all of them local.
        let latest = recent_commits(&repo);
        (latest, 0)
    };
    let (files, more_files) = file_changes(&repo);
    CheckoutChanges {
        commits,
        more_commits,
        files,
        more_files,
        no_remote: !has_remote,
    }
}

/// The commits reachable from `HEAD` that are on no remote-tracking branch
/// (and, in a linked worktree, not in the main checkout), newest first, and
/// how many more there are than are listed.
#[cfg(feature = "git2-fallback")]
fn unpushed_list(repo: &git2::Repository) -> (Vec<CommitMeta>, u32) {
    let Ok(mut walk) = repo.revwalk() else {
        return (Vec::new(), 0);
    };
    walk.set_sorting(git2::Sort::TIME).ok();
    if walk.push_head().is_err() {
        // An unborn branch has no commits.
        return (Vec::new(), 0);
    }
    if repo.is_worktree()
        && let Some(main_head) = crate::snapshot::main_head_of_linked(repo)
    {
        let _ = walk.hide(main_head);
    }
    let _ = walk.hide_glob("refs/remotes/*");
    let mut listed = Vec::new();
    let mut total = 0usize;
    for oid in walk.take(COMMITS_COUNTED) {
        total += 1;
        if listed.len() >= COMMITS_SHOWN {
            continue;
        }
        let Ok(oid) = oid else { continue };
        if let Ok(commit) = repo.find_commit(oid) {
            listed.push(commit_meta_of(&commit));
        }
    }
    let more = total.saturating_sub(listed.len()) as u32;
    (listed, more)
}

/// The uncommitted files of `repo` by path, each with its added and removed
/// line counts, and how many more there are than are listed.
#[cfg(feature = "git2-fallback")]
fn file_changes(repo: &git2::Repository) -> (Vec<FileChange>, u32) {
    let mut changed = changed_files(repo);
    changed.sort_by(|a, b| a.path.cmp(&b.path));
    let more = changed.len().saturating_sub(FILES_SHOWN) as u32;
    changed.truncate(FILES_SHOWN);

    // One diff of the working tree against HEAD (index in between, untracked
    // files with their content), read once for every file's line counts.
    let mut opts = git2::DiffOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .show_untracked_content(true)
        .include_ignored(false);
    let head_tree = repo.head().ok().and_then(|h| h.peel_to_tree().ok());
    let diff = repo
        .diff_tree_to_workdir_with_index(head_tree.as_ref(), Some(&mut opts))
        .ok();
    let mut counts: std::collections::HashMap<String, (u32, u32, bool)> =
        std::collections::HashMap::new();
    // The paths whose lines are worth counting: the capped list only. Building
    // a patch reads the file in full, so it must not run for the files past the
    // cap (a worktree with thousands of untracked files) nor for a secret,
    // whose contents are never read; those keep a count of 0 and the row says
    // "secret" instead.
    let kept: std::collections::HashSet<&str> = changed
        .iter()
        .filter(|file| !cohors_core::is_sensitive_path(&file.path))
        .map(|file| file.path.as_str())
        .collect();
    if let Some(diff) = &diff {
        for index in 0..diff.deltas().len() {
            // The delta alone names the path without reading any content, so
            // the check comes before the (expensive) patch below.
            let Some(delta) = diff.get_delta(index) else {
                continue;
            };
            let Some(name) = delta
                .new_file()
                .path()
                .or_else(|| delta.old_file().path())
                .and_then(|p| p.to_str())
            else {
                continue;
            };
            if !kept.contains(name) {
                continue;
            }
            let Ok(Some(patch)) = git2::Patch::from_diff(diff, index) else {
                continue;
            };
            let delta = patch.delta();
            let binary = delta.flags().is_binary();
            let (_, added, removed) = patch.line_stats().unwrap_or((0, 0, 0));
            counts.insert(name.to_string(), (added as u32, removed as u32, binary));
        }
    }

    let files = changed
        .into_iter()
        .map(|file| {
            let (added, removed, binary) = counts.get(&file.path).copied().unwrap_or((0, 0, false));
            FileChange {
                hidden: cohors_core::is_sensitive_path(&file.path),
                status: file.status,
                path: file.path,
                added,
                removed,
                binary,
            }
        })
        .collect();
    (files, more)
}

/// The diff of ONE uncommitted file of the checkout at `path` against `HEAD`
/// (staged, unstaged and, for a new file, its whole content), capped at
/// `max_bytes`; `(patch, truncated)`. A file that looks like a secret yields
/// an empty patch (its contents are never read out, here or anywhere).
#[cfg(feature = "git2-fallback")]
pub fn file_patch(path: &Utf8Path, file: &str, max_bytes: usize) -> (String, bool) {
    if cohors_core::is_sensitive_path(file) {
        return (String::new(), false);
    }
    let Ok(repo) = git2::Repository::open(path.as_std_path()) else {
        return (String::new(), false);
    };
    patch_of(&repo, max_bytes, Some(file))
}

/// The current local branch name, or `None` for a detached or unborn HEAD.
#[cfg(feature = "git2-fallback")]
fn current_branch(repo: &git2::Repository) -> Option<String> {
    let head = repo.head().ok()?; // Err on an unborn branch → no current branch.
    if !head.is_branch() {
        return None; // Detached HEAD points at a commit, not a branch.
    }
    head.shorthand().map(str::to_string).ok()
}

/// The most recent commits reachable from HEAD, newest first, capped at
/// [`RECENT_COMMITS_LIMIT`]. An unborn/headless repo yields an empty list.
#[cfg(feature = "git2-fallback")]
fn recent_commits(repo: &git2::Repository) -> Vec<CommitMeta> {
    let mut revwalk = match repo.revwalk() {
        Ok(rw) => rw,
        Err(_) => return Vec::new(),
    };
    revwalk.set_sorting(git2::Sort::TIME).ok();
    if revwalk.push_head().is_err() {
        // No HEAD (unborn branch) → nothing to list.
        return Vec::new();
    }

    let mut out = Vec::new();
    for oid in revwalk {
        if out.len() >= RECENT_COMMITS_LIMIT {
            break;
        }
        let Ok(oid) = oid else { continue };
        let Ok(commit) = repo.find_commit(oid) else {
            continue;
        };
        out.push(commit_meta_of(&commit));
    }
    out
}

/// Build the shared [`CommitMeta`] from a git2 commit — short id, author name,
/// commit time, and the summary (first message line) — tolerating decode
/// failures (empty strings rather than errors).
#[cfg(feature = "git2-fallback")]
pub(crate) fn commit_meta_of(commit: &git2::Commit<'_>) -> CommitMeta {
    CommitMeta {
        short_id: short_id_of(commit),
        // `Some` only when the bytes are valid UTF-8.
        author: commit.author().name().unwrap_or_default().to_string(),
        timestamp: commit.time().seconds(),
        summary: commit
            .summary()
            .ok()
            .flatten()
            .unwrap_or_default()
            .to_string(),
    }
}

/// Working-tree changes (staged + modified + untracked), each tagged with a
/// short two-char porcelain-style status. Best-effort: an unreadable status
/// yields an empty list.
#[cfg(feature = "git2-fallback")]
fn changed_files(repo: &git2::Repository) -> Vec<ChangedFile> {
    let mut opts = git2::StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false);

    let Ok(statuses) = repo.statuses(Some(&mut opts)) else {
        return Vec::new();
    };

    // The same rule as the status counts: a linked worktree checked out
    // inside this one is not an untracked file (see `nested_worktree_dirs`).
    let nested = crate::snapshot::nested_worktree_dirs(repo);

    let mut out = Vec::new();
    for entry in statuses.iter() {
        let status = porcelain_status(entry.status());
        // `path()` is the UTF-8 view of the entry's path (relative to the repo
        // root); `None` only for non-UTF-8 paths, which we skip rather than
        // mangle.
        if let Ok(path) = entry.path() {
            if entry.status().contains(git2::Status::WT_NEW)
                && nested.iter().any(|dir| dir == path.trim_end_matches('/'))
            {
                continue;
            }
            out.push(ChangedFile {
                status,
                path: path.to_string(),
            });
        }
    }
    out
}

/// Map a libgit2 status flag set to git's two-character porcelain code: the
/// first char is the index (staged) state, the second the worktree state. We
/// cover the common cases the detail pane shows; anything unrecognised falls
/// back to spaces. Untracked files are `"??"`, matching `git status --porcelain`.
#[cfg(feature = "git2-fallback")]
fn porcelain_status(status: git2::Status) -> String {
    use git2::Status;

    // An unmerged path first: libgit2 collapses all conflict shapes into one
    // CONFLICTED flag (it doesn't distinguish AA/DD/AU/…), so surface the
    // generic both-unmerged code. Checked before everything else — a conflicted
    // entry also carries INDEX_/WT_ bits that would otherwise mislabel it as a
    // plain staged/modified file.
    if status.contains(Status::CONFLICTED) {
        return "UU".to_string();
    }

    if status.contains(Status::WT_NEW) && !status.intersects(INDEX_FLAGS) {
        return "??".to_string();
    }

    let index = if status.contains(Status::INDEX_NEW) {
        'A'
    } else if status.contains(Status::INDEX_MODIFIED) {
        'M'
    } else if status.contains(Status::INDEX_DELETED) {
        'D'
    } else if status.contains(Status::INDEX_RENAMED) {
        'R'
    } else if status.contains(Status::INDEX_TYPECHANGE) {
        'T'
    } else {
        ' '
    };

    let worktree = if status.contains(Status::WT_NEW) {
        'A'
    } else if status.contains(Status::WT_MODIFIED) {
        'M'
    } else if status.contains(Status::WT_DELETED) {
        'D'
    } else if status.contains(Status::WT_RENAMED) {
        'R'
    } else if status.contains(Status::WT_TYPECHANGE) {
        'T'
    } else {
        ' '
    };

    format!("{index}{worktree}")
}

/// The set of index-side (staged) status flags, used to tell a brand-new
/// untracked file (`"??"`) apart from a freshly-added-but-also-modified one.
#[cfg(feature = "git2-fallback")]
const INDEX_FLAGS: git2::Status = git2::Status::INDEX_NEW
    .union(git2::Status::INDEX_MODIFIED)
    .union(git2::Status::INDEX_DELETED)
    .union(git2::Status::INDEX_RENAMED)
    .union(git2::Status::INDEX_TYPECHANGE);

/// Local branches with per-branch upstream sync, current first. A repo with no
/// branches yields an empty list. Each branch is compared against *its own*
/// upstream (not HEAD's), so "which branch has unpushed work" reads directly.
#[cfg(feature = "git2-fallback")]
pub(crate) fn local_branches(repo: &git2::Repository, current: Option<&str>) -> Vec<BranchInfo> {
    let Ok(branches) = repo.branches(Some(git2::BranchType::Local)) else {
        return Vec::new();
    };

    let mut infos: Vec<BranchInfo> = branches
        .filter_map(|b| b.ok())
        .filter_map(|(branch, _)| {
            let name = branch.name().ok().flatten()?.to_string();
            let tip = branch.get().target();
            let mut info = BranchInfo {
                is_current: Some(name.as_str()) == current,
                name,
                // The branch's own tip commit, so each branch shows its last
                // activity — not HEAD's.
                last_commit: tip
                    .and_then(|oid| repo.find_commit(oid).ok())
                    .map(|c| commit_meta_of(&c)),
                ..BranchInfo::default()
            };
            if let (Ok(upstream), Some(local_oid)) = (branch.upstream(), tip)
                && let Some(upstream_oid) = upstream.get().target()
                && let Ok((ahead, behind)) = repo.graph_ahead_behind(local_oid, upstream_oid)
            {
                info.has_upstream = true;
                info.ahead = ahead as u32;
                info.behind = behind as u32;
            }
            Some(info)
        })
        .collect();

    // Hoist the current branch to the front so the detail pane can show it first.
    if let Some(pos) = infos.iter().position(|b| b.is_current) {
        infos.swap(0, pos);
    }
    infos
}

/// Stash messages, newest first. `stash_foreach` requires `&mut`, and index 0 is
/// the most recent entry, so iteration order already matches "newest first".
#[cfg(feature = "git2-fallback")]
fn stashes(repo: &mut git2::Repository) -> Vec<String> {
    let mut out = Vec::new();
    let _ = repo.stash_foreach(|_index, message, _oid| {
        out.push(message.to_string());
        true
    });
    out
}

/// Abbreviated commit id, preferring libgit2's `short_id` (honours the repo's
/// `core.abbrev`); falls back to the first 7 hex chars of the oid.
#[cfg(feature = "git2-fallback")]
fn short_id_of(commit: &git2::Commit<'_>) -> String {
    commit
        .as_object()
        .short_id()
        .ok()
        .and_then(|buf| buf.as_str().map(str::to_string).ok())
        .unwrap_or_else(|| {
            let hex = commit.id().to_string();
            hex[..hex.len().min(7)].to_string()
        })
}

/// Without libgit2 the detail read is unavailable; degrade to an empty
/// [`RepoDetail`] rather than failing. (Migration target: implement via gix —
/// see ADR-004.)
#[cfg(not(feature = "git2-fallback"))]
pub fn repo_detail(path: &Utf8Path) -> RepoDetail {
    let _ = path;
    RepoDetail::default()
}

/// Without libgit2 the changes read is unavailable; degrade to empty.
#[cfg(not(feature = "git2-fallback"))]
pub fn repo_changes(path: &Utf8Path, include_patch: bool, max_patch_bytes: usize) -> RepoChanges {
    let _ = (path, include_patch, max_patch_bytes);
    RepoChanges::default()
}

/// Without libgit2 the patch read is unavailable; degrade to none.
#[cfg(not(feature = "git2-fallback"))]
pub fn working_tree_patch(path: &Utf8Path, max_bytes: usize) -> (Option<String>, bool) {
    let _ = (path, max_bytes);
    (None, false)
}

/// Without libgit2 the checkout read is unavailable; degrade to empty.
#[cfg(not(feature = "git2-fallback"))]
pub fn checkout_changes(path: &Utf8Path, has_remote: bool) -> CheckoutChanges {
    let _ = (path, has_remote);
    CheckoutChanges::default()
}

/// Without libgit2 the file diff is unavailable; degrade to empty.
#[cfg(not(feature = "git2-fallback"))]
pub fn file_patch(path: &Utf8Path, file: &str, max_bytes: usize) -> (String, bool) {
    let _ = (path, file, max_bytes);
    (String::new(), false)
}
