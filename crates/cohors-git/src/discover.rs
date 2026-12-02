//! Repo discovery: walk the configured roots in parallel and collect the
//! directories that contain a `.git`.
//!
//! Uses the `ignore` crate's parallel walker (we turn *off* its gitignore
//! behavior — we want the raw filesystem, including hidden `.git` dirs) plus a
//! `globset` for the user's ignore patterns. Discovery is resilient: an
//! unreadable directory is logged and skipped, never fatal.
//!
//! ## Nested repos (ADR-058)
//!
//! A repo can hold other repos: `~/code` tracked as a repo of private notes,
//! with `~/code/projects/api-dashboard` cloned inside it. Three rules decide
//! what is found:
//!
//! 1. **A root is always walked**, even when the root is itself a repo. Its
//!    nested repos are found at any depth up to `max_depth`.
//! 2. **Below a root**, `stop_at_repo` (the default) does not enter a repo it
//!    found; `deep` enters every repo and drops the depth limit.
//! 3. **Inside a repo**, the walk skips what cannot be a project of its own:
//!    build output and dependency folders ([`GENERATED_DIRS`]), and the
//!    repo's own submodules and linked worktrees, which belong to the repo
//!    that owns them rather than being counted twice.
//!
//! Two more rules keep a wide root (a whole home folder) from listing what the
//! developer never wrote (v4):
//!
//! 4. **Dotfile and tool folders are never repositories.** A shell framework
//!    (`~/.oh-my-zsh`), a version manager (`~/.nvm`), a plugin manager's clones
//!    (`~/.tmux/plugins/tpm`, `~/.vim/plugged/x`), caches and toolchains
//!    (`~/.cache`, `~/.cargo`, `~/.rustup`), dependency folders
//!    (`node_modules`) and the OS's own (`Library`) are git clones, but not
//!    work. Any folder below a root whose name starts with `.` or is in
//!    [`TOOL_DIRS`] is neither listed nor entered. A root itself is always the
//!    person's call, even when it is a dotfile folder.
//! 5. **A linked worktree is never a repository of its own.** It is a
//!    checkout of its repository, so what is listed is that repository, which
//!    already carries every worktree wherever it lives (`~/.codex/worktrees`,
//!    `~/.cursor/worktrees`, a sibling folder). So a worktree found under a
//!    root is replaced by its repository, and two checkouts that are both
//!    called `infra` can no longer be mistaken for two repositories. That
//!    repository is listed only when it is itself inside a root and records the
//!    worktree (`worktrees/<name>/gitdir` points back at it); the one exception
//!    is a root the person typed as a plain path that is a worktree itself
//!    (`cohors <worktree>`), which shows its repository wherever it lives. A
//!    folder a glob root (`~/work/*`) expanded to gets no such exception.
//!
//! Separately, `known` carries repos found earlier (by a `--deep` search):
//! each one still on disk, under a root and not ignored joins the result, so a
//! dashboard keeps them without walking deep on every refresh.

use std::collections::{BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use camino::{Utf8Path, Utf8PathBuf};
use cohors_core::{RepoId, RepoRef};
use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::{WalkBuilder, WalkState};

use crate::error::GitError;

/// Inputs to discovery. The binary fills this from `cohors-config` (roots are
/// already `~`-expanded; globs are still allowed and expanded here).
#[derive(Debug, Clone)]
pub struct DiscoveryOptions {
    /// Directories or globs to search (e.g. `/home/me/projects`, `/home/me/work/*`).
    pub roots: Vec<String>,
    /// Glob patterns whose matching directories are skipped.
    pub ignore: Vec<String>,
    /// How deep to descend from each root (depth 0 = the root itself).
    /// Ignored when `deep` is set.
    pub max_depth: usize,
    /// Below a root, don't enter a repo once it is found (don't look for
    /// repos nested inside it). A root that is itself a repo is always
    /// entered. Ignored when `deep` is set.
    pub stop_at_repo: bool,
    /// Follow symlinks while walking.
    pub follow_symlinks: bool,
    /// The exhaustive search: no depth limit, and every repo is entered to
    /// look for repos nested inside it.
    pub deep: bool,
    /// Repos found by an earlier search (absolute paths). Each one that is
    /// still a repo, sits under a root and matches no ignore glob is added to
    /// the result, wherever it is, without walking to it.
    pub known: Vec<String>,
}

impl Default for DiscoveryOptions {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            ignore: Vec::new(),
            max_depth: 4,
            stop_at_repo: true,
            follow_symlinks: false,
            deep: false,
            known: Vec::new(),
        }
    }
}

