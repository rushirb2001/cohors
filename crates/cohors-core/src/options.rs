//! The options engine: what can be done with one checkout, and which is best.
//!
//! cohors never picks one behaviour for the user. For each checkout (a
//! repository's main checkout, or one of its linked worktrees) it reads the
//! state, lists the actions that make sense for *that* state, puts the one it
//! recommends first, and counts the user's AI agent as someone the work can be
//! handed back to.
//!
//! [`options`] is the ONE function that decides. The terminal dashboard, the
//! CLI (`cohors options`), the MCP server (the `options` tool), the editor
//! extension and the web page all show what it returns, so two surfaces can
//! never give contradictory guidance about the same worktree.
//!
//! Like the rest of `cohors-core` it is pure: it takes the model, the matching
//! agent session (found on disk by an adapter) and the current time, and reads
//! nothing itself. That keeps it WASM-safe and its rules unit-testable.
//!
//! The rules, in the order they are checked:
//!
//! | State of the checkout                              | Options (first is recommended)                      |
//! |----------------------------------------------------|-----------------------------------------------------|
//! | folder gone                                        | open                                                |
//! | conflicted, mid-operation, or work on no branch    | open, hand back (if a session)                      |
//! | files changed in the last 10 minutes, or unknown   | wait, open                                          |
//! | uncommitted files, a session found                 | hand back, save, save and remove, stash, open       |
//! | uncommitted files, no session                      | save, save and remove, stash, open                  |
//! | no remote at all                                   | commit (if dirty), hand back (if a session), open   |
//! | only unpushed commits                              | push, push and remove, hand back (if a session), open |
//! | nothing left, already on a remote                  | remove, open                                        |
//!
//! "Remove" and the "and remove" options only ever exist for a linked
//! worktree that is clean, on a remote, not locked and not freshly committed
//! to; a main checkout is never removed.

use std::borrow::Cow;

use camino::Utf8Path;
use serde::{Deserialize, Serialize};

use crate::lookup::{Resolved, resolve_repo};
use crate::model::{Branch, LinkedRow, LinkedWorktree, RepoOperation, RepoSnapshot};
use crate::suggest::{AgentSession, SESSION_HORIZON_SECS, command_line};

/// A worktree whose files changed this recently may have an agent writing in
/// it, so nothing that writes is offered for it. The write layer
/// (`cohors-actions`) uses this same number for the guard that enforces it.
pub const ACTIVE_WORKTREE_SECS: i64 = 10 * 60;

/// What kind of step an option is. The order is only the enum's; the ranking
/// is [`options`]'s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionKind {
    /// Reopen the agent conversation that made the work, so it finishes it.
    HandBack,
    /// Commit the uncommitted files, then push them.
    Save,
    /// Commit, push, then remove the worktree.
    SaveAndRemove,
    /// Push the commits that exist on no remote.
    Push,
    /// Push, then remove the worktree.
    PushAndRemove,
    /// Commit the uncommitted files (nothing to push them to).
    Commit,
    /// Park the uncommitted changes in a stash.
    Stash,
    /// Remove the worktree: nothing in it is not already on a remote.
    Remove,
    /// Go and look at it first.
    Open,
    /// An agent may still be writing here: leave it for now.
    Wait,
}

impl OptionKind {
    /// The kind's name as it is serialized and typed (`hand_back`, `save`).
    pub fn as_str(self) -> &'static str {
        match self {
            OptionKind::HandBack => "hand_back",
            OptionKind::Save => "save",
            OptionKind::SaveAndRemove => "save_and_remove",
            OptionKind::Push => "push",
            OptionKind::PushAndRemove => "push_and_remove",
            OptionKind::Commit => "commit",
            OptionKind::Stash => "stash",
            OptionKind::Remove => "remove",
            OptionKind::Open => "open",
            OptionKind::Wait => "wait",
        }
    }
}

/// One step of an option: the verb it carries out and what it touches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    /// The registry verb (`commit`, `push`, `stash`, `remove_worktree`), or
    /// `resume` / `open` / `wait` for a step that is not a write.
    pub verb: String,
    /// What it touches, in words: `3 uncommitted files in worktree agent-a`.
    pub touches: String,
}

/// One thing that can be done with a checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkOption {
    pub kind: OptionKind,
    /// A few words, for a button or a menu row.
    pub label: String,
    /// One line on why this is on the list.
    pub why: String,
    /// What carrying it out does, in order.
    pub steps: Vec<Step>,
    /// The exact cohors command that carries it out, to read and copy. Where
    /// several steps are separate commands they are joined with `&&`, and a
    /// commit message is written `<message>` for the person to fill in.
    pub command: String,
    /// The same command as arguments to `cohors`, when ONE cohors command does
    /// it all and needs nothing typed in. Empty otherwise (a chain, or a
    /// commit that needs a message), so nothing runs that cannot run alone.
    pub args: Vec<String>,
    /// Exactly one option of a list is recommended, and it is the first.
    pub recommended: bool,
    /// Changes the repository: a commit, a stash, a push (it can set an
    /// upstream), a removal. Needs the write tier everywhere.
    pub writes: bool,
    /// Talks to the remote.
    pub touches_remote: bool,
    /// Deletes a folder from the disk.
    pub removes_files: bool,
    /// For a hand-back: what the agent is asked, in words (built from counts
    /// and the branch name only, see [`crate::handback`]). Every surface that
    /// reopens the conversation says this, and the calling agent acts on it
    /// when it is the one that made the work. `None` for every other option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    /// For an option that commits (save, save and remove, commit): the commit
    /// message cohors drafted from the work, offline (see
    /// [`crate::commit_message`]). It is the first of the messages a
    /// confirmation offers, and an agent can pass it to the `commit` tool as
    /// it is. `None` until an adapter that can read the work has filled it in
    /// ([`attach_drafts`]), and for every option that does not commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl WorkOption {
    /// Whether any step commits, so a message is needed.
    pub fn needs_message(&self) -> bool {
        self.steps.iter().any(|s| s.verb == "commit")
    }
}

/// Who made a worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Maker {
    Claude,
    Codex,
    Cursor,
    /// Made by hand with `git worktree add`, or by a tool cohors does not know.
    Git,
}

impl Maker {
    /// `Claude`, `Codex`, `Cursor`, `git`.
    pub fn label(self) -> &'static str {
        match self {
            Maker::Claude => "Claude",
            Maker::Codex => "Codex",
            Maker::Cursor => "Cursor",
            Maker::Git => "git",
        }
    }
}

/// Folders agents keep their worktrees under, by path segment: Claude Code
/// under `<repo>/.claude/worktrees/`, Codex under `~/.codex/worktrees/`,
/// Cursor under `~/.cursor/worktrees/`.
const MAKER_SEGMENTS: [(&str, Maker); 4] = [
    (".claude", Maker::Claude),
    (".claude-worktrees", Maker::Claude),
    (".codex", Maker::Codex),
    (".cursor", Maker::Cursor),
];

/// Who made the worktree at `path`: a matching session's runner says so
/// outright (the agent that held the conversation made the work), else the
/// folder it sits in does, else it was made with plain git.
pub fn maker_of(path: &str, session: Option<&AgentSession>) -> Maker {
    if let Some(session) = session {
        match session.runner.as_str() {
            "claude-code" | "claude" => return Maker::Claude,
            "codex" => return Maker::Codex,
            "cursor" => return Maker::Cursor,
            _ => {}
        }
    }
    // One separator, so a Windows path reads like any other.
    let path = path.replace('\\', "/");
    path.split('/')
        .find_map(|segment| {
            MAKER_SEGMENTS
                .iter()
                .find(|(marker, _)| *marker == segment)
                .map(|(_, maker)| *maker)
        })
        .unwrap_or(Maker::Git)
}

/// One checkout to judge: a repository's main checkout (`worktree` is `None`)
/// or one of its linked worktrees.
///
/// The worktree is a [`Cow`] because it comes from two places. Usually it is
/// borrowed from the main row's own `worktrees` list. But a worktree that is a
/// row of the fleet in its own right (a lone repository's worktrees, or one
/// kept beside its repository) is not on that list, so it is built from its
/// row, and that is an owned value. Everything downstream reads it the same
/// way, through [`Target::worktree`].
#[derive(Debug, Clone)]
pub struct Target<'a> {
    /// The repository: its main checkout's row.
    pub repo: &'a RepoSnapshot,
    pub worktree: Option<Cow<'a, LinkedWorktree>>,
}

impl<'a> Target<'a> {
    /// A repository's main checkout.
    pub fn main(repo: &'a RepoSnapshot) -> Self {
        Target {
            repo,
            worktree: None,
        }
    }

    /// One of the worktrees `repo` itself lists.
    pub fn linked(repo: &'a RepoSnapshot, worktree: &'a LinkedWorktree) -> Self {
        Target {
            repo,
            worktree: Some(Cow::Borrowed(worktree)),
        }
    }

    /// A worktree that is a row of the fleet, built from that row.
    fn linked_row(repo: &'a RepoSnapshot, row: &RepoSnapshot) -> Option<Self> {
        Some(Target {
            repo,
            worktree: Some(Cow::Owned(row.as_linked_worktree()?)),
        })
    }

    /// The linked worktree being judged; `None` for a main checkout.
    pub fn worktree(&self) -> Option<&LinkedWorktree> {
        self.worktree.as_deref()
    }

    /// The target's address as a person types it: `api`, or `api/agent-a`.
    pub fn address(&self) -> String {
        match self.worktree() {
            Some(wt) => format!("{}/{}", self.repo.name, wt.name),
            None => self.repo.name.clone(),
        }
    }

    /// Where it is checked out.
    pub fn path(&self) -> Option<&Utf8Path> {
        match self.worktree() {
            Some(wt) => Some(wt.path.as_path()),
            None => self.repo.path.as_deref(),
        }
    }

    /// The target as a row of its own, the way a repository whose worktrees
    /// are rows lists them: a linked worktree becomes a snapshot with its
    /// state and a [`LinkedRow`], so every command that acts on rows (push,
    /// commit, stash, remove) acts on this one checkout and nothing else. A
    /// main checkout is the repository's row unchanged.
    pub fn as_row(&self) -> RepoSnapshot {
        let Some(wt) = self.worktree() else {
            return self.repo.clone();
        };
        let mut row = self.repo.clone();
        // Its own identity (its folder), as in a repository whose worktrees
        // are rows, so it is never mistaken for the repository's own row.
        row.id = crate::model::RepoId(wt.path.to_string());
        row.name = self.address();
        row.path = Some(wt.path.clone());
        row.branch = wt.branch.clone();
        row.upstream = None;
        // The main checkout's count of the commits its branch holds is not
        // this worktree's: it is on another branch, and not known here.
        row.local_commits = 0;
        row.worktree = wt.status;
        row.stash_count = 0;
        row.stash_latest = None;
        row.operation = None;
        row.last_commit = wt.last_commit.clone();
        row.branches = Vec::new();
        row.worktrees = Vec::new();
        row.linked = Some(LinkedRow {
            main: self.repo.path.clone().unwrap_or_default(),
            unpushed: wt.unpushed,
            unpushed_unique: wt.unpushed_unique,
            // What the write layer needs to leave a worktree an agent is
            // writing in alone: it is handed this row, not the worktree.
            touched: wt.touched,
            locked: wt.locked,
        });
        row
    }
}

/// Why a typed target matched nothing usable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetError {
    /// No repository by that name.
    NoRepo,
    /// Several repositories answer to it (their names are listed).
    Ambiguous(Vec<String>),
    /// The repository has no worktree by that name (the ones it has are
    /// listed, by name).
    NoWorktree { repo: String, known: Vec<String> },
}

impl std::fmt::Display for TargetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TargetError::NoRepo => f.write_str("no repository by that name"),
            TargetError::Ambiguous(names) => {
                write!(
                    f,
                    "that name fits several repositories: {}",
                    names.join(", ")
                )
            }
            TargetError::NoWorktree { repo, known } if known.is_empty() => {
                write!(f, "{repo} has no linked worktrees")
            }
            TargetError::NoWorktree { repo, known } => {
                write!(
                    f,
                    "{repo} has no such worktree; it has {}",
                    known.join(", ")
                )
            }
        }
    }
}

impl std::error::Error for TargetError {}

/// Every linked worktree of the repository whose main row is `main`: the ones
/// that row lists itself, then the ones that are rows of the fleet in their own
/// right (a lone repository's worktrees, or one kept beside its repository,
/// which the scanner takes off the main row's list so their work is counted
/// once). Without the second kind, a repository seen that way would look as if
/// it had no worktrees.
pub(crate) fn worktrees_of<'a>(
    snaps: &'a [RepoSnapshot],
    main: &'a RepoSnapshot,
) -> Vec<Cow<'a, LinkedWorktree>> {
    let mut found: Vec<Cow<'a, LinkedWorktree>> =
        main.worktrees.iter().map(Cow::Borrowed).collect();
    let rows = snaps.iter().filter(|s| {
        s.linked
            .as_ref()
            .is_some_and(|l| Some(l.main.as_path()) == main.path.as_deref())
    });
    for row in rows {
        if let Some(wt) = row.as_linked_worktree()
            && !found.iter().any(|w| w.path == wt.path)
        {
            found.push(Cow::Owned(wt));
        }
    }
    found
}

/// The main row of the repository a row that is a linked worktree belongs
/// to, with that worktree.
fn main_of_linked<'a>(snaps: &'a [RepoSnapshot], row: &RepoSnapshot) -> Option<Target<'a>> {
    let linked = row.linked.as_ref()?;
    let main = snaps
        .iter()
        .find(|s| s.linked.is_none() && s.path.as_deref() == Some(linked.main.as_path()))?;
    // The main row's own entry for it when it has one, else the row itself.
    match main
        .worktrees
        .iter()
        .find(|w| Some(w.path.as_path()) == row.path.as_deref())
    {
        Some(wt) => Some(Target::linked(main, wt)),
        None => Target::linked_row(main, row),
    }
}

