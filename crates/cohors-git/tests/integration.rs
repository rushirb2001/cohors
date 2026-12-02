//! Fixture-based integration tests for discovery and snapshotting.
//!
//! Each test builds throwaway git repos with the real `git` CLI (pinned author/
//! committer dates so commit timestamps are deterministic) and asserts the
//! resulting [`RepoSnapshot`]. Requires `git` on `PATH` — which any environment
//! running cohors's tests will have.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

use camino::{Utf8Path, Utf8PathBuf};
use cohors_core::{Branch, RepoId, RepoRef};
use cohors_git::{DiscoveryOptions, discover, owning_repo, snapshot_repo};
use tempfile::TempDir;

/// All fixture commits use this instant (`@<unix-ts> <tz>` is git's unambiguous
/// internal date format), so snapshot timestamps are exact.
const COMMIT_TS: i64 = 1_622_548_800; // 2021-06-01T12:00:00Z
const GIT_DATE: &str = "@1622548800 +0000";

/// A `git` command pre-wired with a fixed identity/date and no global/system
/// config, for reproducible fixtures.
fn git_cmd(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Dev")
        .env("GIT_AUTHOR_EMAIL", "dev@example.com")
        .env("GIT_COMMITTER_NAME", "Dev")
        .env("GIT_COMMITTER_EMAIL", "dev@example.com")
        .env("GIT_AUTHOR_DATE", GIT_DATE)
        .env("GIT_COMMITTER_DATE", GIT_DATE)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null");
    cmd
}

fn git(dir: &Path, args: &[&str]) {
    let out = git_cmd(dir).args(args).output().expect("failed to run git");
    assert!(
        out.status.success(),
        "git {args:?} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn git_output(dir: &Path, args: &[&str]) -> String {
    let out = git_cmd(dir).args(args).output().expect("failed to run git");
    assert!(
        out.status.success(),
        "git {args:?} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// `git init` (default branch `main`) at `dir`, creating it if needed.
fn init_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["-c", "init.defaultBranch=main", "init", "-q"]);
}

/// Init a repo with a single committed file.
fn init_repo_with_commit(dir: &Path, file: &str, content: &str, message: &str) {
    init_repo(dir);
    std::fs::write(dir.join(file), content).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", message]);
}

fn write(dir: &Path, file: &str, content: &str) {
    std::fs::write(dir.join(file), content).unwrap();
}

fn repo_ref(path: &Path) -> RepoRef {
    let p = Utf8PathBuf::from_path_buf(path.to_path_buf()).unwrap();
    RepoRef {
        id: RepoId(p.as_str().to_string()),
        path: Some(p),
    }
}

fn opts_for(root: &Path) -> DiscoveryOptions {
    DiscoveryOptions {
        roots: vec![root.to_str().unwrap().to_string()],
        ignore: Vec::new(),
        max_depth: 6,
        stop_at_repo: true,
        follow_symlinks: false,
        deep: false,
        known: Vec::new(),
    }
}

/// The discovered paths, relative to `root` (the root itself is `.`), sorted.
/// Both sides are canonicalized: on macOS the temp dir sits behind a symlink.
fn found_under(root: &Path, opts: &DiscoveryOptions) -> Vec<String> {
    let base = Utf8PathBuf::from_path_buf(root.canonicalize().unwrap()).unwrap();
    let mut out: Vec<String> = discover(opts)
        .unwrap()
        .into_iter()
        .map(|r| {
            let p = r.path.unwrap();
            match p.strip_prefix(&base) {
                Ok(rel) if rel.as_str().is_empty() => ".".to_string(),
                Ok(rel) => rel.as_str().to_string(),
                Err(_) => p.as_str().to_string(),
            }
        })
        .collect();
    out.sort();
    out
}

// ----- snapshot tests -------------------------------------------------------

#[test]
fn clean_repo_snapshot() {
    let tmp = TempDir::new().unwrap();
    init_repo_with_commit(tmp.path(), "README.md", "hi", "init: first commit");

    let snap = snapshot_repo(&repo_ref(tmp.path()), COMMIT_TS);

    assert!(snap.error.is_none(), "error: {:?}", snap.error);
    assert_eq!(snap.branch, Branch::Named("main".to_string()));
    assert!(!snap.is_dirty());
    assert!(snap.upstream.is_none());
    let commit = snap.last_commit.expect("has a commit");
    assert_eq!(commit.author, "Dev");
    assert_eq!(commit.summary, "init: first commit");
    assert_eq!(commit.timestamp, COMMIT_TS);
    assert!(!commit.short_id.is_empty());
}

#[test]
fn activity_sparkline_buckets_commits_by_week() {
    let tmp = TempDir::new().unwrap();
    init_repo_with_commit(tmp.path(), "a.txt", "x", "init");
    // `now == COMMIT_TS`, so the single fixture commit lands in the current week
    // (the last bucket); the 11 older weeks are empty.
    let snap = snapshot_repo(&repo_ref(tmp.path()), COMMIT_TS);
    assert_eq!(snap.activity.len(), 12, "12 weekly buckets");
    assert_eq!(*snap.activity.last().unwrap(), 1, "1 commit this week");
    assert_eq!(
        snap.activity[..11].iter().map(|&c| c as u32).sum::<u32>(),
        0,
        "no commits in the older weeks"
    );
}

#[test]
fn dirty_repo_counts_staged_modified_untracked() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    init_repo_with_commit(dir, "tracked.txt", "v1", "init");

    write(dir, "tracked.txt", "v2"); // modified (unstaged)
    write(dir, "staged.txt", "new");
    git(dir, &["add", "staged.txt"]); // staged
    write(dir, "untracked.txt", "u"); // untracked

    let snap = snapshot_repo(&repo_ref(dir), COMMIT_TS);

    assert!(snap.is_dirty());
    assert!(
        snap.worktree.staged >= 1,
        "expected staged: {:?}",
        snap.worktree
    );
    assert!(
        snap.worktree.modified >= 1,
        "expected modified: {:?}",
        snap.worktree
    );
    assert!(
        snap.worktree.untracked >= 1,
        "expected untracked: {:?}",
        snap.worktree
    );
    assert!(snap.is_dirty(), "worktree changes flag the repo");
}

#[test]
fn unborn_repo_has_no_commits() {
    let tmp = TempDir::new().unwrap();
    init_repo(tmp.path());

    let snap = snapshot_repo(&repo_ref(tmp.path()), COMMIT_TS);

    assert!(snap.error.is_none(), "error: {:?}", snap.error);
    assert_eq!(snap.branch, Branch::Unborn);
    assert!(snap.last_commit.is_none());
    assert!(!snap.is_dirty());
}

#[test]
fn detached_head_reports_short_sha() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    init_repo_with_commit(dir, "a.txt", "1", "c1");
    let full_sha = git_output(dir, &["rev-parse", "HEAD"]);
    git(dir, &["checkout", "-q", "--detach", "HEAD"]);

    let snap = snapshot_repo(&repo_ref(dir), COMMIT_TS);

    match snap.branch {
        Branch::Detached(short) => {
            assert!(short.len() >= 4, "short sha too short: {short}");
            assert!(
                full_sha.starts_with(&short),
                "{full_sha} !startswith {short}"
            );
        }
        other => panic!("expected detached HEAD, got {other:?}"),
    }
}

#[test]
fn stash_is_counted_and_worktree_clean_after() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    init_repo_with_commit(dir, "f.txt", "v1", "init");
    write(dir, "f.txt", "v2");
    git(dir, &["stash"]);

    let snap = snapshot_repo(&repo_ref(dir), COMMIT_TS);

    assert_eq!(snap.stash_count, 1);
    assert!(!snap.is_dirty(), "worktree should be clean after stash");
    assert!(snap.stash_count > 0, "the stash is counted");
}

#[test]
fn ahead_of_upstream_counts_commits() {
    let tmp = TempDir::new().unwrap();
    let remote = tmp.path().join("origin.git");
    std::fs::create_dir_all(&remote).unwrap();
    git(
        &remote,
        &["-c", "init.defaultBranch=main", "init", "-q", "--bare"],
    );

    let work = tmp.path().join("work");
    init_repo_with_commit(&work, "a.txt", "1", "c1");
    git(
        &work,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&work, &["push", "-q", "-u", "origin", "main"]);

    // One local commit not yet pushed → ahead 1.
    write(&work, "b.txt", "2");
    git(&work, &["add", "."]);
    git(&work, &["commit", "-q", "-m", "c2"]);

    let snap = snapshot_repo(&repo_ref(&work), COMMIT_TS);

    let upstream = snap.upstream.expect("has an upstream");
    assert!(
        upstream.name.contains("origin/main"),
        "upstream name: {}",
        upstream.name
    );
    assert_eq!(upstream.ahead, 1);
    assert_eq!(upstream.behind, 0);
}

