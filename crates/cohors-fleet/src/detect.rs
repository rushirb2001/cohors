//! Best-effort discovery of *where* the user keeps git repos.
//!
//! This powers the zero-config first run: when no roots are configured, the
//! Scanner falls back to these detected roots, and `cohors init` seeds the
//! config with them instead of a blind placeholder. Because every surface
//! (CLI, TUI, MCP) resolves through the Scanner, "just find my repos" behaves
//! identically everywhere.

use camino::{Utf8Path, Utf8PathBuf};

/// Directories developers commonly keep code in, relative to `$HOME`.
const COMMON: &[&str] = &[
    "code",
    "projects",
    "dev",
    "src",
    "work",
    "Developer",
    "repos",
    "git",
    "Documents/code",
    "Documents/GitHub",
    "go/src",
];

/// How deep to peek when deciding whether a candidate directory "contains repos"
/// — enough for both `~/code/repo` and `~/code/org/repo` layouts.
const PROBE_DEPTH: usize = 2;

/// Detect candidate roots that actually contain git repos: the common code
/// directories that exist and hold at least one repo (returned home-relative as
/// `~/x`), plus the current directory when it isn't already covered. Empty when
/// nothing is found — callers then fall back to the current directory.
pub fn detect_roots(home: Option<&Utf8Path>) -> Vec<String> {
    let mut display: Vec<String> = Vec::new();
    let mut absolute: Vec<Utf8PathBuf> = Vec::new();

    if let Some(home) = home {
        for name in COMMON {
            let dir = home.join(name);
            if dir.is_dir() && contains_repo(dir.as_std_path(), PROBE_DEPTH) {
                display.push(format!("~/{name}"));
                absolute.push(dir);
            }
        }
    }

    // Factor in the current directory. If it's *itself* a repo, the useful root
    // is its parent (where sibling repos live); otherwise, if it holds repos,
    // use it directly. Skip when already inside a detected root.
    if let Ok(cwd) = std::env::current_dir()
        && let Ok(cwd) = Utf8PathBuf::from_path_buf(cwd)
    {
        let candidate = if cwd.join(".git").is_dir() {
            cwd.parent().map(Utf8Path::to_owned)
        } else if contains_repo(cwd.as_std_path(), PROBE_DEPTH) {
            Some(cwd)
        } else {
            None
        };
        if let Some(candidate) = candidate
            && !too_broad(&candidate, home)
            && !absolute.iter().any(|root| candidate.starts_with(root))
        {
            let shown = home
                .and_then(|h| candidate.strip_prefix(h).ok())
                .map(|rel| format!("~/{rel}"))
                .unwrap_or_else(|| candidate.to_string());
            if !display.contains(&shown) {
                display.push(shown);
            }
        }
    }

    display
}

/// A folder that holds git repos, and how many: one line of the list
/// `cohors init` lets the user tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The folder, home-relative (`~/work/clients`).
    pub root: String,
    /// How many repos the sweep found under it.
    pub repos: usize,
}

/// How far below home the sweep looks for a `.git`: far enough for
/// `~/work/clients/acme/api`.
const SWEEP_DEPTH: usize = 5;

/// The most folders one sweep opens. A home folder can hold a photo library
/// or a mail archive; past this the sweep keeps what it has found.
const SWEEP_BUDGET: usize = 20_000;

/// Folders that hold a person's media, installed programs or build output,
/// not their code.
const NOT_CODE: &[&str] = &[
    "Library",
    "Applications",
    "Movies",
    "Music",
    "Pictures",
    "Public",
    "node_modules",
    "target",
    "vendor",
];