/// Find what `key` names among `snaps`: `api` (a repository's main checkout),
/// `api/agent-a` (one of its worktrees), or the full path of a worktree.
///
/// A name that is itself a whole repository wins over splitting it at a `/`,
/// so a repository called `a/b` is never mistaken for worktree `b` of `a`.
pub fn find_target<'a>(snaps: &'a [RepoSnapshot], key: &str) -> Result<Target<'a>, TargetError> {
    let key = key.trim();
    // A worktree's own folder, typed whole.
    for snap in snaps.iter().filter(|s| s.linked.is_none()) {
        if let Some(wt) = worktrees_of(snaps, snap)
            .into_iter()
            .find(|w| w.path.as_str() == key)
        {
            return Ok(Target {
                repo: snap,
                worktree: Some(wt),
            });
        }
    }
    let names = |found: Vec<&RepoSnapshot>| found.iter().map(|s| s.name.clone()).collect();
    match resolve_repo(snaps, key, None) {
        Resolved::One(snap) => {
            // A row that is a linked worktree is its main's worktree.
            if let Some(found) = main_of_linked(snaps, snap) {
                return Ok(found);
            }
            return Ok(Target::main(snap));
        }
        Resolved::Many(found) => return Err(TargetError::Ambiguous(names(found))),
        Resolved::Missing => {}
    }
    let Some((repo_key, wt_key)) = key.rsplit_once('/') else {
        return Err(TargetError::NoRepo);
    };
    match resolve_repo(snaps, repo_key, None) {
        Resolved::One(repo) => {
            // In one-repo mode the worktrees are rows: ask the main row.
            let repo = if repo.linked.is_some() {
                main_of_linked(snaps, repo).map_or(repo, |t| t.repo)
            } else {
                repo
            };
            let worktrees = worktrees_of(snaps, repo);
            match worktrees.iter().position(|w| w.answers_to(wt_key)) {
                Some(at) => {
                    let wt = worktrees.into_iter().nth(at);
                    Ok(Target { repo, worktree: wt })
                }
                None => Err(TargetError::NoWorktree {
                    repo: repo.name.clone(),
                    known: worktrees.iter().map(|w| w.name.clone()).collect(),
                }),
            }
        }
        Resolved::Many(found) => Err(TargetError::Ambiguous(names(found))),
        Resolved::Missing => Err(TargetError::NoRepo),
    }
}

/// The agent conversation that ran in `target`, if one is known: the newest
/// session whose folder is the checkout (or inside it). A main checkout does
/// not claim the sessions of its worktrees.
pub fn session_for<'a>(
    sessions: &'a [AgentSession],
    target: &Target<'_>,
    now: i64,
) -> Option<&'a AgentSession> {
    let path = target.path()?.as_str().trim_end_matches('/');
    let inside = |cwd: &str, root: &str| {
        let cwd = cwd.trim_end_matches('/');
        cwd == root
            || cwd
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    sessions
        .iter()
        .filter(|s| now - s.last_active <= SESSION_HORIZON_SECS)
        .filter(|s| inside(&s.cwd, path))
        .filter(|s| {
            target.worktree().is_some()
                || !target
                    .repo
                    .worktrees
                    .iter()
                    .any(|w| inside(&s.cwd, w.path.as_str().trim_end_matches('/')))
        })
        .max_by_key(|s| (s.last_active, s.id.as_str()))
}

/// What the rules look at, read once from the target.
struct Facts<'a> {
    /// The address people type.
    address: String,
    path: &'a Utf8Path,
    /// Uncommitted files (conflicted ones included).
    files: u32,
    conflicted: bool,
    /// A merge, rebase or the like paused in the checkout (known for a main
    /// checkout; a linked worktree's is found when something acts on it).
    operation: Option<RepoOperation>,
    /// Commits that exist on no remote, that a push would send.
    unsent: u32,
    /// `unsent` is a real count. A main checkout's branch that was never
    /// pushed has no upstream to count against, so its `unsent` is only "at
    /// least one".
    unsent_exact: bool,
    /// Untracked files among the uncommitted ones. A stash parks tracked
    /// changes only, so these are the files it would leave behind.
    untracked: u32,
    /// The remote branch it tracks (`origin/main`); `None` for a branch that
    /// was never pushed.
    upstream: Option<String>,
    /// The checked-out branch has at least one commit.
    has_commits: bool,
    /// With no remote at all, how many commits the branch holds, every one of
    /// them only on this machine (0: not known, as for a worktree).
    local_commits: u32,
    /// The branch is checked out by name (a push or a commit has somewhere to go).
    on_branch: bool,
    has_remote: bool,
    touched: Option<i64>,
    locked: bool,
    missing: bool,
    /// When the checked-out commit was made.
    committed: Option<i64>,
    /// A main checkout whose branch and upstream have each moved on, so a
    /// push would be rejected.
    diverged: bool,
}

fn facts<'t>(target: &'t Target<'_>) -> Option<Facts<'t>> {
    let repo = target.repo;
    let has_remote = repo.remote_url.is_some() || repo.upstream.is_some();
    Some(match target.worktree() {
        Some(wt) => Facts {
            address: target.address(),
            path: wt.path.as_path(),
            files: wt.status.total(),
            conflicted: wt.status.has_conflicts(),
            operation: None,
            unsent: wt.unpushed,
            unsent_exact: true,
            untracked: wt.status.untracked,
            upstream: wt.upstream.clone(),
            has_commits: wt.last_commit.is_some(),
            local_commits: 0,
            on_branch: matches!(wt.branch, Branch::Named(_)),
            has_remote,
            touched: wt.touched,
            locked: wt.locked,
            missing: wt.missing,
            committed: wt.last_commit.as_ref().map(|c| c.timestamp),
            diverged: false,
        },
        None => Facts {
            address: target.address(),
            path: repo.path.as_deref()?,
            files: repo.worktree.total(),
            conflicted: repo.worktree.has_conflicts(),
            operation: repo.operation,
            // Ahead of the upstream, or a branch no remote has yet.
            unsent: repo.unpushed().max(u32::from(
                crate::attention::is_unpublished(repo) && repo.last_commit.is_some(),
            )),
            unsent_exact: repo.upstream.is_some(),
            untracked: repo.worktree.untracked,
            upstream: repo.upstream.as_ref().map(|u| u.name.clone()),
            has_commits: repo.last_commit.is_some(),
            local_commits: repo.local_commits,
            on_branch: matches!(repo.branch, Branch::Named(_)),
            has_remote,
            touched: None,
            locked: false,
            missing: false,
            committed: repo.last_commit.as_ref().map(|c| c.timestamp),
            diverged: repo.ahead() > 0 && repo.behind() > 0,
        },
    })
}

/// `1 file` / `3 files`.
fn count(n: u32, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The verb that goes with a count: `1 file is`, `3 files are`. Every
/// sentence the engine builds about a number of things takes its verb and its
/// pronoun from here, so the counts agree with them everywhere.
fn be(n: u32) -> &'static str {
    if n == 1 { "is" } else { "are" }
}

/// `it` for one thing, `them` for several: `commit it`, `commit them`.
fn them(n: u32) -> &'static str {
    if n == 1 { "it" } else { "them" }
}

/// `1 minute` / `5 minutes` (a clock reading, so never negative).
fn minutes(n: i64) -> String {
    format!("{n} {}", if n == 1 { "minute" } else { "minutes" })
}

/// `1 commit` / `3 commits`, and `1000+ commits` at the cap, where a count
/// stops being exact.
fn commits_count(n: u32) -> String {
    let words = count(n.min(crate::model::COMMIT_COUNT_CAP), "commit", "commits");
    if n >= crate::model::COMMIT_COUNT_CAP {
        words.replacen(' ', "+ ", 1)
    } else {
        words
    }
}

/// `3 commits only on this laptop` for a repository with no remote and
/// commits: the commits nothing else has. Without a count (a worktree, an old
/// cache) it says so without a number.
fn only_here(facts: &Facts<'_>) -> Option<String> {
    (!facts.has_remote && facts.has_commits).then(|| match facts.local_commits {
        0 => "commits only on this laptop".to_string(),
        n => format!("{} only on this laptop", commits_count(n)),
    })
}

/// Words for where the work sits: `worktree agent-a` or `the main checkout`.
fn place(target: &Target<'_>) -> String {
    match target.worktree() {
        Some(wt) => format!("worktree {}", wt.name),
        None => format!("the main checkout of {}", target.repo.name),
    }
}

/// The branch's name when the checkout is on one.
fn branch_name<'t>(target: &'t Target<'_>) -> Option<&'t str> {
    let branch = match target.worktree() {
        Some(wt) => &wt.branch,
        None => &target.repo.branch,
    };
    match branch {
        Branch::Named(name) => Some(name.as_str()),
        _ => None,
    }
}

/// The branch's name, or `its branch` when there is none to name.
fn branch_of(target: &Target<'_>) -> String {
    branch_name(target).unwrap_or("its branch").to_string()
}

/// A command from its words, and the same as one `cohors` command's
/// arguments when it is the only one.
struct Cmd {
    /// Each cohors command of the chain.
    chain: Vec<Vec<String>>,
}

impl Cmd {
    fn one(args: &[&str]) -> Self {
        Cmd {
            chain: vec![args.iter().map(|a| a.to_string()).collect()],
        }
    }

    /// Run `next` after this one.
    fn then(mut self, mut next: Cmd) -> Self {
        self.chain.append(&mut next.chain);
        self
    }

    /// The line to read and copy.
    fn line(&self) -> String {
        self.chain
            .iter()
            .map(|args| command_line(args))
            .collect::<Vec<_>>()
            .join(" && ")
    }

    /// The arguments, when this is ONE command that needs nothing filled in.
    fn runnable(&self) -> Vec<String> {
        match self.chain.as_slice() {
            [only] if !only.iter().any(|a| a == MESSAGE) => only.clone(),
            _ => Vec::new(),
        }
    }
}

/// The placeholder for a commit message: the person's to write.
const MESSAGE: &str = "<message>";

/// What every removal step says about ignored files before anyone has looked
/// inside the folder; [`OptionsReport::hold_back_removal`] replaces it with the
/// names of the files that make the removal refuse.
const BUILD_FOLDERS_NOTE: &str = "ignored build folders go with it";

/// How many ignored names a sentence lists before it says "and N more".
pub const IGNORED_NAMES_SHOWN: usize = 4;

/// A name read off a disk (a file git ignores, a folder) made safe to put in a
/// sentence that reaches a terminal: control characters become `?` and the
/// invisible formatting characters (a right-to-left override, a zero-width
/// space) are dropped, so a name an agent or a build tool chose can never move
/// the cursor, clear the screen or restyle a line a person is reading.
pub fn printable(name: &str) -> String {
    name.chars()
        .filter(|c| !crate::handback::invisible(*c))
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// `a, b, c` and, past `shown`, `a, b, c, d and 2 more`. The names are
/// [`printable`] already.
pub fn name_list(names: &[String], shown: usize) -> String {
    let head = names
        .iter()
        .take(shown)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    match names.len().saturating_sub(shown) {
        0 => head,
        more => format!("{head} and {more} more"),
    }
}

/// An option under construction.
struct Draft {
    kind: OptionKind,
    label: String,
    why: String,
    steps: Vec<Step>,
    command: Cmd,
    writes: bool,
    touches_remote: bool,
    removes_files: bool,
    request: Option<String>,
}

impl Draft {
    fn new(kind: OptionKind, label: impl Into<String>, why: impl Into<String>) -> Self {
        Draft {
            kind,
            label: label.into(),
            why: why.into(),
            steps: Vec::new(),
            command: Cmd { chain: Vec::new() },
            writes: false,
            touches_remote: false,
            removes_files: false,
            request: None,
        }
    }

    fn step(mut self, verb: &str, touches: impl Into<String>) -> Self {
        self.steps.push(Step {
            verb: verb.to_string(),
            touches: touches.into(),
        });
        self
    }

    fn command(mut self, command: Cmd) -> Self {
        self.command = command;
        self
    }

    fn flags(mut self, writes: bool, touches_remote: bool, removes_files: bool) -> Self {
        self.writes = writes;
        self.touches_remote = touches_remote;
        self.removes_files = removes_files;
        self
    }

    fn done(self, recommended: bool) -> WorkOption {
        WorkOption {
            kind: self.kind,
            label: self.label,
            why: self.why,
            steps: self.steps,
            args: self.command.runnable(),
            command: self.command.line(),
            recommended,
            writes: self.writes,
            touches_remote: self.touches_remote,
            removes_files: self.removes_files,
            request: self.request,
            message: None,
        }
    }
}

/// Everything the drafts are written from.
struct Ctx<'a> {
    target: &'a Target<'a>,
    facts: &'a Facts<'a>,
    session: Option<&'a AgentSession>,
    maker: Maker,
}