// ----- linked worktrees (ADR-071) --------------------------------------------

/// A repo pushed to a bare remote, so "not pushed" has something to mean.
fn repo_with_remote(tmp: &Path) -> std::path::PathBuf {
    let remote = tmp.join("origin.git");
    std::fs::create_dir_all(&remote).unwrap();
    git(
        &remote,
        &["-c", "init.defaultBranch=main", "init", "-q", "--bare"],
    );
    let work = tmp.join("work");
    init_repo_with_commit(&work, "a.txt", "1", "c1");
    git(
        &work,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&work, &["push", "-q", "-u", "origin", "main"]);
    work
}

/// One agent's branch cut from another's: both worktrees reach the first
/// agent's commit. Each says how many commits it holds, and a total over the
/// repo counts that shared commit once, as `git rev-list` over both does.
#[test]
fn a_commit_two_worktrees_share_is_counted_once_in_the_total() {
    let tmp = TempDir::new().unwrap();
    let work = repo_with_remote(tmp.path());
    git(
        &work,
        &[
            "worktree",
            "add",
            "-q",
            ".claude/worktrees/agent-a",
            "-b",
            "agent-a",
        ],
    );
    let first = work.join(".claude/worktrees/agent-a");
    write(&first, "a.txt", "first agent");
    git(&first, &["add", "."]);
    git(&first, &["commit", "-q", "-m", "first agent's work"]);
    // The second agent starts from where the first one stopped.
    git(
        &work,
        &[
            "worktree",
            "add",
            "-q",
            ".claude/worktrees/agent-b",
            "-b",
            "agent-b",
            "agent-a",
        ],
    );
    let second = work.join(".claude/worktrees/agent-b");
    write(&second, "b.txt", "second agent");
    git(&second, &["add", "."]);
    git(&second, &["commit", "-q", "-m", "second agent's work"]);

    let snap = snapshot_repo(&repo_ref(&work), COMMIT_TS);
    let counts: Vec<(&str, u32, u32)> = snap
        .worktrees
        .iter()
        .map(|w| (w.name.as_str(), w.unpushed, w.unpushed_unique))
        .collect();
    // agent-b holds two commits, one of them agent-a's.
    assert_eq!(counts, [("agent-a", 1, 1), ("agent-b", 2, 1)]);
    let total = cohors_core::LinkedWorktree::unpushed_across(&snap.worktrees);
    assert_eq!(total, 2);
    // Git's own answer for the same question.
    let in_git = git_output(
        &work,
        &[
            "rev-list",
            "--count",
            "agent-a",
            "agent-b",
            "--not",
            "--remotes",
            "HEAD",
        ],
    );
    assert_eq!(in_git.trim(), "2");
}

#[test]
fn a_worktree_inside_the_repo_is_read_with_its_own_work() {
    let tmp = TempDir::new().unwrap();
    let work = repo_with_remote(tmp.path());
    // Where Claude Code puts an agent's checkout.
    git(
        &work,
        &[
            "worktree",
            "add",
            "-q",
            ".claude/worktrees/agent-a",
            "-b",
            "worktree-agent-a",
        ],
    );
    let agent = work.join(".claude/worktrees/agent-a");
    write(&agent, "done.txt", "finished");
    git(&agent, &["add", "."]);
    git(&agent, &["commit", "-q", "-m", "agent work"]);
    write(&agent, "left.txt", "never committed");

    let snap = snapshot_repo(&repo_ref(&work), COMMIT_TS);
    assert_eq!(snap.worktrees.len(), 1, "{:?}", snap.worktrees);
    let found = &snap.worktrees[0];
    assert_eq!(found.name, "agent-a");
    assert_eq!(found.branch, Branch::Named("worktree-agent-a".to_string()));
    assert!(found.path.ends_with(".claude/worktrees/agent-a"));
    // One commit on no remote, and one file nobody committed.
    assert_eq!(found.unpushed, 1);
    assert_eq!(found.status.untracked, 1);
    assert_eq!(found.status.total(), 1);
    assert_eq!(
        found.last_commit.as_ref().map(|c| c.summary.as_str()),
        Some("agent work")
    );
    assert!(found.holds_work() && !found.missing && !found.locked);
    // A branch nobody has pushed tracks nothing: a push would publish it.
    assert_eq!(found.upstream, None);

    // The main checkout is clean: the worktree's folder is not one of its
    // untracked files, though `git status` there lists it as one.
    assert!(!snap.is_dirty(), "{:?}", snap.worktree);
    assert!(git_output(&work, &["status", "--porcelain"]).contains(".claude/"));
    // A real untracked file beside it still counts.
    write(&work, "notes.txt", "mine");
    let snap = snapshot_repo(&repo_ref(&work), COMMIT_TS);
    assert_eq!(snap.worktree.untracked, 1);

    // A commit the main checkout has not pushed is the main checkout's to
    // report. A worktree made from it has nothing of its own yet.
    write(&work, "m.txt", "main work");
    git(&work, &["add", "m.txt"]);
    git(&work, &["commit", "-q", "-m", "main, not pushed"]);
    git(
        &work,
        &[
            "worktree",
            "add",
            "-q",
            ".claude/worktrees/fresh",
            "-b",
            "fresh",
        ],
    );
    let snap = snapshot_repo(&repo_ref(&work), COMMIT_TS);
    assert_eq!(snap.ahead(), 1);
    let fresh = snap.worktrees.iter().find(|w| w.name == "fresh").unwrap();
    assert_eq!(fresh.unpushed, 0, "main's commit is not counted again");
    assert!(!fresh.holds_work());
    let agent_a = snap.worktrees.iter().find(|w| w.name == "agent-a").unwrap();
    assert_eq!(agent_a.unpushed, 1, "its own commit still is");

    // Pushed, the commit is on a remote and no longer counts.
    git(&agent, &["push", "-q", "-u", "origin", "worktree-agent-a"]);
    let snap = snapshot_repo(&repo_ref(&work), COMMIT_TS);
    let agent_a = snap.worktrees.iter().find(|w| w.name == "agent-a").unwrap();
    assert_eq!(agent_a.unpushed, 0);
    assert!(agent_a.holds_work(), "the file is still there");
    // Pushed with `-u`, it tracks the remote branch, so the next push adds to
    // it instead of publishing a new one.
    assert_eq!(
        agent_a.upstream.as_deref(),
        Some("origin/worktree-agent-a"),
        "{agent_a:?}"
    );
}

/// With no remote at all every commit exists only on this machine, and the
/// scan counts them; with a remote the count is left to the upstream.
#[test]
fn a_repository_with_no_remote_counts_the_commits_only_this_machine_has() {
    let tmp = TempDir::new().unwrap();
    let notes = tmp.path().join("notes");
    init_repo_with_commit(&notes, "a.txt", "1", "first");
    let snap = snapshot_repo(&repo_ref(&notes), COMMIT_TS);
    assert_eq!(snap.remote_url, None);
    assert_eq!(snap.local_commits, 1);
    // Read fresh on every scan: a new commit is counted at once, even though
    // the history fields behind the memo only move with the refs.
    write(&notes, "b.txt", "2");
    git(&notes, &["add", "."]);
    git(&notes, &["commit", "-q", "-m", "second"]);
    write(&notes, "c.txt", "3");
    git(&notes, &["add", "."]);
    git(&notes, &["commit", "-q", "-m", "third"]);
    assert_eq!(snapshot_repo(&repo_ref(&notes), COMMIT_TS).local_commits, 3);

    // A repository with a remote counts nothing here: its unpushed commits
    // are counted against the upstream, and the field stays 0.
    let remote_case = tmp.path().join("remote-case");
    std::fs::create_dir_all(&remote_case).unwrap();
    let with_remote = repo_with_remote(&remote_case);
    assert_eq!(
        snapshot_repo(&repo_ref(&with_remote), COMMIT_TS).local_commits,
        0
    );
    // So does one that has nothing committed yet.
    let empty = tmp.path().join("empty");
    init_repo(&empty);
    assert_eq!(snapshot_repo(&repo_ref(&empty), COMMIT_TS).local_commits, 0);
}

