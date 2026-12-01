//! The git mutating primitives: fetch/pull/push/commit/stash via the `git` CLI,
//! plus the shell-out command runners.
//!
//! Network git operations shell out to the user's `git` so they inherit the
//! user's credentials and remote config (see ADR-013). `pull` is
//! fast-forward-only in v0.1 — it can never merge, rebase, or lose work.

use std::process::Command;

use camino::Utf8Path;

/// Errors from running a git command.
#[derive(Debug, thiserror::Error)]
pub enum GitActionError {
    /// The `git` binary could not be spawned (e.g., not on `$PATH`).
    #[error("could not run git: {0}")]
    SpawnFailed(#[source] std::io::Error),
}

/// Convert to string so callers returning `Result<_, String>` can use `?`.
impl From<GitActionError> for String {
    fn from(e: GitActionError) -> String {
        e.to_string()
    }
}

/// Run `git -C <path> <args>`, capturing output.
fn run_git(path: &Utf8Path, args: &[&str]) -> Result<std::process::Output, GitActionError> {
    git_command(path, args)
        .output()
        .map_err(GitActionError::SpawnFailed)
}

/// Set by a front-end that owns the terminal or has no person at it (see
/// [`never_prompt`]).
static NEVER_PROMPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// From now on, no git command started here may ask a question on the
/// terminal.
///
/// Git (for an HTTPS username or password) and ssh (for a key's passphrase,
/// or to confirm a host it has not seen) do not ask on stdin: they open the
/// terminal itself. Under the dashboard that wrote the question across the
/// screen, usually in the header where the cursor rests, and then competed
/// with the dashboard for every key. Under the MCP server it wrote into the
/// agent's own screen. The dashboard, the MCP server and the web server call
/// this once at startup; a fetch that cannot authenticate without a person
/// then fails at once with git's own message, reported like any other
/// failure. A one-off command at a terminal (`cohors push api`) is left
/// alone, since there a person can answer.
pub fn never_prompt() {
    NEVER_PROMPT.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// `git -C <path> <args>`, not yet run.
fn git_command(path: &Utf8Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(path.as_str()).args(args);
    if NEVER_PROMPT.load(std::sync::atomic::Ordering::Relaxed) {
        // Git's own questions: fail ("terminal prompts disabled") instead.
        command.env("GIT_TERMINAL_PROMPT", "0");
        // ssh's: answer through an askpass program, never the terminal
        // (OpenSSH 8.4 and later; older versions ignore the setting). A
        // helper the user set up, such as a desktop dialog, is kept and is
        // now what ssh uses. Without one, `false` answers "no".
        command.env("SSH_ASKPASS_REQUIRE", "force");
        if std::env::var_os("SSH_ASKPASS").is_none() {
            command.env("SSH_ASKPASS", "false");
        }
    }
    command
}

/// Fetch the repo's default remote. Returns a short status message.
pub fn fetch(path: &Utf8Path, name: &str) -> Result<String, String> {
    let out = run_git(path, &["fetch", "--quiet"])?;
    if out.status.success() {
        Ok(format!("fetched {name}"))
    } else {
        Err(format!("fetch {name}: {}", telling_line(&out.stderr)))
    }
}

/// Fast-forward-only pull. Never merges/rebases, so it can't lose work; if it
/// can't fast-forward it reports that and changes nothing.
pub fn pull_ff(path: &Utf8Path, name: &str) -> Result<String, String> {
    let out = run_git(path, &["pull", "--ff-only", "--quiet"])?;
    if out.status.success() {
        Ok(format!("pulled {name}"))
    } else {
        // Match against *all* of stderr: git often leads with `hint:` lines and
        // puts the actual verdict (`fatal: Not possible to fast-forward`) last.
        let all = String::from_utf8_lossy(&out.stderr).to_lowercase();
        if all.trim().is_empty() || all.contains("fast-forward") || all.contains("diverg") {
            Err(format!("pull {name}: not fast-forward — skipped"))
        } else {
            Err(format!("pull {name}: {}", telling_line(&out.stderr)))
        }
    }
}

/// True when git's push stderr says the remote has commits this branch lacks
/// (`! [rejected] main -> main (fetch first)` / `(non-fast-forward)`), i.e. the
/// fix is to pull first. A `[remote rejected]` (a hook or branch protection said
/// no) is deliberately *not* this: pulling would not help, so its own reason is
/// reported instead.
fn rejected_as_behind(stderr: &[u8]) -> bool {
    let all = String::from_utf8_lossy(stderr).to_lowercase();
    all.contains("[rejected]") || all.contains("non-fast-forward") || all.contains("fetch first")
}

/// Push the current branch to its upstream (`git push`). Non-fast-forward
/// pushes are *rejected by git* (we never pass `--force`), so this can't
/// overwrite remote history. Returns a short status message.
///
/// A branch that was never pushed has no upstream, and plain `git push`
/// refuses it. That is exactly the work most at risk (it exists on one disk),
/// so instead of skipping it we *publish* it: `git push -u origin HEAD`, which
/// creates the branch on the remote and starts tracking it. It is still an
/// ordinary push — nothing is forced and nothing existing is overwritten.
pub fn push(path: &Utf8Path, name: &str) -> Result<String, String> {
    let out = run_git(path, &["push"])?;
    if out.status.success() {
        // git succeeds when there was nothing to send, and says so on stderr.
        if String::from_utf8_lossy(&out.stderr)
            .to_lowercase()
            .contains("everything up-to-date")
        {
            Ok(format!("{name}: nothing to push"))
        } else {
            Ok(format!("pushed {name}"))
        }
    } else {
        // Match against *all* of stderr, never its first line: a push always
        // opens with `To <remote-url>`, and the reason comes after it.
        let all = String::from_utf8_lossy(&out.stderr).to_lowercase();
        if all.contains("no upstream") || all.contains("no configured push") {
            let published = run_git(path, &["push", "-u", "origin", "HEAD"])?;
            if published.status.success() {
                Ok(format!("published {name} (new branch on origin)"))
            } else {
                Err(format!(
                    "push {name}: could not publish — {}",
                    telling_line(&published.stderr)
                ))
            }
        } else if rejected_as_behind(&out.stderr) {
            Err(format!("push {name}: rejected (pull first)"))
        } else {
            Err(format!("push {name}: {}", telling_line(&out.stderr)))
        }
    }
}

/// Push one specific local branch to `origin` (`git push [-u] origin <branch>`),
/// used when the user picks a branch that isn't the checked-out one. `set_upstream`
/// adds `-u` for a branch that was never pushed, so it starts tracking. Non-fast-
/// forward pushes are still rejected by git (never `--force`), so remote history is
/// safe. Assumes the remote is named `origin` (the near-universal default); any
/// other name surfaces git's own error verbatim.
pub fn push_branch(
    path: &Utf8Path,
    name: &str,
    branch: &str,
    set_upstream: bool,
) -> Result<String, String> {
    let mut args = vec!["push"];
    if set_upstream {
        args.push("-u");
    }
    args.extend_from_slice(&["origin", branch]);
    let out = run_git(path, &args)?;
    if out.status.success() {
        Ok(format!("pushed {name} ({branch})"))
    } else {
        if rejected_as_behind(&out.stderr) {
            Err(format!("push {name} ({branch}): rejected (pull first)"))
        } else {
            Err(format!(
                "push {name} ({branch}): {}",
                telling_line(&out.stderr)
            ))
        }
    }
}

/// Stage everything (`git add -A`) and commit it with `message`. Stages tracked
/// *and* untracked changes (a fleet-wide "snapshot my WIP"). "Nothing to commit"
/// is a no-op success, not a failure (like [`stash_push`]). Never amends and
/// never rewrites history. Returns a short status message.
pub fn commit(path: &Utf8Path, name: &str, message: &str) -> Result<String, String> {
    commit_with(path, name, message, CommitOptions::default())
}

/// How a commit stages, and whether it may include files that look like
/// secrets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommitOptions {
    /// Commit only what is already staged (no `git add -A`).
    pub staged_only: bool,
    /// Commit even when a file that looks like a secret (`.env`, a private
    /// key) would go in. Off on every surface unless a person asks for it.
    pub allow_secrets: bool,
}

/// The repo-relative paths a commit would include: everything `git add -A`
/// stages, or (`staged_only`) what is staged now.
pub fn paths_to_commit(path: &Utf8Path, staged_only: bool) -> Result<Vec<String>, String> {
    if staged_only {
        let out = run_git(path, &["diff", "--cached", "--name-only", "-z"])?;
        return Ok(String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect());
    }
    // Porcelain v1 with -z: `XY path\0`, and for a rename or copy the old
    // path follows as its own field. Untracked files are listed one by one.
    let out = run_git(
        path,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut fields = text.split('\0').filter(|f| !f.is_empty());
    let mut paths = Vec::new();
    while let Some(entry) = fields.next() {
        if entry.len() < 4 {
            continue;
        }
        let (status, file) = entry.split_at(3);
        // Ignored files (`!!`) are never staged by `add -A`.
        if status.starts_with("!!") {
            continue;
        }
        paths.push(file.to_string());
        if status.starts_with('R') || status.starts_with('C') {
            fields.next(); // the old path of a rename or copy
        }
    }
    Ok(paths)
}

/// Of `paths`, the ones that look like secrets (`.env`, private keys, the
/// same rule the content search and the MCP `changes` read use).
pub fn secret_paths(paths: &[String]) -> Vec<String> {
    paths
        .iter()
        .filter(|p| cohors_core::is_sensitive_path(p))
        .cloned()
        .collect()
}

/// [`commit`] with [`CommitOptions`]. Refuses, before staging anything, when a
/// file that looks like a secret would be committed (unless `allow_secrets`),
/// so a fleet-wide `commit` can never sweep a `.env` into history on the way
/// to a `push`.
pub fn commit_with(
    path: &Utf8Path,
    name: &str,
    message: &str,
    opts: CommitOptions,
) -> Result<String, String> {
    commit_inner(path, name, message, opts, &[])
}

/// [`commit_with`], where `own` are the repo's own linked worktrees, folders
/// that are left out like any other checkout but not mentioned, since the
/// caller commits them in their own right.
fn commit_inner(
    path: &Utf8Path,
    name: &str,
    message: &str,
    opts: CommitOptions,
    own: &[String],
) -> Result<String, String> {
    if message.trim().is_empty() {
        return Err(format!("commit {name}: the message is empty"));
    }
    if !opts.allow_secrets {
        let secrets = secret_paths(&paths_to_commit(path, opts.staged_only)?);
        if !secrets.is_empty() {
            let shown: Vec<&str> = secrets.iter().take(3).map(String::as_str).collect();
            let more = secrets.len().saturating_sub(shown.len());
            let more = if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            };
            return Err(format!(
                "commit {name}: refused, {}{more} looks like a secret (ignore it in .gitignore, or commit it on purpose)",
                shown.join(", ")
            ));
        }
    }
    // A folder with its own `.git` inside the checkout (an agent's worktree
    // under `.claude/worktrees/`, a cloned repo) is another checkout. `git add
    // -A` would record it as a gitlink, a pointer the next clone cannot follow,
    // and its files would stay uncommitted: it is left out, and said so.
    let mut left_out = Vec::new();
    if !opts.staged_only {
        left_out = nested_checkouts(path, &paths_to_commit(path, false)?);
        let mut args: Vec<String> = ["add", "-A", "--", "."].map(String::from).to_vec();
        args.extend(left_out.iter().map(|p| format!(":(exclude){p}")));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let add = run_git(path, &args)?;
        if !add.status.success() {
            return Err(format!("commit {name}: {}", telling_line(&add.stderr)));
        }
    }
    let told: Vec<&String> = left_out.iter().filter(|p| !own.contains(p)).collect();
    let note = match told.as_slice() {
        [] => String::new(),
        [one] => format!(" (left out {one}, a separate checkout)"),
        more => format!(" (left out {} separate checkouts)", more.len()),
    };
    let out = run_git(path, &["commit", "-m", message])?;
    if out.status.success() {
        return Ok(format!("committed {name}{note}"));
    }
    // `git commit` exits non-zero when there's nothing staged; it writes that to
    // stdout, not stderr. Treat an empty index as a benign no-op.
    let combined = format!(
        "{} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
    .to_lowercase();
    // ("nothing added to commit" is git's wording when only untracked files
    // are left, such as another checkout that was left out.)
    if combined.contains("nothing to commit")
        || combined.contains("no changes added")
        || combined.contains("nothing added to commit")
    {
        Ok(format!("{name}: nothing to commit{note}"))
    } else {
        Err(format!("commit {name}: {}", telling_line(&out.stderr)))
    }
}

/// Of `paths` (as [`paths_to_commit`] lists them), the folders that are
/// checkouts of their own: they hold a `.git` file or folder. Listed without
/// a trailing slash, as git's pathspecs want them.
pub fn nested_checkouts(path: &Utf8Path, paths: &[String]) -> Vec<String> {
    paths
        .iter()
        .map(|p| p.trim_end_matches('/'))
        .filter(|p| !p.is_empty() && path.join(p).join(".git").exists())
        .map(str::to_string)
        .collect()
}

/// A worktree whose files changed this recently may have an agent working in
/// it: a commit there is left for later rather than made under its feet. The
/// number is the options engine's (`cohors_core::options`), which offers
/// nothing that writes to such a worktree, so the advice and this guard agree.
pub const ACTIVE_WORKTREE_SECS: i64 = cohors_core::options::ACTIVE_WORKTREE_SECS;

/// How one repository's action ended.
///
/// A guard that leaves a worktree alone (conflicts, a rebase in progress, an
/// agent that may still be writing) is not a success and not a failure: it is
/// `Skipped`, so a summary never counts work that was not done as done, and a
/// script is not failed for a choice the guard made on purpose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// It did something, or found there was nothing to do.
    Done(String),
    /// It was left alone on purpose; the message says why.
    Skipped(String),
    /// It was tried and did not work.
    Failed(String),
}

impl Outcome {
    /// What happened, in one line.
    pub fn message(&self) -> &str {
        match self {
            Outcome::Done(m) | Outcome::Skipped(m) | Outcome::Failed(m) => m,
        }
    }

    /// The line, by value.
    pub fn into_message(self) -> String {
        match self {
            Outcome::Done(m) | Outcome::Skipped(m) | Outcome::Failed(m) => m,
        }
    }

    pub fn is_done(&self) -> bool {
        matches!(self, Outcome::Done(_))
    }

    pub fn is_skipped(&self) -> bool {
        matches!(self, Outcome::Skipped(_))
    }