impl Ctx<'_> {
    fn addr(&self) -> &str {
        &self.facts.address
    }

    /// Hand the work back to the agent that made it.
    fn hand_back(&self) -> Option<Draft> {
        let session = self.session?;
        let who = match self.maker {
            Maker::Git => "your agent",
            maker => maker.label(),
        };
        // What it is asked is worked out here, once, from what this engine
        // counted: the surfaces only show it.
        let request = crate::handback::request(&crate::handback::Situation {
            files: self.facts.files,
            unpushed: self.facts.unsent,
            unpushed_exact: self.facts.unsent_exact,
            branch: branch_name(self.target),
            repo: &self.target.repo.name,
            has_remote: self.facts.has_remote,
            conflicted: self.facts.conflicted,
            operation: self.facts.operation,
            diverged: self.facts.diverged,
        });
        let addr = self.addr();
        let mut draft = Draft::new(
                OptionKind::HandBack,
                format!("Hand back to {who}"),
                format!(
                    "{who} made this work and its conversation is still on this machine, so it can finish it with the context it had."
                ),
            )
            .step(
                "resume",
                format!("reopen the {} conversation in {}", session.runner, self.facts.path),
            )
            // The command is `cohors handback`, not `cohors agent --resume`: the
            // plain resume reopens the conversation with NO request, a weaker
            // flow than this option's. `handback` shows the request, asks y/N
            // at a terminal and prints the command when piped, and it resolves
            // the conversation and the folder itself, so every surface that
            // shows an option's `command` says the same thing as the screen.
            .command(Cmd::one(&["handback", addr]));
        draft.request = Some(request);
        Some(draft)
    }

    fn open(&self, why: impl Into<String>) -> Draft {
        Draft::new(OptionKind::Open, "Open it and look first", why)
            .step(
                "open",
                format!("{} at {}", place(self.target), self.facts.path),
            )
            .command(Cmd::one(&["path", self.addr()]))
    }

    fn commit_step(&self) -> Draft {
        let files = count(self.facts.files, "uncommitted file", "uncommitted files");
        Draft::new(OptionKind::Commit, "Commit the files", "")
            .step(
                "commit",
                format!(
                    "{files} in {}, on {}",
                    place(self.target),
                    branch_of(self.target)
                ),
            )
            .command(Cmd::one(&["commit", "-m", MESSAGE, self.addr()]))
            .flags(true, false, false)
    }

    /// Send the commits. `after_commit` is for a chain that has just made a
    /// commit of its own, which then goes too (`the new commit`).
    ///
    /// What the step says depends on where the branch stands: with an
    /// upstream (`origin/main`) it adds commits to a branch the remote has,
    /// and only without one is "published as a new branch" true. Both are the
    /// same plain push, and nothing is forced either way.
    fn push_step(&self, after_commit: bool) -> Draft {
        let facts = self.facts;
        let commits = match (after_commit, facts.unsent_exact, facts.unsent) {
            (true, true, 0) => "the new commit".to_string(),
            (true, true, n) => format!(
                "{} (the new commit included)",
                commits_count(n.saturating_add(1))
            ),
            (false, true, n) if n > 0 => commits_count(n),
            // A branch never pushed has no upstream to count against: say
            // "the commits" rather than a count that may be one too few.
            _ => "the commits".to_string(),
        };
        let branch = branch_of(self.target);
        let touches = match &facts.upstream {
            Some(upstream) => {
                // `origin/main` is branch `main` on remote `origin`.
                let remote = upstream.split('/').next().unwrap_or("its remote");
                format!("{commits} on {branch} to {remote} (nothing is forced)")
            }
            None => format!(
                "{commits} on {branch}, published as a new branch on origin (nothing is forced)"
            ),
        };
        Draft::new(OptionKind::Push, "Push the commits", "")
            .step("push", touches)
            .command(Cmd::one(&["push", self.addr()]))
            .flags(true, true, false)
    }

    /// Remove the worktree. `just_saved` is for a chain that made the newest
    /// commit itself: the removal rule holds a worktree whose last commit is
    /// under ten minutes old (an agent that has just committed may still be
    /// there), which would refuse the very commit this chain just made. The
    /// flag skips that one check and nothing else (see `RemoveOptions` in
    /// `cohors-actions`): a dirty, locked, unpushed or recently-written
    /// worktree is still left alone.
    ///
    /// It excuses the chain's own commit, not an agent's: `options` offers the
    /// chain only when the newest commit was already ten minutes old before it
    /// ran (see `recently_committed`), so an agent's fresh commit never
    /// reaches the flag. (The TUI's leftovers screen checks the same thing
    /// again when it runs the chain, by the commit's id.)
    fn remove_step(&self, just_saved: bool) -> Draft {
        // A worktree on no branch has no branch that stays to be mentioned.
        let branch_note = match self.target.worktree().map(|wt| &wt.branch) {
            Some(Branch::Named(_)) => "; its branch stays",
            _ => "",
        };
        let command = if just_saved {
            Cmd::one(&["remove-worktree", "--just-saved", self.addr()])
        } else {
            Cmd::one(&["remove-worktree", self.addr()])
        };
        Draft::new(OptionKind::Remove, "Remove the worktree", "")
            .step(
                "remove_worktree",
                // This engine reads the model, which cannot see ignored files
                // (git does not count them as changes), so the step only says
                // what is always true: build folders go with the folder. An
                // adapter that can look inside the folder names any other
                // ignored file that makes the removal refuse, in place of
                // this sentence (see [`OptionsReport::hold_back_removal`]).
                format!(
                    "the folder {} (git worktree remove{branch_note}; {BUILD_FOLDERS_NOTE})",
                    self.facts.path
                ),
            )
            .command(command)
            .flags(true, false, true)
    }

    /// Two of the single steps as one option.
    fn chain(
        &self,
        kind: OptionKind,
        label: &str,
        why: &str,
        first: Draft,
        second: Draft,
    ) -> Draft {
        let mut steps = first.steps;
        steps.extend(second.steps);
        Draft {
            kind,
            label: label.to_string(),
            why: why.to_string(),
            steps,
            command: first.command.then(second.command),
            writes: first.writes || second.writes,
            touches_remote: first.touches_remote || second.touches_remote,
            removes_files: first.removes_files || second.removes_files,
            request: None,
        }
    }
}

/// What can be done with `target`, the recommended option first.
///
/// `session` is the agent conversation that ran in the checkout, if one is
/// known (see [`session_for`]). `now` is Unix seconds. The list is never
/// empty and exactly one option is [`WorkOption::recommended`].
pub fn options(target: &Target<'_>, session: Option<&AgentSession>, now: i64) -> Vec<WorkOption> {
    let Some(facts) = facts(target) else {
        // A repository with no folder on this machine: nothing to act on.
        return Vec::new();
    };
    let maker = match target.worktree() {
        Some(wt) => maker_of(wt.path.as_str(), session),
        None => maker_of("", session),
    };
    let cx = Ctx {
        target,
        facts: &facts,
        session,
        maker,
    };
    let mut drafts: Vec<Draft> = Vec::new();
    let dirty = facts.files > 0;
    let worktree = target.worktree().is_some();
    // A commit or a push needs a branch to go on, but a checkout on no branch
    // (a detached HEAD, which Codex and `git worktree add --detach` make) with
    // nothing to commit or push has nothing that needs one: it is judged like
    // any other clean checkout, so it can still be removed.
    let nowhere_to_put_work = !facts.on_branch && (dirty || facts.unsent > 0);

    if facts.missing {
        drafts.push(cx.open(
            "its folder is gone, so git still lists it; `git worktree prune` clears the entry",
        ));
    } else if facts.conflicted || facts.operation.is_some() || nowhere_to_put_work || facts.diverged
    {
        // Someone's half-finished merge or rebase, a checkout with no branch
        // to commit on, or a branch that has moved apart from its upstream:
        // nothing here is safe to write for them.
        let why = if facts.conflicted {
            "it has conflicts to resolve, and writing over them would bury the work".to_string()
        } else if let Some(op) = facts.operation {
            format!(
                "a {} is in progress there; finish or abort it first",
                op.label()
            )
        } else if facts.diverged {
            "its branch and its upstream have each moved on, so a push would be rejected; reconcile them first"
                .to_string()
        } else {
            "it is on no branch (a detached HEAD), so a commit or push has nowhere to go"
                .to_string()
        };
        drafts.push(cx.open(why));
        drafts.extend(cx.hand_back());
    } else if worktree
        && dirty
        && facts
            .touched
            .is_none_or(|touched| now - touched < ACTIVE_WORKTREE_SECS)
    {
        // Fail closed, as the write layer does: a change time that could not
        // be read may be a minute ago.
        let why = match facts.touched {
            Some(touched) => format!(
                "files there changed {} ago, so an agent may still be writing",
                minutes((now - touched).max(0) / 60)
            ),
            None => "when its files last changed is unknown, so an agent may still be writing"
                .to_string(),
        };
        drafts.push(
            Draft::new(
                OptionKind::Wait,
                "Wait",
                format!(
                    "{why}; look again once it has been quiet for {}",
                    minutes(ACTIVE_WORKTREE_SECS / 60)
                ),
            )
            .step("wait", format!("leave {} alone", place(target)))
            .command(Cmd::one(&["options", cx.addr()])),
        );
        drafts.push(cx.open("look at what is changing without touching it"));
    } else if dirty && facts.has_remote {
        // Uncommitted work: the agent that made it can finish it, or it is
        // saved as it is.
        let files = count(facts.files, "uncommitted file", "uncommitted files");
        let save_why = format!(
            "{files} in {} {} only on this disk; commit {} and push the branch",
            place(target),
            be(facts.files),
            them(facts.files)
        );
        drafts.extend(cx.hand_back());
        drafts.push(cx.chain(
            OptionKind::Save,
            "Save: commit and push",
            &save_why,
            cx.commit_step(),
            cx.push_step(true),
        ));
        // Save and remove is on the approved table for a dirty worktree that
        // has a remote, and it is held back while an agent may still be there,
        // exactly as the removal of a clean worktree is (`recently_committed`).
        //
        // The files' change time is what the `Wait` branch above went by, but
        // it only covers the uncommitted files: an agent that committed two
        // minutes ago and has not touched the rest since leaves nothing else
        // to show it is active, and the chain would then take its folder away.
        // So a commit made in the last ten minutes holds the row back, whoever
        // made it. (The chain's own commit is a different matter: the removal
        // excuses exactly that one with `just_saved`, and checks the rest
        // again when it runs: clean, pushed, not locked, no merge paused, no
        // ignored file that exists nowhere else.)
        if worktree && !facts.locked && recently_committed(&facts, now).is_none() {
            let save = cx.chain(
                OptionKind::Save,
                "",
                "",
                cx.commit_step(),
                cx.push_step(true),
            );
            drafts.push(cx.chain(
                OptionKind::SaveAndRemove,
                "Save and remove the worktree",
                "commit and push everything, then the worktree has nothing left to hold",
                save,
                // The commit it makes is under ten minutes old by the time
                // the removal looks, so this one step says it made it.
                cx.remove_step(true),
            ));
        }
        // A stash parks tracked changes and leaves untracked files where they
        // are (`git stash push`), so it is offered only when it would keep
        // everything: with an untracked file in the way, the person would
        // think the work was parked while some of it still sat in the folder.
        // (Commit, which takes every file, is the way to keep those.)
        if facts.untracked == 0 {
            drafts.push(
                Draft::new(
                    OptionKind::Stash,
                    "Stash the changes",
                    "park the changes in the stash; nothing is thrown away",
                )
                .step(
                    "stash",
                    format!(
                        "{files} in {} (all tracked, so none is left behind)",
                        place(target)
                    ),
                )
                .command(Cmd::one(&["stash", cx.addr()]))
                .flags(true, false, false),
            );
        }
        drafts.push(cx.open("look at the changes first"));
    } else if !facts.has_remote {
        // Nothing to push to: the work can only be committed, here.
        if dirty {
            let mut commit = cx.commit_step();
            commit.why = format!(
                "{} in {} {} uncommitted and this repository has no remote, so a commit is as far as it goes",
                count(facts.files, "file", "files"),
                place(target),
                be(facts.files)
            );
            drafts.push(commit);
        }
        drafts.extend(cx.hand_back());
        drafts.push(cx.open(if dirty {
            "look at the changes first".to_string()
        } else if let Some(here) = only_here(&facts) {
            // The commits exist nowhere else: point at the way out. With no
            // count (a worktree, an old cache) it is the plural that is meant.
            let them = them(if facts.local_commits == 0 {
                2
            } else {
                facts.local_commits
            });
            format!(
                "{here}, so one lost disk loses {them}; add a remote (git remote add origin <url>) and push to back {them} up"
            )
        } else {
            "this repository has no remote, so nothing here can be pushed or removed safely"
                .to_string()
        }));
    } else if facts.unsent > 0 {
        // Clean, but commits that are on no remote.
        let mut push = cx.push_step(false);
        push.why = if facts.unsent_exact {
            format!(
                "{} in {} {} on no remote yet",
                count(facts.unsent, "commit", "commits"),
                place(target),
                be(facts.unsent)
            )
        } else {
            // No upstream to count against: the number would be a guess.
            format!(
                "the commits in {} are on no remote yet (the branch was never pushed)",
                place(target)
            )
        };
        drafts.push(push);
        if worktree && !facts.locked && recently_committed(&facts, now).is_none() {
            drafts.push(cx.chain(
                OptionKind::PushAndRemove,
                "Push, then remove the worktree",
                "send the commits to the remote, then the worktree has nothing left to hold",
                cx.push_step(false),
                cx.remove_step(false),
            ));
        }
        drafts.extend(cx.hand_back());
        drafts.push(cx.open("look at the commits first"));
    } else if worktree && !facts.locked {
        // Nothing left that a remote does not have.
        if let Some(minutes_ago) = recently_committed(&facts, now) {
            drafts.push(
                Draft::new(
                    OptionKind::Wait,
                    "Wait",
                    format!(
                        "its last commit was {} ago, so an agent may still be working in it",
                        minutes(minutes_ago)
                    ),
                )
                .step("wait", format!("leave {} alone", place(target)))
                .command(Cmd::one(&["options", cx.addr()])),
            );
            drafts.push(cx.open("look at it without touching it"));
        } else {
            let mut remove = cx.remove_step(false);
            remove.why =
                "everything in it is already on a remote and nothing is uncommitted".to_string();
            drafts.push(remove);
            drafts.push(cx.open("look at it before it goes"));
        }
    } else {
        // A main checkout with nothing left to do, or a locked worktree,
        // which git will not remove.
        drafts.push(cx.open(if facts.locked {
            "it is locked (git worktree lock), so git will not remove it"
        } else {
            "nothing is waiting here"
        }));
    }

    drafts
        .into_iter()
        .enumerate()
        .map(|(i, draft)| draft.done(i == 0))
        .collect()
}

/// How many minutes ago the checked-out commit was made, when that is within
/// the active window (an agent that just committed may still be working);
/// `None` when it is older or unknown.
fn recently_committed(facts: &Facts<'_>, now: i64) -> Option<i64> {
    let committed = facts.committed?;
    (now - committed < ACTIVE_WORKTREE_SECS).then(|| ((now - committed).max(0)) / 60)
}

/// What one checkout holds, in a sentence: `3 uncommitted files, 2 commits
/// not pushed`, or `nothing left to save`.
pub fn state_line(target: &Target<'_>) -> String {
    let Some(facts) = facts(target) else {
        return "no folder on this machine".to_string();
    };
    if facts.missing {
        return "its folder is gone".to_string();
    }
    let mut parts = Vec::new();
    if facts.files > 0 {
        parts.push(count(facts.files, "uncommitted file", "uncommitted files"));
    }
    if facts.unsent > 0 {
        parts.push(if facts.unsent_exact {
            format!("{} not pushed", count(facts.unsent, "commit", "commits"))
        } else {
            // A branch never pushed has no upstream to count against, so its
            // count is only "at least one": say so without a number, as the
            // push step and the why do, rather than a count that is too low.
            "commits not pushed (the branch was never pushed)".to_string()
        });
    }
    if facts.conflicted {
        parts.push("conflicts".to_string());
    }
    if let Some(op) = facts.operation {
        parts.push(format!("a {} in progress", op.label()));
    }
    // With no remote there is nowhere to push to and nothing else has the
    // commits, so say that instead of "nothing left to save".
    parts.extend(only_here(&facts));
    if !facts.has_remote {
        parts.push("no remote".to_string());
    }
    if facts.locked {
        parts.push("locked".to_string());
    }
    if parts.is_empty() || (parts.len() == 1 && !facts.has_remote && facts.files == 0) {
        parts.insert(0, "nothing left to save".to_string());
    }
    parts.join(", ")
}

/// The options for one checkout with everything a surface shows about it: the
/// same record the CLI prints and the MCP tool returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionsReport {
    /// How the checkout is addressed: `api` or `api/agent-a`.
    pub target: String,
    pub repo: String,
    /// The worktree's name; `None` for a main checkout.
    pub worktree: Option<String>,
    pub path: Option<String>,
    pub branch: Option<String>,
    /// Who made the worktree; `None` for a main checkout.
    pub maker: Option<Maker>,
    /// What the checkout holds, in a sentence.
    pub state: String,
    /// The agent conversation that ran there, when one is known.
    pub session: Option<AgentSession>,
    /// What can be done, the recommended one first.
    pub options: Vec<WorkOption>,
}