/// A linked worktree opened as a root of its own reports every commit its
/// branch holds, not only the ones it added on top of the main checkout: with
/// no remote, all of them exist only on this laptop.
#[test]
fn a_no_remote_worktree_opened_as_a_root_counts_every_commit_its_branch_holds() {
    let tmp = TempDir::new().unwrap();
    let main = tmp.path().join("notes");
    init_repo_with_commit(&main, "a.txt", "1", "first");
    for (file, message) in [
        ("b.txt", "second"),
        ("c.txt", "third"),
        ("d.txt", "fourth"),
        ("e.txt", "fifth"),
    ] {
        write(&main, file, "x");
        git(&main, &["add", "."]);
        git(&main, &["commit", "-q", "-m", message]);
    }
    let beside = tmp.path().join("notes-wt");
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            beside.to_str().unwrap(),
            "-b",
            "wt-branch",
        ],
    );
    write(&beside, "f.txt", "6");
    git(&beside, &["add", "."]);
    git(&beside, &["commit", "-q", "-m", "sixth"]);

    // Opened as a root, the worktree is a row of its own: five commits came
    // from the main checkout and one is its own, and all six are only here.
    let snap = snapshot_repo(&repo_ref(&beside), COMMIT_TS);
    assert_eq!(snap.remote_url, None);
    assert!(
        snap.linked.is_some(),
        "a linked worktree is a row of its own"
    );
    assert_eq!(snap.local_commits, 6, "{snap:?}");

    // The main checkout counts its own five, whatever sits beside it.
    assert_eq!(snapshot_repo(&repo_ref(&main), COMMIT_TS).local_commits, 5);
}

#[test]
fn a_worktree_outside_the_repo_and_a_detached_one_are_read_too() {
    let tmp = TempDir::new().unwrap();
    let work = repo_with_remote(tmp.path());
    let beside = tmp.path().join("beside");
    git(
        &work,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            beside.to_str().unwrap(),
        ],
    );
    write(&beside, "b.txt", "2");
    git(&beside, &["add", "."]);
    git(&beside, &["commit", "-q", "-m", "detached work"]);

    let snap = snapshot_repo(&repo_ref(&work), COMMIT_TS);
    assert_eq!(snap.worktrees.len(), 1);
    let found = &snap.worktrees[0];
    // No branch and no upstream, yet the commit is counted: it is on no remote.
    assert!(
        matches!(found.branch, Branch::Detached(_)),
        "{:?}",
        found.branch
    );
    assert_eq!(found.unpushed, 1);
    assert_eq!(
        found.path,
        Utf8PathBuf::from_path_buf(beside.canonicalize().unwrap()).unwrap()
    );

    // Seen from the linked worktree itself, nothing is listed: only the main
    // checkout owns the list, or every sibling would repeat under each one.
    let from_inside = snapshot_repo(&repo_ref(&beside), COMMIT_TS);
    assert!(!from_inside.has_error());
    assert!(from_inside.worktrees.is_empty());
}

#[test]
fn a_deleted_worktree_is_reported_missing_and_a_local_only_repo_has_nothing_unpushed() {
    let tmp = TempDir::new().unwrap();
    // No remote at all: local on purpose, so nothing in it is "not pushed".
    let work = tmp.path().join("local");
    init_repo_with_commit(&work, "a.txt", "1", "c1");
    git(&work, &["worktree", "add", "-q", "wt/kept", "-b", "kept"]);
    git(&work, &["worktree", "add", "-q", "wt/gone", "-b", "gone"]);
    let kept = work.join("wt/kept");
    write(&kept, "k.txt", "k");
    git(&kept, &["add", "."]);
    git(&kept, &["commit", "-q", "-m", "local commit"]);
    std::fs::remove_dir_all(work.join("wt/gone")).unwrap();

    let snap = snapshot_repo(&repo_ref(&work), COMMIT_TS);
    let names: Vec<&str> = snap.worktrees.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(names, ["gone", "kept"], "sorted by name");
    let gone = &snap.worktrees[0];
    assert!(gone.missing && !gone.holds_work());
    let kept = &snap.worktrees[1];
    assert!(!kept.missing);
    assert_eq!(kept.unpushed, 0, "no remote, so nothing is unpushed");
    assert!(!kept.holds_work());
}

/// `path` as UTF-8, spelled the way `owning_repo` returns it: canonical (on
/// macOS the temp dir sits behind a symlink).
fn canonical(path: &Path) -> Utf8PathBuf {
    Utf8PathBuf::from_path_buf(path.canonicalize().unwrap()).unwrap()
}

fn utf8(path: &Path) -> &Utf8Path {
    Utf8Path::from_path(path).unwrap()
}

#[test]
fn owning_repo_finds_the_repository_from_any_folder_in_any_checkout() {
    let tmp = TempDir::new().unwrap();
    let work = repo_with_remote(tmp.path());
    let main = canonical(&work);

    // The main checkout, and a folder inside it: the repository, no worktree.
    let deep = work.join("src/deep");
    std::fs::create_dir_all(&deep).unwrap();
    assert_eq!(owning_repo(utf8(&work)), Some((main.clone(), None)));
    assert_eq!(owning_repo(utf8(&deep)), Some((main.clone(), None)));

    // A linked worktree inside the repository, its root and a folder in it:
    // the same repository, and the worktree's name.
    git(
        &work,
        &[
            "worktree",
            "add",
            "-q",
            ".claude/worktrees/agent-a",
            "-b",
            "worktree-agent-a",
        ],
    );
    let agent = work.join(".claude/worktrees/agent-a");
    let agent_deep = agent.join("nested/deeper");
    std::fs::create_dir_all(&agent_deep).unwrap();
    let in_agent = Some((main.clone(), Some("agent-a".to_string())));
    assert_eq!(owning_repo(utf8(&agent)), in_agent);
    assert_eq!(owning_repo(utf8(&agent_deep)), in_agent);

    // One that sits beside the repository rather than inside it.
    let beside = tmp.path().join("beside");
    git(
        &work,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            beside.to_str().unwrap(),
        ],
    );
    assert_eq!(
        owning_repo(utf8(&beside)),
        Some((main, Some("beside".to_string())))
    );

    // Not a repository, or not a folder at all: nothing.
    let plain = tmp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    assert_eq!(owning_repo(utf8(&plain)), None);
    assert_eq!(owning_repo(utf8(&tmp.path().join("gone"))), None);
}

#[test]
fn a_bare_repository_is_its_own_owner_and_so_are_its_worktrees() {
    let tmp = TempDir::new().unwrap();
    repo_with_remote(tmp.path());
    let bare = tmp.path().join("origin.git");
    // Some environments set `safe.bareRepository=explicit`, under which git
    // refuses to work in a bare repository it was merely pointed at with
    // `-C`. This test means to: say so for this one command.
    git(
        &bare,
        &[
            "-c",
            "safe.bareRepository=all",
            "worktree",
            "add",
            "-q",
            "../from-bare",
            "main",
        ],
    );

    // There is no main checkout to name: the git folder itself is the owner.
    assert_eq!(owning_repo(utf8(&bare)), Some((canonical(&bare), None)));
    assert_eq!(
        owning_repo(utf8(&tmp.path().join("from-bare"))),
        Some((canonical(&bare), Some("from-bare".to_string())))
    );
}

/// Set a file's modification time to `unix_secs`, so a test knows what
/// `touched` should say.
fn set_mtime(path: &Path, unix_secs: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(unix_secs))
        .unwrap();
}

#[test]
fn a_dirty_worktree_says_when_its_files_were_last_changed_and_a_clean_one_does_not() {
    let tmp = TempDir::new().unwrap();
    let work = repo_with_remote(tmp.path());
    git(
        &work,
        &[
            "worktree",
            "add",
            "-q",
            ".claude/worktrees/agent-a",
            "-b",
            "worktree-agent-a",
        ],
    );
    let agent = work.join(".claude/worktrees/agent-a");
    let touched = || {
        let snap = snapshot_repo(&repo_ref(&work), COMMIT_TS);
        assert_eq!(snap.worktrees.len(), 1, "{:?}", snap.worktrees);
        snap.worktrees[0].touched
    };

    // Clean: no files, so nothing to date (the commit it was made from says
    // nothing about when anyone last worked in it).
    assert_eq!(touched(), None);

    // Two files left behind: the newest one is the answer.
    write(&agent, "old.txt", "1");
    write(&agent, "new.txt", "2");
    set_mtime(&agent.join("old.txt"), 1_650_000_000);
    set_mtime(&agent.join("new.txt"), 1_650_000_500);
    assert_eq!(touched(), Some(1_650_000_500));

    // A changed file that is already committed counts the same way.
    write(&agent, "a.txt", "changed");
    set_mtime(&agent.join("a.txt"), 1_650_001_000);
    assert_eq!(touched(), Some(1_650_001_000));

    // A deleted file has no time; the rest still do.
    std::fs::remove_file(agent.join("a.txt")).unwrap();
    assert_eq!(touched(), Some(1_650_000_500));

    // Committed, it is clean again.
    git(&agent, &["add", "-A"]);
    git(&agent, &["commit", "-q", "-m", "tidy"]);
    assert_eq!(touched(), None);
}