    /// The same outcome with `note` added to its message (what was left
    /// alone, for a result that is otherwise complete).
    pub fn with_note(self, note: &str) -> Self {
        let join = |m: String| format!("{m}; {note}");
        match self {
            Outcome::Done(m) => Outcome::Done(join(m)),
            Outcome::Skipped(m) => Outcome::Skipped(join(m)),
            Outcome::Failed(m) => Outcome::Failed(join(m)),
        }
    }

    /// A single-step primitive's `Result` as an outcome: it never skips.
    pub fn from_result(result: Result<String, String>) -> Self {
        match result {
            Ok(m) => Outcome::Done(m),
            Err(m) => Outcome::Failed(m),
        }
    }
}

/// A message that says a step found nothing to do (not worth repeating in a
/// repository's one-line result).
fn is_nothing(message: &str) -> bool {
    [
        ": nothing to push",
        ": nothing to commit",
        ": nothing to remove",
    ]
    .iter()
    .any(|suffix| message.ends_with(suffix))
}

/// Join the parts of a repo-level action into one outcome: failed when any
/// part failed (every part still listed); else done when any part did
/// something; else skipped when a part was left alone and nothing else was
/// done (so "left alone" never reads as done); else done with `nothing`.
fn combine(parts: Vec<Outcome>, nothing: String) -> Outcome {
    let failed = parts.iter().any(|p| matches!(p, Outcome::Failed(_)));
    let did = parts
        .iter()
        .any(|p| matches!(p, Outcome::Done(m) if !is_nothing(m)));
    let skipped = parts.iter().any(Outcome::is_skipped);
    let said: Vec<String> = parts
        .into_iter()
        .map(Outcome::into_message)
        .filter(|m| !is_nothing(m))
        .collect();
    if failed {
        Outcome::Failed(said.join("; "))
    } else if !did && skipped {
        Outcome::Skipped(said.join("; "))
    } else if said.is_empty() {
        Outcome::Done(nothing)
    } else {
        Outcome::Done(said.join("; "))
    }
}

/// Push one linked worktree's branch, from its own folder. A worktree on no
/// branch (detached) cannot be pushed and is reported, unless it holds nothing
/// to push, which is just said.
pub fn push_linked(wt: &cohors_core::LinkedWorktree, label: &str) -> Outcome {
    match &wt.branch {
        cohors_core::Branch::Named(_) => Outcome::from_result(push(&wt.path, label)),
        _ if wt.unpushed == 0 => Outcome::Done(format!("{label}: nothing to push")),
        _ => Outcome::Failed(format!(
            "{label}: {} on no branch; make a branch there to push {}",
            plural(wt.unpushed, "commit", "commits"),
            if wt.unpushed == 1 { "it" } else { "them" }
        )),
    }
}

/// Push a repository: its main checkout's branch ([`push`]), and the branch of
/// every linked worktree that holds commits found on no remote, from that
/// worktree's own folder. A worktree on no branch (detached) cannot be pushed
/// and is reported. Says what moved, or that nothing needed to.
pub fn push_repo(
    path: &Utf8Path,
    name: &str,
    worktrees: &[cohors_core::LinkedWorktree],
) -> Outcome {
    let mut parts = vec![Outcome::from_result(push(path, name))];
    for wt in worktrees.iter().filter(|w| !w.missing && w.unpushed > 0) {
        parts.push(push_linked(wt, &format!("{name} worktree {}", wt.name)));
    }
    combine(parts, format!("{name}: nothing to push"))
}

/// Why a write that changes the files of one linked worktree (a commit, a
/// stash, a pull) must leave it alone, as a [`Outcome::Skipped`]; `None` when it
/// may go ahead. The ONE guard every such write goes through, so no way of
/// reaching a worktree (naming it, listing it under its repository, or acting
/// on it as a row) can write under an agent's feet:
///
/// - conflicts to resolve, or a merge/rebase/… paused in it (read from the
///   folder now, not from the model), are someone's half-finished work;
/// - files changed in the last [`ACTIVE_WORKTREE_SECS`] mean an agent may be
///   mid-edit, and a change time that could not be read counts as recent
///   (fail closed);
/// - a worktree with nothing uncommitted has no file times to read, so its
///   newest commit is the sign instead (an agent that has just committed may
///   still be there); a pull is the one write that reaches such a worktree.
fn linked_guard(wt: &cohors_core::LinkedWorktree, label: &str, now: i64) -> Option<Outcome> {
    let recent = if wt.status.is_dirty() {
        wt.touched.is_none_or(|t| now - t < ACTIVE_WORKTREE_SECS)
    } else {
        wt.last_commit
            .as_ref()
            .is_some_and(|c| now - c.timestamp < ACTIVE_WORKTREE_SECS)
    };
    if wt.status.conflicted > 0 {
        Some(Outcome::Skipped(format!(
            "{label}: left alone, it has conflicts to resolve"
        )))
    } else if let Some(op) = operation_in(&wt.path) {
        Some(Outcome::Skipped(format!(
            "{label}: left alone, a {op} is in progress there"
        )))
    } else if recent {
        Some(Outcome::Skipped(format!(
            "{label}: left alone, its files may have changed in the last {} minutes",
            ACTIVE_WORKTREE_SECS / 60
        )))
    } else {
        None
    }
}

/// Commit one linked worktree's uncommitted files, in its own folder and on
/// its own branch, unless [`linked_guard`] says to leave it alone: conflicts
/// to resolve, a merge/rebase/… in progress there, or files changed in the last
/// [`ACTIVE_WORKTREE_SECS`] (an agent may be mid-edit; a change time that could
/// not be read counts as recent). A guard's refusal is [`Outcome::Skipped`].
/// A worktree with nothing uncommitted has nothing to commit, and says so.
/// `now` is Unix seconds.
pub fn commit_linked(
    wt: &cohors_core::LinkedWorktree,
    label: &str,
    message: &str,
    opts: CommitOptions,
    now: i64,
) -> Outcome {
    if !wt.status.is_dirty() {
        return Outcome::Done(format!("{label}: nothing to commit"));
    }
    if let Some(left_alone) = linked_guard(wt, label, now) {
        left_alone
    } else if !matches!(wt.branch, cohors_core::Branch::Named(_)) {
        Outcome::Failed(format!(
            "{label}: on no branch; make a branch there to commit"
        ))
    } else {
        Outcome::from_result(commit_with(&wt.path, label, message, opts))
    }
}

/// Stash one linked worktree's tracked changes, in its own folder, under the
/// same guard as a commit there: a stash moves files out from under whatever is
/// writing them. A worktree with nothing uncommitted has nothing to stash.
pub fn stash_linked(wt: &cohors_core::LinkedWorktree, label: &str, now: i64) -> Outcome {
    if !wt.status.is_dirty() {
        return Outcome::Done(format!("{label}: nothing to stash"));
    }
    match linked_guard(wt, label, now) {
        Some(left_alone) => left_alone,
        None => Outcome::from_result(stash_push(&wt.path, label)),
    }
}

/// Fast-forward one linked worktree (`git pull --ff-only` in its own folder)
/// unless [`linked_guard`] says to leave it alone: a pull writes files under
/// whatever is working in the folder, so it keeps the guard a commit and a stash
/// there have. A guard's refusal is [`Outcome::Skipped`].
pub fn pull_linked(wt: &cohors_core::LinkedWorktree, label: &str, now: i64) -> Outcome {
    match linked_guard(wt, label, now) {
        Some(left_alone) => left_alone,
        None => Outcome::from_result(pull_ff(&wt.path, label)),
    }
}

/// Pull one row of the fleet: a row that is a linked worktree under the guard
/// every write in a worktree has ([`pull_linked`]), a repository's row as a
/// plain fast-forward-only pull ([`pull_ff`]).
pub fn pull_row(row: &cohors_core::RepoSnapshot, now: i64) -> Outcome {
    let Some(path) = &row.path else {
        return Outcome::Failed(format!("{}: has no folder", row.name));
    };
    match row.as_linked_worktree() {
        Some(wt) => pull_linked(&wt, &row.name, now),
        None => Outcome::from_result(pull_ff(path, &row.name)),
    }
}

/// Push one row of the fleet. A row that is itself a linked worktree (a lone
/// repository's worktrees, one kept beside its repository, or one named as
/// `repo/worktree`) is pushed as the linked worktree it is ([`push_linked`]);
/// a repository's row pushes its main checkout and, for each worktree in
/// `reach`, that worktree's branch ([`push_repo`]).
pub fn push_row(row: &cohors_core::RepoSnapshot, reach: &[cohors_core::LinkedWorktree]) -> Outcome {
    let Some(path) = &row.path else {
        return Outcome::Failed(format!("{}: has no folder", row.name));
    };
    match row.as_linked_worktree() {
        Some(wt) => push_linked(&wt, &row.name),
        None => push_repo(path, &row.name, reach),
    }
}

/// Commit one row of the fleet. A row that is a linked worktree goes through
/// [`commit_linked`], so it keeps that guard (an agent writing there, a merge
/// paused there) however it was reached; a repository's row commits its main
/// checkout and, for each worktree in `reach`, those too ([`commit_repo`]).
pub fn commit_row(
    row: &cohors_core::RepoSnapshot,
    message: &str,
    opts: CommitOptions,
    reach: &[cohors_core::LinkedWorktree],
    now: i64,
) -> Outcome {
    let Some(path) = &row.path else {
        return Outcome::Failed(format!("{}: has no folder", row.name));
    };
    match row.as_linked_worktree() {
        Some(wt) => commit_linked(&wt, &row.name, message, opts, now),
        None => commit_repo(path, &row.name, message, opts, reach, now),
    }
}

/// Stash one row of the fleet: a row that is a linked worktree under the
/// guard every write in a worktree has ([`stash_linked`]), a repository's row
/// as `git stash push`.
pub fn stash_row(row: &cohors_core::RepoSnapshot, now: i64) -> Outcome {
    let Some(path) = &row.path else {
        return Outcome::Failed(format!("{}: has no folder", row.name));
    };
    match row.as_linked_worktree() {
        Some(wt) => stash_linked(&wt, &row.name, now),
        None => Outcome::from_result(stash_push(path, &row.name)),
    }
}

/// Commit a repository: its main checkout ([`commit_with`], which leaves other
/// checkouts out), then every linked worktree with uncommitted files
/// ([`commit_linked`], which leaves one alone when a guard says so). `now` is
/// Unix seconds.
pub fn commit_repo(
    path: &Utf8Path,
    name: &str,
    message: &str,
    opts: CommitOptions,
    worktrees: &[cohors_core::LinkedWorktree],
    now: i64,
) -> Outcome {
    let own: Vec<String> = worktrees
        .iter()
        .filter_map(|w| w.path.strip_prefix(path).ok())
        .map(|rel| rel.as_str().to_string())
        .collect();
    let main = commit_inner(path, name, message, opts, &own);
    let mut parts = vec![Outcome::from_result(main)];
    for wt in worktrees
        .iter()
        .filter(|w| !w.missing && w.status.is_dirty())
    {
        let label = format!("{name} worktree {}", wt.name);
        parts.push(commit_linked(wt, &label, message, opts, now));
    }
    combine(parts, format!("{name}: nothing to commit"))
}

/// How the removal rule is read. The default is the strict reading, which is
/// what every caller gets unless it says otherwise.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RemoveOptions {
    /// The newest commit in the worktree is one the caller has just made
    /// (`cohors remove-worktree --just-saved`, the last step of the
    /// save-and-remove chain `cohors options` offers). It skips the one check
    /// that holds back a worktree whose last commit is under
    /// [`ACTIVE_WORKTREE_SECS`] old, which would otherwise refuse the commit
    /// that chain has just made, every time. NOTHING else is skipped: a worktree
    /// that is dirty, locked, holds commits on no remote, was written to in the
    /// last ten minutes, or has a merge paused in it is still left alone.
    pub just_saved: bool,
}

/// Why `wt` must NOT be removed, or `None` when it is safe to: the one rule
/// the previews, the confirmations and [`remove_worktree`] all read, so a
/// preview never promises a removal the action then refuses.
///
/// A worktree goes only when removing it deletes nothing that is not already
/// somewhere else: it is clean (nothing uncommitted, nothing untracked),
/// every commit it holds is on a remote (`unpushed_unique == 0`, and the
/// repository has a remote to say so: without one the model counts no commit
/// as unpushed), it is not locked, an agent is not working in it, and it holds
/// no ignored file (a `.env`, a local settings file) that exists nowhere else.
/// The main checkout is never removed.
pub fn remove_blocker(
    main: &Utf8Path,
    wt: &cohors_core::LinkedWorktree,
    has_remote: bool,
    now: i64,
    opts: RemoveOptions,
) -> Option<String> {
    removal_check(main, wt, has_remote, now, opts).err()
}

/// [`remove_blocker`] with its answer in full: `Err(reason)` when the worktree
/// must stay, or `Ok(folders)` when it may go, `folders` being the ignored
/// build folders (`node_modules/`, `target/`) that go with it, so a
/// confirmation can name them. Cheap checks on the model come first; git is
/// asked about ignored files only for a worktree that passed all of them.
fn removal_check(
    main: &Utf8Path,
    wt: &cohors_core::LinkedWorktree,
    has_remote: bool,
    now: i64,
    opts: RemoveOptions,
) -> Result<Vec<String>, String> {
    if let Some(reason) = model_blocker(main, wt, has_remote, now, opts) {
        return Err(reason);
    }
    let found = ignored_content(&wt.path)?;
    match found.refusal() {
        Some(reason) => Err(reason),
        None => Ok(found.folders),
    }
}

/// The part of the removal rule that needs only the model of the worktree.
fn model_blocker(
    main: &Utf8Path,
    wt: &cohors_core::LinkedWorktree,
    has_remote: bool,
    now: i64,
    opts: RemoveOptions,
) -> Option<String> {
    if wt.path == main {
        return Some("it is the main checkout, which is never removed".to_string());
    }
    if wt.missing {
        return Some(
            "its folder is already gone; `git worktree prune` clears the entry".to_string(),
        );
    }
    if wt.locked {
        return Some("it is locked (git worktree lock); unlock it first if it should go".into());
    }
    if wt.status.is_dirty() {
        return Some(format!(
            "it has {} that removing it would delete",
            plural(wt.status.total(), "uncommitted file", "uncommitted files")
        ));
    }
    if wt.unpushed_unique > 0 {
        return Some(format!(
            "{} on no remote, held only here",
            plural(wt.unpushed_unique, "commit is", "commits are")
        ));
    }
    if !has_remote {
        return Some(
            "the repository has no remote, so nothing in it is known to be backed up".to_string(),
        );
    }
    if wt.touched.is_some_and(|t| now - t < ACTIVE_WORKTREE_SECS) {
        return Some(format!(
            "its files changed in the last {} minutes, so an agent may be working in it",
            ACTIVE_WORKTREE_SECS / 60
        ));
    }
    // A clean worktree has no file times; its last commit is the sign an
    // agent that has just committed is still there. (Unless the caller made
    // that commit itself a moment ago: see [`RemoveOptions::just_saved`].)
    if !opts.just_saved
        && let Some(commit) = &wt.last_commit
        && now - commit.timestamp < ACTIVE_WORKTREE_SECS
    {
        return Some(format!(
            "its last commit was {} ago, so an agent may still be working in it",
            plural(
                u32::try_from((now - commit.timestamp).max(0) / 60).unwrap_or(0),
                "minute",
                "minutes"
            )
        ));
    }
    None
}