/// Folder names that, *inside a repo*, hold build output or downloaded
/// dependencies rather than projects. A git clone found in one of them is a
/// package manager's copy (a git dependency, a vendored library, CMake's
/// `_deps`), not a repo the developer works in, and the trees are large, so
/// the walk never enters them. Outside a repo they are walked like any folder
/// (someone may well keep repos in `~/build`).
pub const GENERATED_DIRS: &[&str] = &[
    "node_modules",
    "bower_components",
    "target",
    "build",
    "dist",
    ".build",
    "vendor",
    "Pods",
    "DerivedData",
    ".gradle",
    ".venv",
    "venv",
    "__pycache__",
    ".tox",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".terraform",
    ".cache",
    ".pnpm-store",
    ".yarn",
    ".cargo",
];

/// Folder names that are never repositories wherever they are found below a
/// root, besides every name that starts with `.` (see the module notes). They
/// are installed software or downloaded dependencies, not a developer's work.
pub const TOOL_DIRS: &[&str] = &[
    "Library",
    "Applications",
    "node_modules",
    "bower_components",
];

/// Whether a folder called `name` is a dotfile or tool folder: never listed as
/// a repository, never entered.
pub fn is_tool_dir(name: &str) -> bool {
    name.starts_with('.') || TOOL_DIRS.contains(&name)
}

/// Discover all repos under the configured roots, deduped by canonical path and
/// returned in a stable (sorted) order. Includes the admissible `known` repos.
pub fn discover(opts: &DiscoveryOptions) -> Result<Vec<RepoRef>, GitError> {
    let globs = build_globset(&opts.ignore)?;
    let root_dirs = expand_roots(&opts.roots);
    if root_dirs.is_empty() {
        return Ok(Vec::new());
    }
    let mut unique = walk(opts, &root_dirs, globs.clone());
    unique.extend(admit_known(&opts.known, &root_dirs, &globs));
    Ok(to_refs(unique))
}

/// Of `known`, the repos that would join a discovery with these options: still
/// a repo on disk, under one of the roots, inside no ignored or sensitive
/// folder, and not a submodule or worktree of a repo that encloses it. Returned
/// canonical and sorted. Lets a caller tell remembered repos from walked ones.
pub fn admit_known_repos(opts: &DiscoveryOptions) -> Result<Vec<Utf8PathBuf>, GitError> {
    let globs = build_globset(&opts.ignore)?;
    let root_dirs = expand_roots(&opts.roots);
    Ok(admit_known(&opts.known, &root_dirs, &globs)
        .into_iter()
        .collect())
}

/// The roots' existing directories (globs expanded), canonical — the folders a
/// search with these options covers.
pub fn root_dirs(opts: &DiscoveryOptions) -> Vec<Utf8PathBuf> {
    expand_roots(&opts.roots)
        .into_iter()
        .map(|r| r.canonicalize_utf8().unwrap_or(r))
        .collect()
}