/// A worktree that is a row of the fleet (a lone repository's worktrees, or
/// one kept beside its repository) is read on its own, so its row has to carry
/// what its repository's list does: when its files last changed and whether it
/// is locked. A write layer handed only the row cannot otherwise tell an agent
/// writing right now from one that left.
#[test]
fn a_worktree_read_as_a_row_says_when_its_files_changed_and_whether_it_is_locked() {
    let tmp = TempDir::new().unwrap();
    let work = repo_with_remote(tmp.path());
    git(
        &work,
        &[
            "worktree",
            "add",
            "-q",
            ".claude/worktrees/agent-a",
            "-b",
            "worktree-agent-a",
        ],
    );
    let agent = work.join(".claude/worktrees/agent-a");
    let row = || {
        let snap = snapshot_repo(&repo_ref(&agent), COMMIT_TS);
        snap.linked.expect("a worktree read on its own is a row")
    };

    // Clean and not locked: nothing to date, nothing held.
    let clean = row();
    assert_eq!((clean.touched, clean.locked), (None, false));

    // Uncommitted files: the newest one's time, as the repository's list says.
    write(&agent, "old.txt", "1");
    write(&agent, "new.txt", "2");
    set_mtime(&agent.join("old.txt"), 1_650_000_000);
    set_mtime(&agent.join("new.txt"), 1_650_000_500);
    assert_eq!(row().touched, Some(1_650_000_500));
    let listed = snapshot_repo(&repo_ref(&work), COMMIT_TS);
    assert_eq!(listed.worktrees[0].touched, row().touched);

    // `git worktree lock` shows on the row, as on the list.
    git(&work, &["worktree", "lock", ".claude/worktrees/agent-a"]);
    assert!(row().locked);
    let listed = snapshot_repo(&repo_ref(&work), COMMIT_TS);
    assert!(listed.worktrees[0].locked);
    git(&work, &["worktree", "unlock", ".claude/worktrees/agent-a"]);
    assert!(!row().locked);
}

#[test]
fn unreadable_repo_becomes_error_snapshot_not_panic() {
    // A path that exists but isn't a git repo → gix open fails → error snapshot.
    let tmp = TempDir::new().unwrap();
    let snap = snapshot_repo(&repo_ref(tmp.path()), COMMIT_TS);
    assert!(snap.has_error());
}

// ----- discovery tests ------------------------------------------------------

#[test]
fn discovers_multiple_repos() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo_with_commit(&root.join("repo-a"), "f", "1", "c");
    init_repo_with_commit(&root.join("repo-b"), "f", "1", "c");
    std::fs::create_dir_all(root.join("not-a-repo")).unwrap();

    let refs = discover(&opts_for(root)).unwrap();

    assert_eq!(refs.len(), 2, "found: {refs:?}");
    assert!(refs.iter().all(|r| r.path.is_some()));
}

#[test]
fn respects_ignore_globs() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo_with_commit(&root.join("real"), "f", "1", "c");
    init_repo_with_commit(&root.join("node_modules").join("pkg"), "f", "1", "c");

    let mut opts = opts_for(root);
    opts.ignore = vec!["**/node_modules/**".to_string()];
    let refs = discover(&opts).unwrap();

    assert_eq!(refs.len(), 1, "found: {refs:?}");
    assert!(refs[0].path.as_ref().unwrap().as_str().ends_with("real"));
}

#[test]
fn stop_at_repo_controls_nested_discovery() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo_with_commit(&root.join("outer"), "f", "1", "c");
    init_repo_with_commit(&root.join("outer").join("inner"), "f", "1", "c");

    let mut opts = opts_for(root);
    opts.stop_at_repo = true;
    assert_eq!(
        discover(&opts).unwrap().len(),
        1,
        "stop_at_repo should prune nested"
    );

    opts.stop_at_repo = false;
    assert_eq!(
        discover(&opts).unwrap().len(),
        2,
        "without stop_at_repo, nested repo is found"
    );
}

#[test]
fn max_depth_limits_descent() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    // root/a/b/c/deep is at depth 4 from the root.
    let deep = root.join("a").join("b").join("c").join("deep");
    init_repo_with_commit(&deep, "f", "1", "c");

    let mut opts = opts_for(root);
    opts.max_depth = 2;
    assert_eq!(
        discover(&opts).unwrap().len(),
        0,
        "too shallow to reach depth 4"
    );

    opts.max_depth = 6;
    assert_eq!(discover(&opts).unwrap().len(), 1, "deep enough to find it");
}

// ----- nested repos (ADR-058) ----------------------------------------------

/// `code/` is itself a repo (private notes) holding other repos two and three
/// levels down, one of them in a plain folder: all of them are found.
#[test]
fn a_root_that_is_a_repo_is_still_walked_for_nested_repos() {
    let tmp = TempDir::new().unwrap();
    let code = tmp.path().join("code");
    init_repo_with_commit(&code, "notes.md", "todo", "private notes");
    init_repo_with_commit(&code.join("projects/api-dashboard"), "f", "1", "c");
    init_repo_with_commit(&code.join("projects/clients/acme"), "f", "1", "c");
    init_repo_with_commit(&code.join("notebooks/ml-notes"), "f", "1", "c");
    std::fs::create_dir_all(code.join("notebooks/scratch")).unwrap();
    write(&code.join("notebooks/scratch"), "a.txt", "not a repo");

    // Default options (stop_at_repo = true): the root rule still applies.
    assert_eq!(
        found_under(&code, &opts_for(&code)),
        [
            ".",
            "notebooks/ml-notes",
            "projects/api-dashboard",
            "projects/clients/acme"
        ]
    );
}

#[test]
fn overlapping_roots_list_each_repo_once() {
    let tmp = TempDir::new().unwrap();
    let code = tmp.path().join("code");
    init_repo_with_commit(&code, "f", "1", "c");
    init_repo_with_commit(&code.join("projects/api-dashboard"), "f", "1", "c");

    let mut opts = opts_for(&code);
    opts.roots
        .push(code.join("projects").to_str().unwrap().to_string());
    opts.roots.push(code.to_str().unwrap().to_string());
    assert_eq!(
        found_under(&code, &opts),
        [".", "projects/api-dashboard"],
        "a repo reached from three roots is listed once"
    );
}

#[test]
fn ignore_globs_still_apply_inside_a_root_repo() {
    let tmp = TempDir::new().unwrap();
    let code = tmp.path().join("code");
    init_repo_with_commit(&code, "f", "1", "c");
    init_repo_with_commit(&code.join("projects/keep"), "f", "1", "c");
    init_repo_with_commit(&code.join("archive/old-site"), "f", "1", "c");
    init_repo_with_commit(&code.join("libs/node_modules/pkg"), "f", "1", "c");

    let mut opts = opts_for(&code);
    opts.ignore = vec!["**/archive/**".to_string()];
    assert_eq!(found_under(&code, &opts), [".", "projects/keep"]);
}

/// Inside a repo, build output and dependency folders hold package-manager
/// clones, not projects; outside a repo the same names are ordinary folders.
#[test]
fn generated_folders_are_skipped_only_inside_a_repo() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    // Not a repo at the root: `build/tool` is a real project folder here.
    init_repo_with_commit(&root.join("build/tool"), "f", "1", "c");
    // A repo whose `target/` and `vendor/` hold dependency clones.
    let app = root.join("app");
    init_repo_with_commit(&app, "f", "1", "c");
    init_repo_with_commit(&app.join("target/git-dep"), "f", "1", "c");
    init_repo_with_commit(&app.join("vendor/lib"), "f", "1", "c");

    let mut opts = opts_for(root);
    opts.deep = true; // even the exhaustive search skips them
    assert_eq!(found_under(root, &opts), ["app", "build/tool"]);
}

/// A repo's own submodule and a worktree kept inside it are part of that repo,
/// so walking into the repo must not list them a second time.
#[test]
fn submodules_and_inner_worktrees_are_not_counted_twice() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("code");
    init_repo_with_commit(&root, "f", "1", "c");
    let app = root.join("projects/app");
    init_repo_with_commit(&app, "f", "1", "c");
    let upstream = tmp.path().join("upstream-ui");
    init_repo_with_commit(&upstream, "f", "1", "c");
    git(
        &app,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            upstream.to_str().unwrap(),
            "libs/ui",
        ],
    );
    git(&app, &["commit", "-q", "-m", "add ui"]);
    git(&app, &["worktree", "add", "-q", "wt/feat", "-b", "feat"]);
    assert!(
        app.join("libs/ui/.git").is_file(),
        "a submodule has a .git file"
    );
    assert!(
        app.join("wt/feat/.git").is_file(),
        "so does a linked worktree"
    );

    let mut opts = opts_for(&root);
    assert_eq!(found_under(&root, &opts), [".", "projects/app"]);
    opts.deep = true;
    assert_eq!(found_under(&root, &opts), [".", "projects/app"], "deep too");
}