/// Folders that a build or an install fills and that the same build or
/// install fills again. When git ignores one of these, removing the worktree
/// loses nothing that cannot be remade, so it does not hold a removal back; the
/// confirmation still names it.
const REBUILDABLE_DIRS: [&str; 15] = [
    "target",
    "node_modules",
    ".venv",
    "venv",
    "dist",
    "build",
    "__pycache__",
    ".next",
    ".nuxt",
    ".gradle",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    ".turbo",
];

/// Files an operating system or an editor leaves everywhere; ignored by many
/// global ignore files, worth nothing, and not worth holding a removal back.
const JUNK_FILES: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];

/// What git ignores inside a worktree, split the way a removal judges it. Every
/// name is [`cohors_core::options::printable`]: git reads them off a disk an
/// agent or a build tool writes to, and they end up in a sentence on a terminal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IgnoredContent {
    /// Ignored folders a build or an install fills again (`node_modules/`, see
    /// [`REBUILDABLE_DIRS`]): they go with the worktree, and a confirmation
    /// names them.
    pub folders: Vec<String>,
    /// Anything else git ignores, apart from junk files an operating system
    /// leaves: a `.env`, a local settings file. It exists nowhere else, so its
    /// presence keeps the worktree.
    pub files: Vec<String>,
}

impl IgnoredContent {
    /// Why the worktree must stay, naming what is in it; `None` when only
    /// rebuildable folders (and junk) are ignored there.
    pub fn refusal(&self) -> Option<String> {
        if self.files.is_empty() {
            return None;
        }
        Some(format!(
            "it holds ignored files that git does not count as changes and that exist nowhere else ({}); removing it would delete them, so move or delete them first if it should go",
            cohors_core::options::name_list(&self.files, cohors_core::options::IGNORED_NAMES_SHOWN)
        ))
    }
}

/// What git ignores inside the worktree at `path`.
///
/// `git worktree remove` (never forced) treats a worktree as clean when
/// `git status` is empty, and ignored files do not appear in `git status`, so
/// they would be deleted with the folder: a `.env`, a local settings file,
/// anything a `.gitignore` hides and that lives nowhere else. This lists them
/// (`git ls-files --others --ignored --exclude-standard --directory`, a fully
/// ignored folder shown as one `name/` entry) and sorts them into
/// [`IgnoredContent`].
///
/// `Err(reason)` when git cannot be asked: a removal that cannot be checked
/// does not happen. This is the one listing the removal itself, its preview
/// and confirmation, and the options engine's adapter (which names the files
/// in the removal step and holds the removal back) all go by.
pub fn ignored_content(path: &Utf8Path) -> Result<IgnoredContent, String> {
    let out = run_git(
        path,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            // NUL-separated, so a name with a space or a quote is read as is.
            "-z",
        ],
    )
    .map_err(|e| format!("its ignored files could not be listed ({e}), so it is left alone"))?;
    if !out.status.success() {
        return Err(format!(
            "its ignored files could not be listed ({}), so it is left alone",
            telling_line(&out.stderr)
        ));
    }
    let listing = String::from_utf8_lossy(&out.stdout);
    let mut entries: Vec<&str> = listing.split('\0').filter(|e| !e.is_empty()).collect();
    // Git lists a folder that holds nothing but ignored content (`.claude/`
    // with only a settings file in it) as an entry of its own, and then lists
    // what is in it too. The folder is only the container: what matters is its
    // contents, each listed below it. Sorted, everything under `dir/` follows
    // `dir/` directly, so a folder is a container when the next entry is inside
    // it. (A git that lists the folder alone leaves it as it is: it counts as
    // an ignored file, and the removal stays held back.)
    entries.sort_unstable();
    let containers: Vec<bool> = entries
        .iter()
        .enumerate()
        .map(|(i, entry)| {
            entry.ends_with('/')
                && entries
                    .get(i + 1)
                    .is_some_and(|next| next.starts_with(entry))
        })
        .collect();
    let mut found = IgnoredContent::default();
    for (entry, container) in entries.into_iter().zip(containers) {
        if container {
            continue;
        }
        let last = entry
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(entry);
        if entry.ends_with('/') && REBUILDABLE_DIRS.contains(&last) {
            found.folders.push(cohors_core::options::printable(entry));
        } else if !JUNK_FILES.contains(&last) {
            found.files.push(cohors_core::options::printable(entry));
        }
    }
    Ok(found)
}

/// Remove one linked worktree: `git worktree remove <path>`, run from the
/// repository's main checkout `main`. NEVER `--force`: git itself also
/// refuses a worktree with modified or untracked files, or a locked one, so a
/// stale reading cannot make it delete work. The worktree's branch is left in
/// place, so the commits stay reachable.
///
/// Refuses with [`Outcome::Skipped`] and the reason when [`remove_blocker`]
/// finds one. `has_remote` says whether the repository has a remote; `now` is
/// Unix seconds.
pub fn remove_worktree(
    main: &Utf8Path,
    wt: &cohors_core::LinkedWorktree,
    has_remote: bool,
    label: &str,
    now: i64,
    opts: RemoveOptions,
) -> Outcome {
    let rebuildable = match removal_check(main, wt, has_remote, now, opts) {
        Ok(folders) => folders,
        Err(reason) => return Outcome::Skipped(format!("{label}: left alone, {reason}")),
    };
    // A merge or rebase paused in a clean worktree is someone's work too.
    if let Some(op) = operation_in(&wt.path) {
        return Outcome::Skipped(format!("{label}: left alone, a {op} is in progress there"));
    }
    // `git worktree remove` without --force: no flags beyond the path.
    match run_git(main, &["worktree", "remove", wt.path.as_str()]) {
        Ok(out) if out.status.success() => {
            let branch = match &wt.branch {
                cohors_core::Branch::Named(b) => format!(" (branch {b} stays)"),
                _ => String::new(),
            };
            // The ignored build folders that went with it, said once removed.
            let folders = if rebuildable.is_empty() {
                String::new()
            } else {
                format!(", with its ignored {}", rebuildable.join(", "))
            };
            Outcome::Done(format!("{label}: removed {}{branch}{folders}", wt.path))
        }
        Ok(out) => Outcome::Failed(format!(
            "{label}: git would not remove it: {}",
            telling_line(&out.stderr)
        )),
        Err(e) => Outcome::Failed(format!("{label}: {e}")),
    }
}

/// Remove each of `worktrees` (a repository's linked worktrees, or the ones a
/// call picked) that [`remove_worktree`] allows; the rest are reported as
/// left alone, with why. Says what was removed, or that there was nothing to.
pub fn remove_worktrees(
    main: &Utf8Path,
    name: &str,
    worktrees: &[cohors_core::LinkedWorktree],
    has_remote: bool,
    now: i64,
    opts: RemoveOptions,
) -> Outcome {
    let parts: Vec<Outcome> = worktrees
        .iter()
        .map(|wt| {
            remove_worktree(
                main,
                wt,
                has_remote,
                &format!("{name} worktree {}", wt.name),
                now,
                opts,
            )
        })
        .collect();
    combine(parts, format!("{name}: nothing to remove"))
}

/// The operation git is in the middle of in the checkout at `path` (a
/// linked worktree has its own), if any: the same states that keep cohors
/// from committing in a main checkout.
fn operation_in(path: &Utf8Path) -> Option<&'static str> {
    const MARKERS: [(&str, &str); 6] = [
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("BISECT_LOG", "bisect"),
    ];
    MARKERS.iter().find_map(|(marker, op)| {
        let out = run_git(path, &["rev-parse", "--git-path", marker]).ok()?;
        let rel = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!rel.is_empty() && path.join(&rel).exists()).then_some(*op)
    })
}

/// What a `push` or `commit` of a repository would do in its linked
/// worktrees, one line each, for a dry run or a confirmation to show before
/// anything moves. `included` says whether this push or commit reaches the
/// worktrees: when it does not (an agent's call without `worktrees: true`),
/// each line says what is waiting there and how to include it. Empty for
/// other verbs, or when no worktree holds work.
pub fn worktree_preview(
    verb: &str,
    worktrees: &[cohors_core::LinkedWorktree],
    included: bool,
) -> Vec<String> {
    let branch = |w: &cohors_core::LinkedWorktree| match &w.branch {
        cohors_core::Branch::Named(b) => Some(b.clone()),
        _ => None,
    };
    let left = |what: String| format!("{what}, left as is; pass worktrees: true to {verb} it too");
    worktrees
        .iter()
        .filter(|w| !w.missing)
        .filter_map(|w| match verb {
            "push" if w.unpushed > 0 => Some(match (branch(w), included) {
                (Some(b), true) => format!(
                    "worktree {}: push {} on {b} to origin",
                    w.name,
                    plural(w.unpushed, "commit", "commits")
                ),
                (Some(b), false) => left(format!(
                    "worktree {}: {} on {b} not pushed",
                    w.name,
                    plural(w.unpushed, "commit", "commits")
                )),
                (None, _) => format!("worktree {}: on no branch, cannot be pushed", w.name),
            }),
            "commit" if w.status.is_dirty() => Some(match (branch(w), included) {
                (Some(b), true) => format!(
                    "worktree {}: commit {} on {b}",
                    w.name,
                    plural(w.status.total(), "file", "files")
                ),
                (Some(b), false) => left(format!(
                    "worktree {}: {} uncommitted on {b}",
                    w.name,
                    plural(w.status.total(), "file", "files")
                )),
                (None, _) => format!("worktree {}: on no branch, cannot be committed", w.name),
            }),
            _ => None,
        })
        .collect()
}

/// One worktree's line of a removal preview: what happens to it, and whether
/// that is a folder being deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalStep {
    /// `true` when the folder would be deleted; `false` when it is left alone.
    /// A confirmation lists every step that removes, and may sum up the rest.
    pub removes: bool,
    /// The line to show: `worktree agent-a: remove the folder ...` or
    /// `worktree agent-a: left alone, <why>`.
    pub line: String,
}

/// What a `remove_worktree` of `worktrees` would do, one step each, for a dry
/// run or a confirmation to show before anything is deleted: the folder that
/// would go, or why the worktree is left. The same rule
/// ([`remove_blocker`]) the removal itself applies.
pub fn removal_steps(
    main: &Utf8Path,
    worktrees: &[cohors_core::LinkedWorktree],
    has_remote: bool,
    now: i64,
    opts: RemoveOptions,
) -> Vec<RemovalStep> {
    worktrees
        .iter()
        .map(|w| match removal_check(main, w, has_remote, now, opts) {
            Ok(rebuildable) => {
                // A worktree on no branch has no branch that stays to mention.
                let branch_note = match &w.branch {
                    cohors_core::Branch::Named(_) => "; its branch stays",
                    _ => "",
                };
                // Ignored build folders go with the folder; say which.
                let folders_note = if rebuildable.is_empty() {
                    String::new()
                } else {
                    format!("; also deletes its ignored {}", rebuildable.join(", "))
                };
                RemovalStep {
                    removes: true,
                    line: format!(
                        "worktree {}: remove the folder {} (git worktree remove{branch_note}{folders_note})",
                        w.name, w.path
                    ),
                }
            }
            Err(reason) => RemovalStep {
                removes: false,
                line: format!("worktree {}: left alone, {reason}", w.name),
            },
        })
        .collect()
}

/// [`removal_steps`] as plain lines, for a dry run's JSON.
pub fn removal_preview(
    main: &Utf8Path,
    worktrees: &[cohors_core::LinkedWorktree],
    has_remote: bool,
    now: i64,
    opts: RemoveOptions,
) -> Vec<String> {
    removal_steps(main, worktrees, has_remote, now, opts)
        .into_iter()
        .map(|step| step.line)
        .collect()
}

fn plural(n: u32, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// How many untracked files (not ignored ones) `path` holds: what a plain
/// `git stash push` leaves in the folder. Best effort: 0 when git cannot say.
///
/// A folder with a `.git` of its own inside the checkout (an agent's worktree
/// under `.claude/worktrees/`, a cloned repo) is another checkout, not a file
/// of this one: `ls-files --others` lists it as a single entry, and the scan
/// and the options engine both leave it out, so it is not counted here either.
fn untracked_files(path: &Utf8Path) -> u32 {
    let Some(out) = run_git(path, &["ls-files", "--others", "--exclude-standard", "-z"])
        .ok()
        .filter(|out| out.status.success())
    else {
        return 0;
    };
    let entries: Vec<String> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|f| !f.is_empty())
        .map(|f| String::from_utf8_lossy(f).into_owned())
        .collect();
    let nested = nested_checkouts(path, &entries).len();
    u32::try_from(entries.len().saturating_sub(nested)).unwrap_or(0)
}

/// Stash the repo's tracked changes (`git stash push`). Untracked files are
/// left alone (predictable), and the result says how many stayed, so a stash
/// asked for on a folder that holds some is never taken for a clean sweep.
/// "No local changes" is a no-op success, not a failure. Returns a short status
/// message.
pub fn stash_push(path: &Utf8Path, name: &str) -> Result<String, String> {
    let out = run_git(path, &["stash", "push"])?;
    if !out.status.success() {
        return Err(format!("stash {name}: {}", telling_line(&out.stderr)));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let left = match untracked_files(path) {
        0 => String::new(),
        n => format!(
            " ({} stayed where {} {}: a stash parks tracked changes only)",
            plural(n, "untracked file", "untracked files"),
            if n == 1 { "it" } else { "they" },
            if n == 1 { "was" } else { "were" }
        ),
    };
    if stdout.to_lowercase().contains("no local changes") {
        Ok(format!("{name}: nothing to stash{left}"))
    } else {
        Ok(format!("stashed {name}{left}"))
    }
}

/// Run an arbitrary `cmd` via the user's shell inside `path`, capturing
/// stdout/stderr and the exit code. Uses `sh -c` / `cmd /C` so the user can
/// pipe and glob as in a terminal (consistent with ADR-013's shell-out model).
/// The shell is non-interactive, so shell aliases/functions don't apply — use
/// full commands. Returns `(code, stdout, stderr)`; `code` = -1 if the process
/// could not be spawned.
pub fn run_command(path: &Utf8Path, cmd: &str) -> (i32, String, String) {
    let (shell, flag) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    };
    match Command::new(shell)
        .arg(flag)
        .arg(cmd)
        .current_dir(path.as_str())
        .output()
    {
        Ok(out) => (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ),
        Err(e) => (-1, String::new(), format!("could not run command: {e}")),
    }
}