/// The parallel walk itself: every repo reachable under `root_dirs`.
fn walk(
    opts: &DiscoveryOptions,
    root_dirs: &[Utf8PathBuf],
    globs: GlobSet,
) -> BTreeSet<Utf8PathBuf> {
    let globs = Arc::new(globs);
    // The roots the person typed as plain paths, canonical. Only these are
    // "named" roots (see `admitted_owner`): a folder a glob expanded to is
    // walked at depth 0 too, but nobody asked for that folder by name.
    let named_roots = Arc::new(literal_root_dirs(&opts.roots));

    // Collected from many walker threads, so guard it behind a mutex.
    let found = Arc::new(Mutex::new(Vec::<Utf8PathBuf>::new()));
    // The repositories that linked worktrees found on the way belong to, when
    // `admitted_owner` let them in: a worktree is never listed itself, its
    // repository is (rule 5).
    let owners = Arc::new(Mutex::new(Vec::<Utf8PathBuf>::new()));
    // The walk paths (as the walker spells them) of every repo seen so far, so
    // an entry can tell whether it sits inside a repo. The walker reads a
    // directory's children only after the visitor returned for the directory
    // itself, so a parent is always recorded before its children look.
    let repo_dirs = Arc::new(RwLock::new(HashSet::<PathBuf>::new()));

    let mut builder = WalkBuilder::new(&root_dirs[0]);
    for dir in &root_dirs[1..] {
        builder.add(dir);
    }
    builder
        .hidden(false) // we *need* to see `.git`
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .ignore(false)
        .parents(false)
        .require_git(false)
        .follow_links(opts.follow_symlinks)
        .max_depth(if opts.deep {
            None
        } else {
            Some(opts.max_depth)
        });

    // Below a root, a found repo is left unentered unless the search is deep.
    let stop_at_repo = opts.stop_at_repo && !opts.deep;
    builder.build_parallel().run(|| {
        let found = Arc::clone(&found);
        let owners = Arc::clone(&owners);
        let globs = Arc::clone(&globs);
        let named_roots = Arc::clone(&named_roots);
        let repo_dirs = Arc::clone(&repo_dirs);
        Box::new(move |result| {
            let entry = match result {
                Ok(e) => e,
                Err(err) => {
                    tracing::debug!(error = %err, "skipping unreadable entry during discovery");
                    return WalkState::Continue;
                }
            };

            // We only reason about directories.
            if !entry.file_type().is_some_and(|t| t.is_dir()) {
                return WalkState::Continue;
            }
            let depth = entry.depth();
            let name = entry.path().file_name().and_then(|n| n.to_str());

            // Never descend into a `.git` directory itself.
            if name == Some(".git") {
                return WalkState::Skip;
            }

            // Dotfile and tool folders are never repositories and never entered
            // (rule 4). Depth 0 is the root itself: the person's own call.
            if depth > 0 && name.is_some_and(is_tool_dir) {
                return WalkState::Skip;
            }

            // Never descend into secret stores (`~` as a root must not walk
            // `~/.ssh`, `~/.aws`, …) — the core privacy rule the content search
            // uses. Depth 0 is exempt: a root the user configured explicitly is
            // their call, even if it's a directory we'd otherwise prune.
            if depth > 0 && name.is_some_and(cohors_core::is_sensitive_dir) {
                return WalkState::Skip;
            }

            // Inside a repo, build output and dependency folders are never
            // projects of their own (see GENERATED_DIRS).
            if depth > 0
                && name.is_some_and(|n| GENERATED_DIRS.contains(&n))
                && inside_repo(entry.path(), depth, &repo_dirs)
            {
                return WalkState::Skip;
            }

            let Ok(dir) = Utf8PathBuf::from_path_buf(entry.path().to_path_buf()) else {
                return WalkState::Continue; // non-UTF-8 path: skip quietly
            };

            // Honor the user's ignore globs.
            if globs.is_match(dir.as_std_path()) {
                return WalkState::Skip;
            }

            // A directory containing `.git` (dir or file) is a repo — and a
            // directory that IS a git dir (a bare repo / mirror: `HEAD` +
            // `objects/` + `refs/`, no worktree) counts too, so server-style
            // clones like `foo.git` show up in the fleet.
            let dot_git = dir.join(".git");
            let has_dot_git = dot_git.exists();
            if !has_dot_git && !is_bare_repo(&dir) {
                return WalkState::Continue;
            }

            // A bare repo inside another repo's worktree is never listed: git
            // lets a bare repo be committed (a `.git` dir it refuses), so in a
            // cloned project it is attacker-controlled, and acting on it would
            // run git under its config (hooks, fsmonitor, sshCommand). Real
            // mirrors live outside worktrees.
            if !has_dot_git && depth > 0 && inside_repo(entry.path(), depth, &repo_dirs) {
                return WalkState::Skip;
            }

            // A linked worktree is a checkout of a repository, never a
            // repository of its own (rule 5): it is never listed itself. Its
            // repository is listed on its account only when that repository
            // is itself inside a root and its own record of its worktrees
            // names this folder (see `admitted_owner`); otherwise there is
            // nothing to list. One whose repository is gone has nothing either.
            if dot_git.is_file() {
                if let Some((owner, name)) = linked_owner(&dir) {
                    // A root the person typed out as a plain path is theirs
                    // to ask about, so a worktree that is one lists its
                    // repository wherever that lives. A folder a glob root
                    // expanded to is not: it gets the normal in-root rule.
                    let is_named_root = depth == 0
                        && dir
                            .canonicalize_utf8()
                            .is_ok_and(|canonical| named_roots.contains(&canonical));
                    let admitted = admitted_owner(
                        owner,
                        &name,
                        &dir,
                        is_named_root,
                        root_dirs,
                        globs.as_ref(),
                    );
                    if let Some(owner) = admitted
                        && let Ok(mut guard) = owners.lock()
                    {
                        guard.push(owner);
                    }
                    return WalkState::Skip;
                }
                if gitdir_is_a_worktree_entry(&dir) {
                    return WalkState::Skip;
                }
            }

            // A `.git` *file* inside another repo is that repo's submodule:
            // part of the repo that owns it, not a second repo.
            if depth > 0 && dot_git.is_file() && owned_by_enclosing_repo(&dir) {
                return WalkState::Skip;
            }

            let canonical = dir.canonicalize_utf8().unwrap_or(dir);
            if let Ok(mut guard) = found.lock() {
                guard.push(canonical);
            }
            if let Ok(mut guard) = repo_dirs.write() {
                guard.insert(entry.path().to_path_buf());
            }
            // A bare repo is a git dir: nothing inside it is a project.
            if !has_dot_git {
                return WalkState::Skip;
            }
            // A root is always walked (rule 1); below it, stop_at_repo decides.
            if depth > 0 && stop_at_repo {
                return WalkState::Skip;
            }
            WalkState::Continue
        })
    });

    // Dedupe (a repo can be reached via multiple roots) and sort for stable output.
    let mut all: BTreeSet<Utf8PathBuf> = Arc::try_unwrap(found)
        .expect("all walker threads finished")
        .into_inner()
        .expect("mutex not poisoned")
        .into_iter()
        .collect();
    // The repositories the worktrees found belong to (already inside a root, or
    // the owner of a root the person named), unless they are ones the person
    // asked to leave out or are tool folders themselves.
    let owners = Arc::try_unwrap(owners)
        .expect("all walker threads finished")
        .into_inner()
        .expect("mutex not poisoned");
    for owner in owners {
        let listable = owner.file_name().is_some_and(|n| !is_tool_dir(n))
            && !owner
                .components()
                .any(|c| cohors_core::is_sensitive_dir(c.as_str()))
            && !globs.is_match(owner.as_std_path())
            && (owner.join(".git").exists() || is_bare_repo(&owner));
        if listable {
            all.insert(owner);
        }
    }
    all
}