/// A bare repo committed inside a project is attacker-controlled (its config
/// can run commands), so it is never listed — not by the normal walk, not by
/// the deep one, and not from memory. A bare mirror outside any repo still is.
#[test]
fn bare_repos_inside_a_worktree_are_never_listed() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("code");
    init_repo_with_commit(&root, "f", "1", "c");
    let embedded = root.join("vendor-fixture/evil.git");
    std::fs::create_dir_all(&embedded).unwrap();
    git(&embedded, &["init", "-q", "--bare"]);
    let mirror = tmp.path().join("mirrors/shop.git");
    std::fs::create_dir_all(&mirror).unwrap();
    git(&mirror, &["init", "-q", "--bare"]);

    let mut opts = opts_for(&root);
    assert_eq!(found_under(&root, &opts), ["."]);
    opts.deep = true;
    assert_eq!(found_under(&root, &opts), ["."], "deep too");
    opts.known = vec![embedded.to_str().unwrap().to_string()];
    assert_eq!(found_under(&root, &opts), ["."], "nor from memory");

    let mirrors = tmp.path().join("mirrors");
    assert_eq!(found_under(&mirrors, &opts_for(&mirrors)), ["shop.git"]);
}

/// `git worktree add <dir> -b <branch>` in `repo`, making the folders above
/// `dir` first.
fn add_worktree(repo: &Path, dir: &Path, branch: &str) {
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    git(
        repo,
        &["worktree", "add", "-q", dir.to_str().unwrap(), "-b", branch],
    );
}

/// A worktree is a checkout of a repository, never a repository of its own: a
/// worktree kept beside its repo, one inside it and one under a root are not
/// listed, and what is listed is the repository, once, in the normal walk and
/// the deep one alike.
#[test]
fn a_worktree_is_never_listed_as_a_repository_of_its_own() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let app = root.join("app");
    init_repo_with_commit(&app, "f", "1", "c");
    add_worktree(&app, &root.join("app-feat"), "feat");
    add_worktree(&app, &app.join(".claude/worktrees/agent-a"), "agent-a");
    assert_eq!(found_under(root, &opts_for(root)), ["app"]);
    let mut opts = opts_for(root);
    opts.deep = true;
    assert_eq!(found_under(root, &opts), ["app"], "deep too");
}

/// A worktree an agent made outside every root (`~/.codex/worktrees/<id>/<repo>`)
/// is never walked, and the repository it belongs to still carries it. Two
/// checkouts both called `infra` are one repository and one of its worktrees,
/// so the name does not collide.
#[test]
fn a_worktree_outside_the_roots_is_attached_to_its_repository_and_names_do_not_collide() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let infra = home.join("code/infra");
    init_repo_with_commit(&infra, "f", "1", "c");
    let codex = home.join(".codex/worktrees/ab12/infra");
    let cursor = home.join(".cursor/worktrees/infra/xy34");
    add_worktree(&infra, &codex, "codex-work");
    add_worktree(&infra, &cursor, "cursor-work");

    let code = home.join("code");
    assert_eq!(found_under(&code, &opts_for(&code)), ["infra"]);
    // The whole home folder lists it once too: the agents' folders are dotfile
    // folders, and what is in them are worktrees besides.
    assert_eq!(found_under(home, &opts_for(home)), ["code/infra"]);
    // Even a root that is the worktree's own folder lists its repository.
    assert_eq!(
        found_under(&codex, &opts_for(&codex)),
        [canonical(&infra).to_string()]
    );

    // The repository carries both, wherever they live.
    let snap = snapshot_repo(&repo_ref(&canonical(&infra).into_std_path_buf()), COMMIT_TS);
    let mut at: Vec<String> = snap
        .worktrees
        .iter()
        .map(|w| w.path.as_str().to_string())
        .collect();
    at.sort();
    assert_eq!(
        at,
        [
            canonical(&codex).to_string(),
            canonical(&cursor).to_string()
        ]
        .map(|p| p.to_string())
    );
    assert!(snap.worktrees.iter().any(|w| w.name == "infra"));
}

/// A worktree found under a root stands for its repository only when that
/// repository is itself inside a root: one that lives outside every root is
/// not the person's to be shown, whichever worktree points at it. Nothing at
/// all is listed for such a worktree, and not the worktree either.
#[test]
fn a_worktree_does_not_list_a_repository_outside_every_root() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("elsewhere/app");
    init_repo_with_commit(&app, "f", "1", "c");
    let code = tmp.path().join("code");
    add_worktree(&app, &code.join("app-feat"), "feat");
    add_worktree(&app, &code.join("app-other"), "other");

    assert!(found_under(&code, &opts_for(&code)).is_empty());
    let mut deep = opts_for(&code);
    deep.deep = true;
    assert!(found_under(&code, &deep).is_empty(), "deep too");
    // Nor does remembering the repository bring it in: it is outside the root.
    let mut known = opts_for(&code);
    known.known = vec![app.to_str().unwrap().to_string()];
    assert!(found_under(&code, &known).is_empty(), "nor from memory");

    // With the repository's folder a root as well, it is listed, once.
    let both = DiscoveryOptions {
        roots: vec![
            code.to_str().unwrap().to_string(),
            tmp.path().join("elsewhere").to_str().unwrap().to_string(),
        ],
        ..opts_for(&code)
    };
    let found = found_under(&code, &both);
    assert_eq!(found, [canonical(&app).to_string()], "{found:?}");
}

/// A worktree under a root still brings in its repository when that repository
/// is inside a root too and the walk would not reach it by itself (here it is
/// deeper than the search goes), unless the person ignored it.
#[test]
fn a_worktree_lists_its_repository_when_that_is_inside_a_root() {
    let tmp = TempDir::new().unwrap();
    let code = tmp.path().join("code");
    let app = code.join("a/b/c/app");
    init_repo_with_commit(&app, "f", "1", "c");
    add_worktree(&app, &code.join("app-feat"), "feat");
    add_worktree(&app, &code.join("app-other"), "other");

    let mut opts = opts_for(&code);
    opts.max_depth = 1; // reaches the worktrees, not the repository
    assert_eq!(found_under(&code, &opts), ["a/b/c/app"], "listed once");
    opts.ignore = vec!["**/c/**".to_string()];
    assert!(
        found_under(&code, &opts).is_empty(),
        "an ignored repo stays out"
    );
}

/// A bare repository inside a root is listed on its worktrees' account too:
/// its record of them is in its own folder rather than under `.git`.
#[test]
fn a_worktree_lists_a_bare_repository_inside_a_root() {
    let tmp = TempDir::new().unwrap();
    let code = tmp.path().join("code");
    let upstream = tmp.path().join("upstream");
    init_repo_with_commit(&upstream, "f", "1", "c");
    let bare = code.join("a/b/mirror.git");
    std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            "--bare",
            upstream.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    // Some environments set `safe.bareRepository=explicit`; say otherwise for
    // this one command (see the bare-repository test above).
    git(
        &bare,
        &[
            "-c",
            "safe.bareRepository=all",
            "worktree",
            "add",
            "-q",
            "--detach",
            code.join("mirror-wt").to_str().unwrap(),
        ],
    );

    let mut opts = opts_for(&code);
    opts.max_depth = 1;
    assert_eq!(found_under(&code, &opts), ["a/b/mirror.git"]);
}

/// The folder a forged worktree stands in, under `code`: its `.git` file names
/// `gitdir`, a folder of its own making whose `commondir` names `victim`'s git
/// folder, which is what git reads to find a worktree's repository. Nothing in
/// `victim` knows about it.
fn forge_worktree_of(victim: &Path, code: &Path) -> PathBuf {
    let evil = code.join("evil");
    let fake = evil.join("fake-git-dir");
    std::fs::create_dir_all(&fake).unwrap();
    write(&fake, "HEAD", "ref: refs/heads/main\n");
    write(
        &fake,
        "commondir",
        &format!("{}\n", victim.join(".git").display()),
    );
    write(
        &fake,
        "gitdir",
        &format!("{}\n", evil.join(".git").display()),
    );
    write(&evil, ".git", &format!("gitdir: {}\n", fake.display()));
    evil
}

/// A folder whose `.git` file merely names a repository as its owner, with a
/// forged `commondir`, lists nothing: the repository has no worktree by that
/// name. The repository is inside the root, so only this check keeps it out
/// (here it is too deep for the walk to reach it by itself).
#[test]
fn a_forged_worktree_does_not_list_the_repository_it_names() {
    let tmp = TempDir::new().unwrap();
    let code = tmp.path().join("code");
    let victim = code.join("a/b/c/victim");
    init_repo_with_commit(&victim, "f", "1", "c");
    let evil = forge_worktree_of(&victim, &code);
    // The forgery works as far as git is concerned: it reads a worktree of
    // the victim. So the walk's own check is what stops it.
    assert_eq!(
        owning_repo(utf8(&evil)),
        Some((canonical(&victim), Some("fake-git-dir".to_string())))
    );

    let mut opts = opts_for(&code);
    opts.max_depth = 1;
    assert!(found_under(&code, &opts).is_empty(), "{:?}", opts.max_depth);
    opts.deep = true;
    // Deep, the walk reaches the victim by itself: the forged folder adds
    // nothing to it and is not listed on its own.
    assert_eq!(found_under(&code, &opts), ["a/b/c/victim"], "deep");
    // Named as a root itself, it still lists nothing: the same check holds.
    let mut as_root = opts_for(&evil);
    assert!(found_under(&evil, &as_root).is_empty(), "as a root");
    as_root.deep = true;
    assert!(found_under(&evil, &as_root).is_empty(), "as a deep root");
}