/// Judge `target` and gather the record every surface shows.
pub fn report(target: &Target<'_>, sessions: &[AgentSession], now: i64) -> OptionsReport {
    let session = session_for(sessions, target, now);
    let branch = match target.worktree() {
        Some(wt) => &wt.branch,
        None => &target.repo.branch,
    };
    OptionsReport {
        target: target.address(),
        repo: target.repo.name.clone(),
        worktree: target.worktree().map(|w| w.name.clone()),
        path: target.path().map(|p| p.to_string()),
        branch: match branch {
            Branch::Named(name) => Some(name.clone()),
            _ => None,
        },
        maker: target
            .worktree()
            .map(|wt| maker_of(wt.path.as_str(), session)),
        state: state_line(target),
        session: session.cloned(),
        options: options(target, session, now),
    }
}

impl OptionsReport {
    /// Whether any of the options commits, which is when what the work holds
    /// is worth reading to draft a message.
    pub fn needs_message(&self) -> bool {
        self.options.iter().any(WorkOption::needs_message)
    }

    /// Put the drafted commit message on every option that commits. The
    /// drafting is [`crate::commit_message::draft`]; `basis` is what an
    /// adapter read from the checkout and the agent's conversation, which this
    /// pure crate cannot read itself. Safe to call twice: the second call
    /// replaces the first.
    pub fn attach_drafts(&mut self, basis: &crate::commit_message::Basis) {
        if !self.needs_message() {
            return;
        }
        let drafted = crate::commit_message::draft(basis);
        for option in self.options.iter_mut().filter(|o| o.needs_message()) {
            option.message = Some(drafted.clone());
        }
    }

    /// Say what the model cannot see: the worktree holds ignored files (a
    /// `.env`, a local settings file) that exist nowhere else, `files` being
    /// their names as the write layer lists them (see `ignored_content` in
    /// `cohors-actions`). Removing the folder would delete them, so the write
    /// layer refuses; an option that ends in that removal (remove, push and
    /// remove, save and remove) is therefore not what to recommend.
    ///
    /// Each such option names the files in its removal step and in its `why`,
    /// and goes behind the options that can be carried out, so the first one
    /// (and the recommended) is always something that works. When that leaves
    /// the plain "look at it" option in front, it says what to look at. Does
    /// nothing for an empty `files`, and is safe to call twice.
    pub fn hold_back_removal(&mut self, files: &[String]) {
        if files.is_empty() {
            return;
        }
        let held = format!(
            "it holds ignored files that exist nowhere else ({})",
            name_list(files, IGNORED_NAMES_SHOWN)
        );
        let marker = format!("; {BUILD_FOLDERS_NOTE})");
        let was_first = self.options.first().map(|o| o.kind);
        let mut holds = vec![false; self.options.len()];
        for (option, hold) in self.options.iter_mut().zip(&mut holds) {
            let Some(step) = option
                .steps
                .iter_mut()
                .find(|s| s.verb == "remove_worktree")
            else {
                continue;
            };
            *hold = true;
            // The first call swaps the generic sentence for the names; a
            // second finds it gone and changes nothing.
            if step.touches.contains(&marker) {
                step.touches = step
                    .touches
                    .replace(&marker, &format!("; refused, because {held})"));
                option.why = format!("{}; but a removal is refused: {held}", option.why);
            }
        }
        // Stable: the options that can be carried out keep their order, then
        // the held ones, in theirs.
        let (mut ready, held_options): (Vec<_>, Vec<_>) = std::mem::take(&mut self.options)
            .into_iter()
            .zip(holds)
            .partition(|(_, hold)| !hold);
        ready.extend(held_options);
        self.options = ready.into_iter().map(|(option, _)| option).collect();
        for (i, option) in self.options.iter_mut().enumerate() {
            option.recommended = i == 0;
        }
        if let Some(lead) = self.options.first_mut()
            && lead.kind == OptionKind::Open
            && was_first != Some(OptionKind::Open)
        {
            lead.why = format!(
                "{held}; look at them first, and move or delete what should not go with the folder"
            );
        }
    }

    /// The messages a confirmation of `option` offers: the drafted one first
    /// (the default), the placeholder, and a blank for the person's own.
    /// Empty for an option that does not commit.
    pub fn message_choices(
        &self,
        option: &WorkOption,
    ) -> Vec<crate::commit_message::MessageChoice> {
        if !option.needs_message() {
            return Vec::new();
        }
        // Not drafted (an adapter that could not read the work): say only what
        // is certain, so the default is still a message that is never wrong.
        let drafted = option.message.clone().unwrap_or_else(|| {
            crate::commit_message::wip(
                crate::commit_message::agent_name(self.maker),
                self.branch.as_deref(),
            )
        });
        crate::commit_message::choices(&drafted, self.maker, self.branch.as_deref())
    }
}

/// The recommended option for the worktree that most needs looking at, as a
/// "Do next" step carries it: what the overview and `cohors next` say about
/// work waiting in worktrees, taken from [`options`] like every other surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guide {
    /// The worktree it is about: `api/agent-a`.
    pub target: String,
    pub kind: OptionKind,
    /// The recommended option's label.
    pub label: String,
    /// The recommended option's command.
    pub command: String,
    /// The same as `cohors` arguments when it is one runnable command
    /// (see [`WorkOption::args`]).
    pub args: Vec<String>,
}