fn to_refs(paths: BTreeSet<Utf8PathBuf>) -> Vec<RepoRef> {
    paths
        .into_iter()
        .map(|path| RepoRef {
            id: RepoId(path.as_str().to_string()),
            path: Some(path),
        })
        .collect()
}

/// Does `path` (at walk depth `depth`) sit inside a repo the walk has seen? Its
/// ancestors up to and including the root are checked against `repo_dirs`.
fn inside_repo(path: &Path, depth: usize, repo_dirs: &RwLock<HashSet<PathBuf>>) -> bool {
    let Ok(seen) = repo_dirs.read() else {
        return false;
    };
    path.ancestors()
        .skip(1)
        .take(depth)
        .any(|ancestor| seen.contains(ancestor))
}

/// The repository a linked worktree belongs to, when `dir` (whose `.git` is a
/// file) is one: its main checkout, canonical, and the name the repository
/// gives the worktree (its folder under `worktrees/`). `None` for a submodule,
/// for anything git cannot open, and when libgit2 is not built in.
///
/// This is only what the folder's own `.git` file claims, and a folder can
/// claim anything. Before the owner is listed on the worktree's account it
/// goes through [`admitted_owner`].
fn linked_owner(dir: &Utf8Path) -> Option<(Utf8PathBuf, String)> {
    match crate::snapshot::owning_repo(dir) {
        Some((main, Some(name))) => Some((main, name)),
        _ => None,
    }
}

/// The repository to list because the linked worktree `dir` was found (rule
/// 5), or `None` when a worktree is no reason to list anything.
///
/// A `.git` file is whatever its folder says it is, so a stray or hostile
/// folder can name any repository as its owner. The owner is admitted only
/// when both hold:
/// - it would be listed anyway if it were remembered from an earlier search
///   ([`admit_known`]: inside a root, in no ignored or sensitive folder), or
///   `is_named_root` says the person typed `dir` itself as a root (a plain
///   path, never a folder a glob such as `/home/me/work/*` expanded to); and
/// - the owner's own record of that worktree points back at `dir`
///   ([`registered_worktree`]), which a folder cannot forge for a repository
///   it does not control.
fn admitted_owner(
    owner: Utf8PathBuf,
    name: &str,
    dir: &Utf8Path,
    is_named_root: bool,
    root_dirs: &[Utf8PathBuf],
    globs: &GlobSet,
) -> Option<Utf8PathBuf> {
    if !registered_worktree(&owner, name, dir) {
        return None;
    }
    if is_named_root {
        return Some(owner);
    }
    admit_known(&[owner.to_string()], root_dirs, globs)
        .into_iter()
        .next()
}