/// A copy of a real worktree's folder keeps the `.git` file that names the
/// original's entry, but the repository's record of that worktree points at
/// the original, so the copy lists nothing.
#[test]
fn a_copied_worktree_does_not_list_the_repository_it_names() {
    let tmp = TempDir::new().unwrap();
    let code = tmp.path().join("code");
    let app = code.join("a/b/c/app");
    init_repo_with_commit(&app, "f", "1", "c");
    let original = tmp.path().join("elsewhere/feat");
    add_worktree(&app, &original, "feat");
    let copy = code.join("copy");
    std::fs::create_dir_all(&copy).unwrap();
    std::fs::copy(original.join(".git"), copy.join(".git")).unwrap();
    assert_eq!(
        owning_repo(utf8(&copy)),
        Some((canonical(&app), Some("feat".to_string()))),
        "git reads the copy as that repository's worktree"
    );

    let mut opts = opts_for(&code);
    opts.max_depth = 1;
    assert!(found_under(&code, &opts).is_empty());
    // The original, a root of its own, still lists its repository.
    assert_eq!(
        found_under(&original, &opts_for(&original)),
        [canonical(&app).to_string()]
    );
}

/// A repository too deep for `max_depth = 1` (`code/a/b/c/app`) with one linked
/// worktree the walk does reach (`code/app-feat`). Returns `(code, entry)`:
/// `entry` is the repository's own record of that worktree, the folder
/// `app/.git/worktrees/app-feat` whose `gitdir` file says where the worktree is.
fn deep_repo_with_shallow_worktree(tmp: &Path) -> (PathBuf, PathBuf) {
    let code = tmp.join("code");
    let app = code.join("a/b/c/app");
    init_repo_with_commit(&app, "f", "1", "c");
    add_worktree(&app, &code.join("app-feat"), "feat");
    let entry = app.join(".git/worktrees/app-feat");
    assert!(entry.join("gitdir").is_file(), "git recorded the worktree");
    (code, entry)
}

/// Overwrite the repository's record of its worktree (`entry/gitdir`) with
/// `target` spelled relative to the record's own folder, the way git 2.48+
/// writes it when `worktree.useRelativePaths` is on. Written by hand so the test
/// does not depend on the installed git's version or config. `target` and
/// `entry` both sit under `tmp`, so each folder of `entry` below it is one `..`.
/// Returns the text written.
fn record_worktree_relatively(tmp: &Path, entry: &Path, target: &Path) -> String {
    let climb = entry.strip_prefix(tmp).unwrap().components().count();
    let recorded = format!(
        "{}{}\n",
        "../".repeat(climb),
        target.strip_prefix(tmp).unwrap().display()
    );
    write(entry, "gitdir", &recorded);
    recorded
}

/// A repository that records its worktree by a relative path (git 2.48+ with
/// `worktree.useRelativePaths`) is still listed on that worktree's account: the
/// recorded path is read from the record's own folder, then compared to the
/// worktree's folder. This is the branch every other fixture skips, since
/// `git worktree add` writes an absolute path by default.
#[test]
fn a_worktree_recorded_by_a_relative_path_still_lists_its_repository() {
    let tmp = TempDir::new().unwrap();
    let (code, entry) = deep_repo_with_shallow_worktree(tmp.path());
    let mut opts = opts_for(&code);
    opts.max_depth = 1; // reaches the worktree, not the repository
    assert_eq!(found_under(&code, &opts), ["a/b/c/app"], "absolute record");

    let recorded = record_worktree_relatively(tmp.path(), &entry, &code.join("app-feat/.git"));
    assert!(
        recorded.starts_with("../") && !Path::new(recorded.trim_end()).is_absolute(),
        "the record is relative: {recorded:?}"
    );
    assert_eq!(found_under(&code, &opts), ["a/b/c/app"], "relative record");
}

/// The negative twin: a relative record that resolves to some other folder, one
/// that exists and one that is not there at all, names no worktree of this
/// repository, so nothing is listed. The repository is inside the root, so only
/// the record keeps it out.
#[test]
fn a_worktree_recorded_by_a_relative_path_to_another_folder_lists_nothing() {
    let tmp = TempDir::new().unwrap();
    let (code, entry) = deep_repo_with_shallow_worktree(tmp.path());
    let mut opts = opts_for(&code);
    opts.max_depth = 1;

    // Another folder that exists, outside the root so the walk never visits it.
    let decoy = tmp.path().join("decoy");
    std::fs::create_dir_all(&decoy).unwrap();
    write(&decoy, ".git", "gitdir: nowhere\n");
    record_worktree_relatively(tmp.path(), &entry, &decoy.join(".git"));
    assert!(found_under(&code, &opts).is_empty(), "an existing decoy");

    // Right worktree, but the path climbs one folder too few, so it lands on a
    // folder that does not exist.
    let short = record_worktree_relatively(tmp.path(), &entry, &code.join("app-feat/.git"));
    write(
        &entry,
        "gitdir",
        short.strip_prefix("../").expect("a relative record"),
    );
    assert!(found_under(&code, &opts).is_empty(), "one folder short");

    // Put the right record back and the repository is listed again, so the
    // fixture was never empty for some other reason.
    record_worktree_relatively(tmp.path(), &entry, &code.join("app-feat/.git"));
    assert_eq!(found_under(&code, &opts), ["a/b/c/app"], "restored");
}

/// `opts` with `pattern` as the one root, as the config would carry a glob.
fn opts_for_pattern(pattern: &str, like: &Path) -> DiscoveryOptions {
    DiscoveryOptions {
        roots: vec![pattern.to_string()],
        ..opts_for(like)
    }
}

/// Only a root the person typed as a plain path may be a worktree that lists
/// its repository wherever that lives. A folder a glob root (`globroot/*`)
/// expanded to is walked at depth 0 as well, but nobody named it: its worktree
/// gets the normal rule, so a repository outside every root lists nothing.
#[test]
fn a_folder_a_glob_root_expands_to_does_not_list_a_repository_outside_every_root() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("outside/app");
    init_repo_with_commit(&app, "f", "1", "c");
    let globroot = tmp.path().join("globroot");
    let wt2 = globroot.join("wt2");
    add_worktree(&app, &wt2, "feat");
    let glob = format!("{}/*", globroot.display());

    let mut opts = opts_for_pattern(&glob, &globroot);
    assert!(found_under(tmp.path(), &opts).is_empty(), "{opts:?}");
    opts.deep = true;
    assert!(found_under(tmp.path(), &opts).is_empty(), "deep too");
    // Nor does remembering the repository bring it in: it is outside the roots.
    opts.known = vec![app.to_str().unwrap().to_string()];
    assert!(found_under(tmp.path(), &opts).is_empty(), "nor from memory");

    // The same folder typed out as a root is the person's own ask, and lists
    // its repository, alone or beside the glob.
    let want = [canonical(&app).to_string()];
    assert_eq!(found_under(&wt2, &opts_for(&wt2)), want, "named alone");
    let both = DiscoveryOptions {
        roots: vec![glob, wt2.to_str().unwrap().to_string()],
        ..opts_for(&globroot)
    };
    assert_eq!(found_under(tmp.path(), &both), ["outside/app"], "named too");
}

/// The normal rule holds for the folders a glob root expands to: a worktree
/// brings in its repository when that is inside one of them, even when the walk
/// does not reach it (it sits below the depth the search goes to).
#[test]
fn a_folder_a_glob_root_expands_to_lists_a_repository_inside_another() {
    let tmp = TempDir::new().unwrap();
    let globroot = tmp.path().join("globroot");
    let app = globroot.join("a/deep/app");
    init_repo_with_commit(&app, "f", "1", "c");
    add_worktree(&app, &globroot.join("b"), "feat");

    let mut opts = opts_for_pattern(&format!("{}/*", globroot.display()), &globroot);
    opts.max_depth = 0; // the expanded folders themselves, nothing below them
    assert_eq!(found_under(tmp.path(), &opts), ["globroot/a/deep/app"]);
}

/// A worktree whose repository has been deleted cannot be opened, so it is not
/// listed as a repository either.
#[test]
fn a_worktree_whose_repository_is_gone_is_not_listed() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("code");
    let app = tmp.path().join("gone/app");
    init_repo_with_commit(&app, "f", "1", "c");
    add_worktree(&app, &root.join("app-feat"), "feat");
    std::fs::remove_dir_all(&app).unwrap();
    assert!(root.join("app-feat/.git").is_file());
    assert!(found_under(&root, &opts_for(&root)).is_empty());
}