/// Every folder under home that holds git repos, wherever it is, with the
/// number of repos in each, the fullest first.
///
/// Unlike [`detect_roots`], which only tries well-known names, this walks the
/// home folder, so it is only used where a person is asked what to keep
/// (`cohors init`, and a first run at a terminal): nothing that runs
/// unattended (the MCP server, the web server) widens what it reads this way.
/// It walks the home folder (hidden folders, media and build output left out, to a fixed
/// depth and a fixed number of folders). Repos are grouped by the folder they
/// sit in; groups under the same top-level folder are merged into the folder
/// they share, so `~/code/a` and `~/code/org/b` read as one `~/code`. The home
/// folder itself is never returned: a repo sitting directly in it is listed
/// on its own.
pub fn candidates(home: Option<&Utf8Path>) -> Vec<Candidate> {
    let Some(home) = home else {
        return Vec::new();
    };
    let mut repos: Vec<std::path::PathBuf> = Vec::new();
    let mut budget = SWEEP_BUDGET;
    sweep(home.as_std_path(), SWEEP_DEPTH, &mut budget, &mut repos);

    // The folder each repo sits in, relative to home, grouped by its first part.
    let mut groups: std::collections::BTreeMap<String, (Vec<String>, usize)> = Default::default();
    for repo in &repos {
        let Ok(rel) = repo.strip_prefix(home.as_std_path()) else {
            continue;
        };
        let parts: Vec<String> = rel
            .components()
            .filter_map(|c| c.as_os_str().to_str().map(str::to_owned))
            .collect();
        let Some(first) = parts.first() else { continue };
        // A repo directly in home is its own entry; any other is filed under
        // the folder that holds it.
        let holder = if parts.len() == 1 {
            parts.clone()
        } else {
            parts[..parts.len() - 1].to_vec()
        };
        let (shared, count) = groups
            .entry(first.clone())
            .or_insert_with(|| (holder.clone(), 0));
        let keep = shared
            .iter()
            .zip(&holder)
            .take_while(|(a, b)| a == b)
            .count();
        shared.truncate(keep.max(1));
        *count += 1;
    }

    let mut found: Vec<Candidate> = groups
        .into_values()
        .map(|(shared, repos)| Candidate {
            root: format!("~/{}", shared.join("/")),
            repos,
        })
        .collect();
    found.sort_by(|a, b| b.repos.cmp(&a.repos).then_with(|| a.root.cmp(&b.root)));
    found
}

/// Collect every repo under `dir`, down to `depth` folders, without looking
/// inside a repo once it is found.
fn sweep(
    dir: &std::path::Path,
    depth: usize,
    budget: &mut usize,
    out: &mut Vec<std::path::PathBuf>,
) {
    if depth == 0 || *budget == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        // `file_type` does not follow links, so a link to a folder is skipped
        // and the walk cannot loop.
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // A name with a control character, a quote or a backslash in it is
        // not offered: it would be printed to a terminal and written into the
        // config file exactly as it is.
        let odd = name
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | '\\'));
        if name.starts_with('.') || odd || NOT_CODE.contains(&name) {
            continue;
        }
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        if path.join(".git").exists() {
            out.push(path);
        } else {
            sweep(&path, depth - 1, budget, out);
        }
    }
}

/// Shallow check: does `dir` (or a descendant within `depth`) contain a `.git`?
/// Stops at the first hit and skips dependency/build noise.
fn contains_repo(dir: &std::path::Path, depth: usize) -> bool {
    if dir.join(".git").exists() {
        return true;
    }
    if depth == 0 {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && (name.starts_with('.')
                || matches!(name, "node_modules" | "target" | "vendor" | "Library"))
        {
            continue;
        }
        if contains_repo(&path, depth - 1) {
            return true;
        }
    }
    false
}