/// Does `owner`'s own record of its linked worktree called `name` point back at
/// `dir`? Git writes `<owner git dir>/worktrees/<name>/gitdir` when it makes a
/// worktree: the path of that worktree's `.git` file. A folder whose `.git`
/// file merely names `owner` (a copied worktree, a forged `commondir`) has no
/// such record, or one that names another folder.
fn registered_worktree(owner: &Utf8Path, name: &str, dir: &Utf8Path) -> bool {
    // A bare repository is its own git folder; otherwise it is `<owner>/.git`.
    let dot_git = owner.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        owner.to_path_buf()
    };
    let entry = git_dir.join("worktrees").join(name);
    let Ok(text) = std::fs::read_to_string(entry.join("gitdir")) else {
        return false;
    };
    let Some(recorded) = text.lines().next() else {
        return false;
    };
    // Newer git can record the path relative to the entry's own folder.
    let recorded = Path::new(recorded);
    let recorded = if recorded.is_absolute() {
        recorded.to_path_buf()
    } else {
        entry.as_std_path().join(recorded)
    };
    if recorded.file_name().is_none_or(|n| n != ".git") {
        return false;
    }
    match (
        recorded.parent().map(Path::canonicalize),
        dir.as_std_path().canonicalize(),
    ) {
        (Some(Ok(recorded_dir)), Ok(here)) => recorded_dir == here,
        _ => false,
    }
}

/// Whether `dir`'s `.git` file points into some repository's `worktrees`
/// folder, so `dir` is a linked worktree, even one whose repository is gone
/// (and so cannot say who owns it). A linked worktree is a checkout, never a
/// repository of its own, so nothing that counts repositories counts it.
pub fn is_linked_worktree(dir: &Utf8Path) -> bool {
    gitdir_is_a_worktree_entry(dir)
}

fn gitdir_is_a_worktree_entry(dir: &Utf8Path) -> bool {
    let Ok(text) = std::fs::read_to_string(dir.join(".git")) else {
        return false;
    };
    let Some(target) = text.lines().find_map(|line| line.strip_prefix("gitdir:")) else {
        return false;
    };
    let parts: Vec<&str> = target
        .trim()
        .split(['/', '\\'])
        .filter(|p| !p.is_empty())
        .collect();
    parts
        .windows(2)
        .any(|pair| pair[0].ends_with(".git") && pair[1] == "worktrees")
}

/// Is `dir` (whose `.git` is a file) a submodule or linked worktree of a repo
/// that encloses it? Its `gitdir:` points into `<owner>/.git/modules/…` or
/// `<owner>/.git/worktrees/…` (or `<owner>.git/worktrees/…` for a bare owner);
/// it is owned when `<owner>` is an ancestor of `dir`.
fn owned_by_enclosing_repo(dir: &Utf8Path) -> bool {
    let Some(owner) = owner_of_gitdir_file(dir) else {
        return false;
    };
    let here = dir
        .canonicalize_utf8()
        .unwrap_or_else(|_| dir.to_path_buf());
    here != owner && here.starts_with(&owner)
}

/// The repo a `.git` file's `gitdir:` points into, canonical, when it points
/// into another repo's `modules/` or `worktrees/` (otherwise `None`).
fn owner_of_gitdir_file(dir: &Utf8Path) -> Option<Utf8PathBuf> {
    let text = std::fs::read_to_string(dir.join(".git")).ok()?;
    let target = text
        .lines()
        .find_map(|line| line.strip_prefix("gitdir:"))?
        .trim();
    let gitdir = if Path::new(target).is_absolute() {
        PathBuf::from(target)
    } else {
        dir.as_std_path().join(target)
    };
    let gitdir = gitdir.canonicalize().ok()?;
    let parts: Vec<Component> = gitdir.components().collect();
    // The first `<x>.git/modules` or `<x>.git/worktrees` pair names the owner's
    // git dir; a nested submodule (`.git/modules/a/modules/b`) still resolves to
    // the outermost repo, which is the one that encloses it on disk.
    let at = parts.windows(2).position(|pair| {
        let git_dir = pair[0].as_os_str().to_str().unwrap_or("");
        let kind = pair[1].as_os_str();
        git_dir.ends_with(".git") && (kind == "modules" || kind == "worktrees")
    })?;
    let owner_git: PathBuf = parts[..=at].iter().collect();
    // `<owner>/.git` → `<owner>`; a bare owner (`foo.git`) is the repo itself.
    let owner = if owner_git.file_name().is_some_and(|n| n == ".git") {
        owner_git.parent()?.to_path_buf()
    } else {
        owner_git
    };
    Utf8PathBuf::from_path_buf(owner).ok()
}