/// Dotfile and tool folders are git clones, not work: a home folder as a root
/// lists the code and none of them, normally, deeply and from memory.
#[test]
fn dotfile_and_tool_folders_are_never_repositories() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let tools = [
        ".oh-my-zsh",
        ".nvm",
        ".tmux/plugins/tpm",
        ".vim/plugged/ale",
        ".cache/pkg",
        ".local/share/tool",
        ".cargo/registry/src/crate-1.0",
        ".rustup/toolchains/stable",
        "node_modules/dep",
        "Library/Application Support/tool",
    ];
    for tool in tools {
        init_repo_with_commit(&home.join(tool), "f", "1", "c");
    }
    init_repo_with_commit(&home.join("code/app"), "f", "1", "c");

    let mut opts = opts_for(home);
    assert_eq!(found_under(home, &opts), ["code/app"]);
    opts.deep = true;
    assert_eq!(found_under(home, &opts), ["code/app"], "deep too");
    opts.known = tools
        .iter()
        .map(|t| home.join(t).to_str().unwrap().to_string())
        .collect();
    assert_eq!(found_under(home, &opts), ["code/app"], "nor from memory");
    assert_eq!(cohors_git::admit_known_repos(&opts).unwrap().len(), 0);
    // The names are the rule's, spelled out.
    assert!(cohors_git::is_tool_dir(".oh-my-zsh") && cohors_git::is_tool_dir("Library"));
    assert!(!cohors_git::is_tool_dir("code") && !cohors_git::is_tool_dir("my.repo"));
}

/// A root is the person's own call: a root that is a dotfile folder is walked,
/// and what is in it that is not a dotfile folder is listed.
#[test]
fn a_root_that_is_itself_a_dotfile_folder_is_still_walked() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join(".work");
    init_repo_with_commit(&root.join("proj"), "f", "1", "c");
    init_repo_with_commit(&root.join(".hidden-inside"), "f", "1", "c");
    assert_eq!(found_under(&root, &opts_for(&root)), ["proj"]);
}

/// A repo *below* a root is not entered by default (stop_at_repo); the deep
/// search enters it and finds what is nested inside.
#[test]
fn deep_finds_repos_nested_in_an_intermediate_repo() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo_with_commit(&root.join("archive/old-site"), "f", "1", "c");
    init_repo_with_commit(&root.join("archive/old-site/tools/linter"), "f", "1", "c");

    let mut opts = opts_for(root);
    assert_eq!(found_under(root, &opts), ["archive/old-site"]);
    opts.deep = true;
    assert_eq!(
        found_under(root, &opts),
        ["archive/old-site", "archive/old-site/tools/linter"]
    );
}

#[test]
fn deep_has_no_depth_limit() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo_with_commit(&root.join("a/b/c/d/e/f/g/far"), "f", "1", "c");

    let mut opts = opts_for(root);
    opts.max_depth = 2;
    assert!(found_under(root, &opts).is_empty());
    opts.deep = true;
    assert_eq!(found_under(root, &opts), ["a/b/c/d/e/f/g/far"]);
}

/// Repos remembered from an earlier deep search join a normal one — but only
/// while they are still repos, under a root, and not ignored.
#[test]
fn known_repos_join_only_while_still_valid() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("code");
    let far = root.join("a/b/c/d/e/f/far");
    let ignored = root.join("x/node_modules/pkg");
    let gone = root.join("deleted");
    let outside = tmp.path().join("elsewhere/repo");
    for repo in [&far, &ignored, &outside] {
        init_repo_with_commit(repo, "f", "1", "c");
    }

    let mut opts = opts_for(&root);
    opts.max_depth = 2;
    opts.ignore = vec!["**/node_modules/**".to_string()];
    opts.known = [&far, &ignored, &gone, &outside]
        .iter()
        .map(|p| p.to_str().unwrap().to_string())
        .collect();
    assert_eq!(found_under(&root, &opts), ["a/b/c/d/e/f/far"]);
    assert_eq!(cohors_git::admit_known_repos(&opts).unwrap().len(), 1);
}

// ----- changes / diff -------------------------------------------------------

#[test]
fn repo_changes_lists_files_and_caps_patch() {
    let tmp = TempDir::new().unwrap();
    init_repo_with_commit(tmp.path(), "a.txt", "one\ntwo\nthree\n", "init");
    // Modify a tracked file and add an untracked one — both should surface.
    write(tmp.path(), "a.txt", "one\nTWO\nthree\n");
    write(tmp.path(), "new.txt", "brand new file\n");

    let path = camino::Utf8Path::from_path(tmp.path()).unwrap();

    // No patch requested → just the changed-file list.
    let ch = cohors_git::repo_changes(path, false, 20_000);
    assert_eq!(ch.files.len(), 2, "modified a.txt + untracked new.txt");
    assert!(ch.patch.is_none());
    assert!(
        ch.files
            .iter()
            .any(|f| f.path == "new.txt" && f.status == "??"),
        "untracked file is `??`"
    );
    assert!(ch.files.iter().any(|f| f.path == "a.txt"));

    // Patch requested with a generous cap → real diff, not truncated.
    let ch = cohors_git::repo_changes(path, true, 20_000);
    let patch = ch.patch.expect("patch was requested");
    assert!(patch.contains("TWO"), "diff shows the modified line");
    assert!(
        patch.contains("brand new file"),
        "diff shows the untracked file"
    );
    assert!(!ch.truncated);

    // Tiny cap → the patch is truncated and flagged.
    let ch = cohors_git::repo_changes(path, true, 10);
    assert!(ch.truncated, "a 10-byte cap must truncate");
    assert!(ch.patch.unwrap().len() <= 10);
}

/// The history memo must never serve stale data: a new commit (HEAD moved) has
/// to invalidate it, so ahead-of-upstream and the activity sparkline update on
/// the very next scan. And while nothing moves, repeated snapshots agree.
#[test]
fn history_memo_invalidates_on_new_commit() {
    let tmp = TempDir::new().unwrap();
    let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    let bare = root.join("origin.git");
    let work = root.join("work");
    git(tmp.path(), &["init", "-q", "--bare", bare.as_str()]);
    git(tmp.path(), &["init", "-q", "-b", "main", work.as_str()]);
    let w = work.as_std_path();
    git(w, &["config", "user.email", "t@example.com"]);
    git(w, &["config", "user.name", "Tester"]);
    std::fs::write(work.join("f.txt"), "1").unwrap();
    git(w, &["add", "-A"]);
    git(w, &["commit", "-q", "-m", "one"]);
    git(w, &["remote", "add", "origin", bare.as_str()]);
    git(w, &["push", "-q", "-u", "origin", "main"]);

    let repo_ref = RepoRef {
        id: RepoId(work.as_str().to_string()),
        path: Some(work.clone()),
    };
    let now = 1_700_000_000;

    // Two scans with nothing moved: the memoized fields agree exactly.
    let first = snapshot_repo(&repo_ref, now);
    let second = snapshot_repo(&repo_ref, now);
    assert_eq!(first.upstream, second.upstream);
    assert_eq!(first.activity, second.activity);
    assert_eq!(first.ahead(), 0);

    // A new commit moves HEAD → the memo must roll over, not serve ahead=0.
    std::fs::write(work.join("f.txt"), "2").unwrap();
    git(w, &["add", "-A"]);
    git(w, &["commit", "-q", "-m", "two"]);
    let third = snapshot_repo(&repo_ref, now);
    assert_eq!(third.ahead(), 1, "stale memo served after HEAD moved");
}

#[test]
fn discovery_prunes_secret_directories_but_honors_explicit_roots() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo_with_commit(&root.join("normal"), "f", "1", "c");
    // A repo hiding inside a secret store must not be discovered from above…
    init_repo_with_commit(&root.join(".ssh").join("oops"), "f", "1", "c");

    let refs = discover(&opts_for(root)).unwrap();
    assert_eq!(refs.len(), 1, "found: {refs:?}");
    assert!(refs[0].path.as_ref().unwrap().as_str().ends_with("normal"));

    // …but a sensitive directory the user configured *as a root* is their call.
    let refs = discover(&opts_for(&root.join(".ssh"))).unwrap();
    assert_eq!(refs.len(), 1, "explicit root: {refs:?}");
    assert!(refs[0].path.as_ref().unwrap().as_str().ends_with("oops"));
}