/// Whether `dir` is too much of the disk to be a root nobody asked for.
///
/// The current directory is a hint about where repos live, not a licence to
/// scan the machine. A program started by a desktop app (an editor extension,
/// a launcher) runs in `/` or in the home directory, and treating either as a
/// root would list every tool's checkout on the disk (Homebrew, a shell
/// framework, a version manager) as if it were the user's work. So the
/// filesystem root, the home directory, and anything above home never count.
fn too_broad(dir: &Utf8Path, home: Option<&Utf8Path>) -> bool {
    dir.parent().is_none() || home.is_some_and(|home| home.starts_with(dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn the_whole_disk_and_the_home_directory_are_never_implied_roots() {
        let home = Utf8Path::new("/Users/ada");
        for dir in ["/", "/Users", "/Users/ada"] {
            assert!(too_broad(Utf8Path::new(dir), Some(home)), "{dir}");
        }
        for dir in [
            "/Users/ada/code",
            "/Users/ada/Main/code/work",
            "/srv/checkouts",
        ] {
            assert!(!too_broad(Utf8Path::new(dir), Some(home)), "{dir}");
        }
        // With no home known, only the filesystem root is ruled out.
        assert!(too_broad(Utf8Path::new("/"), None));
        assert!(!too_broad(Utf8Path::new("/srv"), None));
    }

    fn touch_repo(at: &std::path::Path) {
        fs::create_dir_all(at.join(".git")).unwrap();
    }

    #[test]
    fn contains_repo_finds_direct_and_nested() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // ~/code/myrepo/.git  → found from `code` at depth 2.
        touch_repo(&root.join("code/myrepo"));
        assert!(contains_repo(&root.join("code"), 2));
        // A bare, repo-less directory is not a root.
        fs::create_dir_all(root.join("empty/sub")).unwrap();
        assert!(!contains_repo(&root.join("empty"), 2));
    }

    #[test]
    fn repos_outside_the_usual_folders_are_still_found() {
        let tmp = tempfile::tempdir().unwrap();
        let home = Utf8Path::from_path(tmp.path()).unwrap();
        touch_repo(&tmp.path().join("work/clients/acme/api"));
        touch_repo(&tmp.path().join("work/clients/acme/web"));
        touch_repo(&tmp.path().join("Documents/side/tool"));
        // Not code: a hidden tool checkout, an app's files, build output.
        touch_repo(&tmp.path().join(".oh-my-zsh"));
        touch_repo(&tmp.path().join("Library/Caches/some-app"));
        touch_repo(&tmp.path().join("Documents/side/tool/node_modules/dep"));
        // A name that would not survive a terminal or a config file is left out.
        touch_repo(&tmp.path().join("work/bad\u{1b}[31mname"));

        let found = candidates(Some(home));
        assert_eq!(
            found,
            [
                Candidate {
                    root: "~/work/clients/acme".into(),
                    repos: 2
                },
                Candidate {
                    root: "~/Documents/side".into(),
                    repos: 1
                },
            ]
        );
    }

    #[test]
    fn folders_under_one_top_folder_are_offered_as_the_folder_they_share() {
        let tmp = tempfile::tempdir().unwrap();
        let home = Utf8Path::from_path(tmp.path()).unwrap();
        touch_repo(&tmp.path().join("code/alpha"));
        touch_repo(&tmp.path().join("code/org/beta"));
        touch_repo(&tmp.path().join("code/org/team/gamma"));
        // A repo sitting directly in home is listed on its own, never as home.
        touch_repo(&tmp.path().join("dotfiles"));

        let found = candidates(Some(home));
        assert_eq!(
            found,
            [
                Candidate {
                    root: "~/code".into(),
                    repos: 3
                },
                Candidate {
                    root: "~/dotfiles".into(),
                    repos: 1
                },
            ]
        );
        assert!(candidates(None).is_empty());
    }

    #[test]
    fn detect_roots_picks_common_dirs_with_repos() {
        let tmp = tempfile::tempdir().unwrap();
        let home = Utf8Path::from_path(tmp.path()).unwrap();
        touch_repo(tmp.path().join("code/alpha").as_path());
        touch_repo(tmp.path().join("projects/beta").as_path());
        // `dev` exists but holds no repo → excluded.
        fs::create_dir_all(tmp.path().join("dev/notes")).unwrap();

        let roots = detect_roots(Some(home));
        assert!(roots.contains(&"~/code".to_string()), "got {roots:?}");
        assert!(roots.contains(&"~/projects".to_string()), "got {roots:?}");
        assert!(!roots.contains(&"~/dev".to_string()), "got {roots:?}");
    }
}