/// See [`admit_known_repos`].
fn admit_known(
    known: &[String],
    root_dirs: &[Utf8PathBuf],
    globs: &GlobSet,
) -> BTreeSet<Utf8PathBuf> {
    if known.is_empty() {
        return BTreeSet::new();
    }
    let roots: Vec<Utf8PathBuf> = root_dirs
        .iter()
        .map(|r| r.canonicalize_utf8().unwrap_or_else(|_| r.clone()))
        .collect();
    known
        .iter()
        .filter_map(|raw| {
            let path = Utf8PathBuf::from(raw).canonicalize_utf8().ok()?;
            let root = roots.iter().find(|root| path.starts_with(root))?;
            if !(path.join(".git").exists() || is_bare_repo(&path)) {
                return None; // gone, or no longer a repo
            }
            // Every folder from just below the root down to the repo must pass
            // the same checks the walk applies on its way there.
            let below = path.strip_prefix(root).ok()?;
            let mut at = root.clone();
            for part in below.components() {
                let name = part.as_str();
                at.push(name);
                if name == ".git"
                    || is_tool_dir(name)
                    || cohors_core::is_sensitive_dir(name)
                    || globs.is_match(at.as_std_path())
                {
                    return None;
                }
            }
            if path.join(".git").is_file()
                && (owned_by_enclosing_repo(&path)
                    || linked_owner(&path).is_some()
                    || gitdir_is_a_worktree_entry(&path))
            {
                return None;
            }
            // A bare repo inside a worktree is never admitted (see the walk).
            if !path.join(".git").exists()
                && path
                    .ancestors()
                    .skip(1)
                    .take_while(|a| a.starts_with(root))
                    .any(|a| a.join(".git").exists())
            {
                return None;
            }
            Some(path)
        })
        .collect()
}

/// The canonical folders of the `roots` entries that are plain paths: no glob
/// character (`*`, `?`, `[`, `{`), so the person named exactly that folder.
/// Entries that do not exist are left out.
fn literal_root_dirs(roots: &[String]) -> HashSet<Utf8PathBuf> {
    roots
        .iter()
        .filter(|root| !root.contains(['*', '?', '[', '{']))
        .filter_map(|root| Utf8Path::new(root).canonicalize_utf8().ok())
        .collect()
}

/// Expand root patterns (globs allowed) into existing directories.
fn expand_roots(roots: &[String]) -> Vec<Utf8PathBuf> {
    let mut dirs = Vec::new();
    for pattern in roots {
        match glob::glob(pattern) {
            Ok(paths) => dirs.extend(
                paths
                    .flatten()
                    .filter(|p| p.is_dir())
                    .filter_map(|p| Utf8PathBuf::from_path_buf(p).ok()),
            ),
            Err(err) => tracing::warn!(pattern, error = %err, "ignoring invalid root glob"),
        }
    }
    dirs
}

/// Compile ignore globs into a [`GlobSet`].
///
/// For a directory-tree pattern like `**/node_modules/**` we also add the
/// matching directory itself (`**/node_modules`) so the directory is pruned
/// immediately rather than after descending one level.
fn build_globset(patterns: &[String]) -> Result<GlobSet, GitError> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        add_glob(&mut builder, pattern)?;
        if let Some(dir_pattern) = pattern.strip_suffix("/**") {
            add_glob(&mut builder, dir_pattern)?;
        }
    }
    builder.build().map_err(|source| GitError::IgnoreGlob {
        pattern: "<glob set>".to_string(),
        source,
    })
}

fn add_glob(builder: &mut GlobSetBuilder, pattern: &str) -> Result<(), GitError> {
    let glob = Glob::new(pattern).map_err(|source| GitError::IgnoreGlob {
        pattern: pattern.to_string(),
        source,
    })?;
    builder.add(glob);
    Ok(())
}

/// Does `dir` look like a bare repository (it *is* the git dir)? All three
/// hallmarks are required, so an ordinary source tree can't false-positive.
fn is_bare_repo(dir: &Utf8Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}