/// Outcome of a time-bounded command run.
pub struct RunOutcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    /// The command exceeded its deadline and was killed.
    pub timed_out: bool,
}

/// Like [`run_command`], but kills the command (and reports `timed_out`) once it
/// exceeds `timeout`. Output pipes are drained on threads so a chatty command
/// can't deadlock on a full pipe, and partial output is still returned on a kill.
///
/// The deadline covers the whole *job*, not just the shell: `sleep 6; echo done`
/// and `sleep 7 & echo started` both leave work running after (or instead of)
/// the shell's own exit, and a background child keeps our output pipes open.
/// On unix the shell therefore starts in its own process group, and on timeout
/// the whole group is killed, so nothing it started outlives the run. The run
/// returns once the shell has exited *and* its output is closed, or at the
/// deadline (plus a short grace for the readers), whichever comes first.
///
/// stdin is closed (`/dev/null`): a non-interactive fleet run must never read
/// the terminal (or, under the MCP server, the JSON-RPC stream on stdin).
pub fn run_command_timeout(path: &Utf8Path, cmd: &str, timeout: std::time::Duration) -> RunOutcome {
    run_command_until(path, cmd, timeout, &INTERRUPT)
}

/// Set when the user interrupts the runs (Ctrl-C at the CLI): every running
/// job's process group is killed and its run returns at once. Because jobs run
/// in their own process groups, the terminal's SIGINT no longer reaches them by
/// itself; a front-end forwards it by setting this flag from a signal handler
/// ([`interrupt_flag`]). Nothing in this crate installs a handler.
static INTERRUPT: std::sync::LazyLock<std::sync::Arc<std::sync::atomic::AtomicBool>> =
    std::sync::LazyLock::new(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));

/// The flag that stops every running job (see [`INTERRUPT`]), for a front-end
/// to register with its signal handling.
pub fn interrupt_flag() -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    std::sync::Arc::clone(&INTERRUPT)
}

/// [`run_command_timeout`], stopping early when `stop` is set.
fn run_command_until(
    path: &Utf8Path,
    cmd: &str,
    timeout: std::time::Duration,
    stop: &std::sync::atomic::AtomicBool,
) -> RunOutcome {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let (shell, flag) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    };
    let mut command = Command::new(shell);
    command
        .arg(flag)
        .arg(cmd)
        .current_dir(path.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // `process_group(0)` makes the shell the leader of a new process group whose
    // id is the shell's pid; everything it spawns joins that group unless it
    // asks otherwise. That is what lets a timeout kill grandchildren too.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            return RunOutcome {
                code: -1,
                stdout: String::new(),
                stderr: format!("could not run command: {e}"),
                timed_out: false,
            };
        }
    };

    let (out_buf, out_reader) = drain(child.stdout.take());
    let (err_buf, err_reader) = drain(child.stderr.take());
    let readers_done = || out_reader.is_finished() && err_reader.is_finished();

    let start = Instant::now();
    let mut exit: Option<i32> = None;
    let mut timed_out = false;
    let mut interrupted = false;
    loop {
        if exit.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => exit = Some(status.code().unwrap_or(-1)),
                Ok(None) => {}
                Err(_) => exit = Some(-1),
            }
        }
        if exit.is_some() && readers_done() {
            break;
        }
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            interrupted = true;
            kill_job(&mut child);
            break;
        }
        if start.elapsed() >= timeout {
            timed_out = true;
            kill_job(&mut child);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // After a kill the readers see EOF almost at once. Give them a short grace,
    // but never block on them: a process that escaped the group (it called
    // `setsid`, say) could hold the pipe open indefinitely. We then take
    // whatever output arrived and leave the reader threads to finish on their own.
    let grace = Instant::now();
    while !readers_done() && grace.elapsed() < Duration::from_millis(500) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let take = |buf: &std::sync::Arc<std::sync::Mutex<Vec<u8>>>| {
        let bytes = buf.lock().map(|b| b.clone()).unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let mut stderr = take(&err_buf);
    if interrupted {
        // 130: the shell's status for a run ended by SIGINT.
        stderr.push_str("interrupted\n");
    }
    RunOutcome {
        code: match (timed_out, interrupted) {
            (true, _) => -1,
            (_, true) => 130,
            _ => exit.unwrap_or(-1),
        },
        stdout: take(&out_buf),
        stderr,
        timed_out,
    }
}

/// Read `pipe` to EOF on a thread, appending into a shared buffer so the caller
/// can take partial output without joining the thread.
fn drain<R: std::io::Read + Send + 'static>(
    pipe: Option<R>,
) -> (
    std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    std::thread::JoinHandle<()>,
) {
    let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = std::sync::Arc::clone(&buf);
    let handle = std::thread::spawn(move || {
        let Some(mut pipe) = pipe else { return };
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => match sink.lock() {
                    Ok(mut b) => b.extend_from_slice(&chunk[..n]),
                    Err(_) => break,
                },
            }
        }
    });
    (buf, handle)
}