/// The guide for the worktree holding the most that is not backed up (commits
/// first, then files; ties by name), over every repository in `repos`.
pub fn guide(repos: &[RepoSnapshot], sessions: &[AgentSession], now: i64) -> Option<Guide> {
    let mut best: Option<(u64, Target<'_>)> = None;
    for repo in repos
        .iter()
        .filter(|r| r.linked.is_none() && !r.has_error())
    {
        for wt in repo
            .worktrees
            .iter()
            .filter(|w| !w.missing && w.holds_work())
        {
            let weight = u64::from(wt.unpushed_unique.max(wt.unpushed)) * 1_000
                + u64::from(wt.status.total());
            let target = Target::linked(repo, wt);
            let better = match &best {
                None => true,
                Some((w, held)) => {
                    weight > *w || (weight == *w && target.address() < held.address())
                }
            };
            if better {
                best = Some((weight, target));
            }
        }
    }
    let (_, target) = best?;
    let session = session_for(sessions, &target, now);
    let recommended = options(&target, session, now).into_iter().next()?;
    Some(Guide {
        target: target.address(),
        kind: recommended.kind,
        label: recommended.label,
        command: recommended.command,
        args: recommended.args,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CommitMeta, Upstream, WorktreeStatus, sample};

    const NOW: i64 = 1_800_000_000;
    const HOUR: i64 = 3600;
    const DAY: i64 = 24 * HOUR;

    /// A worktree of the repo `api`: `files` uncommitted, `unpushed` commits
    /// on no remote, files last changed `touched_ago` seconds ago, last
    /// commit `commit_ago` seconds ago.
    fn wt(files: u32, unpushed: u32, touched_ago: Option<i64>, commit_ago: i64) -> LinkedWorktree {
        LinkedWorktree {
            name: "agent-a".to_string(),
            path: "/code/api/.claude/worktrees/agent-a".into(),
            branch: Branch::Named("worktree-agent-a".to_string()),
            status: WorktreeStatus {
                staged: 0,
                modified: files,
                untracked: 0,
                conflicted: 0,
            },
            unpushed,
            unpushed_unique: unpushed,
            last_commit: Some(CommitMeta {
                short_id: "abc1234".to_string(),
                author: "agent".to_string(),
                timestamp: NOW - commit_ago,
                summary: "wip".to_string(),
            }),
            touched: touched_ago.map(|ago| NOW - ago),
            locked: false,
            missing: false,
            upstream: None,
        }
    }

    /// A repo `api` (with or without a remote) holding these worktrees.
    fn repo(remote: bool, worktrees: Vec<LinkedWorktree>) -> RepoSnapshot {
        let mut r = sample("/code/api", "api", false, 0, 0, Some(NOW - 30 * DAY));
        r.path = Some("/code/api".into());
        r.remote_url = remote.then(|| "git@github.com:acme/api.git".to_string());
        r.upstream = remote.then(|| Upstream {
            name: "origin/main".to_string(),
            ahead: 0,
            behind: 0,
        });
        r.worktrees = worktrees;
        r
    }

    fn claude_session() -> AgentSession {
        AgentSession {
            runner: "claude-code".to_string(),
            id: "sess-1".to_string(),
            repo: "/code/api".to_string(),
            cwd: "/code/api/.claude/worktrees/agent-a".to_string(),
            branch: None,
            title: "build the cart".to_string(),
            last_active: NOW - 2 * HOUR,
        }
    }

    fn kinds(options: &[WorkOption]) -> Vec<OptionKind> {
        options.iter().map(|o| o.kind).collect()
    }

    fn for_wt(remote: bool, w: LinkedWorktree, session: Option<&AgentSession>) -> Vec<WorkOption> {
        let r = repo(remote, vec![w]);
        let target = Target::linked(&r, &r.worktrees[0]);
        options(&target, session, NOW)
    }

    /// Every list has exactly one recommended option, and it is the first.
    fn check_shape(options: &[WorkOption]) {
        assert!(!options.is_empty());
        assert_eq!(options.iter().filter(|o| o.recommended).count(), 1);
        assert!(options[0].recommended);
        for o in options {
            assert!(!o.label.is_empty() && !o.why.is_empty(), "{o:?}");
            assert!(!o.steps.is_empty() && !o.command.is_empty(), "{o:?}");
        }
    }

    #[test]
    fn uncommitted_files_with_a_session_hand_back_first() {
        let s = claude_session();
        let o = for_wt(true, wt(3, 0, Some(2 * HOUR), DAY), Some(&s));
        check_shape(&o);
        assert_eq!(
            kinds(&o),
            [
                OptionKind::HandBack,
                OptionKind::Save,
                OptionKind::SaveAndRemove,
                OptionKind::Stash,
                OptionKind::Open
            ]
        );
        assert_eq!(o[0].label, "Hand back to Claude");
        // The command is the hand-back flow (which shows the request), not a
        // plain resume with no request.
        assert_eq!(o[0].command, "cohors handback api/agent-a");
        assert_eq!(o[0].args, ["handback", "api/agent-a"]);
        assert!(!o[0].writes && !o[0].touches_remote && !o[0].removes_files);
    }

    #[test]
    fn uncommitted_files_without_a_session_save_first() {
        let o = for_wt(true, wt(3, 0, Some(2 * HOUR), DAY), None);
        check_shape(&o);
        assert_eq!(
            kinds(&o),
            [
                OptionKind::Save,
                OptionKind::SaveAndRemove,
                OptionKind::Stash,
                OptionKind::Open
            ]
        );
        let save = &o[0];
        assert_eq!(
            save.command,
            "cohors commit -m '<message>' api/agent-a && cohors push api/agent-a"
        );
        assert_eq!(
            save.steps
                .iter()
                .map(|s| s.verb.as_str())
                .collect::<Vec<_>>(),
            ["commit", "push"]
        );
        assert!(save.writes && save.touches_remote && !save.removes_files);
        // A chain, and one that needs a message: nothing for `next` to run.
        assert!(save.args.is_empty());
        let both = &o[1];
        assert!(both.writes && both.touches_remote && both.removes_files);
        assert_eq!(
            both.steps
                .iter()
                .map(|s| s.verb.as_str())
                .collect::<Vec<_>>(),
            ["commit", "push", "remove_worktree"]
        );
        // The commit this chain makes is under ten minutes old when the
        // removal looks, so that step says it follows its own commit; the
        // plain removal and the push-then-remove chain never carry the flag.
        assert!(
            both.command
                .ends_with("cohors remove-worktree --just-saved api/agent-a")
        );
        let stash = &o[2];
        assert_eq!(stash.command, "cohors stash api/agent-a");
        assert_eq!(stash.args, ["stash", "api/agent-a"]);
    }

    #[test]
    fn only_unpushed_commits_push_first() {
        let o = for_wt(true, wt(0, 2, None, DAY), None);
        check_shape(&o);
        assert_eq!(
            kinds(&o),
            [
                OptionKind::Push,
                OptionKind::PushAndRemove,
                OptionKind::Open
            ]
        );
        assert_eq!(o[0].command, "cohors push api/agent-a");
        assert_eq!(o[0].args, ["push", "api/agent-a"]);
        assert!(o[0].touches_remote && o[0].writes && !o[0].removes_files);
        assert_eq!(
            o[1].command,
            "cohors push api/agent-a && cohors remove-worktree api/agent-a"
        );
        assert!(o[1].removes_files);
    }

    #[test]
    fn unpushed_commits_with_a_session_also_offer_the_hand_back() {
        let s = claude_session();
        let o = for_wt(true, wt(0, 2, None, DAY), Some(&s));
        check_shape(&o);
        assert_eq!(
            kinds(&o),
            [
                OptionKind::Push,
                OptionKind::PushAndRemove,
                OptionKind::HandBack,
                OptionKind::Open
            ]
        );
    }

    #[test]
    fn nothing_left_and_already_on_a_remote_is_removed() {
        let o = for_wt(true, wt(0, 0, None, DAY), None);
        check_shape(&o);
        assert_eq!(kinds(&o), [OptionKind::Remove, OptionKind::Open]);
        assert_eq!(o[0].command, "cohors remove-worktree api/agent-a");
        assert_eq!(o[0].args, ["remove-worktree", "api/agent-a"]);
        assert!(o[0].removes_files && o[0].writes && !o[0].touches_remote);
        assert_eq!(o[0].steps[0].verb, "remove_worktree");
        // Nothing here made a new commit, so nothing skips the recency rule.
        assert!(!o[0].command.contains("--just-saved"));
        let pushed_first = for_wt(true, wt(0, 2, None, DAY), None);
        let both = pushed_first
            .iter()
            .find(|o| o.kind == OptionKind::PushAndRemove)
            .unwrap();
        assert!(!both.command.contains("--just-saved"), "{}", both.command);
    }

    fn report_for(remote: bool, w: LinkedWorktree) -> OptionsReport {
        let r = repo(remote, vec![w]);
        let target = Target::linked(&r, &r.worktrees[0]);
        report(&target, &[], NOW)
    }

    fn names(files: &[&str]) -> Vec<String> {
        files.iter().map(|f| f.to_string()).collect()
    }

    /// The model cannot see ignored files, so a pushed, quiet worktree is
    /// offered a removal. Once an adapter has looked inside and found a `.env`,
    /// that removal is named as refused and goes behind "look at it", which
    /// then leads and says what to look at: the recommendation is always
    /// something that can be carried out.
    #[test]
    fn a_removal_that_would_be_refused_for_an_ignored_file_is_named_and_not_recommended() {
        let mut rep = report_for(true, wt(0, 0, None, DAY));
        assert_eq!(kinds(&rep.options), [OptionKind::Remove, OptionKind::Open]);
        // Nothing has looked inside yet: only what is always true is said.
        let before = rep.options[0].steps[0].touches.clone();
        assert!(
            before.contains("ignored build folders go with it"),
            "{before}"
        );
        assert!(!before.contains("such as .env"), "{before}");

        rep.hold_back_removal(&names(&[".env"]));
        check_shape(&rep.options);
        assert_eq!(kinds(&rep.options), [OptionKind::Open, OptionKind::Remove]);
        let (open, remove) = (&rep.options[0], &rep.options[1]);
        assert!(open.recommended && !remove.recommended);
        assert!(open.why.contains(".env"), "{}", open.why);
        assert!(open.why.contains("exist nowhere else"), "{}", open.why);
        // The removal stays on the list, naming what holds it back.
        let step = &remove.steps[0].touches;
        assert!(step.contains(".env") && step.contains("refused"), "{step}");
        assert!(!step.contains("go with it"), "{step}");
        assert!(remove.why.contains(".env"), "{}", remove.why);
        assert!(remove.writes && remove.removes_files);

        // Safe to say twice: nothing is repeated or re-ordered.
        let once = rep.clone();
        rep.hold_back_removal(&names(&[".env"]));
        assert_eq!(rep, once);
    }

    /// Nothing found, nothing changed: an empty list leaves the options as the
    /// engine made them.
    #[test]
    fn no_ignored_files_leave_the_options_alone() {
        let rep = report_for(true, wt(0, 0, None, DAY));
        let mut looked = rep.clone();
        looked.hold_back_removal(&[]);
        assert_eq!(looked, rep);
        // And a checkout with no removal on its list has nothing to hold back.
        let mut waiting = report_for(true, wt(2, 0, Some(60), DAY));
        let same = waiting.clone();
        waiting.hold_back_removal(&names(&[".env"]));
        assert_eq!(waiting, same);
    }

    /// The chains that end in a removal are held back too, behind what can be
    /// carried out, and a leader that still works keeps its place.
    #[test]
    fn the_chains_that_end_in_a_removal_follow_the_options_that_can_be_carried_out() {
        let mut saving = report_for(true, wt(3, 0, Some(2 * HOUR), DAY));
        assert_eq!(
            kinds(&saving.options),
            [
                OptionKind::Save,
                OptionKind::SaveAndRemove,
                OptionKind::Stash,
                OptionKind::Open
            ]
        );
        let lead_why = saving.options[0].why.clone();
        saving.hold_back_removal(&names(&[".env", "secrets/prod.key"]));
        check_shape(&saving.options);
        assert_eq!(
            kinds(&saving.options),
            [
                OptionKind::Save,
                OptionKind::Stash,
                OptionKind::Open,
                OptionKind::SaveAndRemove
            ]
        );
        // The leader is not touched: it was never held.
        assert_eq!(saving.options[0].why, lead_why);
        let chain = saving.options.last().unwrap();
        let removal = chain.steps.last().unwrap();
        assert_eq!(removal.verb, "remove_worktree");
        assert!(
            removal.touches.contains(".env, secrets/prod.key"),
            "{removal:?}"
        );
        // The save before it still reads as it did.
        assert!(!chain.steps[0].touches.contains("refused"), "{chain:?}");

        let mut pushing = report_for(true, wt(0, 2, None, DAY));
        pushing.hold_back_removal(&names(&[".env"]));
        check_shape(&pushing.options);
        assert_eq!(pushing.options[0].kind, OptionKind::Push);
        assert_eq!(
            pushing.options.last().map(|o| o.kind),
            Some(OptionKind::PushAndRemove)
        );
        assert!(pushing.options.last().unwrap().why.contains(".env"));
    }

    /// A long list is cut, saying how many more.
    #[test]
    fn many_ignored_files_are_listed_up_to_a_few_and_counted() {
        let many: Vec<String> = (1..=7).map(|n| format!("secret-{n}.env")).collect();
        let mut rep = report_for(true, wt(0, 0, None, DAY));
        rep.hold_back_removal(&many);
        let why = &rep.options[0].why;
        assert!(
            why.contains("secret-1.env, secret-2.env, secret-3.env, secret-4.env and 3 more"),
            "{why}"
        );
        assert!(!why.contains("secret-5.env"), "{why}");
        assert_eq!(name_list(&many[..2], 4), "secret-1.env, secret-2.env");
    }

    /// A name read off a disk reaches a terminal in a sentence, so it carries
    /// no control or invisible character.
    #[test]
    fn a_name_from_a_disk_is_made_printable() {
        let hostile = ".evil\u{1b}[2J\u{1b}[31mPWNED\u{7}\u{202e}txt\u{200b}";
        let clean = printable(hostile);
        assert_eq!(clean, ".evil?[2J?[31mPWNED?txt");
        assert!(!clean.chars().any(|c| c.is_control()));
        assert_eq!(printable("plain name.txt"), "plain name.txt");
        assert_eq!(printable("naïve café 日本"), "naïve café 日本");
    }

    /// The only option whose chain makes a commit of its own says so, and only
    /// on its last step.
    #[test]
    fn only_save_and_remove_follows_its_own_commit() {
        let o = for_wt(true, wt(3, 0, Some(2 * HOUR), DAY), None);
        let flagged: Vec<(OptionKind, bool)> = o
            .iter()
            .map(|o| (o.kind, o.command.contains("--just-saved")))
            .collect();
        assert_eq!(
            flagged,
            [
                (OptionKind::Save, false),
                (OptionKind::SaveAndRemove, true),
                (OptionKind::Stash, false),
                (OptionKind::Open, false)
            ]
        );
        let steps: Vec<&str> = o[1].command.split(" && ").collect();
        assert_eq!(steps.len(), 3);
        assert!(!steps[0].contains("--just-saved") && !steps[1].contains("--just-saved"));
        assert!(steps[2].contains("--just-saved"));
    }

    /// Codex and `git worktree add --detach` leave a worktree on no branch. With
    /// nothing in it that needs a branch (nothing to commit, nothing to push) it
    /// is judged like any clean worktree: saved, so removable.
    #[test]
    fn a_clean_worktree_on_no_branch_that_is_all_on_a_remote_can_be_removed() {
        let mut w = wt(0, 0, None, DAY);
        w.branch = Branch::Detached("abc1234".to_string());
        let o = for_wt(true, w, None);
        check_shape(&o);
        assert_eq!(kinds(&o), [OptionKind::Remove, OptionKind::Open]);
        assert_eq!(o[0].command, "cohors remove-worktree api/agent-a");
        // There is no branch to say "stays" about.
        assert!(
            !o[0].steps[0].touches.contains("branch"),
            "{:?}",
            o[0].steps
        );
    }

    #[test]
    fn a_worktree_on_no_branch_that_holds_something_is_only_looked_at() {
        // Uncommitted files: a commit has nowhere to go.
        let mut dirty = wt(2, 0, Some(2 * HOUR), DAY);
        dirty.branch = Branch::Detached("abc1234".to_string());
        let o = for_wt(true, dirty, None);
        check_shape(&o);
        assert_eq!(kinds(&o), [OptionKind::Open]);
        assert!(o[0].why.contains("no branch"), "{}", o[0].why);
        // Commits that are on no remote: a push has nowhere to go either.
        let mut ahead = wt(0, 2, None, DAY);
        ahead.branch = Branch::Detached("abc1234".to_string());
        let o = for_wt(true, ahead, None);
        assert_eq!(kinds(&o), [OptionKind::Open]);
        assert!(o[0].why.contains("no branch"), "{}", o[0].why);
    }

    /// A removal names its branch only when there is one.
    #[test]
    fn a_named_branch_is_said_to_stay_after_a_removal() {
        let o = for_wt(true, wt(0, 0, None, DAY), None);
        assert!(o[0].steps[0].touches.contains("its branch stays"));
    }

    #[test]
    fn a_locked_worktree_is_never_offered_for_removal() {
        let mut w = wt(0, 0, None, DAY);
        w.locked = true;
        let o = for_wt(true, w, None);
        check_shape(&o);
        assert_eq!(kinds(&o), [OptionKind::Open]);
        let mut w = wt(0, 2, None, DAY);
        w.locked = true;
        assert_eq!(
            kinds(&for_wt(true, w, None)),
            [OptionKind::Push, OptionKind::Open]
        );
    }

    #[test]
    fn no_remote_offers_a_commit_and_never_a_removal() {
        // Dirty, no session.
        let o = for_wt(false, wt(3, 0, Some(2 * HOUR), DAY), None);
        check_shape(&o);
        assert_eq!(kinds(&o), [OptionKind::Commit, OptionKind::Open]);
        assert_eq!(o[0].command, "cohors commit -m '<message>' api/agent-a");
        assert!(o[0].writes && !o[0].touches_remote);
        // Dirty, with a session: commit is recommended, hand back follows.
        let s = claude_session();
        let o = for_wt(false, wt(3, 0, Some(2 * HOUR), DAY), Some(&s));
        check_shape(&o);
        assert_eq!(
            kinds(&o),
            [OptionKind::Commit, OptionKind::HandBack, OptionKind::Open]
        );
        // Clean with a session.
        let o = for_wt(false, wt(0, 0, None, DAY), Some(&s));
        check_shape(&o);
        assert_eq!(kinds(&o), [OptionKind::HandBack, OptionKind::Open]);
        // Clean, no session: only a look.
        let o = for_wt(false, wt(0, 0, None, DAY), None);
        check_shape(&o);
        assert_eq!(kinds(&o), [OptionKind::Open]);
        // Whatever the state, nothing removes a worktree with no remote.
        for w in [wt(0, 0, None, DAY), wt(3, 0, Some(2 * HOUR), DAY)] {
            let o = for_wt(false, w, Some(&s));
            assert!(
                o.iter().all(|o| !o.removes_files
                    && !matches!(
                        o.kind,
                        OptionKind::Remove | OptionKind::SaveAndRemove | OptionKind::PushAndRemove
                    )),
                "{:?}",
                kinds(&o)
            );
        }
    }

    #[test]
    fn an_agent_still_writing_gets_a_wait_and_nothing_that_writes() {
        let s = claude_session();
        // Changed two minutes ago.
        for session in [None, Some(&s)] {
            let o = for_wt(true, wt(3, 0, Some(120), DAY), session);
            check_shape(&o);
            assert_eq!(kinds(&o), [OptionKind::Wait, OptionKind::Open]);
            assert!(o.iter().all(|o| !o.writes && !o.removes_files));
            assert!(o[0].why.contains("2 minutes ago"), "{}", o[0].why);
        }
        // When the files last changed could not be read: fail closed.
        let o = for_wt(true, wt(3, 0, None, DAY), None);
        assert_eq!(kinds(&o), [OptionKind::Wait, OptionKind::Open]);
        assert!(o[0].why.contains("unknown"));
        // Right at the edge: ten minutes is quiet enough.
        let o = for_wt(true, wt(3, 0, Some(ACTIVE_WORKTREE_SECS), DAY), None);
        assert_eq!(o[0].kind, OptionKind::Save);
        let o = for_wt(true, wt(3, 0, Some(ACTIVE_WORKTREE_SECS - 1), DAY), None);
        assert_eq!(o[0].kind, OptionKind::Wait);
    }

    #[test]
    fn a_fresh_commit_holds_back_a_removal_but_not_a_push() {
        // Nothing left, but committed two minutes ago: wait, do not remove.
        let o = for_wt(true, wt(0, 0, None, 120), None);
        check_shape(&o);
        assert_eq!(kinds(&o), [OptionKind::Wait, OptionKind::Open]);
        // Unpushed and fresh: pushing is harmless, removing is not offered.
        let o = for_wt(true, wt(0, 2, None, 120), None);
        assert_eq!(kinds(&o), [OptionKind::Push, OptionKind::Open]);
    }

    #[test]
    fn conflicts_and_operations_offer_only_a_look_and_the_hand_back() {
        let s = claude_session();
        let mut conflicted = wt(3, 0, Some(2 * HOUR), DAY);
        conflicted.status.conflicted = 1;
        for (session, expect) in [
            (None, vec![OptionKind::Open]),
            (Some(&s), vec![OptionKind::Open, OptionKind::HandBack]),
        ] {
            let o = for_wt(true, conflicted.clone(), session);
            check_shape(&o);
            assert_eq!(kinds(&o), expect);
            assert!(o.iter().all(|o| !o.writes && !o.removes_files));
        }
        // A main checkout paused mid-merge, with a session.
        let mut r = repo(true, Vec::new());
        r.operation = Some(RepoOperation::Merge);
        let mut main = claude_session();
        main.cwd = "/code/api".to_string();
        let target = Target {
            repo: &r,
            worktree: None,
        };
        let o = options(&target, Some(&main), NOW);
        check_shape(&o);
        assert_eq!(kinds(&o), [OptionKind::Open, OptionKind::HandBack]);
        assert!(o[0].why.contains("merge is in progress"), "{}", o[0].why);
        // A detached worktree has no branch to commit or push on.
        let mut detached = wt(3, 0, Some(2 * HOUR), DAY);
        detached.branch = Branch::Detached("abc1234".to_string());
        let o = for_wt(true, detached, None);
        assert_eq!(kinds(&o), [OptionKind::Open]);
    }

    #[test]
    fn a_missing_folder_can_only_be_looked_at() {
        let mut w = wt(0, 0, None, DAY);
        w.missing = true;
        let o = for_wt(true, w, None);
        check_shape(&o);
        assert_eq!(kinds(&o), [OptionKind::Open]);
        assert!(o[0].why.contains("prune"));
    }

    #[test]
    fn a_main_checkout_gets_the_analogous_subset_and_is_never_removed() {
        let s = {
            let mut s = claude_session();
            s.cwd = "/code/api".to_string();
            s
        };
        // Dirty, session: hand back, save, stash, open (no "and remove").
        let mut r = repo(true, Vec::new());
        r.worktree.modified = 3;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        let o = options(&target, Some(&s), NOW);
        check_shape(&o);
        assert_eq!(
            kinds(&o),
            [
                OptionKind::HandBack,
                OptionKind::Save,
                OptionKind::Stash,
                OptionKind::Open
            ]
        );
        assert_eq!(o[0].command, "cohors handback api");
        assert_eq!(
            o[1].command,
            "cohors commit -m '<message>' api && cohors push api"
        );
        // Dirty, no session.
        let o = options(&target, None, NOW);
        assert_eq!(
            kinds(&o),
            [OptionKind::Save, OptionKind::Stash, OptionKind::Open]
        );
        // Only unpushed commits.
        let mut r = repo(true, Vec::new());
        r.upstream = Some(Upstream {
            name: "origin/main".to_string(),
            ahead: 2,
            behind: 0,
        });
        let target = Target {
            repo: &r,
            worktree: None,
        };
        let o = options(&target, None, NOW);
        check_shape(&o);
        assert_eq!(kinds(&o), [OptionKind::Push, OptionKind::Open]);
        // Nothing left: a main checkout is looked at, never removed.
        let r = repo(true, Vec::new());
        let target = Target {
            repo: &r,
            worktree: None,
        };
        let o = options(&target, None, NOW);
        check_shape(&o);
        assert_eq!(kinds(&o), [OptionKind::Open]);
        // No remote at all: a commit when dirty.
        let mut r = repo(false, Vec::new());
        r.worktree.untracked = 1;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        let o = options(&target, None, NOW);
        assert_eq!(kinds(&o), [OptionKind::Commit, OptionKind::Open]);
        // A diverged branch: a push would be rejected.
        let mut r = repo(true, Vec::new());
        r.upstream = Some(Upstream {
            name: "origin/main".to_string(),
            ahead: 1,
            behind: 1,
        });
        let target = Target {
            repo: &r,
            worktree: None,
        };
        let o = options(&target, None, NOW);
        assert_eq!(kinds(&o), [OptionKind::Open]);
        assert!(o[0].why.contains("moved on"));
    }

    #[test]
    fn a_main_checkout_never_waits_on_a_change_time_it_cannot_have() {
        let mut r = repo(true, Vec::new());
        r.worktree.modified = 1;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        // A main checkout has no change time; it is the person's own folder.
        assert_eq!(options(&target, None, NOW)[0].kind, OptionKind::Save);
    }

    #[test]
    fn a_main_checkout_with_a_branch_no_remote_has_is_pushed_to_publish_it() {
        let mut r = repo(true, Vec::new());
        r.upstream = None; // has a remote, but this branch was never pushed
        let target = Target {
            repo: &r,
            worktree: None,
        };
        let o = options(&target, None, NOW);
        assert_eq!(kinds(&o), [OptionKind::Push, OptionKind::Open]);
    }

    #[test]
    fn the_same_inputs_give_the_same_list() {
        let s = claude_session();
        let w = wt(3, 2, Some(2 * HOUR), DAY);
        assert_eq!(for_wt(true, w.clone(), Some(&s)), for_wt(true, w, Some(&s)));
    }

    #[test]
    fn options_round_trip_through_json() {
        let o = for_wt(true, wt(3, 0, Some(2 * HOUR), DAY), None);
        let json = serde_json::to_string(&o).unwrap();
        assert!(json.contains("\"save_and_remove\""));
        assert_eq!(serde_json::from_str::<Vec<WorkOption>>(&json).unwrap(), o);
    }

    // ── attribution ─────────────────────────────────────────────────────────

    #[test]
    fn a_worktrees_folder_says_who_made_it() {
        let cases = [
            ("/code/api/.claude/worktrees/x", Maker::Claude),
            ("/Users/me/.codex/worktrees/ab12/api", Maker::Codex),
            ("/Users/me/.cursor/worktrees/api/x", Maker::Cursor),
            ("C:\\Users\\me\\.claude\\worktrees\\x", Maker::Claude),
            ("/code/api-wt", Maker::Git),
            ("/code/claude/api", Maker::Git),
        ];
        for (path, expect) in cases {
            assert_eq!(maker_of(path, None), expect, "{path}");
        }
        assert_eq!(Maker::Git.label(), "git");
        assert_eq!(Maker::Claude.label(), "Claude");
    }

    #[test]
    fn a_sessions_runner_outranks_the_folder() {
        let mut s = claude_session();
        // A Codex conversation in a folder with no marker.
        s.runner = "codex".to_string();
        assert_eq!(maker_of("/code/api-wt", Some(&s)), Maker::Codex);
        // Even under another agent's folder.
        assert_eq!(
            maker_of("/code/api/.claude/worktrees/x", Some(&s)),
            Maker::Codex
        );
        s.runner = "claude-code".to_string();
        assert_eq!(maker_of("/code/api-wt", Some(&s)), Maker::Claude);
        // A runner cohors does not know falls back to the folder.
        s.runner = "someone-else".to_string();
        assert_eq!(maker_of("/code/api/.cursor/x", Some(&s)), Maker::Cursor);
        assert_eq!(maker_of("/code/api-wt", Some(&s)), Maker::Git);
    }

    #[test]
    fn the_hand_back_names_whoever_made_the_work() {
        let mut s = claude_session();
        s.runner = "codex".to_string();
        let o = for_wt(true, wt(3, 0, Some(2 * HOUR), DAY), Some(&s));
        assert_eq!(o[0].label, "Hand back to Codex");
        // A worktree no known agent made: "your agent".
        let mut w = wt(3, 0, Some(2 * HOUR), DAY);
        w.path = "/code/api-wt".into();
        s.runner = "someone-else".to_string();
        let o = for_wt(true, w, Some(&s));
        assert_eq!(o[0].label, "Hand back to your agent");
    }

    #[test]
    fn the_hand_back_carries_the_request_the_agent_is_asked() {
        let s = claude_session();
        let o = for_wt(true, wt(4, 2, Some(2 * HOUR), DAY), Some(&s));
        assert_eq!(o[0].kind, OptionKind::HandBack);
        assert_eq!(
            o[0].request.as_deref(),
            Some(
                "You left 4 uncommitted files and 2 unpushed commits on worktree-agent-a. \
                 Finish the work, commit it with a clear message, and push the branch. \
                 Do not force-push."
            )
        );
        // Counts and the branch only: the session's title (somebody's words)
        // is never part of what the agent is told.
        assert!(!o[0].request.as_deref().unwrap().contains(&s.title));
        // No other option has a request, and it survives a trip through JSON
        // (and is left out of every option that has none).
        for other in &o[1..] {
            assert_eq!(other.request, None, "{:?}", other.kind);
        }
        let json = serde_json::to_value(&o).unwrap();
        assert!(json[0]["request"].is_string());
        assert!(json[1].get("request").is_none());
        let back: Vec<WorkOption> = serde_json::from_value(json).unwrap();
        assert_eq!(back, o);
    }

    #[test]
    fn the_request_follows_the_state_of_the_work() {
        let s = claude_session();
        // Only commits left: no file is mentioned.
        let o = for_wt(true, wt(0, 3, Some(2 * HOUR), DAY), Some(&s));
        let hand = o.iter().find(|o| o.kind == OptionKind::HandBack).unwrap();
        let text = hand.request.as_deref().unwrap();
        assert!(
            text.starts_with("You left 3 unpushed commits on worktree-agent-a."),
            "{text}"
        );
        assert!(!text.contains("uncommitted"), "{text}");
        // No remote: asked to commit, not to push.
        let o = for_wt(false, wt(2, 0, Some(2 * HOUR), DAY), Some(&s));
        let hand = o.iter().find(|o| o.kind == OptionKind::HandBack).unwrap();
        let text = hand.request.as_deref().unwrap();
        assert!(
            text.contains("nothing to push") && !text.contains("push the branch"),
            "{text}"
        );
        // A conflict: said first.
        let mut conflicted = wt(2, 0, Some(2 * HOUR), DAY);
        conflicted.status.conflicted = 1;
        let o = for_wt(true, conflicted, Some(&s));
        let hand = o.iter().find(|o| o.kind == OptionKind::HandBack).unwrap();
        assert!(hand.request.as_deref().unwrap().contains("merge conflicts"));
    }

    // ── finding a target and its session ────────────────────────────────────

    #[test]
    fn a_target_is_a_repo_a_worktree_or_a_worktrees_folder() {
        let fleet = vec![repo(true, vec![wt(0, 0, None, DAY)])];
        let t = find_target(&fleet, "api").unwrap();
        assert!(t.worktree.is_none());
        assert_eq!(t.address(), "api");
        let t = find_target(&fleet, "api/agent-a").unwrap();
        assert_eq!(t.address(), "api/agent-a");
        // By branch, by folder name, by the folder itself.
        for key in [
            "api/worktree-agent-a",
            "/code/api/.claude/worktrees/agent-a",
        ] {
            assert_eq!(
                find_target(&fleet, key).unwrap().address(),
                "api/agent-a",
                "{key}"
            );
        }
        assert_eq!(
            find_target(&fleet, "api/nope").unwrap_err(),
            TargetError::NoWorktree {
                repo: "api".to_string(),
                known: vec!["agent-a".to_string()]
            }
        );
        assert_eq!(find_target(&fleet, "zzz").unwrap_err(), TargetError::NoRepo);
        assert_eq!(
            find_target(&fleet, "zzz/x").unwrap_err(),
            TargetError::NoRepo
        );
    }

    #[test]
    fn a_worktrees_row_resolves_to_its_main_checkouts_worktree() {
        let main = repo(true, vec![wt(0, 0, None, DAY)]);
        let row = Target::linked(&main, &main.worktrees[0]).as_row();
        assert_eq!(row.name, "api/agent-a");
        assert_eq!(
            row.path.as_deref(),
            Some(Utf8Path::new("/code/api/.claude/worktrees/agent-a"))
        );
        let fleet = vec![main, row];
        // Typing the row's name finds the worktree of the main checkout, with
        // the facts only the main row holds (when its files last changed).
        let t = find_target(&fleet, "api/agent-a").unwrap();
        assert!(t.worktree.is_some());
        assert_eq!(t.repo.name, "api");
    }

    /// The fleet as a lone repository (or a worktree kept beside its repository)
    /// has it: the main row's own list of worktrees is empty, because the
    /// scanner takes off it every worktree that is a row of its own, and the
    /// worktree is a row with `linked` set instead.
    fn lone_fleet(w: LinkedWorktree) -> Vec<RepoSnapshot> {
        let full = repo(true, vec![w]);
        let row = Target::linked(&full, &full.worktrees[0]).as_row();
        let mut main = full.clone();
        main.worktrees = Vec::new();
        vec![main, row]
    }

    #[test]
    fn a_worktree_that_is_only_a_row_is_found_by_every_name_it_answers_to() {
        let fleet = lone_fleet(wt(3, 0, Some(2 * HOUR), DAY));
        assert!(fleet[0].worktrees.is_empty());
        // By name, by branch, by the folder itself.
        for key in [
            "api/agent-a",
            "api/worktree-agent-a",
            "/code/api/.claude/worktrees/agent-a",
        ] {
            let t = find_target(&fleet, key).unwrap_or_else(|e| panic!("{key}: {e}"));
            assert_eq!(t.address(), "api/agent-a", "{key}");
            assert_eq!(t.repo.name, "api", "{key}");
            // Its facts come from its row, not from a list it is not on.
            let w = t.worktree().expect("a worktree, not a main checkout");
            assert_eq!(w.status.total(), 3, "{key}");
            assert_eq!(w.touched, Some(NOW - 2 * HOUR), "{key}");
        }
        // The repository itself is still the main checkout.
        assert!(find_target(&fleet, "api").unwrap().worktree.is_none());
        // A miss names the worktrees there are, the rows included.
        assert_eq!(
            find_target(&fleet, "api/nope").unwrap_err(),
            TargetError::NoWorktree {
                repo: "api".to_string(),
                known: vec!["agent-a".to_string()]
            }
        );
    }

    /// The row's own name (what the dashboard lists it as) names the worktree
    /// too: it is not mistaken for a main checkout called `agent-a`.
    #[test]
    fn a_worktree_rows_own_name_finds_the_worktree_not_a_main_checkout() {
        let mut fleet = lone_fleet(wt(3, 0, Some(2 * HOUR), DAY));
        fleet[1].name = "agent-a".to_string();
        let t = find_target(&fleet, "agent-a").unwrap();
        assert_eq!(t.address(), "api/agent-a");
        assert!(t.worktree.is_some());
        let rep = report(&t, &[], NOW);
        assert_eq!(rep.maker, Some(Maker::Claude));
        assert!(rep.state.contains("3 uncommitted files"), "{}", rep.state);
    }

    /// A worktree that is a row is judged by the same rules as one on its main
    /// row's list: an agent still writing gets a wait, a long-quiet one is
    /// saved, a clean one that is all on a remote can go.
    #[test]
    fn a_worktree_that_is_a_row_is_judged_like_any_other() {
        let judged = |w: LinkedWorktree| {
            let fleet = lone_fleet(w);
            let t = find_target(&fleet, "api/agent-a").unwrap();
            kinds(&options(&t, None, NOW))
        };
        // Files changed a minute ago: the agent may still be writing.
        assert_eq!(
            judged(wt(3, 0, Some(60), DAY)),
            [OptionKind::Wait, OptionKind::Open]
        );
        // A change time that could not be read counts as recent: fail closed.
        assert_eq!(
            judged(wt(3, 0, None, DAY)),
            [OptionKind::Wait, OptionKind::Open]
        );
        // Quiet for two hours: save it.
        assert_eq!(
            judged(wt(3, 0, Some(2 * HOUR), DAY))[..2],
            [OptionKind::Save, OptionKind::SaveAndRemove]
        );
        // Nothing left and all on a remote: remove it.
        assert_eq!(
            judged(wt(0, 0, None, DAY)),
            [OptionKind::Remove, OptionKind::Open]
        );
        // Locked, git will not remove it, whatever the row says.
        let mut locked = wt(0, 0, None, DAY);
        locked.locked = true;
        assert_eq!(judged(locked), [OptionKind::Open]);
    }

    #[test]
    fn a_worktree_as_a_row_carries_its_own_state_and_belongs_to_its_main() {
        let mut main = repo(true, vec![wt(3, 2, Some(2 * HOUR), DAY)]);
        // The main checkout's count of what its own branch holds is not the
        // worktree's, so the row never inherits it.
        main.local_commits = 9;
        let row = Target::linked(&main, &main.worktrees[0]).as_row();
        assert_eq!(row.local_commits, 0);
        assert_eq!(row.worktree.total(), 3);
        assert_eq!(row.unpushed(), 2);
        // What the write layer needs to leave an agent's files alone rides
        // along, and the row turns back into the worktree it came from.
        assert_eq!(
            row.linked.as_ref().and_then(|l| l.touched),
            Some(NOW - 2 * HOUR)
        );
        let back = row.as_linked_worktree().unwrap();
        assert_eq!(back.touched, main.worktrees[0].touched);
        assert_eq!(back.path, main.worktrees[0].path);
        assert_eq!(back.name, "agent-a");
        assert_eq!(row.main_checkout(), Some(Utf8Path::new("/code/api")));
        assert!(row.worktrees.is_empty());
        // A main checkout is its own row.
        let own = Target {
            repo: &main,
            worktree: None,
        }
        .as_row();
        assert_eq!(own, main);
    }

    #[test]
    fn the_newest_session_in_a_checkout_is_the_one_and_a_main_does_not_claim_a_worktrees() {
        let r = repo(true, vec![wt(3, 0, Some(2 * HOUR), DAY)]);
        let in_wt = claude_session();
        let mut newer = claude_session();
        newer.id = "sess-2".to_string();
        newer.last_active = NOW - HOUR;
        let mut in_main = claude_session();
        in_main.id = "sess-main".to_string();
        in_main.cwd = "/code/api".to_string();
        let mut old = claude_session();
        old.id = "sess-old".to_string();
        old.last_active = NOW - 90 * DAY;
        let sessions = vec![in_wt, newer, in_main, old];

        let worktree = Target::linked(&r, &r.worktrees[0]);
        assert_eq!(session_for(&sessions, &worktree, NOW).unwrap().id, "sess-2");
        let main = Target {
            repo: &r,
            worktree: None,
        };
        assert_eq!(session_for(&sessions, &main, NOW).unwrap().id, "sess-main");
        // Without a session of its own, a main checkout has none.
        assert!(session_for(&sessions[..2], &main, NOW).is_none());
        // A session older than a month is history.
        assert!(session_for(&sessions[3..], &worktree, NOW).is_none());
    }

    #[test]
    fn the_report_carries_the_state_the_maker_and_the_options() {
        let s = claude_session();
        let r = repo(true, vec![wt(3, 2, Some(2 * HOUR), DAY)]);
        let target = Target::linked(&r, &r.worktrees[0]);
        let rep = report(&target, std::slice::from_ref(&s), NOW);
        assert_eq!(rep.target, "api/agent-a");
        assert_eq!(rep.maker, Some(Maker::Claude));
        assert_eq!(rep.session.as_ref().map(|s| s.id.as_str()), Some("sess-1"));
        assert_eq!(rep.state, "3 uncommitted files, 2 commits not pushed");
        assert_eq!(rep.options, options(&target, Some(&s), NOW));
        assert_eq!(rep.branch.as_deref(), Some("worktree-agent-a"));
        // A main checkout has no maker.
        let main = Target {
            repo: &r,
            worktree: None,
        };
        assert_eq!(report(&main, &[], NOW).maker, None);
        assert_eq!(state_line(&main), "nothing left to save");
    }

    // ── the commit message an option offers ─────────────────────────────────

    fn basis() -> crate::commit_message::Basis {
        crate::commit_message::Basis {
            subjects: vec!["feat(cart): add an empty state".to_string()],
            title: Some("Finish the empty cart".to_string()),
            paths: vec!["src/cart/Empty.tsx".to_string()],
        }
    }

    #[test]
    fn only_the_options_that_commit_carry_a_drafted_message() {
        let s = claude_session();
        let r = repo(true, vec![wt(3, 0, Some(2 * HOUR), DAY)]);
        let target = Target::linked(&r, &r.worktrees[0]);
        let mut rep = report(&target, std::slice::from_ref(&s), NOW);
        assert!(rep.needs_message());
        assert!(rep.options.iter().all(|o| o.message.is_none()));
        rep.attach_drafts(&basis());
        for option in &rep.options {
            // Save and save-and-remove commit; hand back, stash and open do not.
            assert_eq!(
                option.message.is_some(),
                option.needs_message(),
                "{:?}",
                option.kind
            );
        }
        let kinds_with: Vec<OptionKind> = rep
            .options
            .iter()
            .filter(|o| o.message.is_some())
            .map(|o| o.kind)
            .collect();
        assert_eq!(kinds_with, [OptionKind::Save, OptionKind::SaveAndRemove]);
        // One drafted message, the same on both.
        assert_eq!(
            rep.options
                .iter()
                .filter_map(|o| o.message.as_deref())
                .collect::<Vec<_>>(),
            ["feat(cart): finish the empty cart"; 2]
        );
    }

    #[test]
    fn a_report_with_nothing_to_commit_is_left_as_it_is() {
        let r = repo(true, vec![wt(0, 2, Some(2 * HOUR), DAY)]);
        let target = Target::linked(&r, &r.worktrees[0]);
        let mut rep = report(&target, &[], NOW);
        assert!(!rep.needs_message());
        let before = rep.clone();
        rep.attach_drafts(&basis());
        assert_eq!(rep, before);
    }

    #[test]
    fn a_confirmation_offers_the_draft_the_placeholder_and_a_blank_in_that_order() {
        use crate::commit_message::MessageKind;
        let s = claude_session();
        let r = repo(true, vec![wt(3, 0, Some(2 * HOUR), DAY)]);
        let target = Target::linked(&r, &r.worktrees[0]);
        let mut rep = report(&target, std::slice::from_ref(&s), NOW);
        rep.attach_drafts(&basis());
        let save = rep
            .options
            .iter()
            .find(|o| o.kind == OptionKind::Save)
            .unwrap()
            .clone();
        let got = rep.message_choices(&save);
        assert_eq!(
            got.iter().map(|c| c.kind).collect::<Vec<_>>(),
            [MessageKind::Drafted, MessageKind::Wip, MessageKind::Own]
        );
        assert_eq!(got[0].message, "feat(cart): finish the empty cart");
        assert_eq!(
            got[1].message,
            "wip: work left by Claude on worktree-agent-a"
        );
        // An option that does not commit offers no message.
        let open = rep
            .options
            .iter()
            .find(|o| o.kind == OptionKind::Open)
            .unwrap();
        assert!(rep.message_choices(open).is_empty());
    }

    #[test]
    fn without_a_draft_the_default_is_the_placeholder_that_is_never_wrong() {
        let r = repo(true, vec![wt(3, 0, Some(2 * HOUR), DAY)]);
        let target = Target::linked(&r, &r.worktrees[0]);
        let rep = report(&target, &[], NOW);
        let save = rep
            .options
            .iter()
            .find(|o| o.kind == OptionKind::Save)
            .unwrap();
        let got = rep.message_choices(save);
        assert_eq!(got[0].message, got[1].message);
        assert!(got[0].message.starts_with("wip: work left"));
    }

    #[test]
    fn the_drafted_message_round_trips_through_json_and_is_left_out_when_absent() {
        let r = repo(true, vec![wt(3, 0, Some(2 * HOUR), DAY)]);
        let target = Target::linked(&r, &r.worktrees[0]);
        let mut rep = report(&target, &[], NOW);
        let bare = serde_json::to_value(&rep).unwrap().to_string();
        assert!(!bare.contains("\"message\""), "{bare}");
        rep.attach_drafts(&basis());
        let json = serde_json::to_string(&rep).unwrap();
        assert!(json.contains("\"message\":\"feat(cart)"), "{json}");
        assert_eq!(serde_json::from_str::<OptionsReport>(&json).unwrap(), rep);
    }

    // ── the guide a "Do next" step carries ──────────────────────────────────

    #[test]
    fn the_guide_is_the_recommended_option_of_the_worktree_holding_the_most() {
        let mut small = wt(0, 1, None, DAY);
        small.name = "small".to_string();
        small.path = "/code/api/.claude/worktrees/small".into();
        let big = wt(0, 5, None, DAY);
        let r = repo(true, vec![small, big]);
        let g = guide(std::slice::from_ref(&r), &[], NOW).unwrap();
        assert_eq!(g.target, "api/agent-a");
        assert_eq!(g.kind, OptionKind::Push);
        assert_eq!(g.command, "cohors push api/agent-a");
        assert_eq!(g.args, ["push", "api/agent-a"]);
        // The same recommendation `options` gives for that worktree.
        let target = find_target(std::slice::from_ref(&r), "api/agent-a").unwrap();
        assert_eq!(options(&target, None, NOW)[0].label, g.label);
        // With the agent's conversation known, the guide hands back.
        let mut s = claude_session();
        s.cwd = "/code/api/.claude/worktrees/agent-a".to_string();
        let g = guide(std::slice::from_ref(&r), std::slice::from_ref(&s), NOW).unwrap();
        assert_eq!(g.target, "api/agent-a");
        assert_eq!(
            g.kind,
            OptionKind::Push,
            "unpushed-only prefers pushing over a hand back"
        );
        let dirty = repo(true, vec![wt(3, 0, Some(2 * HOUR), DAY)]);
        let g = guide(std::slice::from_ref(&dirty), std::slice::from_ref(&s), NOW).unwrap();
        assert_eq!(g.kind, OptionKind::HandBack);
        // Clean worktrees and repos without any give no guide.
        assert!(guide(&[repo(true, vec![wt(0, 0, None, DAY)])], &[], NOW).is_none());
        assert!(guide(&[repo(true, Vec::new())], &[], NOW).is_none());
    }

    #[test]
    fn an_address_with_a_space_is_quoted_in_the_command() {
        let mut w = wt(0, 0, None, DAY);
        w.name = "my wt".to_string();
        let o = for_wt(true, w, None);
        assert_eq!(o[0].command, "cohors remove-worktree 'api/my wt'");
        assert_eq!(o[0].args, ["remove-worktree", "api/my wt"]);
    }

    // ---- counts agree with their nouns ------------------------------------

    /// Every sentence the engine builds about a number of things takes its
    /// verb and pronoun from that number: one is "is" and "it", the rest "are"
    /// and "them".
    #[test]
    fn counts_agree_with_their_nouns() {
        // Uncommitted files, saved.
        let one = for_wt(true, wt(1, 0, Some(2 * HOUR), DAY), None);
        assert_eq!(
            one[0].why,
            "1 uncommitted file in worktree agent-a is only on this disk; commit it and push the branch"
        );
        let many = for_wt(true, wt(3, 0, Some(2 * HOUR), DAY), None);
        assert_eq!(
            many[0].why,
            "3 uncommitted files in worktree agent-a are only on this disk; commit them and push the branch"
        );
        // The same, for a main checkout (its own place words).
        let mut r = repo(true, Vec::new());
        r.worktree.modified = 1;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        assert_eq!(
            options(&target, None, NOW)[0].why,
            "1 uncommitted file in the main checkout of api is only on this disk; commit it and push the branch"
        );
        // Commits on no remote.
        assert_eq!(
            for_wt(true, wt(0, 1, None, DAY), None)[0].why,
            "1 commit in worktree agent-a is on no remote yet"
        );
        assert_eq!(
            for_wt(true, wt(0, 2, None, DAY), None)[0].why,
            "2 commits in worktree agent-a are on no remote yet"
        );
        // Files and no remote at all.
        assert_eq!(
            for_wt(false, wt(1, 0, Some(2 * HOUR), DAY), None)[0].why,
            "1 file in worktree agent-a is uncommitted and this repository has no remote, so a commit is as far as it goes"
        );
        assert_eq!(
            for_wt(false, wt(4, 0, Some(2 * HOUR), DAY), None)[0].why,
            "4 files in worktree agent-a are uncommitted and this repository has no remote, so a commit is as far as it goes"
        );
    }

    /// Minutes are counted like everything else: "1 minute", "2 minutes".
    #[test]
    fn minutes_agree_with_their_noun_in_a_wait() {
        let why = |touched_ago: i64| {
            for_wt(true, wt(3, 0, Some(touched_ago), DAY), None)[0]
                .why
                .clone()
        };
        assert!(why(60).contains("changed 1 minute ago"), "{}", why(60));
        assert!(why(120).contains("changed 2 minutes ago"), "{}", why(120));
        assert!(why(30).contains("changed 0 minutes ago"), "{}", why(30));
        assert!(why(60).contains("quiet for 10 minutes"), "{}", why(60));
        let fresh = |commit_ago: i64| {
            for_wt(true, wt(0, 0, None, commit_ago), None)[0]
                .why
                .clone()
        };
        assert!(
            fresh(60).contains("last commit was 1 minute ago"),
            "{}",
            fresh(60)
        );
        assert!(
            fresh(180).contains("last commit was 3 minutes ago"),
            "{}",
            fresh(180)
        );
    }

    /// Across every state with a count in it, no sentence the engine writes
    /// puts a one with a plural noun or a plural verb.
    #[test]
    fn no_text_anywhere_pairs_a_one_with_a_plural() {
        let s = claude_session();
        let forbidden = [
            "1 commits",
            "1 files",
            "1 uncommitted files",
            "1 minutes",
            "1 untracked files",
            "1 commit are",
            "1 file are",
            "1 uncommitted file are",
        ];
        for remote in [true, false] {
            for files in [0, 1, 2] {
                for unpushed in [0, 1, 2] {
                    for touched in [Some(60), Some(2 * HOUR)] {
                        for session in [None, Some(&s)] {
                            let o = for_wt(remote, wt(files, unpushed, touched, DAY), session);
                            for option in &o {
                                let mut text = vec![option.why.clone(), option.label.clone()];
                                text.extend(option.steps.iter().map(|s| s.touches.clone()));
                                for t in text {
                                    for bad in forbidden {
                                        assert!(!t.contains(bad), "`{bad}` in `{t}`");
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // ---- the save-and-remove row of the approved table --------------------

    /// A dirty worktree with a remote and a newest commit that is not fresh
    /// gets Save and remove: payments/fix-login as found has 3 uncommitted
    /// files quiet for an hour and 1 commit on no remote. The chain makes a
    /// newer commit itself and the removal excuses that one, but a commit an
    /// agent made in the last ten minutes holds the row back (see the test
    /// below), so these commits are older than that.
    #[test]
    fn save_and_remove_is_on_the_table_for_a_dirty_worktree_whose_agent_has_gone_quiet() {
        let s = claude_session();
        // Ten minutes exactly is no longer fresh (the window is "under ten").
        for commit_ago in [ACTIVE_WORKTREE_SECS, HOUR, DAY] {
            let with_session = for_wt(true, wt(3, 1, Some(HOUR), commit_ago), Some(&s));
            check_shape(&with_session);
            assert_eq!(
                kinds(&with_session),
                [
                    OptionKind::HandBack,
                    OptionKind::Save,
                    OptionKind::SaveAndRemove,
                    OptionKind::Stash,
                    OptionKind::Open
                ],
                "commit made {commit_ago}s ago"
            );
            let without = for_wt(true, wt(3, 1, Some(HOUR), commit_ago), None);
            assert_eq!(
                kinds(&without),
                [
                    OptionKind::Save,
                    OptionKind::SaveAndRemove,
                    OptionKind::Stash,
                    OptionKind::Open
                ],
                "commit made {commit_ago}s ago"
            );
        }
        // The chain finishes: commit, push, then the removal that follows its
        // own commit. Nothing in it is forced.
        let o = for_wt(true, wt(3, 1, Some(HOUR), HOUR), None);
        let both = o
            .iter()
            .find(|o| o.kind == OptionKind::SaveAndRemove)
            .unwrap();
        assert_eq!(
            both.command,
            "cohors commit -m '<message>' api/agent-a && cohors push api/agent-a && cohors remove-worktree --just-saved api/agent-a"
        );
        assert!(both.writes && both.touches_remote && both.removes_files);
        assert!(!both.command.contains("--force"));
    }

    /// An agent that committed a minute or two ago may still be there: a dirty
    /// worktree's file times only cover its uncommitted files, so that commit
    /// is the one sign of it, and it holds Save and remove back exactly as it
    /// holds back the removal of a clean worktree. The save itself is still
    /// offered, and so is everything that does not take the folder away.
    #[test]
    fn a_commit_an_agent_made_in_the_last_ten_minutes_holds_back_save_and_remove() {
        let s = claude_session();
        for commit_ago in [60, 120, 9 * 60, ACTIVE_WORKTREE_SECS - 1] {
            let with_session = for_wt(true, wt(3, 1, Some(HOUR), commit_ago), Some(&s));
            check_shape(&with_session);
            assert_eq!(
                kinds(&with_session),
                [
                    OptionKind::HandBack,
                    OptionKind::Save,
                    OptionKind::Stash,
                    OptionKind::Open
                ],
                "commit made {commit_ago}s ago"
            );
            let without = for_wt(true, wt(3, 1, Some(HOUR), commit_ago), None);
            assert_eq!(
                kinds(&without),
                [OptionKind::Save, OptionKind::Stash, OptionKind::Open],
                "commit made {commit_ago}s ago"
            );
            // Nothing offered takes the folder away or says it will.
            assert!(
                without
                    .iter()
                    .all(|o| !o.removes_files && !o.command.contains("remove-worktree")),
                "{without:?}"
            );
        }
        // The same worktree with a clean tree and a fresh commit is held back
        // by the same rule, so the two cases agree.
        let clean = for_wt(true, wt(0, 0, None, 60), None);
        assert_eq!(kinds(&clean), [OptionKind::Wait, OptionKind::Open]);
    }

    /// The guards that kept it off the table before still do.
    #[test]
    fn save_and_remove_is_still_never_offered_where_a_removal_must_not_happen() {
        // Locked: git will not remove it.
        let mut locked = wt(3, 1, Some(HOUR), DAY);
        locked.locked = true;
        assert!(!kinds(&for_wt(true, locked, None)).contains(&OptionKind::SaveAndRemove),);
        // No remote: nothing is backed up, so nothing is removed.
        assert!(
            !kinds(&for_wt(false, wt(3, 1, Some(HOUR), DAY), None))
                .contains(&OptionKind::SaveAndRemove)
        );
        // An agent still writing: it waits.
        let waiting = for_wt(true, wt(3, 1, Some(120), 120), None);
        assert_eq!(kinds(&waiting), [OptionKind::Wait, OptionKind::Open]);
        // A main checkout is never removed.
        let mut r = repo(true, Vec::new());
        r.worktree.modified = 3;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        assert!(!kinds(&options(&target, None, NOW)).contains(&OptionKind::SaveAndRemove));
        // A clean worktree whose commit is two minutes old is still held back:
        // with no files there is no change time, so the commit is the only
        // sign of an agent being there.
        let clean = for_wt(true, wt(0, 0, None, 120), None);
        assert_eq!(kinds(&clean), [OptionKind::Wait, OptionKind::Open]);
    }

    // ---- what a push says -------------------------------------------------

    /// A branch with an upstream is added to, and only a branch with none is
    /// published as a new one.
    #[test]
    fn a_push_says_published_as_a_new_branch_only_without_an_upstream() {
        // The main checkout, two commits ahead of origin/main.
        let ahead = |n: u32| {
            let mut r = repo(true, Vec::new());
            r.upstream = Some(Upstream {
                name: "origin/main".to_string(),
                ahead: n,
                behind: 0,
            });
            r
        };
        let r = ahead(2);
        let target = Target {
            repo: &r,
            worktree: None,
        };
        let o = options(&target, None, NOW);
        assert_eq!(o[0].kind, OptionKind::Push);
        assert_eq!(
            o[0].steps[0].touches,
            "2 commits on main to origin (nothing is forced)"
        );
        let r = ahead(1);
        let target = Target {
            repo: &r,
            worktree: None,
        };
        assert_eq!(
            options(&target, None, NOW)[0].steps[0].touches,
            "1 commit on main to origin (nothing is forced)"
        );
        // After a save, the commit the chain makes goes too.
        let mut r = ahead(0);
        r.worktree.modified = 2;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        let save = &options(&target, None, NOW)[0];
        assert_eq!(save.kind, OptionKind::Save);
        assert_eq!(
            save.steps[1].touches,
            "the new commit on main to origin (nothing is forced)"
        );
        let mut r = ahead(2);
        r.worktree.modified = 2;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        assert_eq!(
            options(&target, None, NOW)[0].steps[1].touches,
            "3 commits (the new commit included) on main to origin (nothing is forced)"
        );
        // None of those publishes anything.
        assert!(save.steps.iter().all(|s| !s.touches.contains("new branch")));

        // A branch the remote has never seen is published, and the count is
        // not guessed: there is no upstream to count against.
        let mut r = repo(true, Vec::new());
        r.upstream = None;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        let o = options(&target, None, NOW);
        assert_eq!(o[0].kind, OptionKind::Push);
        assert_eq!(
            o[0].steps[0].touches,
            "the commits on main, published as a new branch on origin (nothing is forced)"
        );
        assert!(
            o[0].why.contains("the branch was never pushed"),
            "{}",
            o[0].why
        );
    }

    /// A branch the remote has never seen has no upstream to count against, so
    /// its `1` is only "at least one". Every sentence about it must agree: the
    /// state line, the push step, the why and the hand-back's request all say
    /// "the commits", never a number that understates the work.
    #[test]
    fn a_branch_never_pushed_is_never_given_a_guessed_commit_count_anywhere() {
        // Five commits sit on `main`, a remote is set, and nothing was ever pushed.
        let mut r = repo(true, Vec::new());
        r.upstream = None;
        r.last_commit = Some(CommitMeta {
            short_id: "abc1234".to_string(),
            author: "me".to_string(),
            timestamp: NOW - DAY,
            summary: "work".to_string(),
        });
        let target = Target {
            repo: &r,
            worktree: None,
        };
        let session = claude_session();

        let state = state_line(&target);
        assert_eq!(state, "commits not pushed (the branch was never pushed)");
        assert!(!state.contains('1'), "{state}");

        let o = options(&target, Some(&session), NOW);
        assert_eq!(o[0].kind, OptionKind::Push);
        assert!(!o[0].why.contains('1'), "{}", o[0].why);
        assert!(!o[0].steps[0].touches.contains('1'), "{:?}", o[0].steps);

        let hand_back = o.iter().find(|o| o.kind == OptionKind::HandBack).unwrap();
        let request = hand_back.request.as_deref().unwrap();
        assert!(
            request.starts_with("You left unpushed commits on main."),
            "{request}"
        );
        assert!(!request.contains("1 unpushed"), "{request}");

        // Dirty on top of that: the files are a real count, the commits are not.
        r.worktree.modified = 2;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        assert_eq!(
            state_line(&target),
            "2 uncommitted files, commits not pushed (the branch was never pushed)"
        );
        let o = options(&target, Some(&session), NOW);
        let hand_back = o.iter().find(|o| o.kind == OptionKind::HandBack).unwrap();
        assert!(
            hand_back
                .request
                .as_deref()
                .unwrap()
                .starts_with("You left 2 uncommitted files and unpushed commits on main."),
            "{:?}",
            hand_back.request
        );

        // With an upstream the count is exact and is said as one.
        let mut ahead = repo(true, Vec::new());
        ahead.upstream = Some(Upstream {
            name: "origin/main".to_string(),
            ahead: 1,
            behind: 0,
        });
        let target = Target {
            repo: &ahead,
            worktree: None,
        };
        assert_eq!(state_line(&target), "1 commit not pushed");
        let o = options(&target, Some(&session), NOW);
        let hand_back = o.iter().find(|o| o.kind == OptionKind::HandBack).unwrap();
        assert!(
            hand_back
                .request
                .as_deref()
                .unwrap()
                .starts_with("You left 1 unpushed commit on main."),
            "{:?}",
            hand_back.request
        );
    }

    /// A worktree's branch is judged the same way, by the upstream the scan
    /// found for it.
    #[test]
    fn a_worktrees_push_follows_its_own_upstream() {
        // Never pushed (an agent's branch, as found): published as new.
        let o = for_wt(true, wt(0, 2, None, DAY), None);
        assert_eq!(
            o[0].steps[0].touches,
            "2 commits on worktree-agent-a, published as a new branch on origin (nothing is forced)"
        );
        // Pushed before with `-u`, and two commits on top since.
        let mut tracked = wt(0, 2, None, DAY);
        tracked.upstream = Some("origin/worktree-agent-a".to_string());
        let o = for_wt(true, tracked.clone(), None);
        assert_eq!(
            o[0].steps[0].touches,
            "2 commits on worktree-agent-a to origin (nothing is forced)"
        );
        assert!(!o[0].steps[0].touches.contains("new branch"));
        // The push-then-remove chain says the same about its push.
        let both = o
            .iter()
            .find(|o| o.kind == OptionKind::PushAndRemove)
            .unwrap();
        assert_eq!(both.steps[0].touches, o[0].steps[0].touches);
        // And a save counts the commit it makes.
        let mut dirty = wt(3, 0, Some(2 * HOUR), DAY);
        dirty.upstream = Some("origin/worktree-agent-a".to_string());
        let o = for_wt(true, dirty, None);
        assert_eq!(
            o[0].steps[1].touches,
            "the new commit on worktree-agent-a to origin (nothing is forced)"
        );
    }

    // ---- what a stash would leave behind ----------------------------------

    /// A stash parks tracked changes and leaves untracked files in the folder,
    /// so it is offered only when it would keep everything.
    #[test]
    fn a_stash_is_offered_only_when_no_untracked_file_would_be_left_behind() {
        // All tracked: offered, and it says all of it is kept.
        let o = for_wt(true, wt(3, 0, Some(2 * HOUR), DAY), None);
        let stash = o.iter().find(|o| o.kind == OptionKind::Stash).unwrap();
        assert!(
            stash.steps[0].touches.contains("all tracked"),
            "{:?}",
            stash.steps
        );
        // Tracked changes beside an untracked file: not offered.
        let mut mixed = wt(3, 0, Some(2 * HOUR), DAY);
        mixed.status.modified = 2;
        mixed.status.untracked = 1;
        let o = for_wt(true, mixed.clone(), None);
        check_shape(&o);
        assert_eq!(
            kinds(&o),
            [
                OptionKind::Save,
                OptionKind::SaveAndRemove,
                OptionKind::Open
            ]
        );
        // Mostly untracked: not offered either; with a session the hand-back
        // and the save, which takes every file, remain.
        let mut mostly = wt(0, 0, Some(2 * HOUR), DAY);
        mostly.status.modified = 1;
        mostly.status.untracked = 5;
        let s = claude_session();
        let o = for_wt(true, mostly, Some(&s));
        assert_eq!(
            kinds(&o),
            [
                OptionKind::HandBack,
                OptionKind::Save,
                OptionKind::SaveAndRemove,
                OptionKind::Open
            ]
        );
        assert!(o.iter().all(|o| !o.command.contains("cohors stash")));
        // Staged changes are tracked: they are parked whole.
        let mut staged = wt(0, 0, Some(2 * HOUR), DAY);
        staged.status.staged = 2;
        assert!(kinds(&for_wt(true, staged, None)).contains(&OptionKind::Stash));
        // The main checkout is held to the same rule.
        let mut r = repo(true, Vec::new());
        r.worktree.modified = 2;
        r.worktree.untracked = 1;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        assert_eq!(
            kinds(&options(&target, None, NOW)),
            [OptionKind::Save, OptionKind::Open]
        );
        r.worktree.untracked = 0;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        assert_eq!(
            kinds(&options(&target, None, NOW)),
            [OptionKind::Save, OptionKind::Stash, OptionKind::Open]
        );
    }

    // ---- commits only this laptop has -------------------------------------

    /// A repository with commits and no remote holds work that exists only on
    /// this laptop. It is said so, and the way out is named.
    #[test]
    fn commits_with_no_remote_are_said_to_be_only_on_this_laptop() {
        let mut r = repo(false, Vec::new());
        r.local_commits = 1;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        assert_eq!(
            state_line(&target),
            "1 commit only on this laptop, no remote"
        );
        let o = options(&target, None, NOW);
        check_shape(&o);
        assert_eq!(kinds(&o), [OptionKind::Open]);
        assert!(
            o[0].why.starts_with("1 commit only on this laptop"),
            "{}",
            o[0].why
        );
        assert!(o[0].why.contains("add a remote"), "{}", o[0].why);
        assert!(
            !o[0].why.contains("nothing here can be pushed"),
            "{}",
            o[0].why
        );
        // One commit is "it"; several, or an unknown number, are "them".
        assert!(
            o[0].why.contains("loses it") && o[0].why.contains("back it up"),
            "{}",
            o[0].why
        );
        // Several, clean.
        r.local_commits = 5;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        let several = &options(&target, None, NOW)[0].why;
        assert!(
            several.starts_with("5 commits only on this laptop")
                && several.contains("loses them")
                && several.contains("back them up"),
            "{several}"
        );
        // Several, with files beside them.
        r.worktree.modified = 2;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        assert_eq!(
            state_line(&target),
            "2 uncommitted files, 5 commits only on this laptop, no remote"
        );
        assert_eq!(
            kinds(&options(&target, None, NOW)),
            [OptionKind::Commit, OptionKind::Open]
        );
        // A count not known (an old cache, a worktree) still says where they are.
        r.local_commits = 0;
        r.worktree.modified = 0;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        assert_eq!(
            state_line(&target),
            "commits only on this laptop, no remote"
        );
        // A long history is read as at least this many.
        r.local_commits = crate::model::COMMIT_COUNT_CAP;
        let target = Target {
            repo: &r,
            worktree: None,
        };
        assert_eq!(
            state_line(&target),
            "1000+ commits only on this laptop, no remote"
        );
    }

    /// No commits yet is not "only on this laptop", and a remote changes
    /// nothing about a repository that has one.
    #[test]
    fn nothing_committed_or_a_remote_leaves_the_state_as_it_was() {
        let mut empty = repo(false, Vec::new());
        empty.last_commit = None;
        empty.branch = Branch::Unborn;
        let target = Target {
            repo: &empty,
            worktree: None,
        };
        assert_eq!(state_line(&target), "nothing left to save, no remote");
        let backed_up = repo(true, Vec::new());
        let target = Target {
            repo: &backed_up,
            worktree: None,
        };
        assert_eq!(state_line(&target), "nothing left to save");
    }

    /// A worktree of a repository with no remote cannot say how many commits
    /// it holds, but it does not call them saved.
    #[test]
    fn a_worktree_of_a_repository_with_no_remote_says_its_commits_are_only_here() {
        let r = repo(false, vec![wt(0, 0, None, DAY)]);
        let target = Target::linked(&r, &r.worktrees[0]);
        assert_eq!(
            state_line(&target),
            "commits only on this laptop, no remote"
        );
    }
}