#[test]
fn remote_url_falls_back_beyond_origin() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    init_repo_with_commit(dir, "f", "1", "c");
    git(
        dir,
        &[
            "remote",
            "add",
            "upstream",
            "https://github.com/o/upstream-only.git",
        ],
    );

    let snap = snapshot_repo(&repo_ref(dir), 0);
    assert_eq!(
        snap.remote_url.as_deref(),
        Some("https://github.com/o/upstream-only.git"),
        "a repo without `origin` still resolves its remote"
    );

    // With `origin` present it wins over other names.
    git(
        dir,
        &["remote", "add", "origin", "https://github.com/o/origin.git"],
    );
    let snap = snapshot_repo(&repo_ref(dir), 0);
    assert_eq!(
        snap.remote_url.as_deref(),
        Some("https://github.com/o/origin.git")
    );
}

/// A repo with several local branches: the snapshot lists all of them,
/// current-first and flagged, each carrying its own tip commit.
#[test]
fn snapshot_lists_all_local_branches() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    init_repo_with_commit(dir, "a.txt", "1", "init on main");

    // A feature branch with its own commit, then back to main.
    git(dir, &["checkout", "-q", "-b", "feat/x"]);
    write(dir, "b.txt", "2");
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "feat commit"]);
    git(dir, &["checkout", "-q", "main"]);

    let snap = snapshot_repo(&repo_ref(dir), COMMIT_TS);

    let names: Vec<&str> = snap.branches.iter().map(|b| b.name.as_str()).collect();
    assert!(names.contains(&"main"), "branches: {names:?}");
    assert!(names.contains(&"feat/x"), "branches: {names:?}");

    // The checked-out branch is hoisted first and flagged current.
    let first = &snap.branches[0];
    assert_eq!(first.name, "main");
    assert!(first.is_current);

    // Each branch carries its OWN tip commit, not HEAD's.
    let feat = snap.branches.iter().find(|b| b.name == "feat/x").unwrap();
    assert!(!feat.is_current);
    assert_eq!(
        feat.last_commit.as_ref().map(|c| c.summary.as_str()),
        Some("feat commit")
    );
    let main = snap.branches.iter().find(|b| b.name == "main").unwrap();
    assert_eq!(
        main.last_commit.as_ref().map(|c| c.summary.as_str()),
        Some("init on main")
    );
    // No remote → no per-branch upstream.
    assert!(!main.has_upstream);
}

// ----- what a checkout holds (the leftovers screen's changes view) ---------

/// The changes view lists the very commits the worktree's `unpushed` count was
/// about, and the uncommitted files with their line counts. A commit the
/// remote already has, or one the main checkout holds, is not listed.
#[test]
fn a_worktrees_changes_are_its_unpushed_commits_and_its_uncommitted_files() {
    let tmp = TempDir::new().unwrap();
    let work = repo_with_remote(tmp.path());
    git(
        &work,
        &[
            "worktree",
            "add",
            "-q",
            ".claude/worktrees/agent-a",
            "-b",
            "worktree-agent-a",
        ],
    );
    let agent = work.join(".claude/worktrees/agent-a");
    write(&agent, "one.txt", "1\n");
    git(&agent, &["add", "."]);
    git(&agent, &["commit", "-q", "-m", "first agent commit"]);
    write(&agent, "two.txt", "2\n");
    git(&agent, &["add", "."]);
    git(&agent, &["commit", "-q", "-m", "second agent commit"]);
    // Uncommitted: a tracked file edited (one line added, one removed) and a
    // new file of three lines.
    write(&agent, "one.txt", "changed\n");
    write(&agent, "new.txt", "a\nb\nc\n");

    let path = Utf8PathBuf::from_path_buf(agent.clone()).unwrap();
    let changes = cohors_git::checkout_changes(&path, true);
    let summaries: Vec<&str> = changes.commits.iter().map(|c| c.summary.as_str()).collect();
    // Newest first, and not the commit the remote (and the main checkout) has.
    assert_eq!(summaries, ["second agent commit", "first agent commit"]);
    assert_eq!(changes.more_commits, 0);
    assert!(!changes.no_remote);

    let by_path = |name: &str| changes.files.iter().find(|f| f.path == name).unwrap();
    assert_eq!(changes.files.len(), 2, "{:?}", changes.files);
    assert_eq!(by_path("new.txt").letter(), '?');
    assert_eq!(
        (by_path("new.txt").added, by_path("new.txt").removed),
        (3, 0)
    );
    assert_eq!(by_path("one.txt").letter(), 'M');
    assert_eq!(
        (by_path("one.txt").added, by_path("one.txt").removed),
        (1, 1)
    );
    // By path, so the screen's order never shuffles.
    assert_eq!(changes.files[0].path, "new.txt");

    // The count the model made and the list agree.
    let snap = snapshot_repo(&repo_ref(&work), COMMIT_TS);
    assert_eq!(snap.worktrees[0].unpushed as usize, changes.commits.len());
    assert_eq!(
        snap.worktrees[0].status.total() as usize,
        changes.files.len()
    );
}

/// Without a remote there is no "not pushed": every commit is only here, so the
/// newest are listed and the view says so.
#[test]
fn a_repository_with_no_remote_lists_its_newest_commits() {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("scratch");
    init_repo_with_commit(&work, "a.txt", "1", "the only commit");
    let path = Utf8PathBuf::from_path_buf(work).unwrap();
    let changes = cohors_git::checkout_changes(&path, false);
    assert!(changes.no_remote);
    assert_eq!(changes.commits.len(), 1);
    assert_eq!(changes.commits[0].summary, "the only commit");
    assert!(changes.files.is_empty());
}

/// A folder that is not a repository reads as nothing, never a panic.
#[test]
fn a_folder_that_is_not_a_repository_has_no_changes() {
    let tmp = TempDir::new().unwrap();
    let path = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    assert_eq!(
        cohors_git::checkout_changes(&path, true),
        cohors_core::CheckoutChanges::default()
    );
    assert_eq!(
        cohors_git::file_patch(&path, "a.txt", 100),
        (String::new(), false)
    );
}

/// The list is capped (200 files, sorted by path) and only the listed files
/// are read for their line counts, so a worktree with thousands of untracked
/// files cannot stall the screen. The rest are counted in `more_files`.
#[test]
fn a_checkout_with_very_many_files_lists_a_capped_set_and_counts_the_rest() {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("repo");
    init_repo_with_commit(&work, "a.txt", "old\n", "c1");
    // 205 new files "f000.txt" .. "f204.txt", two lines each.
    for n in 0..205 {
        write(&work, &format!("f{n:03}.txt"), "x\ny\n");
    }
    let path = Utf8PathBuf::from_path_buf(work).unwrap();
    let changes = cohors_git::checkout_changes(&path, false);
    assert_eq!(changes.files.len(), 200);
    assert_eq!(changes.more_files, 5);
    // The listed files carry their counts, the ones past the cap are not listed.
    assert!(
        changes.files.iter().all(|f| f.added == 2),
        "{:?}",
        changes.files.iter().find(|f| f.added != 2)
    );
    assert!(!changes.files.iter().any(|f| f.path == "f204.txt"));
}

/// One file's diff: only that file, new files with their whole content, capped
/// on a char boundary, and a secret's contents are never read out.
#[test]
fn a_files_diff_is_that_file_alone_and_never_a_secrets() {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("repo");
    init_repo_with_commit(&work, "a.txt", "old\n", "c1");
    write(&work, "a.txt", "new\n");
    write(&work, "b.txt", "brand new\n");
    write(&work, ".env", "TOKEN=hunter2\n");
    let path = Utf8PathBuf::from_path_buf(work).unwrap();

    let (patch, cut) = cohors_git::file_patch(&path, "a.txt", 10_000);
    assert!(!cut);
    assert!(patch.contains("-old") && patch.contains("+new"), "{patch}");
    assert!(
        !patch.contains("brand new"),
        "only the file asked for: {patch}"
    );

    // A new file shows its whole content as added.
    let (patch, _) = cohors_git::file_patch(&path, "b.txt", 10_000);
    assert!(patch.contains("+brand new"), "{patch}");

    // A secret is named by the list but its contents are never in a diff.
    let (patch, _) = cohors_git::file_patch(&path, ".env", 10_000);
    assert!(patch.is_empty(), "{patch}");
    let changes = cohors_git::checkout_changes(&path, false);
    let env = changes.files.iter().find(|f| f.path == ".env").unwrap();
    assert!(env.hidden);
    // Its contents are not read even to count lines: the counts stay at 0.
    assert_eq!((env.added, env.removed), (0, 0), "{env:?}");
    assert!(
        !changes
            .files
            .iter()
            .find(|f| f.path == "a.txt")
            .unwrap()
            .hidden
    );

    // A cap cuts the patch and says so.
    let (patch, cut) = cohors_git::file_patch(&path, "a.txt", 12);
    assert!(cut && patch.len() <= 12, "{patch:?}");

    // A path is matched literally: a glob picks nothing.
    let (patch, _) = cohors_git::file_patch(&path, "*.txt", 10_000);
    assert!(patch.is_empty(), "{patch}");
}