/// Kill a timed-out run and everything it started, then reap the shell.
///
/// On unix the shell leads its own process group (see [`run_command_timeout`]),
/// so `kill -s KILL -- -<pgid>` takes down the shell *and* its grandchildren.
/// The crates forbid `unsafe`, so rather than calling `killpg` through `libc`
/// this runs the standard `kill` utility. `child.kill()` follows as a fallback
/// (and is the whole story on Windows, unchanged).
fn kill_job(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-s", "KILL", "--", &format!("-{}", child.id())])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The most telling line of git's stderr, for an error message.
///
/// Not simply the first line: a push always opens with `To <remote-url>`, and
/// many failures lead with `hint:` lines before the verdict. So prefer, in
/// order: a `fatal:` line or a `!` ref-status line (`! [rejected] main -> main
/// (fetch first)`), then an `error:` line, then any other line, and only then
/// `hint:` / `To …` lines. Ties go to the earliest line. Runs of whitespace are
/// collapsed (git pads its ref-status columns).
fn telling_line(bytes: &[u8]) -> String {
    let rank = |line: &str| -> u8 {
        if line.starts_with("fatal:") || line.starts_with('!') {
            0
        } else if line.starts_with("error:") {
            1
        } else if line.starts_with("hint:") || line.starts_with("To ") {
            3
        } else {
            2
        }
    };
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        // `min_by_key` returns the *first* of equally ranked lines.
        .min_by_key(|l| rank(l))
        // One plain line: git's own words can carry a file name, and a name
        // is somebody else's text on its way to a terminal.
        .map(|l| {
            cohors_core::options::printable(&l.split_whitespace().collect::<Vec<_>>().join(" "))
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telling_line_skips_blank_lines_and_falls_back_to_the_first() {
        assert_eq!(telling_line(b"\n  hello \nworld"), "hello");
        assert_eq!(telling_line(b""), "");
    }

    /// A push's stderr opens with `To <url>`; the reason is the `!` line, and the
    /// verdict of a failed `pull --ff-only` is the `fatal:` line after the hints.
    #[test]
    fn telling_line_prefers_the_reason_over_to_url_and_hints() {
        let push = b"To /tmp/remote.git\n ! [remote rejected]   main -> main (pre-receive hook declined)\nerror: failed to push some refs to '/tmp/remote.git'\n";
        assert_eq!(
            telling_line(push),
            "! [remote rejected] main -> main (pre-receive hook declined)"
        );
        let pull = b"hint: Diverging branches can't be fast-forwarded, you need to either:\nhint:\nhint: \tgit merge --no-ff\nfatal: Not possible to fast-forward, aborting.\n";
        assert_eq!(
            telling_line(pull),
            "fatal: Not possible to fast-forward, aborting."
        );
        let fetch = b"fatal: 'origin' does not appear to be a git repository\nfatal: Could not read from remote repository.\n";
        assert_eq!(
            telling_line(fetch),
            "fatal: 'origin' does not appear to be a git repository"
        );
    }

    /// Only "the remote has commits you lack" means "pull first"; a hook or
    /// branch protection refusing the push (`[remote rejected]`) does not.
    #[test]
    fn rejected_as_behind_is_only_the_pull_first_case() {
        assert!(rejected_as_behind(
            b"To x\n ! [rejected]        main -> main (fetch first)\nerror: failed to push some refs to 'x'\n"
        ));
        assert!(rejected_as_behind(
            b"To x\n ! [rejected]        main -> main (non-fast-forward)\n"
        ));
        assert!(!rejected_as_behind(
            b"To x\n ! [remote rejected] main -> main (pre-receive hook declined)\n"
        ));
    }

    /// The real case from review: the remote moved on (another clone pushed), so
    /// our push is rejected. The message must say so and point at pulling, not
    /// echo git's first stderr line (`To <remote-url>`).
    #[test]
    fn rejected_push_says_rejected_and_pull_first_not_the_remote_url() {
        use std::process::Command;
        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let bare = root.join("remote.git");
        let work = root.join("work");
        let other = root.join("other");
        let git = |dir: &Utf8Path, args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir.as_str())
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        let ok = |args: &[&str]| {
            let out = Command::new("git").args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        ok(&["init", "--bare", bare.as_str()]);
        ok(&["init", "-b", "main", work.as_str()]);
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "Tester"]);
        git(&work, &["remote", "add", "origin", bare.as_str()]);
        std::fs::write(work.join("a.txt"), "1").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-m", "one"]);
        git(&work, &["push", "-u", "origin", "main"]);

        // A second clone pushes a commit `work` has never seen…
        ok(&["clone", "-q", "-b", "main", bare.as_str(), other.as_str()]);
        git(&other, &["config", "user.email", "o@example.com"]);
        git(&other, &["config", "user.name", "Other"]);
        std::fs::write(other.join("b.txt"), "from other").unwrap();
        git(&other, &["add", "."]);
        git(&other, &["commit", "-m", "theirs"]);
        git(&other, &["push", "origin", "main"]);

        // …while `work` commits on top of the old tip: the histories diverge.
        std::fs::write(work.join("a.txt"), "2").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-m", "ours"]);

        let err = push(&work, "work").unwrap_err();
        assert_eq!(err, "push work: rejected (pull first)");
        assert!(!err.contains("To "), "leaked the remote URL line: {err}");

        // Same for the named-branch variant.
        let err = push_branch(&work, "work", "main", false).unwrap_err();
        assert_eq!(err, "push work (main): rejected (pull first)");
    }

    #[cfg(unix)]
    #[test]
    fn once_told_git_is_set_up_to_never_ask_on_the_terminal() {
        let env_of = |command: &Command, name: &str| {
            command
                .get_envs()
                .find(|(key, _)| *key == std::ffi::OsStr::new(name))
                .and_then(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
        };
        // A one-off command at a terminal: nothing is changed.
        let plain = git_command(Utf8Path::new("/repo"), &["fetch"]);
        assert_eq!(env_of(&plain, "GIT_TERMINAL_PROMPT"), None);

        never_prompt();
        let quiet = git_command(Utf8Path::new("/repo"), &["fetch"]);
        assert_eq!(env_of(&quiet, "GIT_TERMINAL_PROMPT").as_deref(), Some("0"));
        assert_eq!(
            env_of(&quiet, "SSH_ASKPASS_REQUIRE").as_deref(),
            Some("force")
        );
        // The arguments are untouched.
        let args: Vec<_> = quiet
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["-C", "/repo", "fetch"]);
    }

    #[test]
    fn run_command_captures_exit_and_output() {
        let dir = camino::Utf8PathBuf::from_path_buf(std::env::temp_dir())
            .expect("temp dir is valid UTF-8");
        let (code, out, err) = run_command(&dir, "printf hi; printf oops 1>&2; exit 3");
        assert_eq!(code, 3);
        assert_eq!(out, "hi");
        assert_eq!(err, "oops");
    }

    #[cfg(unix)]
    #[test]
    fn run_command_timeout_completes_fast_command() {
        let dir = camino::Utf8PathBuf::from_path_buf(std::env::temp_dir()).unwrap();
        let r = run_command_timeout(&dir, "printf hi; exit 0", std::time::Duration::from_secs(5));
        assert!(!r.timed_out);
        assert_eq!(r.code, 0);
        assert_eq!(r.stdout, "hi");
    }

    #[cfg(unix)]
    #[test]
    fn run_command_timeout_kills_a_hang() {
        let dir = camino::Utf8PathBuf::from_path_buf(std::env::temp_dir()).unwrap();
        let r = run_command_timeout(&dir, "sleep 30", std::time::Duration::from_millis(300));
        assert!(r.timed_out);
    }

    /// A commit that would sweep in a secret is refused before anything is
    /// staged; asking for it on purpose still works; `staged_only` commits just
    /// the index.
    #[test]
    fn commit_refuses_secrets_and_can_commit_only_the_index() {
        use std::process::Command;
        let tmp = tempfile::tempdir().unwrap();
        let dir = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir.as_str())
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "T"]);
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        std::fs::write(dir.join(".env"), "API_KEY=x").unwrap();

        let refused = commit(&dir, "app", "wip").unwrap_err();
        assert!(
            refused.contains("refused") && refused.contains(".env"),
            "{refused}"
        );
        assert_eq!(
            git(&["diff", "--cached", "--name-only"]),
            "",
            "nothing was staged"
        );

        // Only the index: stage a.txt by hand, the .env stays out.
        git(&["add", "a.txt"]);
        let staged = CommitOptions {
            staged_only: true,
            ..Default::default()
        };
        assert_eq!(
            commit_with(&dir, "app", "add a", staged),
            Ok("committed app".into())
        );
        assert_eq!(git(&["show", "--name-only", "--format=", "HEAD"]), "a.txt");

        // On purpose, it goes in.
        let anyway = CommitOptions {
            allow_secrets: true,
            ..Default::default()
        };
        assert_eq!(
            commit_with(&dir, "app", "env", anyway),
            Ok("committed app".into())
        );
        assert_eq!(
            commit(&dir, "app", "   ").unwrap_err(),
            "commit app: the message is empty"
        );
    }

    #[test]
    fn paths_to_commit_lists_untracked_files_and_renames_once() {
        use std::process::Command;
        let tmp = tempfile::tempdir().unwrap();
        let dir = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir.as_str())
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "T"]);
        std::fs::write(dir.join("old.txt"), "x").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "one"]);
        git(&["mv", "old.txt", "new.txt"]);
        std::fs::create_dir_all(dir.join("keys")).unwrap();
        std::fs::write(dir.join("keys/id_rsa"), "k").unwrap();
        let mut paths = paths_to_commit(&dir, false).unwrap();
        paths.sort();
        assert_eq!(paths, ["keys/id_rsa", "new.txt"]);
        assert_eq!(secret_paths(&paths), ["keys/id_rsa"]);
    }

    /// Ctrl-C at the CLI sets the interrupt flag: the running job (here a
    /// compound command) is killed at once rather than at its timeout.
    #[cfg(unix)]
    #[test]
    fn an_interrupt_stops_a_run_at_once() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        let stop = std::sync::atomic::AtomicBool::new(false);
        let started = std::time::Instant::now();
        let r = std::thread::scope(|scope| {
            let run = scope.spawn(|| {
                run_command_until(
                    &dir,
                    "sleep 5; echo x",
                    std::time::Duration::from_secs(30),
                    &stop,
                )
            });
            std::thread::sleep(std::time::Duration::from_millis(300));
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            run.join().unwrap()
        });
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        assert_eq!(r.code, 130);
        assert!(!r.timed_out);
        assert!(r.stderr.contains("interrupted"));
        assert!(!r.stdout.contains('x'), "the rest of the job never ran");
    }

    /// A compound command keeps the shell alive as a parent of `sleep`; killing
    /// only `sh` would leave `sleep` holding our pipes until it finished. The
    /// timeout must stop the whole job promptly.
    #[cfg(unix)]
    #[test]
    fn run_command_timeout_stops_a_compound_command() {
        let dir = camino::Utf8PathBuf::from_path_buf(std::env::temp_dir()).unwrap();
        let start = std::time::Instant::now();
        let r = run_command_timeout(&dir, "sleep 5; echo x", std::time::Duration::from_secs(1));
        let elapsed = start.elapsed();
        assert!(r.timed_out);
        assert_eq!(r.code, -1);
        assert!(!r.stdout.contains('x'), "the command ran to the end");
        assert!(
            elapsed < std::time::Duration::from_secs(3),
            "took {elapsed:?}"
        );
    }

    /// A background child (`… &`) outlives the shell and keeps the output pipes
    /// open. The run must still return at the deadline with what was printed,
    /// and must not leave the background job running after it returns.
    #[cfg(unix)]
    #[test]
    fn run_command_timeout_kills_background_children_too() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let start = std::time::Instant::now();
        let r = run_command_timeout(
            dir,
            "(sleep 2; touch leaked) & echo started",
            std::time::Duration::from_millis(300),
        );
        let elapsed = start.elapsed();
        assert!(
            elapsed < std::time::Duration::from_millis(1500),
            "took {elapsed:?}"
        );
        assert!(r.timed_out);
        assert_eq!(r.stdout.trim(), "started");
        // Had the background job survived, it would create the file by now.
        std::thread::sleep(std::time::Duration::from_millis(2200));
        assert!(
            !dir.join("leaked").exists(),
            "background job outlived the run"
        );
    }

    /// `push` succeeds against a configured (local, offline) upstream. Exercises
    /// the happy path without touching the network.
    #[test]
    fn push_succeeds_to_a_configured_local_remote() {
        use std::process::Command;
        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let bare = root.join("remote.git");
        let work = root.join("work");
        let git = |dir: &Utf8Path, args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir.as_str())
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {:?}", out);
        };
        Command::new("git")
            .args(["init", "--bare", bare.as_str()])
            .output()
            .unwrap();
        Command::new("git")
            .args(["init", "-b", "main", work.as_str()])
            .output()
            .unwrap();
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "Tester"]);
        git(&work, &["remote", "add", "origin", bare.as_str()]);
        std::fs::write(work.join("a.txt"), "1").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-m", "one"]);
        git(&work, &["push", "-u", "origin", "main"]);
        // A new commit, then push it through our action.
        std::fs::write(work.join("a.txt"), "2").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-m", "two"]);

        let res = push(&work, "work");
        assert_eq!(res, Ok("pushed work".to_string()));
    }

    /// A branch that was never pushed has no upstream; `push` publishes it
    /// (`-u origin HEAD`) rather than skipping the work most at risk.
    #[test]
    fn push_publishes_a_branch_that_has_no_upstream() {
        use std::process::Command;
        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let bare = root.join("remote.git");
        let work = root.join("work");
        let git = |dir: &Utf8Path, args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir.as_str())
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {:?}", out);
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        Command::new("git")
            .args(["init", "--bare", bare.as_str()])
            .output()
            .unwrap();
        Command::new("git")
            .args(["init", "-b", "feature", work.as_str()])
            .output()
            .unwrap();
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "Tester"]);
        git(&work, &["remote", "add", "origin", bare.as_str()]);
        std::fs::write(work.join("a.txt"), "1").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-m", "one"]);

        let res = push(&work, "work");
        assert_eq!(res, Ok("published work (new branch on origin)".to_string()));
        // The remote has the branch, and the local branch now tracks it.
        // `--git-dir` names the bare remote outright: `-C` into a bare repo is
        // refused where git runs with `safe.bareRepository=explicit`.
        let git_dir = format!("--git-dir={bare}");
        assert_eq!(
            git(root, &[&git_dir, "rev-parse", "refs/heads/feature"]),
            git(&work, &["rev-parse", "HEAD"])
        );
        assert_eq!(
            git(&work, &["rev-parse", "--abbrev-ref", "feature@{upstream}"]),
            "origin/feature"
        );
    }

    /// `push_branch` pushes a branch that is *not* checked out, setting upstream on
    /// a never-pushed branch. The bare remote gains the ref without a checkout.
    #[test]
    fn push_branch_pushes_a_non_current_branch() {
        use std::process::Command;
        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let bare = root.join("remote.git");
        let work = root.join("work");
        let git = |dir: &Utf8Path, args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir.as_str())
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {:?}", out);
        };
        Command::new("git")
            .args(["init", "--bare", bare.as_str()])
            .output()
            .unwrap();
        Command::new("git")
            .args(["init", "-b", "main", work.as_str()])
            .output()
            .unwrap();
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "Tester"]);
        git(&work, &["remote", "add", "origin", bare.as_str()]);
        std::fs::write(work.join("a.txt"), "1").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-m", "one"]);
        git(&work, &["push", "-u", "origin", "main"]);
        // A feature branch with its own commit, then back to main so it isn't current.
        git(&work, &["checkout", "-b", "feat"]);
        std::fs::write(work.join("b.txt"), "2").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-m", "feat work"]);
        git(&work, &["checkout", "main"]);

        let res = push_branch(&work, "work", "feat", true);
        assert_eq!(res, Ok("pushed work (feat)".to_string()));
        // `--git-dir`, not `-C`: see push_publishes_a_branch_that_has_no_upstream.
        let refs = Command::new("git")
            .arg(format!("--git-dir={bare}"))
            .args(["branch", "--list"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&refs.stdout).contains("feat"));
    }

    /// `commit` stages tracked + untracked and commits; a second call with a
    /// clean tree reports "nothing to commit" as a no-op success.
    #[test]
    fn commit_stages_then_reports_nothing_to_commit() {
        use std::process::Command;
        let tmp = tempfile::tempdir().unwrap();
        let work = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(work.as_str())
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        Command::new("git")
            .args(["init", "-b", "main", work.as_str()])
            .output()
            .unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "Tester"]);
        std::fs::write(work.join("a.txt"), "1").unwrap();

        // First commit stages the new (untracked) file and commits it.
        assert_eq!(
            commit(work, "work", "snap"),
            Ok("committed work".to_string())
        );
        // Nothing changed since: a benign no-op, not an error.
        assert_eq!(
            commit(work, "work", "snap again"),
            Ok("work: nothing to commit".to_string())
        );
    }

    /// A repo the way an agent leaves one: a remote, a main checkout that is
    /// in sync, and a linked worktree under `.claude/worktrees/agent-a` on its
    /// own branch, holding one commit that is on no remote and one
    /// uncommitted file. `.claude/` is not ignored, the case that used to
    /// commit the worktree into main as a gitlink.
    struct AgentRepo {
        _tmp: tempfile::TempDir,
        bare: camino::Utf8PathBuf,
        main: camino::Utf8PathBuf,
        wt: camino::Utf8PathBuf,
    }

    fn git_in(dir: &Utf8Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.as_str())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn agent_repo() -> AgentRepo {
        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        let bare = root.join("remote.git");
        let main = root.join("shop");
        std::process::Command::new("git")
            .args(["init", "-q", "--bare", bare.as_str()])
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["init", "-q", "-b", "main", main.as_str()])
            .output()
            .unwrap();
        for (k, v) in [("user.email", "t@example.com"), ("user.name", "Tester")] {
            git_in(&main, &["config", k, v]);
        }
        git_in(&main, &["remote", "add", "origin", bare.as_str()]);
        std::fs::write(main.join("a.txt"), "1").unwrap();
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-q", "-m", "one"]);
        git_in(&main, &["push", "-q", "-u", "origin", "main"]);
        let wt = main.join(".claude/worktrees/agent-a");
        git_in(
            &main,
            &["worktree", "add", "-q", "-b", "agent/a", wt.as_str()],
        );
        std::fs::write(wt.join("b.txt"), "2").unwrap();
        git_in(&wt, &["add", "."]);
        git_in(&wt, &["commit", "-q", "-m", "agent work"]);
        std::fs::write(wt.join("c.txt"), "3").unwrap();
        AgentRepo {
            _tmp: tmp,
            bare,
            main,
            wt,
        }
    }

    fn linked(
        wt: &Utf8Path,
        branch: cohors_core::Branch,
        unpushed: u32,
        files: u32,
        touched: Option<i64>,
    ) -> cohors_core::LinkedWorktree {
        cohors_core::LinkedWorktree {
            name: "agent-a".into(),
            path: wt.to_path_buf(),
            branch,
            status: cohors_core::WorktreeStatus {
                untracked: files,
                ..Default::default()
            },
            unpushed,
            unpushed_unique: unpushed,
            last_commit: None,
            touched,
            locked: false,
            missing: false,
            upstream: None,
        }
    }

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn a_push_sends_the_worktree_branch_and_says_so() {
        let r = agent_repo();
        let named = cohors_core::Branch::Named("agent/a".into());
        let res = push_repo(&r.main, "shop", &[linked(&r.wt, named, 1, 1, None)]);
        // Main was in sync, so only the worktree is named.
        assert_eq!(
            res,
            Outcome::Done("published shop worktree agent-a (new branch on origin)".into())
        );
        let branches = std::process::Command::new("git")
            .arg(format!("--git-dir={}", r.bare))
            .args(["branch", "--list"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&branches.stdout).contains("agent/a"));
        // Nothing left: said, not "pushed".
        assert_eq!(
            push_repo(&r.main, "shop", &[]),
            Outcome::Done("shop: nothing to push".into())
        );
    }

    #[test]
    fn a_worktree_on_no_branch_is_reported_not_pushed() {
        let r = agent_repo();
        let detached = cohors_core::Branch::Detached("abc1234".into());
        let res = push_repo(&r.main, "shop", &[linked(&r.wt, detached, 1, 0, None)]);
        let Outcome::Failed(err) = res else {
            panic!("a detached worktree cannot be pushed: {res:?}");
        };
        assert!(
            err.contains("worktree agent-a: 1 commit on no branch"),
            "{err}"
        );
    }

    #[test]
    fn a_commit_lands_in_the_worktree_and_never_as_a_gitlink_in_main() {
        let r = agent_repo();
        std::fs::write(r.main.join("d.txt"), "4").unwrap();
        let named = cohors_core::Branch::Named("agent/a".into());
        let wts = [linked(&r.wt, named, 1, 1, Some(NOW - 3600))];
        let res = commit_repo(&r.main, "shop", "wip", CommitOptions::default(), &wts, NOW);
        // Main's part does not repeat that the worktree was left out: the next
        // part commits it.
        assert_eq!(
            res,
            Outcome::Done("committed shop; committed shop worktree agent-a".into())
        );
        // Main's commit holds d.txt and no pointer to another checkout.
        let tree = git_in(&r.main, &["ls-tree", "-r", "HEAD"]);
        assert!(tree.contains("d.txt"), "{tree}");
        assert!(!tree.contains("160000"), "a gitlink was committed: {tree}");
        // The agent's file is committed on the agent's branch.
        assert!(git_in(&r.wt, &["ls-tree", "-r", "--name-only", "agent/a"]).contains("c.txt"));
        assert_eq!(git_in(&r.wt, &["status", "--porcelain"]), "");

        // Any other checkout inside (a cloned repo) is left out, and said so.
        let clone = r.main.join("vendor/lib");
        std::process::Command::new("git")
            .args(["init", "-q", clone.as_str()])
            .output()
            .unwrap();
        std::fs::write(clone.join("x.txt"), "x").unwrap();
        std::fs::write(r.main.join("e.txt"), "5").unwrap();
        let named = cohors_core::Branch::Named("agent/a".into());
        let clean = [linked(&r.wt, named, 0, 0, None)];
        let res = commit_repo(
            &r.main,
            "shop",
            "more",
            CommitOptions::default(),
            &clean,
            NOW,
        );
        assert_eq!(
            res,
            Outcome::Done("committed shop (left out vendor/lib, a separate checkout)".into())
        );
        assert!(!git_in(&r.main, &["ls-tree", "-r", "HEAD"]).contains("160000"));
    }

    #[test]
    fn a_worktree_changed_minutes_ago_is_left_alone_and_is_skipped_not_done() {
        let r = agent_repo();
        let named = cohors_core::Branch::Named("agent/a".into());
        let wts = [linked(&r.wt, named, 1, 1, Some(NOW - 60))];
        let res = commit_repo(&r.main, "shop", "wip", CommitOptions::default(), &wts, NOW);
        // Nothing was committed anywhere, so it is not "ok": it is skipped.
        assert!(res.is_skipped(), "{res:?}");
        assert!(
            res.message().contains("worktree agent-a: left alone"),
            "{res:?}"
        );
        assert!(git_in(&r.wt, &["status", "--porcelain"]).contains("c.txt"));
    }

    #[test]
    fn a_main_commit_beside_a_skipped_worktree_is_done_and_says_what_was_left() {
        let r = agent_repo();
        std::fs::write(r.main.join("d.txt"), "4").unwrap();
        let named = cohors_core::Branch::Named("agent/a".into());
        let wts = [linked(&r.wt, named, 1, 1, Some(NOW - 60))];
        let res = commit_repo(&r.main, "shop", "wip", CommitOptions::default(), &wts, NOW);
        // The main checkout was committed, so the repo did something; the
        // worktree is still named as left.
        assert!(res.is_done(), "{res:?}");
        assert!(res.message().contains("committed shop;"), "{res:?}");
        assert!(res.message().contains("left alone"), "{res:?}");
    }

    #[test]
    fn a_worktree_in_trouble_or_of_unknown_age_is_left_alone() {
        let r = agent_repo();
        let named = || cohors_core::Branch::Named("agent/a".into());
        let commit = |wt: cohors_core::LinkedWorktree| {
            commit_repo(&r.main, "shop", "wip", CommitOptions::default(), &[wt], NOW)
        };
        // Conflicts to resolve.
        let mut conflicted = linked(&r.wt, named(), 1, 1, Some(NOW - 3600));
        conflicted.status.conflicted = 1;
        let res = commit(conflicted);
        assert!(res.is_skipped() && res.message().contains("left alone, it has conflicts"));
        // A change time that could not be read: fail closed.
        let res = commit(linked(&r.wt, named(), 1, 1, None));
        assert!(res.is_skipped());
        assert!(
            res.message()
                .contains("left alone, its files may have changed")
        );
        // A merge in progress in that worktree (its own git folder).
        let marker = git_in(&r.wt, &["rev-parse", "--git-path", "MERGE_HEAD"]);
        std::fs::write(
            r.wt.join(marker.trim()),
            "0000000000000000000000000000000000000000\n",
        )
        .unwrap();
        let res = commit(linked(&r.wt, named(), 1, 1, Some(NOW - 3600)));
        assert!(res.is_skipped() && res.message().contains("a merge is in progress"));
        // Nothing was committed in the worktree by any of these.
        assert!(git_in(&r.wt, &["status", "--porcelain"]).contains("c.txt"));
    }

    #[test]
    fn the_preview_names_what_a_push_or_commit_does_in_each_worktree() {
        let named = cohors_core::Branch::Named("agent/a".into());
        let detached = cohors_core::Branch::Detached("abc1234".into());
        let wts = [
            linked(
                Utf8Path::new("/r/.claude/worktrees/agent-a"),
                named,
                2,
                3,
                None,
            ),
            linked(
                Utf8Path::new("/r/.claude/worktrees/agent-b"),
                detached,
                1,
                0,
                None,
            ),
        ];
        assert_eq!(
            worktree_preview("push", &wts, true),
            [
                "worktree agent-a: push 2 commits on agent/a to origin",
                "worktree agent-a: on no branch, cannot be pushed"
            ]
        );
        assert_eq!(
            worktree_preview("commit", &wts, true),
            ["worktree agent-a: commit 3 files on agent/a"]
        );
        assert!(worktree_preview("fetch", &wts, true).is_empty());
        // Not included (an agent that did not opt in): says what waits there
        // and how to include it.
        assert_eq!(
            worktree_preview("push", &wts[..1], false),
            [
                "worktree agent-a: 2 commits on agent/a not pushed, left as is; pass worktrees: true to push it too"
            ]
        );
    }

    // ── remove_worktree ─────────────────────────────────────────────────────

    /// The agent fixture with everything saved: its branch pushed and its
    /// loose file gone, so the worktree is clean and on a remote.
    fn saved_repo() -> AgentRepo {
        let r = agent_repo();
        git_in(&r.wt, &["push", "-q", "-u", "origin", "agent/a"]);
        std::fs::remove_file(r.wt.join("c.txt")).unwrap();
        assert_eq!(git_in(&r.wt, &["status", "--porcelain"]), "");
        r
    }

    /// The model of the saved worktree: clean, nothing unpushed.
    fn saved(r: &AgentRepo) -> cohors_core::LinkedWorktree {
        linked(
            &r.wt,
            cohors_core::Branch::Named("agent/a".into()),
            0,
            0,
            None,
        )
    }

    #[test]
    fn a_clean_pushed_worktree_is_removed_and_its_branch_stays() {
        let r = saved_repo();
        let res = remove_worktree(
            &r.main,
            &saved(&r),
            true,
            "shop worktree agent-a",
            NOW,
            RemoveOptions::default(),
        );
        assert!(res.is_done(), "{res:?}");
        assert!(res.message().contains("removed"), "{res:?}");
        assert!(res.message().contains("branch agent/a stays"), "{res:?}");
        assert!(!r.wt.exists(), "the folder should be gone");
        // The branch, and so every commit on it, is still there.
        assert!(git_in(&r.main, &["branch", "--list", "agent/a"]).contains("agent/a"));
        assert!(!git_in(&r.main, &["worktree", "list"]).contains("agent-a"));
    }

    #[test]
    fn a_worktree_is_refused_unless_nothing_in_it_is_lost() {
        let r = saved_repo();
        let named = || cohors_core::Branch::Named("agent/a".into());
        let refuse = |wt: cohors_core::LinkedWorktree, has_remote: bool, why: &str| {
            let res = remove_worktree(
                &r.main,
                &wt,
                has_remote,
                "shop worktree agent-a",
                NOW,
                RemoveOptions::default(),
            );
            assert!(res.is_skipped(), "{why}: {res:?}");
            assert!(res.message().contains(why), "{why}: {res:?}");
            assert!(r.wt.exists(), "{why}: the folder must stay");
        };
        // Uncommitted files.
        refuse(
            linked(&r.wt, named(), 0, 2, None),
            true,
            "2 uncommitted files",
        );
        // Commits that only it holds.
        refuse(
            linked(&r.wt, named(), 3, 0, None),
            true,
            "3 commits are on no remote",
        );
        // No remote to say anything is backed up.
        refuse(saved(&r), false, "no remote");
        // Locked.
        let mut locked = saved(&r);
        locked.locked = true;
        refuse(locked, true, "locked");
        // Its folder is already gone.
        let mut gone = saved(&r);
        gone.missing = true;
        refuse(gone, true, "already gone");
        // An agent working in it: files changed minutes ago, or a commit just made.
        let mut busy = saved(&r);
        busy.touched = Some(NOW - 60);
        refuse(busy, true, "may be working in it");
        let mut fresh = saved(&r);
        fresh.last_commit = Some(cohors_core::CommitMeta {
            short_id: "abc1234".into(),
            author: "agent".into(),
            timestamp: NOW - 120,
            summary: "wip".into(),
        });
        refuse(fresh, true, "last commit was 2 minutes ago");
        // The main checkout is never removed, however clean.
        let mut main = saved(&r);
        main.path = r.main.clone();
        let res = remove_worktree(&r.main, &main, true, "shop", NOW, RemoveOptions::default());
        assert!(
            res.is_skipped() && res.message().contains("main checkout"),
            "{res:?}"
        );
        assert!(r.main.join("a.txt").exists());
    }

    #[test]
    fn git_itself_refuses_a_worktree_that_changed_after_it_was_read() {
        // The model says clean, but a file appeared since: git's own check
        // stops the removal, since cohors never passes --force.
        let r = saved_repo();
        std::fs::write(r.wt.join("late.txt"), "new work").unwrap();
        let res = remove_worktree(
            &r.main,
            &saved(&r),
            true,
            "shop worktree agent-a",
            NOW,
            RemoveOptions::default(),
        );
        let Outcome::Failed(message) = &res else {
            panic!("git should have refused: {res:?}");
        };
        assert!(message.contains("git would not remove it"), "{message}");
        assert!(r.wt.join("late.txt").exists(), "the file must survive");
    }

    #[test]
    fn a_merge_paused_in_a_clean_worktree_is_left_alone() {
        let r = saved_repo();
        let marker = git_in(&r.wt, &["rev-parse", "--git-path", "MERGE_HEAD"]);
        std::fs::write(
            r.wt.join(marker.trim()),
            "0000000000000000000000000000000000000000\n",
        )
        .unwrap();
        let res = remove_worktree(
            &r.main,
            &saved(&r),
            true,
            "shop worktree agent-a",
            NOW,
            RemoveOptions::default(),
        );
        assert!(res.is_skipped(), "{res:?}");
        assert!(res.message().contains("a merge is in progress"), "{res:?}");
        assert!(r.wt.exists());
    }

    /// Make git ignore `patterns` in every worktree of the fixture, without
    /// touching a tracked file: `.git/info/exclude` lives in the common git
    /// directory, so it applies to the linked worktree too and keeps its
    /// `git status` empty (which is exactly why ignored files are dangerous).
    fn ignore_in_every_worktree(r: &AgentRepo, patterns: &[&str]) {
        let exclude = r.main.join(".git/info/exclude");
        let mut text = std::fs::read_to_string(&exclude).unwrap_or_default();
        for p in patterns {
            text.push_str(p);
            text.push('\n');
        }
        std::fs::write(&exclude, text).unwrap();
    }

    #[test]
    fn an_ignored_file_that_lives_nowhere_else_keeps_a_clean_worktree_in_place() {
        let r = saved_repo();
        ignore_in_every_worktree(&r, &[".env", "node_modules/"]);
        std::fs::write(r.wt.join(".env"), "API_KEY=secret\n").unwrap();
        std::fs::create_dir_all(r.wt.join("node_modules/pkg")).unwrap();
        std::fs::write(r.wt.join("node_modules/pkg/index.js"), "x").unwrap();
        // The trap: git calls this worktree clean, so the model does too.
        assert_eq!(git_in(&r.wt, &["status", "--porcelain"]), "");

        let res = remove_worktree(
            &r.main,
            &saved(&r),
            true,
            "shop worktree agent-a",
            NOW,
            RemoveOptions::default(),
        );
        assert!(res.is_skipped(), "{res:?}");
        assert!(res.message().contains(".env"), "{res:?}");
        assert!(res.message().contains("nowhere else"), "{res:?}");
        // Nothing was deleted, not the secret and not the folder.
        assert!(r.wt.join(".env").exists(), "the ignored file must survive");
        assert!(r.wt.exists());

        // The preview and the confirmation say the same, by the same rule.
        let steps = removal_steps(&r.main, &[saved(&r)], true, NOW, RemoveOptions::default());
        assert!(!steps[0].removes, "{steps:?}");
        assert!(steps[0].line.contains(".env"), "{}", steps[0].line);
        assert!(remove_blocker(&r.main, &saved(&r), true, NOW, RemoveOptions::default()).is_some());
    }

    #[test]
    fn ignored_build_folders_do_not_hold_a_removal_back_but_are_named() {
        let r = saved_repo();
        ignore_in_every_worktree(&r, &["node_modules/", "target/", ".DS_Store"]);
        std::fs::create_dir_all(r.wt.join("node_modules/pkg")).unwrap();
        std::fs::write(r.wt.join("node_modules/pkg/index.js"), "x").unwrap();
        std::fs::create_dir_all(r.wt.join("target/debug")).unwrap();
        std::fs::write(r.wt.join("target/debug/app"), "bin").unwrap();
        // Junk the operating system leaves is not worth a word either.
        std::fs::write(r.wt.join(".DS_Store"), "junk").unwrap();
        assert_eq!(git_in(&r.wt, &["status", "--porcelain"]), "");

        let steps = removal_steps(&r.main, &[saved(&r)], true, NOW, RemoveOptions::default());
        assert!(steps[0].removes, "{steps:?}");
        assert!(
            steps[0]
                .line
                .contains("also deletes its ignored node_modules/, target/"),
            "{}",
            steps[0].line
        );

        let res = remove_worktree(
            &r.main,
            &saved(&r),
            true,
            "shop worktree agent-a",
            NOW,
            RemoveOptions::default(),
        );
        assert!(res.is_done(), "{res:?}");
        assert!(res.message().contains("node_modules/"), "{res:?}");
        assert!(!r.wt.exists(), "the folder should be gone");
    }

    /// Git lists a folder holding nothing but ignored content as an entry of its
    /// own and then lists what is in it. Only the contents are named: a local
    /// settings file under `.claude/` is one file, not `.claude/` and the file,
    /// and a build folder under a folder with nothing tracked in it is still
    /// only a build folder.
    #[test]
    fn a_folder_that_only_holds_ignored_things_is_not_named_beside_them() {
        let r = saved_repo();
        ignore_in_every_worktree(&r, &["settings.local.json", "node_modules/"]);
        std::fs::create_dir_all(r.wt.join(".claude")).unwrap();
        std::fs::write(r.wt.join(".claude/settings.local.json"), "{}").unwrap();
        std::fs::create_dir_all(r.wt.join("tools/node_modules/dep")).unwrap();
        std::fs::write(r.wt.join("tools/node_modules/dep/a.js"), "x").unwrap();
        assert_eq!(git_in(&r.wt, &["status", "--porcelain"]), "");

        let found = ignored_content(&r.wt).unwrap();
        assert_eq!(found.files, [".claude/settings.local.json"], "{found:?}");
        assert_eq!(found.folders, ["tools/node_modules/"], "{found:?}");
        let why = found.refusal().expect("a settings file is not rebuildable");
        assert!(why.contains("(.claude/settings.local.json);"), "{why}");

        // Without the settings file only the build folder is left, which goes.
        std::fs::remove_file(r.wt.join(".claude/settings.local.json")).unwrap();
        let found = ignored_content(&r.wt).unwrap();
        assert_eq!(found.refusal(), None, "{found:?}");
        assert_eq!(found.folders, ["tools/node_modules/"], "{found:?}");
    }

    /// An ignored file's name is the agent's (or a build tool's) to choose, and
    /// the refusal that names it is read at a delete prompt. A name holding an
    /// escape sequence must reach no terminal as one: the preview, the refusal
    /// and the listing itself carry no control character.
    #[test]
    fn an_ignored_file_named_with_control_characters_is_named_without_them() {
        let r = saved_repo();
        let evil = ".evil\u{1b}[2J\u{1b}[31mPWNED\u{1b}[0m";
        ignore_in_every_worktree(&r, &[".evil*"]);
        std::fs::write(r.wt.join(evil), "x").unwrap();
        // A rebuildable folder whose parent is named the same way.
        ignore_in_every_worktree(&r, &["node_modules/"]);
        let folder = "pkg\u{1b}[2J/node_modules/dep";
        std::fs::create_dir_all(r.wt.join(folder)).unwrap();
        std::fs::write(r.wt.join(folder).join("a.js"), "x").unwrap();
        assert_eq!(git_in(&r.wt, &["status", "--porcelain"]), "");
        let no_control = |text: &str| !text.chars().any(char::is_control);

        let found = ignored_content(&r.wt).unwrap();
        assert!(!found.files.is_empty(), "{found:?}");
        assert!(found.files.iter().all(|f| no_control(f)), "{found:?}");
        assert!(found.files.iter().any(|f| f.contains("PWNED")), "{found:?}");
        assert!(found.folders.iter().all(|f| no_control(f)), "{found:?}");

        let steps = removal_steps(&r.main, &[saved(&r)], true, NOW, RemoveOptions::default());
        assert!(!steps[0].removes, "{steps:?}");
        assert!(steps[0].line.contains("PWNED"), "{}", steps[0].line);
        assert!(no_control(&steps[0].line), "{:?}", steps[0].line);

        let res = remove_worktree(
            &r.main,
            &saved(&r),
            true,
            "shop worktree agent-a",
            NOW,
            RemoveOptions::default(),
        );
        assert!(res.is_skipped(), "{res:?}");
        assert!(no_control(res.message()), "{:?}", res.message());
        assert!(r.wt.join(evil).exists(), "the file must survive");

        // With the file gone, the folder named through a hostile parent is
        // listed without it too, and the removal says so once done.
        std::fs::remove_file(r.wt.join(evil)).unwrap();
        let found = ignored_content(&r.wt).unwrap();
        assert!(found.files.is_empty(), "{found:?}");
        assert!(
            found.folders.iter().any(|f| f.ends_with("node_modules/")),
            "{found:?}"
        );
        let res = remove_worktree(
            &r.main,
            &saved(&r),
            true,
            "shop worktree agent-a",
            NOW,
            RemoveOptions::default(),
        );
        assert!(res.is_done(), "{res:?}");
        assert!(no_control(res.message()), "{:?}", res.message());
    }

    /// Git's own words can carry a name too, and reach a terminal the same way.
    #[test]
    fn git_s_words_are_one_plain_line() {
        let err = b"fatal: '/tmp/x\x1b[2Jy' contains modified or untracked files\n";
        let line = telling_line(err);
        assert!(!line.chars().any(char::is_control), "{line:?}");
        assert!(line.contains("contains modified"), "{line:?}");
    }

    #[test]
    fn a_worktree_whose_ignored_files_cannot_be_listed_is_left_alone() {
        let r = saved_repo();
        // A folder that is no git checkout: the question cannot be answered, so
        // the answer is no.
        let nowhere = r.main.join("no-such-folder");
        let mut wt = saved(&r);
        wt.path = nowhere;
        let reason = remove_blocker(&r.main, &wt, true, NOW, RemoveOptions::default());
        assert!(
            reason.is_some_and(|why| why.contains("could not be listed")),
            "a removal that cannot be checked must not happen"
        );
    }

    /// A worktree whose newest commit is `ago` seconds old, as a fresh read of
    /// the saved worktree would see it.
    fn saved_with_a_commit(r: &AgentRepo, now: i64, ago: i64) -> cohors_core::LinkedWorktree {
        let mut wt = saved(r);
        wt.last_commit = Some(cohors_core::CommitMeta {
            short_id: "abc1234".into(),
            author: "agent".into(),
            timestamp: now - ago,
            summary: "save".into(),
        });
        wt
    }

    /// The real clock: a commit git makes now is stamped now, and the removal
    /// rule compares against it.
    fn real_now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    /// `just_saved` skips the one recency check on the newest commit, and
    /// nothing else: every other reason to leave a worktree alone still holds.
    #[test]
    fn just_saved_excuses_only_the_fresh_commit() {
        let r = saved_repo();
        let just_saved = RemoveOptions { just_saved: true };
        let label = "shop worktree agent-a";
        let now = real_now();

        // The newest commit is two minutes old: held back, unless it is the
        // caller's own.
        let fresh = saved_with_a_commit(&r, now, 120);
        let held = remove_blocker(&r.main, &fresh, true, now, RemoveOptions::default());
        assert!(
            held.is_some_and(|why| why.contains("last commit was 2 minutes ago")),
            "the strict reading holds a fresh commit back"
        );
        assert_eq!(
            remove_blocker(&r.main, &fresh, true, now, just_saved),
            None,
            "the caller's own commit is excused"
        );

        // Everything else is still a reason, flag or no flag.
        let mut dirty = saved_with_a_commit(&r, now, 120);
        dirty.status.untracked = 2;
        let mut unpushed = saved_with_a_commit(&r, now, 120);
        unpushed.unpushed_unique = 1;
        let mut locked = saved_with_a_commit(&r, now, 120);
        locked.locked = true;
        let mut writing = saved_with_a_commit(&r, now, 120);
        writing.touched = Some(now - 60);
        for (wt, why) in [
            (dirty, "uncommitted"),
            (unpushed, "on no remote"),
            (locked, "locked"),
            (writing, "may be working in it"),
        ] {
            let res = remove_worktree(&r.main, &wt, true, label, now, just_saved);
            assert!(
                res.is_skipped() && res.message().contains(why),
                "{why}: {res:?}"
            );
            assert!(r.wt.exists(), "{why}: the folder must stay");
        }
        // No remote: nothing is known to be backed up.
        let res = remove_worktree(&r.main, &fresh, false, label, now, just_saved);
        assert!(
            res.is_skipped() && res.message().contains("no remote"),
            "{res:?}"
        );
        // A paused merge in a clean worktree.
        let marker = git_in(&r.wt, &["rev-parse", "--git-path", "MERGE_HEAD"]);
        std::fs::write(
            r.wt.join(marker.trim()),
            "0000000000000000000000000000000000000000\n",
        )
        .unwrap();
        let res = remove_worktree(&r.main, &fresh, true, label, now, just_saved);
        assert!(res.is_skipped() && res.message().contains("a merge is in progress"));
        assert!(r.wt.exists());
    }

    /// The whole chain `cohors options` offers as "save and remove": commit,
    /// push, remove. The commit it makes is seconds old when the removal looks,
    /// so without `just_saved` the chain made a commit, pushed it, and then the
    /// removal refused its own work. With it, the worktree is gone.
    #[test]
    fn the_save_and_remove_chain_finishes() {
        let r = agent_repo();
        let named = || cohors_core::Branch::Named("agent/a".into());
        let label = "shop worktree agent-a";
        let now = real_now();

        // Step 1: commit the uncommitted file (quiet for an hour: not active).
        let dirty = linked(&r.wt, named(), 1, 1, Some(now - 3600));
        let committed = commit_linked(&dirty, label, "save", CommitOptions::default(), now);
        assert!(committed.is_done(), "{committed:?}");
        assert_eq!(git_in(&r.wt, &["status", "--porcelain"]), "");

        // Step 2: push the branch (both commits were on no remote).
        let pushed = push_linked(&linked(&r.wt, named(), 2, 0, None), label);
        assert!(pushed.is_done(), "{pushed:?}");

        // Step 3: a fresh read now says clean and on a remote, with a newest
        // commit made a moment ago.
        let fresh = saved_with_a_commit(&r, now, 1);
        let refused = remove_worktree(&r.main, &fresh, true, label, now, RemoveOptions::default());
        assert!(
            refused.is_skipped() && refused.message().contains("last commit was 0 minutes ago"),
            "without the flag the chain strands its own work: {refused:?}"
        );
        assert!(r.wt.exists());
        let removed = remove_worktree(
            &r.main,
            &fresh,
            true,
            label,
            now,
            RemoveOptions { just_saved: true },
        );
        assert!(removed.is_done(), "{removed:?}");
        assert!(!r.wt.exists(), "the folder should be gone");
        // Nothing was lost: the branch holds both commits on the remote.
        assert!(git_in(&r.main, &["branch", "--list", "agent/a"]).contains("agent/a"));
        let remote = std::process::Command::new("git")
            .arg(format!("--git-dir={}", r.bare))
            .args(["log", "--oneline", "agent/a"])
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&remote.stdout);
        assert!(log.contains("save") && log.contains("agent work"), "{log}");
    }

    // ── a worktree reached as a row keeps every guard ───────────────────────

    /// The agent worktree as a row of the fleet, the way naming it
    /// (`shop/agent-a`) or listing it in a lone repository hands it over.
    fn as_row(
        r: &AgentRepo,
        files: u32,
        touched: Option<i64>,
        main: &cohors_core::RepoSnapshot,
    ) -> cohors_core::RepoSnapshot {
        let wt = linked(
            &r.wt,
            cohors_core::Branch::Named("agent/a".into()),
            1,
            files,
            touched,
        );
        cohors_core::Target::linked(main, &wt).as_row()
    }

    fn main_row(r: &AgentRepo) -> cohors_core::RepoSnapshot {
        let mut main = cohors_core::demo::fleet(NOW).remove(0);
        main.error = None;
        main.name = "shop".into();
        main.path = Some(r.main.clone());
        main.remote_url = Some("git@example.com:acme/shop.git".into());
        main
    }

    #[test]
    fn a_commit_or_stash_on_a_worktree_row_is_left_alone_while_an_agent_may_be_writing() {
        let r = agent_repo();
        let main = main_row(&r);
        let opts = CommitOptions::default();
        // Written a minute ago, and a change time nobody could read.
        for touched in [Some(NOW - 60), None] {
            let row = as_row(&r, 1, touched, &main);
            let committed = commit_row(&row, "under its feet", opts, &[], NOW);
            assert!(
                committed.is_skipped()
                    && committed
                        .message()
                        .contains("left alone, its files may have changed"),
                "{touched:?}: {committed:?}"
            );
            let stashed = stash_row(&row, NOW);
            assert!(
                stashed.is_skipped()
                    && stashed
                        .message()
                        .contains("left alone, its files may have changed"),
                "{touched:?}: {stashed:?}"
            );
            // Nothing moved: the file is still there, uncommitted, and no stash.
            assert!(git_in(&r.wt, &["status", "--porcelain"]).contains("c.txt"));
            assert_eq!(git_in(&r.wt, &["stash", "list"]), "");
        }
        // A merge paused in it is someone's half-finished work.
        let marker = git_in(&r.wt, &["rev-parse", "--git-path", "MERGE_HEAD"]);
        std::fs::write(
            r.wt.join(marker.trim()),
            "0000000000000000000000000000000000000000\n",
        )
        .unwrap();
        let row = as_row(&r, 1, Some(NOW - 3600), &main);
        for res in [commit_row(&row, "x", opts, &[], NOW), stash_row(&row, NOW)] {
            assert!(
                res.is_skipped() && res.message().contains("a merge is in progress"),
                "{res:?}"
            );
        }
        assert!(git_in(&r.wt, &["status", "--porcelain"]).contains("c.txt"));
    }

    #[test]
    fn a_worktree_row_quiet_for_an_hour_is_committed_and_stashed_as_a_worktree() {
        let r = agent_repo();
        let main = main_row(&r);
        let row = as_row(&r, 1, Some(NOW - 3600), &main);
        // Committed in the worktree, on its own branch, as a worktree.
        let res = commit_row(&row, "wip", CommitOptions::default(), &[], NOW);
        assert!(res.is_done(), "{res:?}");
        assert_eq!(git_in(&r.wt, &["status", "--porcelain"]), "");
        assert!(git_in(&r.wt, &["ls-tree", "-r", "--name-only", "agent/a"]).contains("c.txt"));
        // Clean now: nothing to commit, and nothing to stash, said as such.
        let clean = as_row(&r, 0, None, &main);
        assert_eq!(
            commit_row(&clean, "wip", CommitOptions::default(), &[], NOW),
            Outcome::Done("shop/agent-a: nothing to commit".into())
        );
        assert_eq!(
            stash_row(&clean, NOW),
            Outcome::Done("shop/agent-a: nothing to stash".into())
        );
        // A tracked change, quiet for an hour, is stashed.
        std::fs::write(r.wt.join("b.txt"), "changed").unwrap();
        let tracked = as_row(&r, 1, Some(NOW - 3600), &main);
        let res = stash_row(&tracked, NOW);
        assert_eq!(res, Outcome::Done("stashed shop/agent-a".into()));
        assert!(git_in(&r.wt, &["stash", "list"]).contains("stash@{0}"));
    }

    /// A stash parks tracked changes only, so a folder that also holds
    /// untracked files says how many stayed where they were, and one that
    /// holds none says nothing of the kind.
    #[test]
    fn a_stash_says_how_many_untracked_files_it_left() {
        let r = agent_repo(); // `c.txt` is untracked in the worktree
        let said = |res: Result<String, String>| res.unwrap();
        // Only an untracked file: nothing to park, and it says what stays.
        assert_eq!(
            said(stash_push(&r.wt, "shop/agent-a")),
            "shop/agent-a: nothing to stash (1 untracked file stayed where it was: a stash parks tracked changes only)"
        );
        // A tracked change beside two untracked files: the change is parked,
        // both files stay, and the count says two.
        std::fs::write(r.wt.join("b.txt"), "changed").unwrap();
        std::fs::write(r.wt.join("d.txt"), "4").unwrap();
        assert_eq!(
            said(stash_push(&r.wt, "shop/agent-a")),
            "stashed shop/agent-a (2 untracked files stayed where they were: a stash parks tracked changes only)"
        );
        assert!(r.wt.join("c.txt").exists() && r.wt.join("d.txt").exists());
        // Nothing untracked: the plain message, as before.
        std::fs::remove_file(r.wt.join("c.txt")).unwrap();
        std::fs::remove_file(r.wt.join("d.txt")).unwrap();
        std::fs::write(r.wt.join("b.txt"), "changed again").unwrap();
        assert_eq!(
            said(stash_push(&r.wt, "shop/agent-a")),
            "stashed shop/agent-a"
        );
    }

    /// The main checkout of a repo that keeps agent worktrees inside it (the
    /// common layout) lists each of them as one untracked entry, which is
    /// another checkout and not a file the stash left behind. Counting it made
    /// the stash say "1 untracked file stayed" where `cohors options` had
    /// offered the stash because none would.
    #[test]
    fn a_nested_worktree_folder_is_not_an_untracked_file_a_stash_left() {
        let r = agent_repo(); // `.claude/worktrees/agent-a` sits inside `r.main`
        std::fs::write(r.main.join("a.txt"), "edited").unwrap();
        let listed = git_in(&r.main, &["ls-files", "--others", "--exclude-standard"]);
        assert!(
            listed.contains(".claude/worktrees/agent-a/"),
            "git lists the nested checkout as one untracked entry: {listed:?}"
        );
        assert_eq!(untracked_files(&r.main), 0);
        let said = stash_push(&r.main, "shop").unwrap();
        assert_eq!(said, "stashed shop");
        assert!(!said.contains("untracked"), "{said}");
        // The nested checkout and its files are untouched by the stash.
        assert!(r.wt.join("c.txt").exists());

        // A real untracked file beside the nested checkout still counts, once.
        std::fs::write(r.main.join("notes.txt"), "n").unwrap();
        std::fs::write(r.main.join("a.txt"), "edited again").unwrap();
        assert_eq!(untracked_files(&r.main), 1);
        assert_eq!(
            stash_push(&r.main, "shop").unwrap(),
            "stashed shop (1 untracked file stayed where it was: a stash parks tracked changes only)"
        );
    }

    /// A count agrees with its noun in the reason a removal is held back too.
    #[test]
    fn a_removal_held_back_for_a_one_minute_old_commit_says_minute() {
        let r = saved_repo();
        let now = real_now();
        let held = |ago: i64| {
            let wt = saved_with_a_commit(&r, now, ago);
            remove_blocker(&r.main, &wt, true, now, RemoveOptions::default())
        };
        assert!(held(60).is_some_and(|why| why.contains("last commit was 1 minute ago")));
        assert!(held(120).is_some_and(|why| why.contains("last commit was 2 minutes ago")));
        assert!(held(30).is_some_and(|why| why.contains("last commit was 0 minutes ago")));
    }

    /// Put one commit (`upstream.txt`) on the remote's `agent/a`, from another
    /// clone, and let the worktree see it: the worktree is now one behind.
    fn someone_pushes_to_the_agent_branch(r: &AgentRepo) {
        git_in(&r.wt, &["push", "-q", "-u", "origin", "agent/a"]);
        let other = r.main.parent().unwrap().join("other");
        let out = std::process::Command::new("git")
            .args(["clone", "-q", r.bare.as_str(), other.as_str()])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        for (k, v) in [("user.email", "o@example.com"), ("user.name", "Other")] {
            git_in(&other, &["config", k, v]);
        }
        git_in(&other, &["checkout", "-q", "agent/a"]);
        std::fs::write(other.join("upstream.txt"), "from upstream").unwrap();
        git_in(&other, &["add", "."]);
        git_in(&other, &["commit", "-q", "-m", "upstream work"]);
        git_in(&other, &["push", "-q", "origin", "agent/a"]);
        git_in(&r.wt, &["fetch", "-q"]);
    }

    /// A pull is a write under an agent's feet like a commit or a stash, so a
    /// worktree reached as a row (`pull shop/agent-a`) keeps the same guard:
    /// the files of one an agent may be writing in are left alone, and so are a
    /// merge paused in it and a clean one whose last commit is minutes old.
    #[test]
    fn a_pull_on_a_worktree_row_is_left_alone_while_an_agent_may_be_writing() {
        let r = agent_repo();
        someone_pushes_to_the_agent_branch(&r);
        let main = main_row(&r);
        let landed = || r.wt.join("upstream.txt").exists();

        // Written a minute ago, and a change time nobody could read.
        for touched in [Some(NOW - 60), None] {
            let res = pull_row(&as_row(&r, 1, touched, &main), NOW);
            assert!(
                res.is_skipped()
                    && res
                        .message()
                        .contains("left alone, its files may have changed"),
                "{touched:?}: {res:?}"
            );
            assert!(!landed(), "{touched:?}: nothing may land under the agent");
        }

        // A clean worktree has no file times; a commit made two minutes ago is
        // the sign of an agent still there.
        let mut clean = linked(
            &r.wt,
            cohors_core::Branch::Named("agent/a".into()),
            0,
            0,
            None,
        );
        clean.last_commit = Some(cohors_core::CommitMeta {
            short_id: "abc1234".into(),
            author: "agent".into(),
            timestamp: NOW - 120,
            summary: "wip".into(),
        });
        let recent = cohors_core::Target::linked(&main, &clean).as_row();
        let res = pull_row(&recent, NOW);
        assert!(res.is_skipped(), "{res:?}");
        assert!(!landed());

        // A merge paused in it is someone's half-finished work.
        let marker = git_in(&r.wt, &["rev-parse", "--git-path", "MERGE_HEAD"]);
        std::fs::write(
            r.wt.join(marker.trim()),
            "0000000000000000000000000000000000000000\n",
        )
        .unwrap();
        let res = pull_row(&as_row(&r, 1, Some(NOW - 3600), &main), NOW);
        assert!(
            res.is_skipped() && res.message().contains("a merge is in progress"),
            "{res:?}"
        );
        assert!(!landed());
        std::fs::remove_file(r.wt.join(marker.trim())).unwrap();

        // Quiet for an hour, nothing paused: pulled, as any worktree is.
        let res = pull_row(&as_row(&r, 1, Some(NOW - 3600), &main), NOW);
        assert!(res.is_done(), "{res:?}");
        assert!(landed(), "a quiet worktree is fast-forwarded");
    }

    /// The dispatcher (MCP and the web) reaches a worktree row the same way.
    #[test]
    fn the_dispatcher_guards_a_pull_on_a_worktree_row() {
        use serde_json::json;
        let r = agent_repo();
        someone_pushes_to_the_agent_branch(&r);
        let main = main_row(&r);
        // The row of the worktree, touched a minute ago.
        let row = as_row(&r, 1, Some(NOW - 60), &main);
        let v = crate::dispatch(
            "pull",
            &json!({"selector": {"all": true}, "confirm": true}),
            &[row],
            crate::Caps {
                allow_writes: true,
                allow_run: false,
            },
            &[],
            0,
            NOW,
            "cohors test",
        )
        .unwrap();
        let result = &v["results"][0];
        assert_eq!(result["ok"], false, "{v}");
        assert_eq!(result["skipped"], true, "{v}");
        assert!(
            result["message"].as_str().unwrap().contains("left alone"),
            "{v}"
        );
        assert!(!r.wt.join("upstream.txt").exists());
    }

    #[test]
    fn pushing_a_worktree_row_pushes_its_branch_and_a_detached_clean_one_has_nothing_to_push() {
        let r = agent_repo();
        let main = main_row(&r);
        let row = as_row(&r, 0, None, &main);
        let res = push_row(&row, &[]);
        assert!(
            res.is_done() && res.message().contains("published"),
            "{res:?}"
        );
        // A worktree on no branch with nothing to push is not a failure.
        let mut detached = row.clone();
        detached.branch = cohors_core::Branch::Detached("abc1234".into());
        detached.linked.as_mut().unwrap().unpushed = 0;
        assert_eq!(
            push_row(&detached, &[]),
            Outcome::Done("shop/agent-a: nothing to push".into())
        );
        // With commits to push and no branch to push them on, it says so.
        detached.linked.as_mut().unwrap().unpushed = 2;
        let res = push_row(&detached, &[]);
        assert!(
            matches!(&res, Outcome::Failed(m) if m.contains("on no branch")),
            "{res:?}"
        );
    }

    #[test]
    fn removal_steps_say_which_lines_delete_a_folder_and_a_detached_one_has_no_branch_to_keep() {
        let r = saved_repo();
        let mut busy = saved(&r);
        busy.name = "busy".into();
        busy.touched = Some(NOW - 60);
        let mut detached = saved(&r);
        detached.name = "detached".into();
        detached.branch = cohors_core::Branch::Detached("abc1234".into());
        let steps = removal_steps(
            &r.main,
            &[saved(&r), busy, detached],
            true,
            NOW,
            RemoveOptions::default(),
        );
        assert_eq!(
            steps.iter().map(|s| s.removes).collect::<Vec<_>>(),
            [true, false, true]
        );
        assert!(
            steps[0]
                .line
                .ends_with("(git worktree remove; its branch stays)")
        );
        assert!(
            steps[2].line.ends_with("(git worktree remove)"),
            "{}",
            steps[2].line
        );
        assert!(steps[1].line.starts_with("worktree busy: left alone"));
    }

    #[test]
    fn removal_goes_through_the_repos_worktrees_and_names_each() {
        let r = saved_repo();
        // One removable, one with files.
        let other = r.main.join(".claude/worktrees/agent-b");
        git_in(
            &r.main,
            &["worktree", "add", "-q", "-b", "agent/b", other.as_str()],
        );
        git_in(&other, &["push", "-q", "-u", "origin", "agent/b"]);
        std::fs::write(other.join("wip.txt"), "x").unwrap();
        let mut b = linked(
            &other,
            cohors_core::Branch::Named("agent/b".into()),
            0,
            1,
            None,
        );
        b.name = "agent-b".into();
        let wts = [saved(&r), b];
        let strict = RemoveOptions::default();
        let res = remove_worktrees(&r.main, "shop", &wts, true, NOW, strict);
        // Something was removed, so the repo is done; the other is named as left.
        assert!(res.is_done(), "{res:?}");
        assert!(
            res.message().contains("shop worktree agent-a: removed"),
            "{res:?}"
        );
        assert!(
            res.message()
                .contains("shop worktree agent-b: left alone, it has 1 uncommitted file"),
            "{res:?}"
        );
        assert!(!r.wt.exists() && other.exists());
        // With none to consider there is nothing to do, and it says so.
        assert_eq!(
            remove_worktrees(&r.main, "shop", &[], true, NOW, strict),
            Outcome::Done("shop: nothing to remove".into())
        );
        // When every worktree is left alone, the repo is skipped, not done.
        let res = remove_worktrees(&r.main, "shop", &wts[1..], true, NOW, strict);
        assert!(res.is_skipped(), "{res:?}");
    }

    #[test]
    fn the_removal_preview_names_each_folder_and_each_one_left() {
        let r = saved_repo();
        let mut locked = saved(&r);
        locked.name = "locked-one".into();
        locked.locked = true;
        let lines = removal_preview(
            &r.main,
            &[saved(&r), locked],
            true,
            NOW,
            RemoveOptions::default(),
        );
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].starts_with("worktree agent-a: remove the folder "),
            "{lines:?}"
        );
        assert!(lines[0].contains("its branch stays"), "{lines:?}");
        assert!(
            lines[1].starts_with("worktree locked-one: left alone, it is locked"),
            "{lines:?}"
        );
        // The preview changes nothing.
        assert!(r.wt.exists());
    }

    #[test]
    fn the_dispatcher_removes_only_with_the_opt_in_the_gate_and_a_confirm() {
        use serde_json::json;
        let r = saved_repo();
        let mut repos = cohors_core::demo::fleet(NOW);
        repos.truncate(1);
        repos[0].error = None;
        repos[0].path = Some(r.main.clone());
        repos[0].remote_url = Some("git@example.com:acme/shop.git".into());
        repos[0].worktrees = vec![saved(&r)];
        let call = |args: serde_json::Value, caps: crate::Caps| {
            crate::dispatch(
                "remove_worktree",
                &args,
                &repos,
                caps,
                &[],
                0,
                NOW,
                "cohors test",
            )
        };
        let writes = crate::Caps {
            allow_writes: true,
            allow_run: false,
        };
        let select = json!({"all": true});
        // Without worktrees: true, not even a preview.
        let err = call(json!({"selector": select}), writes).unwrap_err();
        assert!(err.contains("worktrees"), "{err}");
        // A dry run names the folder, and works on a read-only surface.
        let v = call(
            json!({"selector": select, "worktrees": true, "dry_run": true}),
            crate::Caps::default(),
        )
        .unwrap();
        let line = v["repos"][0]["worktrees"][0].as_str().unwrap();
        assert!(
            line.starts_with("worktree agent-a: remove the folder "),
            "{line}"
        );
        assert!(r.wt.exists(), "a preview removes nothing");
        // Read-only: refused, naming the flag.
        let err = call(
            json!({"selector": select, "worktrees": true}),
            crate::Caps::default(),
        )
        .unwrap_err();
        assert!(err.contains("--allow-writes"), "{err}");
        // Writes on, but no confirm.
        let err = call(json!({"selector": select, "worktrees": true}), writes).unwrap_err();
        assert!(err.contains("confirm"), "{err}");
        assert!(r.wt.exists());
        // A name that picks no worktree removes nothing.
        let v = call(
            json!({"selector": select, "worktrees": true, "confirm": true, "worktree": "nope"}),
            writes,
        )
        .unwrap();
        assert!(
            v["results"][0]["message"]
                .as_str()
                .unwrap()
                .contains("nothing to remove")
        );
        assert!(r.wt.exists());
        // The real thing.
        let v = call(
            json!({"selector": select, "worktrees": true, "confirm": true, "worktree": "agent-a"}),
            writes,
        )
        .unwrap();
        assert_eq!(v["results"][0]["ok"], true, "{v}");
        assert!(!r.wt.exists());
    }

    /// The agent surfaces (MCP, web) reach the same rule: an ignored `.env`
    /// that lives nowhere else is named in the preview and keeps the folder
    /// through a confirmed removal, reported as skipped, never as removed.
    #[test]
    fn the_dispatcher_keeps_a_worktree_that_holds_an_ignored_file_and_names_it() {
        use serde_json::json;
        let r = saved_repo();
        ignore_in_every_worktree(&r, &[".env"]);
        std::fs::write(r.wt.join(".env"), "API_KEY=secret\n").unwrap();
        assert_eq!(git_in(&r.wt, &["status", "--porcelain"]), "");
        let mut repos = cohors_core::demo::fleet(NOW);
        repos.truncate(1);
        repos[0].error = None;
        repos[0].path = Some(r.main.clone());
        repos[0].remote_url = Some("git@example.com:acme/shop.git".into());
        repos[0].worktrees = vec![saved(&r)];
        let writes = crate::Caps {
            allow_writes: true,
            allow_run: false,
        };
        let call = |extra: serde_json::Value, caps: crate::Caps| {
            let mut args = json!({"selector": {"all": true}, "worktrees": true});
            for (k, v) in extra.as_object().unwrap() {
                args[k] = v.clone();
            }
            crate::dispatch(
                "remove_worktree",
                &args,
                &repos,
                caps,
                &[],
                0,
                NOW,
                "cohors test",
            )
            .unwrap()
        };

        let preview = call(json!({"dry_run": true}), crate::Caps::default());
        let line = preview["repos"][0]["worktrees"][0].as_str().unwrap();
        assert!(line.contains("left alone"), "{line}");
        assert!(line.contains(".env"), "{line}");

        let v = call(json!({"confirm": true}), writes);
        let result = &v["results"][0];
        assert_eq!(result["ok"], false, "{v}");
        assert_eq!(result["skipped"], true, "{v}");
        assert!(result["message"].as_str().unwrap().contains(".env"), "{v}");
        assert!(r.wt.join(".env").exists(), "the ignored file must survive");
    }

    #[test]
    fn a_commit_that_only_skipped_a_worktree_is_reported_skipped_by_the_dispatcher() {
        use serde_json::json;
        let r = agent_repo();
        let mut repos = cohors_core::demo::fleet(NOW);
        repos.truncate(1);
        repos[0].error = None;
        repos[0].path = Some(r.main.clone());
        // Files changed a minute ago: an agent may be writing in it.
        repos[0].worktrees = vec![linked(
            &r.wt,
            cohors_core::Branch::Named("agent/a".into()),
            1,
            1,
            Some(NOW - 60),
        )];
        let v = crate::dispatch(
            "commit",
            &json!({"selector": {"all": true}, "message": "wip", "confirm": true, "worktrees": true}),
            &repos,
            crate::Caps {
                allow_writes: true,
                allow_run: false,
            },
            &[],
            0,
            NOW,
            "cohors test",
        )
        .unwrap();
        let row = &v["results"][0];
        assert_eq!(row["ok"], false, "{v}");
        assert_eq!(row["skipped"], true, "{v}");
        assert!(
            row["message"].as_str().unwrap().contains("left alone"),
            "{v}"
        );
        assert!(git_in(&r.wt, &["status", "--porcelain"]).contains("c.txt"));
    }
}
