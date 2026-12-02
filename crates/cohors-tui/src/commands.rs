//! Implementations of the CLI subcommands.

pub mod agent;
pub mod connect;
pub mod handback;
pub mod hook;
pub mod launchpad;
pub mod leftovers;
pub mod look;
pub mod message;
pub mod next;
pub mod options;
pub mod pick;
pub mod reads;
pub mod watch;

use std::collections::HashMap;
use std::io::{IsTerminal, Write};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use camino::{Utf8Path, Utf8PathBuf};
use cohors_core::{Selector, SortMode};

use crate::cli::Cli;

/// A command that already said what went wrong and only needs the process to
/// end with this status: `1` when some repos failed, `2` for a usage problem.
/// `main` exits with it quietly, without anyhow's `Error:` line.
#[derive(Debug)]
pub struct ExitCode(pub i32);

impl std::fmt::Display for ExitCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "exit status {}", self.0)
    }
}

impl std::error::Error for ExitCode {}

/// `cohors init` — write a starter config and print its path. Auto-detects where
/// the user keeps repos and seeds `roots` with them, so the first `cohors` run
/// shows a populated fleet instead of an empty one.
pub fn init(cli: &Cli, force: bool, yes: bool) -> Result<()> {
    let path: Utf8PathBuf = match &cli.config {
        Some(p) => Utf8PathBuf::from(p),
        None => cohors_config::paths::config_file().context("resolving the config path")?,
    };
    // Already set up: say where, and what it holds, rather than failing.
    if path.exists() && !force {
        let roots = cohors_config::Config::load(Some(&path))
            .map(|c| c.roots)
            .unwrap_or_default();
        println!("A config already exists at {path}");
        if !roots.is_empty() {
            println!("Roots: {}", roots.join(", "));
        }
        println!(
            "Edit it, or run `cohors init --force` to start over (the old one is kept as .bak)."
        );
        return Ok(());
    }
    // `--root` seeds the roots as given; otherwise find where repos live, and
    // at a terminal let the user tick which of those folders to keep.
    let roots = if cli.root.is_empty() {
        let home = cohors_config::paths::home_dir().ok();
        let found = found_folders(home.as_deref());
        let at_terminal = std::io::stdout().is_terminal() && std::io::stdin().is_terminal();
        if found.len() > 1 && at_terminal && !yes {
            let color = wants_color(true);
            // The same header every cohors screen opens with.
            let total: usize = found.iter().map(|row| row.repos).sum();
            let scanned = format!(
                "{} in {}",
                plural(total, "repository", "repositories"),
                plural(found.len(), "folder", "folders")
            );
            // A function, since a frame draws it narrower than the look.
            let head_at = || masthead(&scanned, "found under your home folder", color);
            let head = head_at();
            let mut picker = pick::Picker::new(found.into_iter().map(|f| f.row).collect());
            // At a colour terminal the list takes the whole screen, as the
            // launch screen does; otherwise it is drawn in place.
            let picked = if color {
                let picked = pick::run_full(&mut picker, &head_at, pick::FOLDERS)?;
                // Left in the terminal, over what was saved, as it was shown.
                print!("{head}");
                picked
            } else {
                print!("{head}");
                let heading = section(
                    "choose your folders",
                    "tick the ones cohors should watch",
                    color,
                );
                pick::run(&mut picker, color, &heading)?
            };
            match picked {
                Some(chosen) => chosen,
                None => {
                    println!("  Nothing was written. Run `cohors init` again when you are ready.");
                    return Ok(());
                }
            }
        } else {
            folder_labels(found)
        }
    } else {
        cli.root.clone()
    };
    let color = wants_color(std::io::stdout().is_terminal());
    if roots.is_empty() {
        // Writing a config that points nowhere would make every later run
        // look in the wrong place, so nothing is written.
        print!(
            "{}",
            masthead(
                "No git repositories found",
                "looked through your home folder",
                color
            )
        );
        print!(
            "{}",
            section("name the folder", "no config was written", color)
        );
        let cmd = "cohors init --root <folder>";
        print!(
            "{}",
            guide_row(cmd, "the folder that holds your repos", cmd.len(), color)
        );
        return Ok(());
    }
    let backup = Utf8PathBuf::from(format!("{path}.bak"));
    let kept_old = path.exists();
    if kept_old {
        std::fs::copy(&path, &backup)
            .with_context(|| format!("keeping the old config as {backup}"))?;
    }
    cohors_config::write_starter(&path, true, &roots)
        .with_context(|| format!("writing config to {path}"))?;
    print_watching(
        &roots,
        &crate::ui::abbrev_home(path.as_str()),
        &[
            ("cohors", "see your fleet"),
            ("cohors config", "change the folders later"),
        ],
        color,
    );
    if kept_old {
        let kept = crate::ui::abbrev_home(backup.as_str());
        println!(
            "\n  {}",
            dim(color, &format!("The old config is kept as {kept}"))
        );
    }
    // The folders are set; the other half of setup is the agent asking. Setup
    // itself has worked, so when the offer cannot start it says why and init
    // still succeeds.
    if let Err(why) = connect::offer(connect::When::Always, color) {
        println!("\n  {}", dim(color, &why));
    }
    Ok(())
}

/// `cohors connect`: connect your AI agents to cohors, or with `--remove` take
/// cohors out of them. It is a list at a terminal and says so when there is
/// none.
pub fn connect_agents(remove: bool) -> Result<()> {
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        eprintln!(
            "cohors: `cohors connect` shows a list to tick, so it needs a terminal. Register the server by hand instead: `claude mcp add cohors -- <path to cohors> mcp`."
        );
        return Err(ExitCode(1).into());
    }
    let color = wants_color(true);
    let started = if remove {
        connect::remove(color)
    } else {
        connect::offer(connect::When::Always, color)
    };
    // A command that was asked for never ends with no output: when it could
    // not start, or left an agent unchanged, the reason (a sentence of its own,
    // which already names cohors) goes to stderr and the exit code says it failed.
    if let Err(why) = started {
        eprintln!("{why}");
        return Err(ExitCode(1).into());
    }
    Ok(())
}

/// `cohors config`: the folders cohors watches, changed without editing a
/// file. Bare at a terminal it is the tick-box list (`pick`), with the
/// folders watched now ticked; `add` and `remove` change one folder; `show`,
/// `path` and `edit` say where the settings live or open them. Only `roots`
/// is written, through the comment-preserving editor, so everything else in
/// the file stays as the person left it.
pub fn config(cli: &Cli, action: Option<&crate::cli::ConfigAction>) -> Result<()> {
    use crate::cli::ConfigAction as A;
    let path = config_path(cli)?;
    let color = wants_color(std::io::stdout().is_terminal());
    let home = cohors_config::paths::home_dir().ok();
    let shown_path = crate::ui::abbrev_home(path.as_str());
    let current: Vec<String> = cohors_config::Config::load(Some(&path))
        .map(|c| c.roots)
        .unwrap_or_default();
    // Two spellings of one folder (`~/code`, `/Users/me/code`) are one folder.
    let full = |root: &str| -> String {
        let expanded = match &home {
            Some(h) => cohors_config::expand_tilde(root, h),
            None => root.to_string(),
        };
        std::fs::canonicalize(&expanded)
            .map(|p| p.display().to_string())
            .unwrap_or(expanded.trim_end_matches('/').to_string())
    };
    // How a folder is written in the file: from home with `~`, as everywhere.
    let spelled = |folder: &str| -> String {
        let full = full(folder);
        match home.as_ref().map(|h| full_of(h.as_str())) {
            Some(h) if full == h => "~".to_string(),
            Some(h) => match full.strip_prefix(&format!("{h}/")) {
                Some(rest) => format!("~/{rest}"),
                None => full,
            },
            None => full,
        }
    };
    let watching = |roots: &[String], color: bool| {
        if roots.is_empty() {
            print!("{}", section("watching", "nothing yet", color));
            println!(
                "  {}\n",
                dim(
                    color,
                    "cohors looks in the folders where code usually lives"
                )
            );
        }
        print_watching(
            roots,
            &shown_path,
            &[
                ("cohors config", "tick the folders to watch"),
                ("cohors config add <folder>", "watch one more"),
                ("cohors config remove <folder>", "stop watching one"),
            ],
            color,
        );
    };

    let at_terminal = std::io::stdout().is_terminal() && std::io::stdin().is_terminal();
    match action {
        Some(A::Path) => {
            println!("{path}");
            Ok(())
        }
        Some(A::Show) => {
            watching(&current, color);
            Ok(())
        }
        None if !at_terminal => {
            watching(&current, color);
            Ok(())
        }
        Some(A::Edit) => {
            if !path.exists() {
                cohors_config::write_starter(&path, false, &current)
                    .with_context(|| format!("writing {path}"))?;
            }
            let editor = cohors_config::Config::load(Some(&path))
                .ok()
                .and_then(|c| c.editor_command())
                .or_else(|| {
                    std::env::var("VISUAL")
                        .ok()
                        .filter(|v| !v.trim().is_empty())
                })
                .or_else(|| {
                    std::env::var("EDITOR")
                        .ok()
                        .filter(|v| !v.trim().is_empty())
                })
                .unwrap_or_else(|| "vi".to_string());
            // Through the shell, so an editor with flags (`code -w`) works,
            // with the path passed as an argument, never spliced in.
            let status = std::process::Command::new("sh")
                .args(["-c", &format!("{editor} \"$1\""), "sh", path.as_str()])
                .status()
                .with_context(|| format!("starting {editor}"))?;
            if !status.success() {
                bail!("{editor} exited with {status}");
            }
            Ok(())
        }
        Some(A::Add { folders }) => {
            let mut added = Vec::new();
            for folder in folders {
                let real = full(folder);
                if !std::path::Path::new(&real).is_dir() {
                    eprintln!("cohors: {folder} is not a folder");
                    return Err(ExitCode(1).into());
                }
                let entry = spelled(folder);
                let known = current.iter().chain(&added).any(|r| full(r) == real);
                if !known {
                    added.push(entry);
                }
            }
            if added.is_empty() {
                println!("  {}", dim(color, "Already watched; nothing changed."));
            } else {
                cohors_config::edit::add_roots(&path, &added)
                    .with_context(|| format!("writing {path}"))?;
            }
            let now = cohors_config::Config::load(Some(&path))
                .map(|c| c.roots)
                .unwrap_or_default();
            watching(&now, color);
            Ok(())
        }
        Some(A::Remove { folders }) => {
            let gone: Vec<String> = folders.iter().map(|f| full(f)).collect();
            let kept: Vec<String> = current
                .iter()
                .filter(|r| !gone.contains(&full(r)))
                .cloned()
                .collect();
            for (folder, real) in folders.iter().zip(&gone) {
                if !current.iter().any(|r| &full(r) == real) {
                    eprintln!("cohors: {folder} is not one of the watched folders");
                    return Err(ExitCode(1).into());
                }
            }
            cohors_config::edit::set_roots(&path, &kept)
                .with_context(|| format!("writing {path}"))?;
            watching(&kept, color);
            Ok(())
        }
        None => {
            // The folders watched now, ticked, then every other folder under
            // home that holds repositories, unticked.
            let mut rows: Vec<pick::Row> = current
                .iter()
                .map(|root| pick::Row {
                    label: root.clone(),
                    note: "watched now".into(),
                    on: true,
                    locked: false,
                })
                .collect();
            for found in found_folders(home.as_deref()) {
                let real = full(&found.row.label);
                let covered = current.iter().any(|r| full(r) == real);
                if !covered {
                    rows.push(pick::Row {
                        on: false,
                        ..found.row
                    });
                }
            }
            if rows.is_empty() {
                println!("  No folders with git repositories were found under your home folder.");
                println!(
                    "  {}",
                    dim(color, "Add one with: cohors config add <folder>")
                );
                return Ok(());
            }
            let scanned = format!(
                "{} watched, {} more found",
                plural(current.len(), "folder", "folders"),
                rows.len() - current.len()
            );
            let head_at = || masthead(&scanned, &format!("saved in {shown_path}"), color);
            let mut picker = pick::Picker::new(rows);
            let labels = pick::Labels {
                frame: "cohors config",
                title: "Choose your folders",
                note: "tick the ones cohors should watch",
                band: "Save",
            };
            let picked = if color {
                pick::run_full(&mut picker, &head_at, labels)?
            } else {
                print!("{}", head_at());
                let heading = section(
                    "choose your folders",
                    "tick the ones cohors should watch",
                    color,
                );
                pick::run(&mut picker, color, &heading)?
            };
            let Some(chosen) = picked else {
                println!("  {}", dim(color, "Nothing changed."));
                return Ok(());
            };
            let same = chosen.len() == current.len()
                && chosen.iter().zip(&current).all(|(a, b)| full(a) == full(b));
            if same {
                println!("  {}", dim(color, "Nothing changed."));
            } else {
                cohors_config::edit::set_roots(&path, &chosen)
                    .with_context(|| format!("writing {path}"))?;
            }
            watching(&chosen, color);
            Ok(())
        }
    }
}

/// What cohors watches and where that is saved, then the commands to change
/// it: what `cohors init` and `cohors config` both leave in the terminal.
fn print_watching(roots: &[String], saved: &str, next: &[(&str, &str)], color: bool) {
    if !roots.is_empty() {
        print!(
            "{}",
            section("watching", &plural(roots.len(), "folder", "folders"), color)
        );
        for root in roots {
            print!("{}", guide_row(root, "", 0, color));
        }
        println!();
    }
    print!("{}", section("saved", saved, color));
    let w = next.iter().map(|(c, _)| c.len()).max().unwrap_or(0);
    for (cmd, why) in next {
        print!("{}", guide_row(cmd, why, w, color));
    }
}

/// `path` as its real location, for comparing folders.
fn full_of(path: &str) -> String {
    std::fs::canonicalize(path)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.trim_end_matches('/').to_string())
}

/// One folder `cohors init` offers, with the number of repos behind it.
struct Found {
    row: pick::Row,
    repos: usize,
}

/// The folders `cohors init` offers: every folder under home that holds repos,
/// then the folder the command was run in when that is somewhere else.
fn found_folders(home: Option<&camino::Utf8Path>) -> Vec<Found> {
    let mut rows: Vec<Found> = cohors_fleet::candidates(home)
        .into_iter()
        .map(|c| Found {
            row: pick::Row {
                label: c.root,
                note: plural(c.repos, "repository", "repositories"),
                on: true,
                locked: false,
            },
            repos: c.repos,
        })
        .collect();
    // Compare real locations: a home reached through a link (`/tmp` on macOS)
    // must not come back as a second folder that is really home itself.
    let real = |path: String| -> std::path::PathBuf {
        std::fs::canonicalize(&path).unwrap_or_else(|_| path.into())
    };
    let expand = |root: &str| match (home, root.strip_prefix("~/")) {
        (Some(home), Some(rest)) => real(home.join(rest).to_string()),
        _ => real(root.to_string()),
    };
    let home_real = home.map(|h| real(h.to_string()));
    for root in cohors_fleet::detect_roots(home) {
        let full = expand(&root);
        let is_home = home_real.as_ref().is_some_and(|h| h.starts_with(&full));
        let covered = rows.iter().any(|f| {
            let have = expand(&f.row.label);
            full.starts_with(&have) || have.starts_with(&full)
        });
        if !is_home && !covered {
            rows.push(Found {
                row: pick::Row {
                    label: root,
                    note: "where you are now".into(),
                    on: true,
                    locked: false,
                },
                repos: 0,
            });
        }
    }
    rows
}

/// The folders of `found`, as the roots they are written into a config as.
fn folder_labels(found: Vec<Found>) -> Vec<String> {
    found.into_iter().map(|f| f.row.label).collect()
}

/// The roots a first run without a config scans: exactly the folders
/// `cohors init` proposes (the one function, [`found_folders`], picks them for
/// both), so a first `cohors` shows what `cohors init` would have offered to
/// watch, and never the home folder itself with every tool's clones in it.
fn first_run_roots(home: Option<&camino::Utf8Path>) -> Vec<String> {
    folder_labels(found_folders(home))
}

/// `cohors scan` — discover + snapshot all repos and report them.
///
/// A human at a terminal gets the styled report ([`scan_report`]); anything else
/// (a pipe, a redirect, or an explicit `--json`) gets the raw JSON, so scripts
/// keep the contract they always had.
///
/// With `--select`, only the matching repos are printed, in dirty-first order,
/// using the same [`cohors_core::resolve`] the dashboard and (later) the MCP
/// server use — so `scan --select behind` and `list_repos({behind:true})` agree.
pub fn scan(cli: &Cli, select: Option<&str>, json: bool, deep: bool) -> Result<()> {
    // Decide the surface up front: only a human at a terminal gets the progress
    // note and the styled report.
    let human = wants_report(json);
    let color = wants_color(human);
    let scanner = crate::scan::from_cli(cli)?;
    let roots = scanner.roots();

    // Discovery walks the disk, which on a large fleet is a beat or two of
    // silence. Say what is happening on stderr (so a pipe stays clean), then wipe
    // the line once the report is ready to take its place.
    let announce = human && std::io::stderr().is_terminal();
    if announce {
        let where_at = roots
            .iter()
            .map(|r| crate::ui::abbrev_home(r))
            .collect::<Vec<_>>()
            .join(", ");
        let doing = if deep {
            "searching deep in"
        } else {
            "scanning"
        };
        eprint!("  {} {where_at}…", dim(color, doing));
        let _ = std::io::stderr().flush();
    }
    let started = std::time::Instant::now();
    let (mut snapshots, found) = scanner.scan_discovered(deep);
    let took = started.elapsed();
    if announce {
        eprint!("\r\x1b[2K"); // carriage return, then erase the line
        let _ = std::io::stderr().flush();
    }

    // An empty fleet is cryptic on the scriptable surface. Keep stdout a clean
    // `[]` (the JSON contract), but nudge a human via stderr so they aren't left
    // guessing why nothing came back. Scripts piping `scan` ignore stderr.
    if snapshots.is_empty() {
        eprintln!(
            "cohors: no git repositories found under {}.\n  {NO_REPOS_ADVICE}",
            roots.join(", ")
        );
    }

    let scanned = snapshots.len();
    if let Some(query) = select {
        let selector = parse_selector(query)?;
        let order = cohors_core::resolve(&snapshots, &selector, SortMode::DirtyFirst, now_secs());
        // Reorder/filter the snapshots to the resolved set, preserving order.
        let by_id: HashMap<&str, usize> = snapshots
            .iter()
            .enumerate()
            .map(|(i, s)| (s.id.0.as_str(), i))
            .collect();
        let picked: Vec<usize> = order
            .iter()
            .filter_map(|id| by_id.get(id.0.as_str()).copied())
            .collect();
        snapshots = picked.into_iter().map(|i| snapshots[i].clone()).collect();
    }

    // JSON stays the contract for scripts: forced by `--json`, and the default
    // whenever stdout is not a terminal (piped into jq and friends).
    if !human {
        let out = serde_json::to_string_pretty(&snapshots).context("serializing snapshots")?;
        println!("{out}");
        return Ok(());
    }
    let matched = select.map(|q| (q, scanned));
    // With the agents' conversations, so the "do next" step about work in
    // worktrees is the recommendation `cohors options` and `cohors overview`
    // give for them, not a second opinion. (Read only for the report: the JSON
    // above is the snapshots, which carry no guidance.)
    let user_home = cohors_config::paths::home_dir().ok();
    let sessions = cohors_fleet::sessions_for_guidance(
        &snapshots,
        user_home.as_deref().map(|h| h.as_std_path()),
        now_secs(),
    );
    print!(
        "{}",
        scan_report(
            &snapshots,
            &sessions,
            &roots,
            took,
            now_secs(),
            term_width(),
            color,
            matched
        )
    );
    print!("{}", deep_note(deep, found.deep_only.len(), "scan", color));
    Ok(())
}

/// The line under a `scan`/`discover` report about the search's reach: what a
/// deep search found and kept, what an earlier one left remembered, or how to
/// search deeper. `cmd` is the command to suggest `--deep` on.
fn deep_note(deep: bool, deep_only: usize, cmd: &str, color: bool) -> String {
    let text = match (deep, deep_only) {
        (true, 0) => "The deep search found nothing a normal search misses.".to_string(),
        (true, 1) => "Remembered 1 repository only a deep search reaches: the dashboard shows it from now on.".to_string(),
        (true, n) => format!(
            "Remembered {n} repositories only a deep search reaches: the dashboard shows them from now on."
        ),
        (false, 0) => {
            return format!(
                "  {}  {}\n\n",
                bold(color, &format!("cohors {cmd} --deep")),
                dim(color, "also looks inside every repo, at any depth")
            );
        }
        (false, n) => format!(
            "Includes {} remembered from an earlier --deep search.",
            plural(n, "repository", "repositories")
        ),
    };
    format!("  {}\n\n", dim(color, &text))
}

/// `cohors discover` — list the repos a search finds, without reading them.
///
/// At a terminal: the repos under each root, nested ones marked. Piped: one
/// absolute path per line. `--json`: `[{path, name, nested_in, deep_only}]`.
pub fn discover(cli: &Cli, deep: bool, json: bool) -> Result<()> {
    let human = wants_report(json);
    let color = wants_color(human);
    let scanner = crate::scan::from_cli(cli)?;
    let roots = scanner.root_dirs();

    let announce = human && std::io::stderr().is_terminal();
    if announce {
        let where_at = roots
            .iter()
            .map(|r| crate::ui::abbrev_home(r.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        let doing = if deep {
            "searching deep in"
        } else {
            "looking in"
        };
        eprint!("  {} {where_at}…", dim(color, doing));
        let _ = std::io::stderr().flush();
    }
    let started = std::time::Instant::now();
    let found = scanner.discover(deep);
    let took = started.elapsed();
    if announce {
        eprint!("\r\x1b[2K");
        let _ = std::io::stderr().flush();
    }

    if found.repos.is_empty() {
        let shown: Vec<String> = if roots.is_empty() {
            scanner.roots()
        } else {
            roots.iter().map(|r| r.to_string()).collect()
        };
        eprintln!(
            "cohors: no git repositories found under {}.\n  {NO_REPOS_ADVICE}",
            shown.join(", ")
        );
    }

    if json {
        let rows: Vec<serde_json::Value> = found
            .repos
            .iter()
            .map(|path| {
                serde_json::json!({
                    "path": path,
                    "name": path.file_name().unwrap_or(path.as_str()),
                    "nested_in": found.nested_in(path),
                    "deep_only": found.deep_only.contains(path),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    if !human {
        // One path per line is only safe when no path can break the line: a
        // folder name with a newline or an escape sequence would forge entries
        // or reach the terminal. Those are left out here (JSON carries them).
        let mut held_back = 0;
        for path in &found.repos {
            if path.as_str().chars().any(char::is_control) {
                held_back += 1;
            } else {
                println!("{path}");
            }
        }
        if held_back > 0 {
            eprintln!(
                "cohors: left out {} whose path has control characters; `cohors discover --json` lists every repo.",
                plural(held_back, "repository", "repositories")
            );
        }
        return Ok(());
    }
    print!("{}", discover_report(&found, &roots, took, deep, color));
    Ok(())
}

/// The human `cohors discover` list: each root as a section, its repos by
/// path relative to it, nested and deep-only ones marked. Pure (the paths come
/// in) so it's unit-testable; `color` gates the ANSI.
fn discover_report(
    found: &cohors_fleet::Discovery,
    roots: &[Utf8PathBuf],
    took: std::time::Duration,
    deep: bool,
    color: bool,
) -> String {
    let where_at = roots
        .iter()
        .map(|r| crate::ui::abbrev_home(r.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    let mut out = masthead(
        &format!(
            "found {} in {}{}",
            plural(found.repos.len(), "repository", "repositories"),
            took_label(took),
            if deep { ", searching deep" } else { "" }
        ),
        &where_at,
        color,
    );
    if found.repos.is_empty() {
        out.push_str(&format!("  {}\n\n", dim(color, "nothing found")));
        return out;
    }

    // Each repo belongs to the closest root that holds it (roots may overlap).
    let home_of = |path: &Utf8Path| -> Option<usize> {
        roots
            .iter()
            .enumerate()
            .filter(|(_, root)| path.starts_with(root))
            .max_by_key(|(_, root)| root.as_str().len())
            .map(|(i, _)| i)
    };
    let width = found
        .repos
        .iter()
        .map(|p| match home_of(p).map(|i| &roots[i]) {
            Some(root) => relative_label(p, root).chars().count(),
            None => crate::ui::abbrev_home(p.as_str()).chars().count(),
        })
        .max()
        .unwrap_or(0)
        .min(term_width().saturating_sub(30).max(20));

    let mut groups: Vec<(String, Vec<&Utf8PathBuf>)> = roots
        .iter()
        .map(|r| {
            (
                crate::ui::text::safe(&crate::ui::abbrev_home(r.as_str())),
                Vec::new(),
            )
        })
        .collect();
    let mut elsewhere: Vec<&Utf8PathBuf> = Vec::new();
    for path in &found.repos {
        match home_of(path) {
            Some(i) => groups[i].1.push(path),
            None => elsewhere.push(path),
        }
    }
    for (i, (label, paths)) in groups.iter().enumerate() {
        if paths.is_empty() {
            continue;
        }
        out.push_str(&section(
            label,
            &plural(paths.len(), "repository", "repositories"),
            color,
        ));
        for path in paths {
            let shown = relative_label(path, &roots[i]);
            out.push_str(&discover_row(&shown, path, found, width, color));
        }
        out.push('\n');
    }
    if !elsewhere.is_empty() {
        out.push_str(&section("elsewhere", "outside every root", color));
        for path in elsewhere {
            let shown = crate::ui::abbrev_home(path.as_str());
            out.push_str(&discover_row(&shown, path, found, width, color));
        }
        out.push('\n');
    }
    out.push_str(&deep_note(deep, found.deep_only.len(), "discover", color));
    out
}

/// `path` relative to `root`; the root itself reads `.` (the folder is a repo).
fn relative_label(path: &Utf8Path, root: &Utf8Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) if rel.as_str().is_empty() => ".".to_string(),
        Ok(rel) => rel.to_string(),
        Err(_) => crate::ui::abbrev_home(path.as_str()),
    }
}

/// One `discover` row: the path, then what is notable about it.
fn discover_row(
    shown: &str,
    path: &Utf8Path,
    found: &cohors_fleet::Discovery,
    width: usize,
    color: bool,
) -> String {
    let mut notes: Vec<String> = Vec::new();
    if shown == "." {
        notes.push("this folder is a repo".to_string());
    }
    if let Some(outer) = found.nested_in(path) {
        let name = outer.file_name().unwrap_or(outer.as_str());
        notes.push(format!("inside {}", crate::ui::text::safe(name)));
    }
    let mut tail: Vec<String> = Vec::new();
    if found.deep_only.iter().any(|p| p == path) {
        tail.push(brand(color, "deep"));
    }
    if !notes.is_empty() {
        tail.push(dim(color, &notes.join(" · ")));
    }
    // A folder name is repository-controlled text: no escape sequences.
    let name = clip(&crate::ui::text::safe(shown), width);
    if tail.is_empty() {
        return format!("    {}\n", bold(color, &name));
    }
    format!(
        "    {}  {}\n",
        bold(color, &format!("{name:<width$}")),
        tail.join("  ")
    )
}

/// How long the scan took, in the coarsest unit that still reads honestly.
fn took_label(d: std::time::Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", d.as_secs_f32())
    }
}

/// Cut `s` to fit a row on a person's screen. A program reading the report
/// (`--report` on a pipe, which is how a coding agent reads it) has no screen
/// to fit, and what is cut it can only get by asking again, so it gets the
/// text whole and the line runs as long as it needs.
fn fit(s: &str, max: usize) -> String {
    if report_on_a_pipe() {
        s.to_string()
    } else {
        clip(s, max)
    }
}

/// Clip `s` to `max` columns, marking the cut with an ellipsis.
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Break `text` into lines of at most `width` columns at spaces. A single
/// word longer than the width is clipped rather than left to overflow.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let word = clip(word, width);
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// Like [`wrap`], but a word wider than the line is never cut: it goes on a
/// line of its own, whole, and runs past the width rather than lose its end.
/// For text a person copies or reads as a name (a folder, a branch), where an
/// ellipsis would drop the very part that told one from another.
fn wrap_whole(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
        // A word too wide for any line stands alone: close it right away so
        // the next word does not join it.
        if line.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// Where a repo stands against its upstream, in words: `level`, `2 ahead`,
/// `3 behind`, `2 ahead, 3 behind`, `no upstream` (a remote exists but the
/// branch was never pushed) or `no remote`. Blank for a repo that could not be
/// read, since nothing is known about it.
fn sync_words(line: &cohors_core::RepoLine) -> String {
    if line.error.is_some() {
        return String::new();
    }
    match (&line.upstream, line.ahead, line.behind) {
        (None, _, _) if !line.has_remote => "no remote".to_string(),
        (None, _, _) => "no upstream".to_string(),
        (Some(_), 0, 0) => "level".to_string(),
        (Some(_), ahead, 0) => format!("{ahead} ahead"),
        (Some(_), 0, behind) => format!("{behind} behind"),
        (Some(_), ahead, behind) => format!("{ahead} ahead, {behind} behind"),
    }
}

/// `7 repositories` / `1 repository`.
fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The command that starts a "Do next" step. One definition for every surface
/// ([`cohors_core::suggest::step_command`]): the verb that carries the step
/// out, or the listing to look at first, and for work in worktrees the options
/// engine's recommendation, so `cohors overview`, `cohors next` and the
/// dashboard cannot disagree about what to do.
fn action_command(action: &cohors_core::NextAction) -> String {
    cohors_core::suggest::step_command(action)
}

/// A key bar in the dashboard's grammar: `enter  open the dashboard    q  quit`.
fn key_bar(keys: &[(&str, &str)], color: bool) -> String {
    look::key_bar(keys, color)
}

/// The report's masthead: the mark beside the wordmark, mirroring the launch
/// screen so both surfaces open the same way.
fn masthead(scanned: &str, where_at: &str, color: bool) -> String {
    look::masthead(scanned, where_at, color)
}

/// One report section, in the launch screen's grammar: a brand-purple heading
/// over a dim one-line descriptor.
fn section(heading: &str, descriptor: &str, color: bool) -> String {
    look::section(heading, descriptor, color)
}

/// How wide the terminal is, for reports that lay out columns. A report that
/// is wider than the terminal wraps, and a wrapped table cannot be read, so
/// every column report sizes itself to this. Falls back to 100 when the width
/// cannot be read (output piped into a pager, say).
/// What to try when a scan found no repositories. Worded for both cases: the
/// folders came from the config, or from a `--root` that was the wrong one.
pub(crate) const NO_REPOS_ADVICE: &str =
    "Pass the folder that holds your repos with --root <dir>, or run `cohors init` to find them.";

fn term_width() -> usize {
    ratatui::crossterm::terminal::size()
        .map(|(cols, _)| cols as usize)
        .unwrap_or(100)
        .clamp(60, 200)
}

/// The column widths of a repo listing: name, branch (0 = column dropped),
/// sync, and what is left for the reasons.
#[derive(Clone, Copy)]
struct RowWidths {
    name: usize,
    branch: usize,
    sync: usize,
    why: usize,
}

/// The age column is always this wide (`12mo`, `3w`), right-aligned.
const AGE_W: usize = 4;

impl RowWidths {
    /// Fit the columns of `lines` into `width` terminal columns. The reasons
    /// are the point of the report, so they get the room: the branch column is
    /// dropped first when the terminal is too narrow to show both properly.
    fn fit<'a>(
        lines: impl Iterator<Item = &'a cohors_core::RepoLine> + Clone,
        width: usize,
    ) -> Self {
        let widest = |of: &dyn Fn(&cohors_core::RepoLine) -> usize, min: usize, max: usize| {
            lines.clone().map(of).max().unwrap_or(min).clamp(min, max)
        };
        // A narrow terminal cannot afford a 28-column name.
        let name_cap = if width < 100 { 22 } else { 28 };
        let mut name = widest(&|r| r.name.chars().count(), 4, name_cap);
        let branch = widest(&|r| r.branch.chars().count(), 6, 20);
        let sync = widest(&|r| sync_words(r).chars().count(), 5, 18);
        // indent + mark + name + sync + age, each followed by a two-space gap.
        // indent, the severity block and a space, then each column and its gap.
        let fixed = |name: usize| 4 + BLOCK_W + 1 + name + 2 + sync + 2 + AGE_W + 2;
        // Reasons want at least this much to be worth reading…
        const WHY_WANTED: usize = 48;
        // …and below this they say nothing, so the name gives up room instead.
        const WHY_MIN: usize = 16;
        let branch = if fixed(name) + branch + 2 + WHY_WANTED <= width {
            branch
        } else {
            0
        };
        let branch_cols = if branch > 0 { branch + 2 } else { 0 };
        // One spare column, so the last character never touches the edge.
        let room = |name: usize| width.saturating_sub(fixed(name) + branch_cols + 1);
        if room(name) < WHY_MIN {
            name = name.saturating_sub(WHY_MIN - room(name)).max(8);
        }
        RowWidths {
            name,
            branch,
            sync,
            why: room(name).max(1),
        }
    }
}

/// One repo line: `mark name  [branch]  sync  age  why`. The mark is a shape
/// (triangle, diamond, ring), so urgency reads with colour off; colour is spent
/// only on what is genuinely urgent, so a long list of ordinary dirty repos
/// reads calm instead of turning the screen into a wall of red.
fn scan_row(line: &cohors_core::RepoLine, w: RowWidths, now: i64, color: bool) -> String {
    let age = line
        .commit
        .as_ref()
        .map(|c| cohors_core::time::relative(c.timestamp, now))
        .unwrap_or_default();
    // Every reason, not only the first: a repo with a never-pushed branch AND
    // an old stash should say both.
    let why = fit(&line.reasons.join("; "), w.why);
    // Pad before painting: ANSI escapes have no width, so colouring first would
    // throw the column alignment off.
    let branch = if w.branch > 0 {
        format!(
            "{}  ",
            dim(
                color,
                &format!("{:<width$}", clip(&line.branch, w.branch), width = w.branch)
            )
        )
    } else {
        String::new()
    };
    format!(
        "    {} {}  {branch}{}  {}  {}\n",
        severity_mark(line.severity, color),
        bold(
            color,
            &format!("{:<width$}", clip(&line.name, w.name), width = w.name)
        ),
        format_args!("{:<width$}", sync_words(line), width = w.sync),
        dim(color, &format!("{age:>AGE_W$}")),
        why,
    )
}

/// The human-facing `cohors scan` report: every repo that has something to
/// say, most urgent first, then the commands that start each next step. It is
/// drawn from the same [`cohors_core::Overview`] the dashboard uses, so a repo
/// is "at risk" here exactly when it is there. `color` gates the ANSI;
/// otherwise pure so it's unit-testable.
///
/// `selected` is `Some((query, scanned))` under `--select`: the masthead then
/// counts what was scanned and what matched, and clean matches are listed by
/// name (they are what was asked for) instead of collapsing into a count.
#[allow(clippy::too_many_arguments)] // a renderer: each argument is one input of the report
fn scan_report(
    snaps: &[cohors_core::RepoSnapshot],
    sessions: &[cohors_core::suggest::AgentSession],
    roots: &[String],
    took: std::time::Duration,
    now: i64,
    width: usize,
    color: bool,
    selected: Option<(&str, usize)>,
) -> String {
    let _width = look::narrow_to(width);
    let where_at = roots
        .iter()
        .map(|r| crate::ui::abbrev_home(r))
        .collect::<Vec<_>>()
        .join(", ");
    let headline = match selected {
        Some((query, scanned)) => format!(
            "scanned {} in {}, {} --select {query}",
            plural(scanned, "repository", "repositories"),
            took_label(took),
            if snaps.len() == 1 {
                "1 matches".to_string()
            } else {
                format!("{} match", snaps.len())
            }
        ),
        None => format!(
            "scanned {} in {}",
            plural(snaps.len(), "repository", "repositories"),
            took_label(took)
        ),
    };
    let mut out = masthead(&headline, &where_at, color);
    if snaps.is_empty() {
        let empty = if selected.is_some() {
            "nothing matched"
        } else {
            "nothing to report"
        };
        out.push_str(&format!("  {}\n\n", dim(color, empty)));
        return out;
    }

    // The scan needs no launchpad: tasks have their own report. It does take
    // the agents' conversations: they decide what a worktree's step says.
    let overview = cohors_fleet::overview_from(snaps, &[], &Default::default(), sessions, now);
    let risky: Vec<&cohors_core::RepoLine> = overview.at_risk().collect();
    let look: Vec<&cohors_core::RepoLine> = overview
        .repos
        .iter()
        .filter(|r| !r.at_risk && !r.reasons.is_empty())
        .collect();
    // Under --select the clean matches are part of the answer: list them.
    let calm: Vec<&cohors_core::RepoLine> = if selected.is_some() {
        overview
            .repos
            .iter()
            .filter(|r| !r.at_risk && r.reasons.is_empty())
            .collect()
    } else {
        Vec::new()
    };

    // Size the columns to the rows actually printed and to the terminal, so a
    // short fleet stays tight and no row is ever wider than the screen.
    let widths = RowWidths::fit(
        risky.iter().chain(look.iter()).chain(calm.iter()).copied(),
        width,
    );

    if !risky.is_empty() {
        out.push_str(&section(
            "work at risk",
            &format!("{} where local work could be lost", risky.len()),
            color,
        ));
        for line in &risky {
            out.push_str(&scan_row(line, widths, now, color));
        }
        out.push('\n');
    }
    if !look.is_empty() {
        out.push_str(&section(
            "needs a look",
            &format!("{} with uncommitted work or small drift", look.len()),
            color,
        ));
        for line in &look {
            out.push_str(&scan_row(line, widths, now, color));
        }
        out.push('\n');
    }
    // The clean ones collapse to a count: listing a dozen "up to date" rows is the
    // noise this report exists to remove.
    if !calm.is_empty() {
        out.push_str(&section(
            "clean",
            &format!("{} up to date, nothing to do", calm.len()),
            color,
        ));
        for line in &calm {
            out.push_str(&scan_row(line, widths, now, color));
        }
        out.push('\n');
    } else if overview.figures.clean > 0 {
        out.push_str(&section(
            "clean",
            &format!("{} up to date, nothing to do", overview.figures.clean),
            color,
        ));
        out.push('\n');
    }

    // What to do about it, as the command that starts each step.
    if !overview.actions.is_empty() {
        out.push_str(&section(
            "do next",
            "most urgent first; each command starts that step",
            color,
        ));
        let cmd_w = overview
            .actions
            .iter()
            .map(|a| action_command(a).chars().count())
            .max()
            .unwrap_or(0);
        // indent + mark + command + gap, then the title in what is left.
        let title_w = width.saturating_sub(4 + BLOCK_W + 1 + cmd_w + 2 + 1).max(8);
        for action in &overview.actions {
            out.push_str(&format!(
                "    {} {}  {}\n",
                severity_mark(action.severity, color),
                bold(color, &format!("{:<cmd_w$}", action_command(action))),
                dim(color, &fit(&action.title, title_w)),
            ));
        }
        out.push('\n');
    }
    out
}

/// `cohors overview` — the briefing, without the dashboard.
///
/// Renders the shared [`cohors_core::Overview`] (built once by the fleet
/// facade): what to do next, the key figures, and the work at risk. A pipe, a
/// redirect or `--json` gets the whole model as JSON, which is how the editor
/// extension and scripts read it.
pub fn overview(cli: &Cli, select: Option<&str>, json: bool) -> Result<()> {
    let human = wants_report(json);
    let color = wants_color(human);
    let scanner = crate::scan::from_cli(cli)?;
    let snapshots = selected(scanner.scan(), select)?;
    let home = cohors_fleet::launchpad::launchpad_home();
    // With the agents' conversations, so the step about work in worktrees is
    // the recommendation `cohors options` gives for them.
    let user_home = cohors_config::paths::home_dir().ok();
    let overview = cohors_fleet::overview_with_sessions(
        &snapshots,
        home.as_deref(),
        user_home.as_deref().map(|h| h.as_std_path()),
        now_secs(),
    );

    if !human {
        // The roots travel with the model so a consumer can show where it
        // looked (and explain an empty fleet) without a second call.
        let mut value = serde_json::to_value(&overview).context("serializing the overview")?;
        if let serde_json::Value::Object(map) = &mut value {
            map.insert("roots".to_string(), serde_json::json!(scanner.roots()));
        }
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    print!(
        "{}",
        overview_report(&overview, &scanner.roots(), now_secs(), term_width(), color)
    );
    Ok(())
}

/// Keep the snapshots `select` matches (all of them without one).
fn selected(
    snapshots: Vec<cohors_core::RepoSnapshot>,
    select: Option<&str>,
) -> Result<Vec<cohors_core::RepoSnapshot>> {
    let Some(query) = select else {
        return Ok(snapshots);
    };
    let keep: std::collections::HashSet<String> = action_targets(&snapshots, query)?
        .into_iter()
        .map(|s| s.id.0.clone())
        .collect();
    Ok(snapshots
        .into_iter()
        .filter(|s| keep.contains(&s.id.0))
        .collect())
}

/// `--since`: `yesterday`, `Nd` (N days back), or a date `YYYY-MM-DD` (UTC).
fn parse_since(text: &str, now: i64) -> Result<i64> {
    const DAY: i64 = 24 * 60 * 60;
    let text = text.trim().to_ascii_lowercase();
    let midnight = now - now.rem_euclid(DAY);
    if text == "yesterday" {
        return Ok(midnight - DAY);
    }
    if text == "today" {
        return Ok(midnight);
    }
    if let Some(days) = text.strip_suffix('d').and_then(|n| n.parse::<i64>().ok()) {
        return Ok(now - days.max(0) * DAY);
    }
    let parts: Vec<i64> = text.split('-').filter_map(|p| p.parse().ok()).collect();
    if let [y, m, d] = parts[..]
        && (1..=12).contains(&m)
        && (1..=31).contains(&d)
    {
        // Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let mp = (m + 9) % 12;
        let doy = (153 * mp + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        return Ok((era * 146_097 + doe - 719_468) * DAY);
    }
    bail!("--since takes `yesterday`, `3d` (days back) or a date like 2026-11-01, not `{text}`")
}

/// `cohors standup` — your commits across every repo, as a digest.
///
/// At a terminal it prints the markdown digest (the one the dashboard copies);
/// with `--json` it prints the commits grouped by repo. `today` narrows the
/// window from the last seven days to today.
pub fn standup(
    cli: &Cli,
    today: bool,
    since: Option<&str>,
    select: Option<&str>,
    json: bool,
) -> Result<()> {
    use cohors_core::StandupWindow;
    let scanner = crate::scan::from_cli(cli)?;
    let Some(author) = scanner.author_email() else {
        bail!(
            "no git identity: set `git config --global user.email` so cohors knows which commits are yours"
        );
    };
    let now = now_secs();
    let window = match since {
        Some(text) => StandupWindow::Custom {
            since: parse_since(text, now)?,
            until: now,
        },
        None if today => StandupWindow::Today,
        None => StandupWindow::Week,
    };
    let (since, until) = window.range(now);
    let fleet = selected(scanner.scan(), select)?;
    let commits = cohors_fleet::fleet_commits(&fleet, &author, since, until);
    if json {
        let groups: Vec<serde_json::Value> = cohors_core::group_commits(&commits)
            .into_iter()
            .map(|(repo, commits)| serde_json::json!({ "repo": repo, "commits": commits }))
            .collect();
        let out = serde_json::json!({
            "window": window.label(),
            "author": author,
            "total": commits.len(),
            "groups": groups,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        print!("{}", cohors_core::to_markdown(&commits, window));
    }
    Ok(())
}

/// How wide a severity block is: ` RISK `, ` WARN `, ` NOTE `.
const BLOCK_W: usize = 6;

/// A severity as a block, the same one the dashboard leads its rows with: a
/// filled ` RISK ` (brick red) or ` WARN ` (ochre), a quiet unfilled ` NOTE `
/// or ` INFO `, and blank for a clean repo. Always [`BLOCK_W`] columns. The
/// word carries the meaning, so it reads with colour off and when piped.
///
/// The fills are the muted tones of the neutral theme. A report cannot ask
/// whether the terminal is light or dark, so it uses the deeper pair with
/// white text, which reads on both.
fn severity_mark(severity: cohors_core::Severity, color: bool) -> String {
    look::severity_mark(severity, color)
}

/// The human-facing `cohors overview` report. Pure (given the model, the
/// roots and a clock) so it is unit-testable; `color` gates the ANSI.
fn overview_report(
    o: &cohors_core::Overview,
    roots: &[String],
    now: i64,
    width: usize,
    color: bool,
) -> String {
    let _width = look::narrow_to(width);
    let where_at = roots
        .iter()
        .map(|r| crate::ui::abbrev_home(r))
        .collect::<Vec<_>>()
        .join(", ");
    let mut out = masthead(&o.headline, &where_at, color);
    if o.repos.is_empty() {
        out.push_str(&format!("  {}\n\n", dim(color, NO_REPOS_ADVICE)));
        return out;
    }

    // ── Do next.
    if o.actions.is_empty() {
        out.push_str(&section("do next", "nothing needs you right now", color));
    } else {
        out.push_str(&section(
            "do next",
            "most urgent first; the command under each step starts it",
            color,
        ));
        // The reason and the command sit under the title, past the block.
        let lead = 4 + BLOCK_W + 1;
        let pad = " ".repeat(lead);
        for action in &o.actions {
            // The command that starts this step.
            let how = action_command(action);
            out.push_str(&format!(
                "    {} {}\n",
                severity_mark(action.severity, color),
                bold(color, &clip(&action.title, width.saturating_sub(lead + 1))),
            ));
            // The reason can be a full sentence: wrap it under the title
            // rather than let the terminal break it mid-word.
            for line in wrap(&action.why, width.saturating_sub(lead + 1)) {
                out.push_str(&format!("{pad}{}\n", dim(color, &line)));
            }
            out.push_str(&format!("{pad}{}\n", sgr(color, "36", &how)));
        }
    }
    out.push('\n');

    // ── At a glance: the same six figures every surface leads with.
    let f = &o.figures;
    let figures: [(String, &str, String); 6] = [
        (
            f.not_backed_up.to_string(),
            "not backed up",
            format!(
                "{} never pushed, {} with unpushed commits",
                f.unpublished, f.unpushed_repos
            ),
        ),
        (
            f.stashes.to_string(),
            if f.stashes == 1 { "stash" } else { "stashes" },
            format!(
                "in {}, {} older than a week",
                plural(f.stash_repos, "repo", "repos"),
                f.stale_stash_repos
            ),
        ),
        (
            f.uncommitted_files.to_string(),
            if f.uncommitted_files == 1 {
                "uncommitted file"
            } else {
                "uncommitted files"
            },
            format!("across {}", plural(f.dirty_repos, "repo", "repos")),
        ),
        (
            f.stale_fetch_repos.to_string(),
            if f.stale_fetch_repos == 1 {
                "stale fetch"
            } else {
                "stale fetches"
            },
            if f.stale_fetch_repos == 0 {
                "every remote fetched recently".to_string()
            } else {
                format!("oldest {} days", f.oldest_fetch_days)
            },
        ),
        (
            f.open_tasks.to_string(),
            if f.open_tasks == 1 {
                "open task"
            } else {
                "open tasks"
            },
            format!(
                "{} high priority, {} in progress",
                f.high_tasks, f.doing_tasks
            ),
        ),
        (
            f.commits_week.to_string(),
            if f.commits_week == 1 {
                "commit, 7 days"
            } else {
                "commits, 7 days"
            },
            format!("{} the week before", f.commits_prev_week),
        ),
    ];
    out.push_str(&section("at a glance", "the fleet in six numbers", color));
    let num_w = figures.iter().map(|(n, _, _)| n.len()).max().unwrap_or(1);
    // indent + number + label column, then the detail in what is left.
    let detail_w = width.saturating_sub(4 + num_w + 2 + 18 + 2 + 1).max(8);
    for (number, label, detail) in &figures {
        let detail = &clip(detail, detail_w);
        out.push_str(&format!(
            "    {}  {}  {}\n",
            bold(color, &format!("{number:>num_w$}")),
            format_args!("{label:<18}"),
            dim(color, detail),
        ));
    }
    out.push('\n');

    // ── Work at risk.
    let risky: Vec<&cohors_core::RepoLine> = o.at_risk().collect();
    if !risky.is_empty() {
        out.push_str(&section(
            "work at risk",
            &format!("{} where local work could be lost", risky.len()),
            color,
        ));
        // The same row as `cohors scan`, sized to this terminal.
        let widths = RowWidths::fit(risky.iter().copied(), width);
        for repo in risky {
            out.push_str(&scan_row(repo, widths, now, color));
        }
        out.push('\n');
    }
    out
}

/// A bulk git action issued from the CLI. Mirrors the TUI verbs and the MCP
/// action tools — one core (`crate::action`), three surfaces.
#[derive(Clone)]
pub enum CliAction {
    Fetch,
    Pull,
    Push,
    /// `None` means the message was omitted, which prints the guide. The
    /// options say how to stage and whether secrets may go in.
    Commit(Option<String>, cohors_actions::CommitOptions),
    Stash,
    /// `git worktree remove` for each linked worktree of the repos that holds
    /// nothing which is not already on a remote. The options say whether the
    /// newest commit is one this very chain has just made (`--just-saved`).
    RemoveWorktree(cohors_actions::RemoveOptions),
}

impl CliAction {
    /// The verb used in the human-facing summary lines.
    fn verb(&self) -> &'static str {
        match self {
            CliAction::Fetch => "fetch",
            CliAction::Pull => "pull",
            CliAction::Push => "push",
            CliAction::Commit(..) => "commit",
            CliAction::Stash => "stash",
            CliAction::RemoveWorktree(..) => "remove-worktree",
        }
    }

    /// The question a confirmation asks about `n` repositories.
    fn question(&self, n: usize) -> String {
        let repos = format!("{n} repositor{}", if n == 1 { "y" } else { "ies" });
        match self {
            CliAction::RemoveWorktree(..) => format!("Remove the worktrees listed in {repos}?"),
            other => format!("{} {repos}?", capitalize(other.verb())),
        }
    }

    /// Present participle, for the "doing it now" heading.
    fn doing(&self) -> &'static str {
        match self {
            CliAction::Fetch => "fetching",
            CliAction::Pull => "pulling",
            CliAction::Push => "pushing",
            CliAction::Commit(..) => "committing",
            CliAction::Stash => "stashing",
            CliAction::RemoveWorktree(..) => "removing worktrees",
        }
    }

    /// The extra argument this verb needs beyond a selector, shown in the guide's
    /// worked examples so the shape of a real invocation is obvious.
    fn arg_hint(&self) -> &'static str {
        match self {
            CliAction::Commit(..) => "-m \"your message\"",
            _ => "",
        }
    }

    /// Whether a required argument other than the selector is still missing, which
    /// (like a missing selector) sends the user to the guide rather than an error.
    fn missing_arg(&self) -> bool {
        matches!(self, CliAction::Commit(None, _))
    }

    /// What the verb does, and why it is safe to run. Shown in the command's own
    /// guide and above every run, so the safety rule is never a surprise.
    fn blurb(&self) -> (&'static str, &'static str) {
        match self {
            CliAction::Fetch => (
                "git fetch across the repos you pick",
                "safe anywhere: it never touches your working tree",
            ),
            CliAction::Pull => (
                "git pull --ff-only across the repos you pick",
                "fast-forward only, so it can never merge or lose work",
            ),
            CliAction::Push => (
                "git push across the repos you pick",
                "never force-pushes, so remote history stays safe",
            ),
            CliAction::Commit(..) => (
                "git add -A and commit across the repos you pick",
                "stages tracked and untracked files, and never amends",
            ),
            CliAction::Stash => (
                "git stash push across the repos you pick",
                "shelves your changes, nothing is thrown away",
            ),
            CliAction::RemoveWorktree(..) => (
                "git worktree remove for each worktree of the repos you pick",
                "only one with nothing unsaved; never forced, and its branch stays",
            ),
        }
    }
}

/// The line that ends a bulk action: how many repositories it did something
/// for, how many it left alone on purpose and how many failed. Work a guard
/// left alone is never counted as done: when nothing at all was done, it says
/// so instead of "0 of 3 ok".
fn summary_line(n: usize, ok: usize, skipped: usize, failed: usize) -> String {
    let all = if n == 1 {
        "the repository".to_string()
    } else {
        format!("all {n} repositories")
    };
    if ok == 0 && failed == 0 && skipped > 0 {
        return format!("nothing done: {all} left alone ({skipped} skipped)");
    }
    let mut tail = format!("{ok} of {n} ok");
    if skipped > 0 {
        tail.push_str(&format!(", {skipped} skipped"));
    }
    if failed > 0 {
        tail.push_str(&format!(", {failed} failed"));
    }
    tail
}

/// A guide row: `▸ command   what it does`, the launch screen's item grammar.
fn guide_row(cmd: &str, why: &str, width: usize, color: bool) -> String {
    look::guide_row(cmd, why, width, color)
}

/// The masthead and footer clap wraps around `cohors --help`, so the help page
/// opens and closes the same way the dashboard and the reports do.
///
/// These are built here rather than as `#[command(before_help = …)]` attributes
/// because whether to paint them depends on the terminal, which is only knowable
/// at runtime. `main` attaches them before parsing.
/// The groups `cohors --help` lists its commands in, each with what the
/// group is for. Every command is in one of them (a test makes sure), so a
/// new command cannot quietly go missing from the help.
pub const COMMAND_GROUPS: &[(&str, &str, &[&str])] = &[
    (
        "See what needs you",
        "reports and reads; nothing changes",
        &[
            "overview",
            "next",
            "leftovers",
            "options",
            "show",
            "changes",
            "prs",
            "standup",
            "search",
            "path",
            "scan",
            "discover",
            "watch",
        ],
    ),
    (
        "Change your repositories",
        "each lists the repositories and asks before it acts",
        &[
            "fetch",
            "pull",
            "push",
            "commit",
            "stash",
            "remove-worktree",
            "run",
        ],
    ),
    (
        "Agents and the launchpad",
        "start a coding agent, or serve your fleet to one",
        &["agent", "handback", "launchpad", "mcp"],
    ),
    (
        "Other ways to look",
        "run `cohors` alone for the terminal dashboard",
        &["web", "demo"],
    ),
    (
        "Set up and keep cohors current",
        "config, install, updates, completions",
        &[
            "init",
            "config",
            "connect",
            "install",
            "update",
            "doctor",
            "uninstall",
            "completions",
            "help",
        ],
    ),
];

/// The commands block of `cohors --help`: [`COMMAND_GROUPS`], each heading
/// with its line of purpose, then its commands and what each does (from the
/// command's own description, without the `(no TUI)` the group heading
/// already says), aliases kept.
pub fn grouped_commands(command: &clap::Command) -> String {
    let color = wants_color(std::io::stdout().is_terminal());
    let about = |name: &str| -> Option<String> {
        if name == "help" {
            return Some("Print this message or the help of the given command".into());
        }
        let sub = command.find_subcommand(name)?;
        let text = sub.get_about().map(|a| a.to_string()).unwrap_or_default();
        let text = text.replace(" (no TUI)", "");
        let aliases: Vec<&str> = sub.get_visible_aliases().collect();
        Some(if aliases.is_empty() {
            text
        } else {
            format!("{text} [alias: {}]", aliases.join(", "))
        })
    };
    let width = COMMAND_GROUPS
        .iter()
        .flat_map(|(_, _, names)| names.iter())
        .map(|n| n.len())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for (i, (title, purpose, names)) in COMMAND_GROUPS.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&format!(
            "{}  {}\n",
            brand(color, &bold(color, title)),
            dim(color, purpose)
        ));
        for name in *names {
            if let Some(text) = about(name) {
                out.push_str(&format!(
                    "  {}  {text}\n",
                    bold(color, &format!("{name:<width$}"))
                ));
            }
        }
    }
    out
}

/// `help` with its flat `Commands:` block swapped for `grouped`. `None` when
/// it has no top-level command list (a subcommand's own help), which is
/// then printed as clap wrote it.
pub fn regroup_help(help: &str, grouped: &str) -> Option<String> {
    let plain = |line: &str| strip_ansi(line).trim_end().to_string();
    let lines: Vec<&str> = help.split_inclusive('\n').collect();
    let start = lines.iter().position(|l| plain(l) == "Commands:")?;
    // The top-level list, not a subcommand's (`cohors agent --help` has one).
    let block: Vec<String> = lines[start..].iter().map(|l| plain(l)).collect();
    let end = block
        .iter()
        .position(|l| l.is_empty())
        .unwrap_or(block.len());
    let names: Vec<&str> = block[1..end]
        .iter()
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    if !(names.contains(&"overview") && names.contains(&"fetch")) {
        return None;
    }
    let mut out: String = lines[..start].concat();
    out.push_str(grouped);
    out.push_str(&lines[start + end..].concat());
    Some(out)
}

/// `text` without its ANSI colour codes.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            // Skip to the end of the escape sequence (a letter).
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn help_decorations() -> (String, String) {
    let color = wants_color(std::io::stdout().is_terminal());

    // clap prints its own blank line after `{before-help}`, so trim ours.
    let mut before = masthead(
        "every git repo you own, on one screen",
        "run it bare for the dashboard, or pick a command below",
        color,
    );
    while before.ends_with('\n') {
        before.pop();
    }

    // A flag list tells a new reader what exists, not what to do next. These
    // are the shortest paths to actually seeing, and acting on, their own fleet.
    let rows = [
        (
            "cohors demo",
            "the whole dashboard on sample data, no config, nothing touched",
        ),
        (
            "cohors --root ~/code",
            "skip the config and scan one folder right now",
        ),
        (
            "cohors init",
            "find your repos, tick the folders to watch, connect your agents",
        ),
        (
            "cohors config",
            "change the folders cohors watches, no file to edit",
        ),
        (
            "cohors overview",
            "what to do next across every repo, and why, as a report",
        ),
        (
            "cohors agent setup-repo",
            "have your coding agent set the current repo up for the launchpad",
        ),
    ];
    let w = rows
        .iter()
        .map(|(c, _)| c.chars().count())
        .max()
        .unwrap_or(0);
    let mut after = String::new();
    after.push_str(&section(
        "start here",
        // Short enough for an 80-column page: a longer line is cut mid-word.
        // (That actions ask first is said where they are listed.)
        "--root and --config work on every command",
        color,
    ));
    for (cmd, why) in rows {
        after.push_str(&guide_row(cmd, why, w, color));
    }
    // Scripts and agents branch on these; every command keeps to them.
    after.push_str(&section("exit codes", "what a script can branch on", color));
    for (code, means) in [
        ("0", "done"),
        ("1", "something failed, or nothing matched a name"),
        (
            "2",
            "usage: a missing argument, or a name that fits several repos",
        ),
        ("130", "interrupted (Ctrl-C)"),
    ] {
        after.push_str(&guide_row(code, means, 3, color));
    }
    (before, after)
}

/// The selector vocabulary, shared by every action's guide.
const SELECTORS: [(&str, &str); 8] = [
    ("dirty", "repos with uncommitted work"),
    ("behind", "repos behind their upstream"),
    ("ahead", "repos with unpushed commits"),
    ("unpublished", "branches that were never pushed"),
    ("stash", "repos holding stashes"),
    ("attention", "anything that wants you"),
    ("name:pay*", "by name, globs allowed"),
    ("all", "the whole fleet, deliberately"),
];

/// What a bulk action prints when no selector was given: what the verb does, how
/// to pick repos, and where to start if you are new. A selector is required so an
/// action never silently hits every repo you own, and a missing one is a question
/// to answer, not an error to punish.
fn action_guide(verb: &str, arg: &str, does: &str, safety: &str, color: bool) -> String {
    let mut out = masthead(&format!("{verb}: {does}"), safety, color);

    // Verbs needing more than a selector (`commit -m`, `run <cmd>`) carry it into
    // every example, so the shape of a real invocation is never guesswork.
    let head = if arg.is_empty() {
        format!("cohors {verb}")
    } else {
        format!("cohors {verb} {arg}")
    };
    let picks: Vec<(String, &str)> = SELECTORS
        .iter()
        .map(|(s, why)| (format!("{head} --select {s}"), *why))
        .collect();
    let starts: Vec<(String, &str)> = vec![
        (
            "cohors".to_string(),
            "open the dashboard and act from there",
        ),
        (
            "cohors scan".to_string(),
            "see what is going on, changes nothing",
        ),
        (
            format!("{head} --select dirty --dry-run"),
            "preview the targets without acting",
        ),
    ];
    // One width across both blocks so every description starts in the same column.
    let w = picks
        .iter()
        .chain(starts.iter())
        .map(|(c, _)| c.chars().count())
        .max()
        .unwrap_or(0);

    out.push_str(&section(
        "pick what to act on",
        "cohors never touches the whole fleet unless you say so",
        color,
    ));
    for (cmd, why) in &picks {
        out.push_str(&guide_row(cmd, why, w, color));
    }
    out.push('\n');

    out.push_str(&section("new here?", "look before you leap", color));
    for (cmd, why) in &starts {
        out.push_str(&guide_row(cmd, why, w, color));
    }
    out.push('\n');
    out
}

/// Resolve a `--select` query to the actionable repos: the matching, readable
/// repos in dirty-first order, using the same [`cohors_core::resolve`] the
/// dashboard and MCP use — so `cohors push --select behind` hits exactly what
/// `scan --select behind` lists.
fn action_targets<'a>(
    snaps: &'a [cohors_core::RepoSnapshot],
    select: &str,
) -> Result<Vec<&'a cohors_core::RepoSnapshot>> {
    let selector = parse_selector(select)?;
    let order = cohors_core::resolve(snaps, &selector, SortMode::DirtyFirst, now_secs());
    let by_id: HashMap<&str, &cohors_core::RepoSnapshot> =
        snaps.iter().map(|s| (s.id.0.as_str(), s)).collect();
    Ok(order
        .iter()
        .filter_map(|id| by_id.get(id.0.as_str()).copied())
        .filter(|s| !s.has_error() && s.path.is_some())
        .collect())
}

/// `cohors fetch|pull|push|commit|stash --select <q>` — run a bulk git action
/// across the matching repos. The human typing the command is the consent, so
/// there are no capability flags here (unlike the agent-facing MCP server);
/// `--dry-run` previews the targets without acting. Safety still holds in the
/// action layer: pull is ff-only, push never force-pushes, stash/commit can't
/// lose work.
pub fn run_action(
    cli: &Cli,
    action: CliAction,
    select: Option<&str>,
    repos: &[String],
    dry_run: bool,
    json: bool,
    yes: bool,
) -> Result<()> {
    let human = !json;
    let color = human && wants_color(std::io::stdout().is_terminal());
    let verb = action.verb();
    let (does, safety) = action.blurb();
    // What picked the repos, as the person typed it (for messages).
    let picked = match select {
        Some(s) => format!("--select {s}"),
        None => repos.join(" "),
    };

    // At a terminal, a commit with no `-m` is a question, not a mistake: the
    // person is offered the drafted message, a placeholder and their own (see
    // `message`). A script or an agent has no terminal and passes `-m`.
    let offer_messages = matches!(&action, CliAction::Commit(m, _) if m.as_deref().is_none_or(|m| m.trim().is_empty()))
        && (select.is_some() || !repos.is_empty())
        && should_ask(dry_run, json, yes);

    // A selector but no usable message is a mistake, not a question: name it.
    if (select.is_some() || !repos.is_empty())
        && !offer_messages
        && let CliAction::Commit(message, _) = &action
        && message.as_deref().is_none_or(|m| m.trim().is_empty())
    {
        eprintln!("cohors: commit needs a message: cohors commit -m \"your message\" {picked}");
        return Err(ExitCode(2).into());
    }
    // No repos named at all is a question, not an error: say what this verb
    // does and how to choose repos, rather than a bare "required argument".
    if (select.is_none() && repos.is_empty()) || (action.missing_arg() && !offer_messages) {
        print!(
            "{}",
            action_guide(verb, action.arg_hint(), does, safety, color)
        );
        return Ok(());
    }

    let scanner = crate::scan::from_cli(cli)?;
    let snapshots = scanner.scan();
    // Owned rows, because naming one worktree (`api/agent-a`) makes a row of
    // that worktree alone, which every verb then acts on and nothing else.
    let rows: Vec<cohors_core::RepoSnapshot> = if repos.is_empty() {
        action_targets(&snapshots, select.unwrap_or_default())?
            .into_iter()
            .cloned()
            .collect()
    } else {
        // Repos named directly: each must name exactly one (a typo or an
        // ambiguous name stops here, with close names or the candidates).
        let roots = scanner.roots();
        let mut picked: Vec<cohors_core::RepoSnapshot> = Vec::new();
        for key in repos {
            let row = match cohors_core::find_target(&snapshots, key) {
                Ok(target) if target.worktree.is_some() => target.as_row(),
                // A worktree the repo does not have: say which it has.
                Err(err @ cohors_core::TargetError::NoWorktree { .. }) => {
                    eprintln!("cohors: {}", crate::ui::text::safe(&err.to_string()));
                    return Err(ExitCode(2).into());
                }
                // A repository: the usual lookup, with its own explanations.
                _ => reads::resolve_or_explain(&snapshots, key, &roots)?.clone(),
            };
            // A repository whose worktrees are rows of the fleet (a lone
            // repository's, or ones kept beside it) lists none of its own, so
            // removing "its worktrees" means those rows: say so, rather than
            // finding "no linked worktrees to remove" beside rows that are.
            if matches!(action, CliAction::RemoveWorktree(..))
                && row.linked.is_none()
                && row.worktrees.is_empty()
            {
                let kin: Vec<&cohors_core::RepoSnapshot> = snapshots
                    .iter()
                    .filter(|s| s.linked.is_some() && s.main_checkout() == row.path.as_deref())
                    .collect();
                if !kin.is_empty() {
                    for kid in kin {
                        if !picked.iter().any(|p| p.id == kid.id && p.path == kid.path) {
                            picked.push(kid.clone());
                        }
                    }
                    continue;
                }
            }
            if !picked.iter().any(|p| p.id == row.id && p.path == row.path) {
                picked.push(row);
            }
        }
        picked
    };
    let targets: Vec<&cohors_core::RepoSnapshot> = rows.iter().collect();
    if human {
        print!("{}", masthead(&format!("{verb}: {does}"), safety, color));
    }

    if targets.is_empty() {
        if json {
            println!(
                "{}",
                serde_json::json!({ "verb": verb, "dry_run": dry_run, "results": [], "ok": 0, "failed": 0, "skipped": 0 })
            );
        } else {
            out_nothing_matched(verb, select.unwrap_or_default(), color);
        }
        return Ok(());
    }
    let n = targets.len();
    let plural = if n == 1 { "" } else { "s" };
    if dry_run {
        if json {
            let rows: Vec<serde_json::Value> = targets
                .iter()
                .map(|s| {
                    let mut row =
                        serde_json::json!({ "repo": s.name, "id": s.id.0, "path": s.path });
                    if let (CliAction::Commit(_, opts), Some(path)) = (&action, &s.path) {
                        let files = cohors_actions::paths_to_commit(path, opts.staged_only)
                            .unwrap_or_default();
                        row["secrets"] = serde_json::json!(cohors_actions::secret_paths(&files));
                        row["files"] = serde_json::json!(files);
                    }
                    let worktrees = worktree_lines(&action, s, now_secs());
                    if !worktrees.is_empty() {
                        row["worktrees"] = serde_json::json!(worktrees);
                    }
                    row
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({ "verb": verb, "dry_run": true, "targets": rows })
                )?
            );
            return Ok(());
        }
        print!(
            "{}",
            section(
                "dry run",
                &format!("would {verb} {n} repo{plural}, nothing will change"),
                color
            )
        );
        print_targets(&targets, Some(&action), color);
        println!();
        return Ok(());
    }

    // The message each repo commits with, when the person is asked which: the
    // drafted one, a placeholder or their own, chosen before the yes.
    let mut chosen_messages: HashMap<String, String> = HashMap::new();

    // At a terminal, nothing changes until the person has seen what will and
    // said yes (ADR-069). `--yes`, and scripts, go straight on.
    if should_ask(dry_run, json, yes) {
        print!(
            "{}",
            section(&format!("will {verb}"), &format!("{n} repo{plural}"), color)
        );
        print_targets(&targets, Some(&action), color);
        if offer_messages {
            let now = now_secs();
            let offers: Vec<message::Offer> = targets
                .iter()
                .map(|s| message::offer_for(&snapshots, s, now))
                .collect();
            let picked = message::ask(
                &offers,
                &mut std::io::stdin().lock(),
                &mut std::io::stdout(),
                color,
            )?;
            let Some(picked) = picked else {
                println!("\n  {}\n", dim(color, "Nothing done."));
                return Ok(());
            };
            for (s, text) in targets.iter().zip(picked) {
                chosen_messages.insert(s.id.0.clone(), text);
            }
            println!();
        }
        if !confirm(&action.question(n), color) {
            println!("  {}\n", dim(color, "Nothing done."));
            return Ok(());
        }
        println!();
    }

    // Pull/stash/commit mutate the worktree: a conflicted or mid-operation
    // repo is reported and skipped (same `worktree_block` rule every surface
    // applies); fetch/push never touch the worktree.
    let guard_worktree = matches!(
        action,
        CliAction::Pull | CliAction::Stash | CliAction::Commit(..)
    );
    if human {
        print!(
            "{}",
            section(action.doing(), &format!("{n} repo{plural}"), color)
        );
    }
    // One record per repo, for the summary and for --json.
    let mut results: Vec<serde_json::Value> = Vec::new();
    let (mut ok, mut skipped) = (0usize, 0usize);
    // Skips first (they need no git), then every repo at once on the shared
    // bounded pool the MCP server and the web use (ADR-050), each line printed
    // the moment its repo finishes, so a big fleet shows progress, not a pause.
    let (tx, rx) = std::sync::mpsc::channel::<(String, String, cohors_actions::Outcome)>();
    let mut started = 0usize;
    for s in &targets {
        if guard_worktree && let Some(reason) = cohors_actions::worktree_block(s) {
            skipped += 1;
            if human {
                println!("    {} {}: {reason}", dim(color, "·"), dim(color, &s.name));
            }
            results.push(serde_json::json!({ "repo": s.name, "id": s.id.0, "ok": false, "skipped": true, "message": reason }));
            continue;
        }
        let path = s.path.clone().unwrap_or_default();
        let (name, id) = (s.name.clone(), s.id.0.clone());
        // The row itself, for the actions that act on a row: a repository's
        // push and commit reach its linked worktrees too, and a row that is
        // itself a worktree (named `repo/worktree`, or listed in a lone
        // repository) is guarded like any worktree, never written to while an
        // agent may be writing in it.
        let row = (**s).clone();
        // A removal's scope: where to run git, which worktrees, and whether
        // the repository has a remote to say they are backed up.
        let scope = matches!(action, CliAction::RemoveWorktree(..))
            .then(|| cohors_actions::removal_scope(s, None))
            .flatten();
        let now = now_secs();
        let action = action.clone();
        let tx = tx.clone();
        // The message the person picked for this repo, when they were asked.
        let picked_message = chosen_messages.get(&s.id.0).cloned();
        started += 1;
        cohors_actions::spawn_bounded(move || {
            use cohors_actions::Outcome;
            let result = match &action {
                CliAction::Fetch => Outcome::from_result(crate::action::fetch(&path, &name)),
                CliAction::Pull => cohors_actions::pull_row(&row, now),
                CliAction::Push => cohors_actions::push_row(&row, &row.worktrees),
                // Guarded above: a commit with no message never gets here.
                CliAction::Commit(message, opts) => cohors_actions::commit_row(
                    &row,
                    picked_message
                        .as_deref()
                        .or(message.as_deref())
                        .unwrap_or_default(),
                    *opts,
                    &row.worktrees,
                    now,
                ),
                CliAction::Stash => cohors_actions::stash_row(&row, now),
                CliAction::RemoveWorktree(opts) => match &scope {
                    Some((main, picked, has_remote)) => cohors_actions::remove_worktrees(
                        main,
                        &name,
                        picked,
                        *has_remote,
                        now,
                        *opts,
                    ),
                    None => Outcome::Failed(format!("{name}: has no folder")),
                },
            };
            let _ = tx.send((name, id, result));
        });
    }
    drop(tx);
    let mut refused_secret = false;
    let mut failed = 0usize;
    for (name, id, outcome) in rx.iter().take(started) {
        // Done is ok; a repo a guard left alone is skipped, never ok; the rest failed.
        let (good, left_alone) = (outcome.is_done(), outcome.is_skipped());
        let message = outcome.into_message();
        if good {
            ok += 1;
        } else if left_alone {
            skipped += 1;
        } else {
            failed += 1;
            refused_secret |= message.contains("looks like a secret");
        }
        if human {
            let mark = if good {
                sgr(color, "32", "✓")
            } else if left_alone {
                dim(color, "·")
            } else {
                sgr(color, "31", "✗")
            };
            // The words may carry a name an agent or a build tool chose (an
            // ignored file's, a branch's): none of it may reach the terminal
            // as a control sequence. (The JSON below escapes it.)
            println!("    {mark} {}", crate::ui::text::safe(&message));
            let _ = std::io::stdout().flush();
        }
        results.push(serde_json::json!({ "repo": name, "id": id, "ok": good, "skipped": left_alone, "message": message }));
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "verb": verb, "dry_run": false, "results": results,
                "ok": ok, "failed": failed, "skipped": skipped,
            }))?
        );
    } else {
        println!(
            "\n  {}\n",
            bold(color, &summary_line(n, ok, skipped, failed))
        );
        if refused_secret {
            println!(
                "  {}\n",
                dim(
                    color,
                    "A repo was refused because a file looks like a secret. Ignore it in .gitignore, commit with --staged after staging by hand, or pass --allow-secrets."
                )
            );
        }
    }
    // Scripts and CI read the status: a repo that failed fails the command.
    // Skipped repos (conflicted, mid-operation) were left alone on purpose.
    if failed > 0 {
        return Err(ExitCode(1).into());
    }
    Ok(())
}

/// What `action` would do in `s`'s linked worktrees, one line each: a push or
/// commit names what it reaches there; a removal names each folder that would
/// be deleted and each that is left, and why.
fn worktree_lines(action: &CliAction, s: &cohors_core::RepoSnapshot, now: i64) -> Vec<String> {
    match action {
        CliAction::RemoveWorktree(opts) => match cohors_actions::removal_scope(s, None) {
            Some((main, picked, has_remote)) if !picked.is_empty() => {
                cohors_actions::removal_preview(&main, &picked, has_remote, now, *opts)
            }
            _ => vec!["no linked worktrees to remove".to_string()],
        },
        CliAction::Push => cohors_actions::worktree_preview("push", &s.worktrees, true),
        CliAction::Commit(..) => cohors_actions::worktree_preview("commit", &s.worktrees, true),
        _ => Vec::new(),
    }
}

/// The files one repo's commit would include, under its row in a dry run:
/// what `git add -A` would stage (or, `--staged`, the index), each with its
/// porcelain status, and any that look like secrets marked as refused.
fn commit_preview(path: &Utf8Path, opts: cohors_actions::CommitOptions, color: bool) -> String {
    let files = match cohors_actions::paths_to_commit(path, opts.staged_only) {
        Ok(files) => files,
        Err(err) => return format!("        {}\n", dim(color, &err)),
    };
    if files.is_empty() {
        return format!("        {}\n", dim(color, "nothing to commit"));
    }
    let secrets = cohors_actions::secret_paths(&files);
    let status: HashMap<String, String> = cohors_fleet::repo_changes(path, false, 0)
        .files
        .into_iter()
        .map(|f| (f.path, f.status))
        .collect();
    const SHOWN: usize = 12;
    let mut out = String::new();
    for file in files.iter().take(SHOWN) {
        let code = status.get(file).map(String::as_str).unwrap_or("  ");
        let shown = crate::ui::text::safe(file);
        if secrets.contains(file) {
            let note = if opts.allow_secrets {
                "looks like a secret; --allow-secrets commits it"
            } else {
                "looks like a secret; the commit will be refused"
            };
            out.push_str(&format!(
                "        {} {}  {}\n",
                dim(color, code),
                sgr(color, "1;31", &shown),
                sgr(color, "31", note)
            ));
        } else {
            out.push_str(&format!("        {} {}\n", dim(color, code), shown));
        }
    }
    if files.len() > SHOWN {
        out.push_str(&format!(
            "        {}\n",
            dim(color, &format!("and {} more", files.len() - SHOWN))
        ));
    }
    out
}

/// The "your selector matched nothing" state: never a bare error, always a way
/// forward. Shared by every bulk action and by `run`.
fn out_nothing_matched(verb: &str, select: &str, color: bool) {
    print!(
        "{}",
        section(
            "nothing matched",
            &format!("no repos match --select {select}"),
            color
        )
    );
    let rows: Vec<(String, &str)> = vec![
        (
            "cohors scan".to_string(),
            "see the whole fleet and its state",
        ),
        (
            format!("cohors {verb} --select all"),
            "act on every repo, deliberately",
        ),
        (
            format!("cohors {verb}"),
            "the selector vocabulary for this command",
        ),
    ];
    let w = rows
        .iter()
        .map(|(c, _)| c.chars().count())
        .max()
        .unwrap_or(0);
    for (cmd, why) in &rows {
        print!("{}", guide_row(cmd, why, w, color));
    }
    println!();
}

/// `cohors run <command> --select <q>` — run a shell command in each matching
/// repo, bounded per-repo by `timeout` seconds, printing each repo's output and
/// a pass/fail summary. `--dry-run` previews the targets without running.
/// The command `run` was given, as one shell line: a single argument is
/// already a shell string (`cohors run "npm test"`); several (the words after
/// `--`) are quoted where a word needs it, so `-- git commit -m "two words"`
/// reaches the shell intact. `None` when no command was given.
pub fn shell_line(words: &[String]) -> Option<String> {
    match words {
        [] => None,
        [one] => Some(one.clone()),
        many => Some(
            many.iter()
                .map(|w| {
                    let plain = !w.is_empty()
                        && w.chars()
                            .all(|c| c.is_ascii_alphanumeric() || "-_./=:,@%+".contains(c));
                    if plain {
                        w.clone()
                    } else {
                        format!("'{}'", w.replace('\'', "'\\''"))
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
        ),
    }
}

pub fn run_command_action(
    cli: &Cli,
    select: Option<&str>,
    command: Option<&str>,
    timeout: u64,
    dry_run: bool,
    json: bool,
    yes: bool,
) -> Result<()> {
    let human = !json;
    let color = human && wants_color(std::io::stdout().is_terminal());
    let does = "run a shell command in each repo you pick";
    let safety = "arbitrary shell, bounded by a per-repo timeout";

    // `run` needs both a command and a selector. Missing either explains the verb
    // instead of failing with a clap error.
    if let (None, Some(select)) = (command, select) {
        eprintln!("cohors: run needs a command: cohors run \"your command\" --select {select}");
        return Err(ExitCode(2).into());
    }
    let (Some(command), Some(select)) = (command, select) else {
        print!(
            "{}",
            action_guide("run", "\"your command\"", does, safety, color)
        );
        return Ok(());
    };

    let scanner = crate::scan::from_cli(cli)?;
    let snapshots = scanner.scan();
    let targets = action_targets(&snapshots, select)?;
    if human {
        print!("{}", masthead(&format!("run: {does}"), safety, color));
    }

    if targets.is_empty() {
        if json {
            println!(
                "{}",
                serde_json::json!({ "command": command, "results": [], "ok": 0, "failed": 0 })
            );
        } else {
            out_nothing_matched("run", select, color);
        }
        return Ok(());
    }
    let n = targets.len();
    let plural = if n == 1 { "" } else { "s" };
    if dry_run && json {
        let rows: Vec<serde_json::Value> = targets
            .iter()
            .map(|s| serde_json::json!({ "repo": s.name, "id": s.id.0, "path": s.path }))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(
                &serde_json::json!({ "command": command, "dry_run": true, "targets": rows })
            )?
        );
        return Ok(());
    }
    if dry_run {
        print!(
            "{}",
            section(
                "dry run",
                &format!("would run `{command}` in {n} repo{plural}, nothing will change"),
                color
            )
        );
        print_targets(&targets, None, color);
        println!();
        return Ok(());
    }

    // As for the git verbs: at a terminal, see where it will run, then say yes.
    if should_ask(dry_run, json, yes) {
        print!(
            "{}",
            section(
                "will run",
                &format!("`{command}` in {n} repo{plural}"),
                color
            )
        );
        print_targets(&targets, None, color);
        if !confirm(
            &format!(
                "Run `{command}` in {n} repositor{}?",
                if n == 1 { "y" } else { "ies" }
            ),
            color,
        ) {
            println!("  {}\n", dim(color, "Nothing done."));
            return Ok(());
        }
        println!();
    }

    let timeout = std::time::Duration::from_secs(timeout.max(1));
    // The shared bounded-pool runner (ADR-020) executes the targets concurrently
    // and returns results in target order, so we zip them back to print by name.
    let owned: Vec<cohors_core::RepoSnapshot> = targets.iter().map(|s| (*s).clone()).collect();
    // The jobs run in their own process groups (so a timeout can stop all
    // they start), which also keeps the terminal's Ctrl-C from reaching them:
    // forward it, so Ctrl-C stops every job instead of orphaning them.
    let interrupt = cohors_actions::interrupt_flag();
    #[cfg(unix)]
    let sigint =
        signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&interrupt)).ok();
    let results = cohors_actions::run_each(&owned, command, timeout);
    #[cfg(unix)]
    if let Some(id) = sigint {
        signal_hook::low_level::unregister(id);
    }
    if interrupt.load(std::sync::atomic::Ordering::Relaxed) {
        eprintln!("\ncohors: interrupted; every running command was stopped.");
        return Err(ExitCode(130).into());
    }
    let ok = results.iter().filter(|r| r.ok).count();
    if json {
        let rows: Vec<serde_json::Value> = targets
            .iter()
            .zip(&results)
            .map(|(s, r)| {
                let mut row = serde_json::to_value(r).unwrap_or_default();
                row["name"] = serde_json::json!(s.name);
                row
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "command": command, "results": rows, "ok": ok, "failed": n - ok,
            }))?
        );
        if ok < n {
            return Err(ExitCode(1).into());
        }
        return Ok(());
    }
    for (s, r) in targets.iter().zip(&results) {
        let (mark, tag) = if r.timed_out {
            (sgr(color, "33", "!"), "timed out".to_string())
        } else if r.ok {
            (sgr(color, "32", "✓"), "ok".to_string())
        } else {
            (
                sgr(color, "31", "✗"),
                format!("failed (exit {})", r.exit_code),
            )
        };
        println!("\n  {mark} {}  {}", bold(color, &s.name), dim(color, &tag));
        if !r.stdout.trim().is_empty() {
            print!("{}", r.stdout);
        }
        if !r.stderr.trim().is_empty() {
            eprint!("{}", r.stderr);
        }
    }
    println!("\n  {}\n", bold(color, &format!("{ok} of {n} ok")));
    if ok < n {
        return Err(ExitCode(1).into());
    }
    Ok(())
}

/// Current Unix time in seconds (for the clock-dependent `attention` predicate).
fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Parse a `--select` value into a [`Selector`]. A value starting with `{` is
/// JSON; anything else is the shared shorthand (parsed in `cohors-core`, so
/// every surface speaks the same language). `~` expansion reads `$HOME` here —
/// an environment concern that stays out of core.
fn parse_selector(query: &str) -> Result<Selector> {
    let query = query.trim();
    let mut selector = if query.starts_with('{') {
        serde_json::from_str::<Selector>(query).context("parsing --select JSON")?
    } else {
        cohors_core::parse_shorthand(query)?
    };
    cohors_core::expand_selector_tilde(&mut selector, std::env::var("HOME").ok().as_deref());
    Ok(selector)
}

/// The branded local host the dashboard is served at. `*.localhost` is reserved
/// loopback (RFC 6761) — modern browsers resolve it to 127.0.0.1 with no
/// `/etc/hosts` edit and no privileges — so `http://cohors.localhost:<port>` is a
/// clean, device-local URL that just works.
const WEB_HOST: &str = "cohors.localhost";

/// `cohors web` — one command to serve and open the web dashboard.
///
/// The page comes from one of two places. A release build carries it inside
/// the binary (see `build.rs`), so it is served from memory and nothing else is
/// needed. A build without it (from source) builds the page itself: it locates
/// the `cohors-web` crate in a checkout, ensures Trunk (the WASM bundler) is
/// installed, and keeps `trunk watch` running so an edit rebuilds the page.
/// Either way it serves on loopback, waits until the server accepts
/// connections, then prints and opens the branded local URL
/// (`http://cohors.localhost:<port>`). Blocks until Ctrl-C.
pub fn run_web(
    cli: &Cli,
    port: u16,
    open: bool,
    install: bool,
    allow_writes: bool,
    allow_run: bool,
    demo: bool,
) -> Result<()> {
    // Actions here are started from a browser; nobody is at this terminal to
    // answer a git or ssh question.
    cohors_actions::never_prompt();
    // A release build has the page compiled in; anything else must build it,
    // which needs a checkout (the developer path, with Trunk).
    let built_in = !crate::web_assets::WEB_ASSETS.is_empty();
    let web_dir = if built_in {
        None
    } else {
        Some(find_web_crate().context(
            "this cohors was built without the browser dashboard inside it. The release \
             builds (Homebrew, pip, the shell installer) include it. From source, run \
             `cohors web` inside a clone of the cohors repository, where it builds the page \
             with Trunk",
        )?)
    };
    // The web app is just another front-end over the SAME local scan the TUI,
    // CLI, and MCP run: discover the repos under `--root`/config, snapshot their
    // local state, and (with a token) enrich with remote CI/PRs. The server does
    // the scan and serves the `cohors-core` snapshots as JSON; the browser
    // renders them through the same `assess`/sort logic. The token is the SAME
    // one the TUI uses (`gh auth token` / `$GITHUB_TOKEN`) and never leaves here.
    let scanner = std::sync::Arc::new(crate::scan::from_cli(cli)?);

    // Fresh-user gate. The dashboard is only useful once cohors knows where the
    // repos live; launching into an empty (demo) fleet just confuses a first-time
    // user. So mirror the TUI's empty-state rescue: if nothing is found, point
    // them at `cohors` (which detects the roots and saves them to the config),
    // then back to `cohors web`. Checked *before* the Trunk install + WASM build,
    // so a first run isn't spent waiting only to be told to start over.
    // `--demo` serves the built-in sample fleet (like `cohors demo`): skip the
    // real scan and this fresh-user gate entirely.
    if !demo && scanner.scan().is_empty() {
        eprint!("{}", web_setup_hint(&scanner.roots(), stderr_wants_color()));
        return Ok(());
    }

    if web_dir.is_some() {
        ensure_trunk(install)?;
    }

    // If the requested port is busy (e.g. another `cohors web`), step to the next
    // free one rather than failing.
    let color = wants_color(std::io::stdout().is_terminal());
    let chosen = pick_port(port);
    if chosen != port {
        eprintln!(
            "  {}",
            dim(
                color,
                &format!("port {port} is in use, serving on {chosen} instead")
            )
        );
    }
    let port = chosen;

    let token = scanner.github_token();

    // Build the WASM assets to dist/ and keep watching for rebuilds while we
    // serve. (Our own server — not `trunk serve` — so we can proxy GitHub.)
    // The masthead lands before Trunk's own logs so the brand opens the run.
    print!(
        "{}",
        masthead(
            "web: the dashboard in your browser",
            if built_in {
                "the page is built in, starting the server"
            } else {
                "building the WASM bundle, this takes a moment"
            },
            color
        )
    );
    let mut watcher = None;
    let assets = match &web_dir {
        None => cohors_web::Assets::Embedded(crate::web_assets::WEB_ASSETS),
        Some(web_dir) => {
            let child = std::process::Command::new("trunk")
                .arg("watch")
                .current_dir(web_dir)
                .spawn()
                .context("starting `trunk watch` (is Trunk installed and on PATH?)")?;
            let watching = watcher.insert(child);
            let dist = web_dir.join("dist");
            if !wait_for_file(
                &dist.join("index.html"),
                std::time::Duration::from_secs(240),
            ) {
                let _ = watching.kill();
                bail!("the WASM build didn't finish in time");
            }
            cohors_web::Assets::Dir(dist)
        }
    };

    let url = format!("http://{WEB_HOST}:{port}");
    // What it is serving, and what that means, in the same two-column grammar the
    // rest of the CLI uses.
    let source = if demo {
        (
            "the built-in demo fleet".to_string(),
            "sample data, nothing on disk is read",
        )
    } else {
        (
            scanner
                .roots()
                .iter()
                .map(|r| crate::ui::abbrev_home(r))
                .collect::<Vec<_>>()
                .join(", "),
            "scanning your fleet live",
        )
    };
    let auth = if demo {
        ("no GitHub needed".to_string(), "the demo fleet is offline")
    } else if token.is_some() {
        (
            "GitHub login found".to_string(),
            "remote CI and PRs are enriched",
        )
    } else {
        (
            "no GitHub login".to_string(),
            "local status only, run `gh auth login` for CI and PRs",
        )
    };
    let rows: Vec<(String, &str)> = vec![source, auth, ("Ctrl-C".to_string(), "stop the server")];
    let w = rows
        .iter()
        .map(|(c, _)| c.chars().count())
        .max()
        .unwrap_or(0);
    print!("{}", section("live", &url, color));
    for (what, why) in &rows {
        print!("{}", guide_row(what, why, w, color));
    }
    println!();
    if open {
        let url = url.clone();
        std::thread::spawn(move || {
            if wait_for_port(port, std::time::Duration::from_secs(15)) {
                let _ = open_url(&url);
            }
        });
    }

    // Serve until stopped; then tear down the watcher. `--watch` makes the page
    // poll `/api/repos` so a fresh scan shows up without a manual rescan. The
    // server lives in `cohors-web` now (the write seam is no longer trapped in
    // this binary); we hand it a scan closure + the shared safety config.
    let actions_config = scanner.actions_config();
    // A newer cohors, for the page's header. Like the MCP server, the web
    // server looks in the background, now and every few minutes, and only
    // reports: installing is left to the dashboard or `cohors update`. The
    // demo shows sample data and says nothing about this machine's install.
    let update = (!demo).then(|| {
        let mode = crate::update::effective_mode(scanner.updates_mode());
        crate::update::watch(mode, false, |_| true);
        let remembered: std::sync::Arc<cohors_web::UpdateFn> =
            std::sync::Arc::new(move || crate::update::remembered(mode));
        cohors_web::UpdateSource(remembered)
    });
    let options = cohors_web::ServeOptions {
        port,
        roots: scanner.roots(),
        token,
        watch: cli.watch,
        caps: cohors_web::Caps {
            allow_writes,
            allow_run,
        },
        allowlist: actions_config.run_allowlist,
        max_targets: actions_config.max_action_targets,
        demo,
        author_email: scanner.author_email(),
        // The page offers a setup tip and notes that it was opened (ADR-065).
        tips: !demo,
        update,
    };
    // A real fleet is live: the fleet watch keeps the scan current and the
    // page hears about each change over `/api/events`.
    let source = if demo {
        let now = now_secs();
        let scan: std::sync::Arc<cohors_web::ScanFn> =
            std::sync::Arc::new(move || cohors_core::demo::fleet(now));
        cohors_web::Source::from(scan)
    } else {
        cohors_web::Source::live(scanner.clone())
    };
    let result = cohors_web::serve(assets, source, options);
    if let Some(mut watching) = watcher {
        let _ = watching.kill();
    }
    result
}

// ── First-run welcome (shared by `cohors` and `cohors web`) ─────────────────
// These build the branded greeting the CLI prints before any dashboard appears.
// The CLI doesn't route through ratatui, so we emit our own ANSI — all of it
// gated on `color`, set only for a real terminal with colour allowed, so pipes,
// redirects, and `NO_COLOR` degrade to clean plain text.

/// True when `is_tty` and `NO_COLOR` is unset — the rule for emitting ANSI.
pub(crate) fn wants_color(is_tty: bool) -> bool {
    is_tty && std::env::var_os("NO_COLOR").is_none() && !report_on_a_pipe()
}

/// `--report`, chosen once at startup (see [`set_report`]).
static REPORT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Record the global `--report` flag. Called once, from `main`, before any
/// command runs; a process-wide switch like [`look::init`], so the dozen
/// commands that print a report do not each take one more argument.
pub fn set_report(on: bool) {
    REPORT.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether a read prints its report (what a person reads) rather than JSON.
///
/// A terminal gets the report and a pipe gets JSON, so scripts keep working.
/// `--json` always wins, and `--report` asks for the report on a pipe too:
/// the full JSON of a view is many times larger than its report, which
/// matters when the reader is a coding agent that pays for every character
/// (ADR-070).
fn wants_report(json: bool) -> bool {
    !json && (REPORT.load(std::sync::atomic::Ordering::Relaxed) || std::io::stdout().is_terminal())
}

/// Whether `--report` was given (see [`set_report`]): the person asked for the
/// text report even where a screen would otherwise open.
fn report_requested() -> bool {
    REPORT.load(std::sync::atomic::Ordering::Relaxed)
}

/// `--report` on a pipe: the reader is a program, so the report is plain
/// text. Without this a forced report would carry colour codes, since most
/// commands colour whenever they print for a person.
fn report_on_a_pipe() -> bool {
    REPORT.load(std::sync::atomic::Ordering::Relaxed) && !std::io::stdout().is_terminal()
}

/// Whether the `cohors web` hint (which goes to stderr) should be styled.
fn stderr_wants_color() -> bool {
    wants_color(std::io::stderr().is_terminal())
}

/// Wrap `s` in an ANSI SGR sequence when `color`, else return it unchanged.
fn sgr(color: bool, code: &str, s: &str) -> String {
    if color {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

/// Brand purple, bold — kept in lockstep with the TUI via `SPIDER_PURPLE_RGB`.
fn brand(color: bool, s: &str) -> String {
    let (r, g, b) = crate::ui::SPIDER_PURPLE_RGB;
    sgr(color, &format!("1;38;2;{r};{g};{b}"), s)
}
fn bold(color: bool, s: &str) -> String {
    sgr(color, "1", s)
}
fn dim(color: bool, s: &str) -> String {
    sgr(color, "2", s)
}

/// The guidance a front-end prints when it finds no repos anywhere: where it
/// looked, then the three shortest ways to get a fleet on screen. `cmd` is the
/// invoking command (`cohors` or `cohors web`) so the sample line matches.
/// `color` gates the ANSI; otherwise pure so it's unit-testable.
fn nothing_found_hint(cmd: &str, roots: &[String], color: bool) -> String {
    let mut out = masthead(
        "No git repositories found",
        &format!("looked under {}", roots.join(", ")),
        color,
    );
    let rows = [
        (format!("{cmd} --root ~/code"), "look in one folder"),
        (
            "cohors init".to_string(),
            "find your repos and tick the folders to watch",
        ),
        (
            "cohors demo".to_string(),
            "try the dashboard on sample data first",
        ),
    ];
    let w = rows
        .iter()
        .map(|(c, _)| c.chars().count())
        .max()
        .unwrap_or(0);
    out.push_str(&section(
        "point cohors at your code",
        "any of these puts a fleet on screen",
        color,
    ));
    for (cmd, why) in &rows {
        out.push_str(&guide_row(cmd, why, w, color));
    }
    out.push_str(&format!(
        "\n  {}\n",
        dim(
            color,
            "With no --root, cohors gathers every folder it detects into one super fleet."
        )
    ));
    out
}

/// The `cohors web` no-repos guidance.
fn web_setup_hint(roots: &[String], color: bool) -> String {
    nothing_found_hint("cohors web", roots, color)
}

/// The bare-`cohors` no-repos guidance.
fn tui_welcome(roots: &[String], color: bool) -> String {
    nothing_found_hint("cohors", roots, color)
}

/// Outcome of the first-run onboarding step.
enum Onboard {
    /// Repos exist somewhere — launch the dashboard on the super fleet.
    Proceed,
    /// Nothing was found anywhere — guidance was printed; don't launch the TUI.
    Quit,
}

/// The config path: the `--config` override, else the default location.
fn config_path(cli: &Cli) -> Result<Utf8PathBuf> {
    match &cli.config {
        Some(p) => Ok(Utf8PathBuf::from(p)),
        None => cohors_config::paths::config_file().context("resolving the config path"),
    }
}

/// How many "Do next" steps the launch screen shows before pointing at the
/// dashboard for the rest.
const LAUNCH_STEPS: usize = 4;

/// The launch screen: what cohors checked, what to do first and what it
/// found, shown in the plain terminal before the dashboard takes the screen.
///
/// It is drawn in the dashboard's own look, so the two read as one tool: each
/// part opens with a filled title bar (Do next is card 1 and Repositories
/// card 5, as on the dashboard) and sits on the dashboard's panel colour, with
/// a line of bare terminal between one part and the next.
///
/// - **Checked**: the six things cohors looks for in every repository, each
///   as a number in colour or, with nothing to report, a green tick. It is
///   why the tool is installed, said before anything else.
/// - **Do next**: the dashboard's own first steps, so the two never disagree.
/// - **Repositories**: one block per folder. Under the folder's name a line
///   runs down to each repository, as `tree` draws a folder: first those that
///   need something, one per line with the reason in words, then the clean
///   ones in columns, each with its tick.
/// - The one action, opening the dashboard, is a band at the bottom
///   ([`launch_action`]).
///
/// `first_run` is the bare `cohors` with no config: it adds how to look in
/// just one folder. `color` gates the ANSI, the box-drawing lines and the
/// panel colour; without it every part is plain text under a ruled heading.
/// Pure, so it is unit-tested.
fn launch_screen(
    overview: &cohors_core::Overview,
    roots: &[(String, String)],
    first_run: bool,
    tip: Option<&cohors_core::suggest::Suggestion>,
    update: Option<&str>,
    color: bool,
) -> String {
    let groups = found_groups(overview, roots);
    let width = look::get().width.max(40);
    let total = overview.repos.len();

    let folders: Vec<String> = groups.iter().map(|g| folder_from_home(&g.label)).collect();
    let mut out = masthead(
        &overview.headline,
        &clip(
            &format!("in {}", folders.join(", ")),
            width.saturating_sub(16),
        ),
        color,
    );

    // A title bar the full width: `left` on a tinted band, `right` at its end.
    // Without colour it is the same words on a ruled line.
    let bar = |left: &str, right: &str, bg: &str, fg: &str| -> String {
        title_bar(left, right, bg, fg, width, color)
    };
    let green = |text: &str| sgr(color, "38;2;120;190;130", text);
    let tick = green(if color { "\u{2713}" } else { "+" });

    // ── Checked ──────────────────────────────────────────────────────────
    out.push_str(&bar(
        "     \u{2713} Checked",
        "every repository, for work that could be lost  ",
        "52;72;60",
        "130;190;140",
    ));
    let f = &overview.figures;
    // (count, one, many, when there are none, the number's colour)
    let checks: [(u64, &str, &str, &str, &str); 6] = [
        (
            f.unpushed_commits as u64,
            "commit not pushed",
            "commits not pushed",
            "nothing unpushed",
            "1;38;2;214;96;84",
        ),
        (
            f.uncommitted_files as u64,
            "file not committed",
            "files not committed",
            "nothing uncommitted",
            "1;38;2;214;158;72",
        ),
        (
            f.worktrees_holding_work as u64,
            "worktree holding work",
            "worktrees holding work",
            "no work left in worktrees",
            "1;38;2;214;96;84",
        ),
        (
            f.behind_repos as u64,
            "repository behind",
            "repositories behind",
            "none behind their remote",
            "1;38;2;110;150;200",
        ),
        (
            f.stashes as u64,
            "stash",
            "stashes",
            "no stashes",
            "1;38;2;110;150;200",
        ),
        (
            f.stale_fetch_repos as u64,
            "not fetched lately",
            "not fetched lately",
            "all fetched recently",
            "1;38;2;150;150;160",
        ),
    ];
    let per_row = if width >= 96 { 3 } else { 2 };
    let cell = width.saturating_sub(6) / per_row;
    for row in checks.chunks(per_row) {
        let mut line = String::from("      ");
        for (n, one, many, none, code) in row {
            let (shown, used) = if *n == 0 {
                (
                    format!("{tick} {}", dim(color, none)),
                    2 + none.chars().count(),
                )
            } else {
                let word = if *n == 1 { one } else { many };
                let num = n.to_string();
                (
                    format!("{} {word}", sgr(color, code, &num)),
                    num.len() + 1 + word.chars().count(),
                )
            };
            line.push_str(&shown);
            line.push_str(&" ".repeat(cell.saturating_sub(used)));
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out.push('\n');

    // ── Do next ──────────────────────────────────────────────────────────
    let name_of = |id: &str| {
        overview
            .repos
            .iter()
            .find(|r| r.id == id)
            .map(|r| crate::ui::text::safe(&r.name))
            .unwrap_or_else(|| id.rsplit('/').next().unwrap_or(id).to_string())
    };
    let steps_note = if overview.actions.is_empty() {
        "nothing needs you right now  "
    } else {
        "most urgent first  "
    };
    out.push_str(&bar(
        "  1  \u{25b6} Do next",
        steps_note,
        "70;44;66",
        "224;154;212",
    ));
    for action in overview.actions.iter().take(LAUNCH_STEPS) {
        // Which repos it is about, so the step says where, not only what.
        let names: Vec<String> = action.repos.iter().take(3).map(|id| name_of(id)).collect();
        let more = action.repos.len().saturating_sub(3);
        let who = if more > 0 {
            format!("{} +{more}", names.join(", "))
        } else {
            names.join(", ")
        };
        let room = width.saturating_sub(4 + BLOCK_W + 2 + action.title.chars().count() + 3);
        out.push_str(&format!(
            "    {}  {}  {}\n",
            severity_mark(action.severity, color),
            bold(color, &action.title),
            dim(color, &clip(&who, room))
        ));
    }
    let more = overview.actions.len().saturating_sub(LAUNCH_STEPS);
    if more > 0 {
        out.push_str(&format!(
            "    {}  {}\n",
            " ".repeat(BLOCK_W),
            dim(color, &format!("and {more} more in the dashboard"))
        ));
    }
    out.push('\n');

    // ── Repositories ─────────────────────────────────────────────────────
    out.push_str(&bar(
        &format!("  5  \u{25a4} Repositories  {total}"),
        &format!("in {}  ", plural(groups.len(), "folder", "folders")),
        "44;78;74",
        "110;196;184",
    ));
    use cohors_core::Severity as S;
    let mark = |sev: S| match sev {
        S::Risk => sgr(
            color,
            "1;38;2;214;96;84",
            if color { "\u{25b2}" } else { "!" },
        ),
        S::Warn => sgr(
            color,
            "1;38;2;214;158;72",
            if color { "\u{25c6}" } else { "*" },
        ),
        S::Notice => sgr(
            color,
            "38;2;110;150;200",
            if color { "\u{25cf}" } else { "o" },
        ),
        _ => dim(color, if color { "\u{b7}" } else { "." }),
    };
    // The tree's pieces: a branch, the last branch, the trunk, and the rail
    // that carries the trunk across the columns of clean repositories.
    let (t_mid, t_end, t_bar, t_h, t_tee, t_turn) = if color {
        (
            "\u{251c}\u{2500} ",
            "\u{2570}\u{2500} ",
            "\u{2502}",
            "\u{2500}",
            "\u{252c}",
            "\u{256e}",
        )
    } else {
        ("|- ", "`- ", "|", "-", "+", "+")
    };
    // One name column for the whole section, so every folder's rows line up.
    let nw = overview
        .repos
        .iter()
        .filter(|r| !r.reasons.is_empty())
        .map(|r| r.name.chars().count())
        .max()
        .unwrap_or(0)
        .max(8);
    for (n, g) in groups.iter().enumerate() {
        if n > 0 {
            out.push('\n');
        }
        let busy: Vec<&&cohors_core::RepoLine> =
            g.repos.iter().filter(|r| !r.reasons.is_empty()).collect();
        let calm: Vec<&&cohors_core::RepoLine> =
            g.repos.iter().filter(|r| r.reasons.is_empty()).collect();
        let all = g.repos.len();
        let mut state = if calm.len() == all {
            format!("all {all} clean")
        } else {
            format!("{} of {all} clean", calm.len())
        };
        if g.nested > 0 {
            state.push_str(&format!(", {} inside another repository", g.nested));
        }
        out.push_str(&bar(
            &format!("     {}  {all}", folders[n]),
            &format!("{state}  "),
            "58;34;54",
            "243;230;239",
        ));
        let bw = busy
            .iter()
            .map(|r| r.branch.chars().count())
            .max()
            .unwrap_or(0);
        for (i, r) in busy.iter().enumerate() {
            let room = width.saturating_sub(6 + 3 + 2 + nw + 2 + bw + 2);
            let branch = if i + 1 == busy.len() && calm.is_empty() {
                t_end
            } else {
                t_mid
            };
            out.push_str(&format!(
                "      {}{} {}  {}  {}\n",
                dim(color, branch),
                mark(r.severity),
                bold(color, &format!("{:<nw$}", crate::ui::text::safe(&r.name))),
                dim(color, &format!("{:<bw$}", crate::ui::text::safe(&r.branch))),
                clip(&crate::ui::text::safe(&r.reasons.join(", ")), room)
            ));
        }
        if calm.is_empty() {
            continue;
        }
        // The clean ones, each with its tick, in three columns (two on a
        // narrow terminal), read down each column like any list. A very
        // large folder shows its first rows and counts the rest.
        let cols = if width >= 96 { 3 } else { 2 };
        let cell = width.saturating_sub(6) / cols;
        let full_rows = calm.len().div_ceil(cols);
        let rows = full_rows.min(LAUNCH_CLEAN_ROWS);
        let shown = calm.len().min(rows * cols);
        let used = shown.div_ceil(rows);
        let name_w = cell.saturating_sub(3 + 2 + 2);
        if !busy.is_empty() {
            out.push_str(&format!("      {}\n", dim(color, t_bar)));
        }
        if used > 1 {
            // The trunk runs across the top of the columns and drops a
            // branch at each: a tee over the middle ones, a turn over the last.
            let mut rail: String = t_mid.chars().take(1).collect();
            for col in 1..used {
                rail.push_str(&t_h.repeat(cell - 1));
                rail.push_str(if col + 1 == used { t_turn } else { t_tee });
            }
            out.push_str(&format!("      {}\n", dim(color, &rail)));
        }
        for row in 0..rows {
            let mut line = String::from("      ");
            for col in 0..cols {
                let at = col * rows + row;
                if at >= shown {
                    continue;
                }
                let name = clip(&crate::ui::text::safe(&calm[at].name), name_w);
                let last = row + 1 == rows || at + 1 >= shown;
                line.push_str(&dim(color, if last { t_end } else { t_mid }));
                line.push_str(&format!(
                    "{tick} {name}{}",
                    " ".repeat(cell.saturating_sub(3 + 2 + name.chars().count()))
                ));
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        if shown < calm.len() {
            out.push_str(&format!(
                "         {}\n",
                dim(
                    color,
                    &format!("and {} more clean in the dashboard", calm.len() - shown)
                )
            ));
        }
    }
    if first_run && roots.len() > 1 {
        out.push('\n');
        out.push_str(&guide_row(
            "cohors --root <dir>",
            "next time, to show just one of these folders",
            0,
            color,
        ));
    }

    if color {
        // Everything under the header sits on the dashboard's panel colour,
        // each line filled to the full width. The title bars keep their own
        // colour, and an empty line stays bare terminal: the gap that makes
        // each part, and each folder, a window of its own.
        let head_end = out.find("\n\n").map(|i| i + 2).unwrap_or(0);
        let (head, body) = out.split_at(head_end);
        let mut painted = String::from(head);
        for line in body.lines() {
            if line.starts_with(BAR_OPEN) {
                painted.push_str(line);
            } else if !line.trim().is_empty() {
                painted.push_str(&on_panel(line, PANEL, width));
            }
            painted.push('\n');
        }
        out = painted;
    }
    out.push('\n');

    // A newer cohors, when one is known, in the place of the tip: the screen
    // keeps its height, and the notice is the more useful of the two.
    // Otherwise one quiet line about a part of cohors not used yet (ADR-065).
    if let Some(update) = update {
        out.push_str(&format!(
            "  {}\n\n",
            bold(color, &clip(update, width.saturating_sub(2)))
        ));
    } else if let Some(tip) = tip {
        out.push_str(&tip_line(tip, width, color));
    }
    out.push_str(&launch_action(color, true));
    out
}

/// A folder's path as a person would say it: from home, with `~`. Real
/// locations are compared, so a home reached through a link still shortens.
fn folder_from_home(label: &str) -> String {
    let home = cohors_config::paths::home_dir()
        .ok()
        .and_then(|h| std::fs::canonicalize(h.as_str()).ok());
    let real = std::fs::canonicalize(label).unwrap_or_else(|_| label.into());
    match home.as_ref().and_then(|h| real.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => label.to_string(),
    }
}

/// How a title bar on the launch screen starts: bold, then its text colour.
const BAR_OPEN: &str = "\x1b[1;38;2;";

/// The dashboard's panel colour, as a background.
pub(crate) const PANEL: &str = "\x1b[48;2;40;40;42m";

/// The plum of a folder's title bar and of the row under a cursor.
pub(crate) const PLUM: &str = "\x1b[48;2;58;34;54m";

/// A title bar `width` wide: `left` bold on the `bg` band in `fg`, `right`
/// quieter at its end (both are RGB triples, `r;g;b`). Without colour it is
/// the same words on a ruled line.
pub(crate) fn title_bar(
    left: &str,
    right: &str,
    bg: &str,
    fg: &str,
    width: usize,
    color: bool,
) -> String {
    // When both do not fit, the right-hand words (the quieter ones) go.
    let right = if left.chars().count() + right.chars().count() > width {
        ""
    } else {
        right
    };
    if !color {
        let left = left.trim();
        let right = right.trim();
        let fill = width.saturating_sub(2 + 3 + left.chars().count() + 2 + right.chars().count());
        return format!("  -- {left} {} {right}\n", "-".repeat(fill.max(2)));
    }
    let pad = width.saturating_sub(left.chars().count() + right.chars().count());
    format!(
        "{BAR_OPEN}{fg};48;2;{bg}m{left}\x1b[22;38;2;170;170;176m{}{right}\x1b[0m\n",
        " ".repeat(pad)
    )
}

/// `line` on the background `bg` out to `width` columns, the background kept
/// through every colour reset inside it. No newline is added.
pub(crate) fn on_panel(line: &str, bg: &str, width: usize) -> String {
    format!(
        "{bg}{}{}\x1b[0m",
        line.replace("\x1b[0m", &format!("\x1b[0m{bg}")),
        " ".repeat(width.saturating_sub(shown_columns(line)))
    )
}

/// The most rows of clean repositories one folder shows on the launch screen
/// (three columns of them); the rest are counted.
const LAUNCH_CLEAN_ROWS: usize = 8;

/// Visible columns of `text`, ignoring ANSI colour sequences.
fn shown_columns(text: &str) -> usize {
    let (mut n, mut esc) = (0usize, false);
    for c in text.chars() {
        match (esc, c) {
            (false, '\x1b') => esc = true,
            (true, 'm') => esc = false,
            (true, _) => {}
            (false, _) => n += 1,
        }
    }
    n
}

/// The launch screen's one action: opening the dashboard, with `q` to leave,
/// as the look's action band ([`look::action_band`]). It is the last thing on
/// the screen and the brightest, so it is where the eye ends up;
/// [`prompt_launch`] redraws it `lit` and unlit in turn while it waits, so it
/// pulses. Without colour, or on a terminal too narrow for the buttons, it is
/// the plain key bar.
fn launch_action(color: bool, lit: bool) -> String {
    if color && let Some(band) = look::action_band("Open the dashboard", &LAUNCH_KEYS, lit) {
        return band;
    }
    key_bar(&[("enter", "open the dashboard"), ("q", "quit")], color)
}

/// The start screen's tip: `Tip: Open your fleet in the browser  cohors web`,
/// then a blank line. The command is left to `cohors next` when the line would
/// not fit, and how to hide the tip is added when it does.
fn tip_line(tip: &cohors_core::suggest::Suggestion, width: usize, color: bool) -> String {
    let title = crate::ui::text::safe(&tip.title);
    let command = if tip.copyable() {
        crate::ui::text::safe(&tip.command)
    } else {
        // Keys: they work in the dashboard, which this screen opens.
        match tip.action() {
            action if action.is_empty() => "(in the dashboard)".to_string(),
            action => format!("{} in the dashboard", crate::ui::text::safe(&action)),
        }
    };
    let lead = 2 + "Tip: ".len() + title.chars().count() + 3;
    let (shown, room) = if lead + command.chars().count() <= width {
        (
            brand(color, &command),
            width - lead - command.chars().count(),
        )
    } else {
        let note = "`cohors next` shows how";
        (dim(color, note), width.saturating_sub(lead + note.len()))
    };
    // A first-run tip retires after a day by itself: no need to say how to
    // hide it.
    let hide = tip
        .tip
        .as_deref()
        .filter(|_| !tip.is_first_run_tip())
        .map(|id| format!(" \u{b7} cohors next --dismiss {id} hides it"))
        .filter(|h| h.chars().count() <= room)
        .map(|h| dim(color, &h))
        .unwrap_or_default();
    format!(
        "  {} {}   {shown}{hide}\n\n",
        dim(color, "Tip:"),
        bold(color, &title)
    )
}

/// One folder on the start screen: its label and the repos found under it
/// (most urgent first, the overview's order).
struct FoundGroup<'a> {
    label: String,
    repos: Vec<&'a cohors_core::RepoLine>,
    /// How many of them sit inside another repo found here.
    nested: usize,
}

/// The overview's repos by the root that holds them: `roots` are `(label,
/// path)`, and a repo belongs to the deepest root its path is under. Repos
/// under none of them (remembered from elsewhere) form a group of their own.
fn found_groups<'a>(
    overview: &'a cohors_core::Overview,
    roots: &[(String, String)],
) -> Vec<FoundGroup<'a>> {
    let under = |path: &str, root: &str| {
        path == root || path.starts_with(&format!("{}/", root.trim_end_matches('/')))
    };
    let mut groups: Vec<FoundGroup> = roots
        .iter()
        .map(|(label, _)| FoundGroup {
            label: crate::ui::text::safe(label),
            repos: Vec::new(),
            nested: 0,
        })
        .collect();
    let mut elsewhere: Vec<&cohors_core::RepoLine> = Vec::new();
    for repo in &overview.repos {
        let path = repo.path.as_deref().unwrap_or(&repo.id);
        let home = roots
            .iter()
            .enumerate()
            .filter(|(_, (_, root))| under(path, root))
            .max_by_key(|(_, (_, root))| root.len())
            .map(|(i, _)| i);
        match home {
            Some(i) => groups[i].repos.push(repo),
            None => elsewhere.push(repo),
        }
    }
    if !elsewhere.is_empty() {
        groups.push(FoundGroup {
            label: "elsewhere".to_string(),
            repos: elsewhere,
            nested: 0,
        });
    }
    for group in &mut groups {
        let paths: Vec<&str> = group
            .repos
            .iter()
            .map(|r| r.path.as_deref().unwrap_or(&r.id))
            .collect();
        group.nested = paths
            .iter()
            .filter(|p| paths.iter().any(|q| q != *p && under(p, q)))
            .count();
    }
    groups.retain(|g| !g.repos.is_empty());
    groups
}

/// The repositories a command is about to act on, one per line with its
/// path; for a commit, each with the files that would go in.
fn print_targets(targets: &[&cohors_core::RepoSnapshot], action: Option<&CliAction>, color: bool) {
    let now = now_secs();
    let w = targets
        .iter()
        .map(|s| s.name.chars().count())
        .max()
        .unwrap_or(0);
    for s in targets {
        let path = s.path.as_ref().map(|p| p.as_str()).unwrap_or_default();
        print!("{}", guide_row(&s.name, path, w, color));
        // A commit's preview names the files, so nothing goes in unseen.
        if let (Some(CliAction::Commit(_, opts)), Some(path)) = (action, &s.path) {
            print!("{}", commit_preview(path, *opts, color));
        }
        // A push or commit also acts in the repo's linked worktrees, and a
        // removal is only about them: say how, so nothing is deleted unseen.
        if let Some(action) = action {
            for line in worktree_lines(action, s, now) {
                println!("        {}", dim(color, &crate::ui::text::safe(&line)));
            }
        }
    }
}

/// Whether to ask before acting: a real run (not `--dry-run`), for a person
/// (not `--json`), not told `--yes`, with a terminal at both ends. A script
/// or an agent piping cohors is never asked; it chose its repos already.
fn should_ask(dry_run: bool, json: bool, yes: bool) -> bool {
    !dry_run && !json && !yes && std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// Ask `question [y/N]` and wait for the answer: only `y` or `yes` goes
/// ahead; Enter alone, anything else, or a closed input is no.
pub(crate) fn confirm(question: &str, color: bool) -> bool {
    use std::io::Write;
    print!("  {} {} ", bold(color, question), dim(color, "[y/N]"));
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).is_ok() && is_yes(&answer)
}

fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// `pull` → `Pull`.
fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The launch screen's two buttons, in the order they are drawn.
const LAUNCH_KEYS: [(&str, &str); 2] = [("enter", "open"), ("q", "quit")];

/// Wait for the launch prompt's answer: Enter / `y` or a click on the open
/// button launches; `q` / `Esc` / `Ctrl-C` or a click on quit leaves; anything
/// else is ignored. Raw mode, so one keypress is enough.
///
/// In colour the action band pulses while it waits (its rows, just above the
/// cursor, are redrawn lit and unlit in turn) and takes the mouse, so its
/// buttons can be clicked. A plain terminal gets a line that holds still and
/// keys only.
fn prompt_launch() -> Result<bool> {
    use ratatui::crossterm::event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyModifiers, MouseButton,
        MouseEventKind,
    };
    use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode};
    use std::io::Write;

    let band = wants_color(std::io::stdout().is_terminal())
        && look::action_band("Open the dashboard", &LAUNCH_KEYS, true).is_some();
    enable_raw_mode().context("entering raw mode for the launch prompt")?;
    // The band's three rows end on the line above the cursor.
    let below = ratatui::crossterm::cursor::position()
        .map(|(_, row)| row)
        .ok();
    if band {
        let _ = ratatui::crossterm::execute!(std::io::stdout(), EnableMouseCapture);
    }
    let mut lit = true;
    let launch = loop {
        if band {
            match event::poll(std::time::Duration::from_millis(650)) {
                Ok(true) => {}
                Ok(false) => {
                    lit = !lit;
                    // Back up over the band's rows and draw each again.
                    let drawn = launch_action(true, lit);
                    print!("\x1b[{}A", drawn.lines().count());
                    for line in drawn.lines() {
                        print!("\r\x1b[2K{line}\r\n");
                    }
                    let _ = std::io::stdout().flush();
                    continue;
                }
                Err(_) => break false,
            }
        }
        match event::read() {
            Ok(Event::Key(k)) => match k.code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => break true,
                KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Esc => break false,
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => break false,
                _ => continue,
            },
            Ok(Event::Mouse(m)) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                let on_band = below.is_some_and(|row| m.row < row && m.row + 3 >= row);
                if !on_band {
                    continue;
                }
                match look::band_button_at("Open the dashboard", &LAUNCH_KEYS, m.column as usize) {
                    Some(0) => break true,
                    Some(_) => break false,
                    None => continue,
                }
            }
            Ok(_) => continue,
            Err(_) => break false,
        }
    };
    if band {
        let _ = ratatui::crossterm::execute!(std::io::stdout(), DisableMouseCapture);
    }
    let _ = disable_raw_mode();
    println!(); // land the cursor on a fresh line before the TUI / shell prompt
    Ok(launch)
}

/// The launch sequence, in the plain terminal *before* the dashboard takes the
/// screen: scan, show what was found and what to do next, then wait for Enter
/// (open the dashboard) or `q` (quit).
///
/// Scanning first is what makes the screen worth reading: it reports real
/// counts instead of only naming a folder. The scan is also written to the
/// cache, so the dashboard opens already populated rather than scanning again
/// from nothing.
///
/// An empty scan skips the screen: the dashboard's own empty state explains
/// what to do (and offers to adopt the folders it detected).
fn launch(scanner: &crate::scan::Scanner, roots: &[String], first_run: bool) -> Result<Onboard> {
    let chose = launch_screens(scanner, roots, first_run)?;
    // The very first run asks, once, which AI agents should have cohors. It
    // asks last: after the start screen and the leftovers screen have shown
    // what cohors found, which is what the person came to see, and only when
    // they are going on (a quit is a person who is done). Nothing in the list
    // is ticked for them.
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if asks_for_agents(first_run, &chose, interactive) {
        // Unasked, so it never reports a failure to start: it is always `Ok`.
        let _ = connect::offer(
            connect::When::Once,
            wants_color(std::io::stdout().is_terminal()),
        );
    }
    Ok(chose)
}

/// Whether the first-run offer to connect the AI agents comes now: only on a
/// first run, only for a person at a terminal, and only once the screens have
/// been seen and they are going on to the dashboard.
fn asks_for_agents(first_run: bool, chose: &Onboard, interactive: bool) -> bool {
    first_run && interactive && matches!(chose, Onboard::Proceed)
}

/// The start screen and, after it, the leftovers screen: what [`launch`] shows
/// before it asks anything.
fn launch_screens(
    scanner: &crate::scan::Scanner,
    roots: &[String],
    first_run: bool,
) -> Result<Onboard> {
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let color = wants_color(std::io::stdout().is_terminal());

    // Discovery walks the disk, which on a large fleet is a beat or two of
    // silence. Say what is happening, then wipe the line.
    let announce = interactive && std::io::stderr().is_terminal();
    if announce {
        eprint!("  {} {}…", dim(color, "scanning"), roots.join(", "));
        let _ = std::io::stderr().flush();
    }
    // Look for a newer cohors while the scan runs; never waited for.
    let update = interactive.then(|| crate::update::check_in_background(scanner.updates_mode()));
    let scan_started = std::time::Instant::now();
    let repos = scanner.scan();
    // Kept for the leftovers screen's footer ("looked in ..., T ms"), which
    // may open after the launch screen has waited for a key.
    let scan_took = scan_started.elapsed();
    if announce {
        eprint!("\r\x1b[2K"); // carriage return, then erase the line
        let _ = std::io::stderr().flush();
    }
    crate::cache::save(&repos);
    if repos.is_empty() {
        return Ok(Onboard::Proceed);
    }

    let home = cohors_fleet::launchpad::launchpad_home();
    let user_home = cohors_config::paths::home_dir().ok();
    let overview = cohors_fleet::overview_with_sessions(
        &repos,
        home.as_deref(),
        user_home.as_deref().map(|h| h.as_std_path()),
        now_secs(),
    );
    // Each root as shown (`~/…`) and as the path its repos sit under.
    let pairs: Vec<(String, String)> = scanner
        .root_dirs()
        .iter()
        .map(|dir| (crate::ui::abbrev_home(dir.as_str()), dir.to_string()))
        .collect();
    // A setup tip for a person at the terminal, not for a report (ADR-065).
    let tip_env = interactive
        .then(cohors_fleet::tips::TipEnv::from_env)
        .flatten();
    let tip = tip_env
        .as_ref()
        .and_then(|env| cohors_fleet::tips::current_with_first_run(env, now_secs(), 1).pop());
    let update = update
        .and_then(crate::update::Pending::state)
        .map(|state| state.notice());
    // At a colour terminal the screen is drawn inside a frame, so it is drawn
    // that much narrower.
    let full = interactive && color;
    let screen = {
        let _narrow =
            full.then(|| look::narrow_to(look::get().width.saturating_sub(2 * FRAME_INSET)));
        launch_screen(
            &overview,
            &pairs,
            first_run,
            tip.as_ref(),
            update.as_deref(),
            color,
        )
    };
    // The tip counts as shown only when it was: the notice takes its place.
    if let (Some(env), Some(tip), None) = (&tip_env, &tip, &update) {
        cohors_fleet::tips::note_shown(env, std::slice::from_ref(tip), now_secs());
    }

    // At a colour terminal the launch screen takes the whole screen, as the
    // dashboard does, so the two are one experience; what it said is left in
    // the terminal as a few lines when it closes.
    if full {
        let open = launch_full(&screen)?;
        let folders: Vec<String> = pairs.iter().map(|(_, dir)| folder_from_home(dir)).collect();
        let folders: Vec<&str> = folders.iter().map(String::as_str).collect();
        print!("{}", launch_receipt(&overview, &folders, color));
        let _ = std::io::stdout().flush();
        if !open {
            return Ok(Onboard::Quit);
        }
        // The launch screen said what is there. When agents left work that
        // nobody is writing in right now, that screen comes before the
        // dashboard, as it does for a configured launch (`d` goes on).
        return Ok(if leftovers::open_after_scan(scanner, &repos, scan_took)? {
            Onboard::Proceed
        } else {
            Onboard::Quit
        });
    }
    print!("{screen}");
    let _ = std::io::stdout().flush();
    // A real terminal is needed both to read the key and to run the dashboard
    // at all; without one the screen was printed as a report and we stop.
    if interactive && prompt_launch()? {
        Ok(Onboard::Proceed)
    } else {
        Ok(Onboard::Quit)
    }
}

/// What the launch screen leaves behind in the terminal once it has closed:
/// where cohors looked, the headline, and the first thing to do. Enough to
/// read back later what the command found, without the whole screen.
fn launch_receipt(overview: &cohors_core::Overview, folders: &[&str], color: bool) -> String {
    let width = look::get().width.max(40);
    let mut out = format!(
        "  {} {}  {}\n",
        brand(color, "cohors"),
        dim(color, &format!("v{}", crate::ui::version_str())),
        dim(
            color,
            &clip(
                &format!("in {}", folders.join(", ")),
                width.saturating_sub(20)
            )
        )
    );
    out.push_str(&format!(
        "  {}\n",
        clip(&overview.headline, width.saturating_sub(2))
    ));
    if let Some(action) = overview.actions.first() {
        let who = action
            .repos
            .first()
            .and_then(|id| overview.repos.iter().find(|r| &r.id == id))
            .map(|r| format!(" ({})", crate::ui::text::safe(&r.name)))
            .unwrap_or_default();
        out.push_str(&format!(
            "  {} {}{}\n",
            dim(color, "next"),
            bold(color, &action.title),
            dim(color, &who)
        ));
    }
    out
}

/// A screen of cohors's own that takes the whole terminal (the launch screen,
/// the folder list of `cohors init`): it enters the alternate screen, raw mode
/// and mouse reporting, and puts all three back when dropped, so no way out,
/// a panic included, leaves the shell on a blank alternate screen.
pub(crate) struct FullScreen;

impl FullScreen {
    pub(crate) fn enter() -> Result<Self> {
        use ratatui::crossterm::{cursor, event, execute, terminal};
        terminal::enable_raw_mode().context("entering raw mode")?;
        let guard = FullScreen;
        execute!(
            std::io::stdout(),
            terminal::EnterAlternateScreen,
            cursor::Hide,
            event::EnableMouseCapture
        )?;
        Ok(guard)
    }
}

impl Drop for FullScreen {
    fn drop(&mut self) {
        use ratatui::crossterm::{cursor, event, execute, terminal};
        let _ = execute!(
            std::io::stdout(),
            event::DisableMouseCapture,
            cursor::Show,
            terminal::LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

/// Where a full screen was drawn: its left column, its top row, and the
/// band's first row. A click is read against these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    pub left: u16,
    pub top: u16,
    pub band: u16,
}

impl Place {
    /// The screen is at most the look's width wide; on a wider or taller
    /// terminal it sits in the middle as one block: `body` rows, `gap` empty rows, then
    /// `band` rows. When it is taller than the terminal it starts at the top
    /// and the band is pinned to the bottom rows.
    pub(crate) fn centred(body: usize, gap: u16, band: u16, cols: u16, rows: u16) -> Place {
        let width = look::get().width as u16;
        let left = cols.saturating_sub(width) / 2;
        let block = body as u16 + gap + band;
        if block <= rows {
            let top = (rows - block) / 2;
            Place {
                left,
                top,
                band: top + block - band,
            }
        } else {
            Place {
                left,
                top: 0,
                band: rows.saturating_sub(band),
            }
        }
    }

    /// The column inside the screen a terminal column is on, if it is on it.
    pub(crate) fn column(self, col: u16) -> Option<usize> {
        col.checked_sub(self.left).map(usize::from)
    }

    /// Whether terminal row `row` is one of the band's `rows` rows.
    pub(crate) fn on_band(self, row: u16, rows: u16) -> bool {
        row >= self.band && row < self.band + rows
    }
}

/// Draw `body` and `band` on the whole screen, centred ([`Place::centred`]).
/// Body lines that do not fit are left out with a line saying how many.
pub(crate) fn draw_full(body: &[String], gap: u16, band: &str) -> Result<Place> {
    use ratatui::crossterm::terminal::{Clear, ClearType, size};
    use ratatui::crossterm::{cursor, queue};
    let mut out = std::io::stdout();
    let (cols, rows) = size().unwrap_or((80, 24));
    let band_rows = band.lines().count() as u16;
    let at = Place::centred(body.len(), gap, band_rows, cols, rows);
    queue!(out, Clear(ClearType::All))?;
    // `gap` rows are kept between the body and the band.
    let room = usize::from(at.band.saturating_sub(at.top + gap));
    let fits = body.len() <= room;
    let shown = if fits {
        body.len()
    } else {
        room.saturating_sub(1)
    };
    for (i, line) in body.iter().take(shown).enumerate() {
        queue!(out, cursor::MoveTo(at.left, at.top + i as u16))?;
        write!(out, "{line}")?;
    }
    if !fits && room > 0 {
        queue!(out, cursor::MoveTo(at.left, at.top + shown as u16))?;
        let note = format!(
            "  {}",
            dim(
                true,
                &format!("\u{2026} {} more lines not shown", body.len() - shown)
            )
        );
        // Inside a frame the note is a row of the frame, sides and all.
        if body.first().is_some_and(|line| line.starts_with(EDGE)) {
            write!(out, "{}", frame_side(&note, look::get().width))?;
        } else {
            write!(out, "{note}")?;
        }
    }
    draw_band(band, at)?;
    Ok(at)
}

/// Draw only the band again (to pulse it), where [`draw_full`] put it.
pub(crate) fn draw_band(band: &str, at: Place) -> Result<()> {
    use ratatui::crossterm::{cursor, queue};
    let mut out = std::io::stdout();
    for (i, line) in band.lines().enumerate() {
        queue!(out, cursor::MoveTo(at.left, at.band + i as u16))?;
        write!(out, "{line}")?;
    }
    out.flush()?;
    Ok(())
}

/// Columns between a frame's edge and what is drawn inside it.
pub(crate) const FRAME_INSET: usize = 2;

/// The surface inside a frame, a step lighter than the terminal, so a full
/// screen reads as one window raised off it.
const SURFACE: &str = "\x1b[48;2;34;31;40m";

/// A frame's edge colour (cohors's pink, quieter than the band).
const EDGE: &str = "\x1b[38;2;150;96;140m";

/// The top of a frame `width` wide with `title` set into its edge
/// (`╭─ title ───╮`), then an empty row of the surface under it.
pub(crate) fn frame_open(title: &str, width: usize) -> Vec<String> {
    let fill = width.saturating_sub(title.chars().count() + 6);
    vec![
        format!(
            "{EDGE}\u{256d}\u{2500} \x1b[1;38;2;224;154;212m{title}\x1b[0m{EDGE} {}\u{2500}\u{256e}\x1b[0m",
            "\u{2500}".repeat(fill)
        ),
        frame_side("", width),
    ]
}

/// `line` between a frame's two sides, `width` wide in all, on the surface.
pub(crate) fn frame_side(line: &str, width: usize) -> String {
    format!(
        "{EDGE}\u{2502}\x1b[0m{}{EDGE}\u{2502}\x1b[0m",
        on_panel(&format!(" {line}"), SURFACE, width.saturating_sub(2))
    )
}

/// Every line of `text` between a frame's sides.
pub(crate) fn frame_lines(text: &str, width: usize) -> Vec<String> {
    text.trim_end_matches('\n')
        .lines()
        .map(|line| frame_side(line, width))
        .collect()
}

/// An action band inside a frame, then an empty row and the frame's bottom
/// edge, as one string; the band's own rows are all but the last two.
pub(crate) fn frame_band(band: &str, width: usize) -> String {
    let mut rows = frame_lines(band, width);
    rows.push(frame_side("", width));
    rows.push(format!(
        "{EDGE}\u{2570}{}\u{256f}\x1b[0m",
        "\u{2500}".repeat(width.saturating_sub(2))
    ));
    rows.join("\n") + "\n"
}

/// Show the launch screen on the whole screen and wait: `true` to open the
/// dashboard (Enter, `y`, or a click on the open button), `false` to leave
/// (`q`, Esc, Ctrl-C, or a click on quit).
///
/// `screen` was drawn [`FRAME_INSET`] columns narrower on each side than the
/// look, and is shown inside a frame on a raised surface in the middle of the
/// terminal, its action band at the frame's foot, pulsing while it waits.
/// Because cohors placed every row itself, a click's row and column say
/// exactly what was clicked.
fn launch_full(screen: &str) -> Result<bool> {
    use ratatui::crossterm::event::{
        self, Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind,
    };

    let width = look::get().width;
    let inner = width.saturating_sub(2 * FRAME_INSET);
    // The band, in a frame, at the inside width.
    let band = |lit: bool| {
        let _narrow = look::narrow_to(inner);
        frame_band(&launch_action(true, lit), width)
    };
    let plain_band = {
        let _narrow = look::narrow_to(inner);
        launch_action(true, true)
    };
    let mut body = frame_open("cohors", width);
    body.extend(frame_lines(
        screen.strip_suffix(plain_band.as_str()).unwrap_or(screen),
        width,
    ));
    body.push(frame_side("", width));
    // The band's own rows: not the frame's empty row and edge under it.
    let band_rows = band(true).lines().count().saturating_sub(2) as u16;

    let _guard = FullScreen::enter()?;
    let mut lit = true;
    let mut at = draw_full(&body, 0, &band(lit))?;
    let open = loop {
        match event::poll(std::time::Duration::from_millis(650)) {
            Ok(true) => {}
            Ok(false) => {
                lit = !lit;
                draw_band(&band(lit), at)?;
                continue;
            }
            Err(_) => break false,
        }
        match event::read() {
            Ok(Event::Key(k)) => match k.code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => break true,
                KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Esc => break false,
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => break false,
                _ => {}
            },
            Ok(Event::Mouse(m)) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                let Some(col) = at
                    .column(m.column)
                    .filter(|_| at.on_band(m.row, band_rows))
                    .and_then(|col| col.checked_sub(FRAME_INSET))
                else {
                    continue;
                };
                let _narrow = look::narrow_to(inner);
                match look::band_button_at("Open the dashboard", &LAUNCH_KEYS, col) {
                    Some(0) => break true,
                    Some(_) => break false,
                    None => {}
                }
            }
            Ok(Event::Resize(..)) => at = draw_full(&body, 0, &band(lit))?,
            Ok(_) => {}
            Err(_) => break false,
        }
    };
    Ok(open)
}

/// First run of a bare `cohors` (no `--root`, no config). cohors looks for
/// where the user keeps repos and scans exactly the folders `cohors init`
/// would propose ([`first_run_roots`]), not the folder the command was typed
/// in. When nothing is found it prints guidance instead of launching an empty
/// dashboard. Returns what the person chose and the scanner to run on, which
/// is scoped to those folders.
///
/// `watch` skips the launch screen. `--watch` is a live-monitoring mode people
/// re-run in a loop, so a "press Enter" gate there is a keypress on every
/// iteration. The empty-fleet guard still applies: watching nothing is worse
/// than being told why.
fn onboard(
    scanner: &Arc<crate::scan::Scanner>,
    cli: &Cli,
) -> Result<(Onboard, Arc<crate::scan::Scanner>)> {
    let watch = cli.watch;
    let home = cohors_config::paths::home_dir().ok();
    let detected = cohors_fleet::detect_roots(home.as_deref());

    if detected.is_empty() {
        // Nothing in the usual places. At a terminal, look through the home
        // folder and let the person tick what to watch: that is asked, never
        // assumed, and it saves a config so the next run opens the fleet.
        let at_terminal = std::io::stdout().is_terminal() && std::io::stdin().is_terminal();
        if at_terminal && !found_folders(home.as_deref()).is_empty() {
            init(cli, false, false)?;
            return Ok((Onboard::Quit, Arc::clone(scanner)));
        }
        let color = wants_color(std::io::stdout().is_terminal());
        print!("{}", tui_welcome(&scanner.roots(), color));
        let _ = std::io::stdout().flush();
        return Ok((Onboard::Quit, Arc::clone(scanner)));
    }
    // The same folders `cohors init` proposes, so the first run and the second
    // (after init) look at one fleet.
    let roots = first_run_roots(home.as_deref());
    let scanner = if roots.is_empty() {
        Arc::clone(scanner)
    } else {
        let config = cli.config.as_deref().map(Utf8Path::new);
        Arc::new(crate::scan::Scanner::new_allowing_missing_config(
            config, &roots,
        )?)
    };
    if watch {
        return Ok((Onboard::Proceed, scanner));
    }
    let shown: Vec<String> = scanner
        .roots()
        .iter()
        .map(|r| crate::ui::abbrev_home(r))
        .collect();
    let chose = launch(&scanner, &shown, true)?;
    Ok((chose, scanner))
}

/// `cohors --root <dir>`: the launch screen for the folder(s) named. As with
/// [`onboard`], `--watch` skips it and goes straight to the live dashboard.
fn scoped_onboard(scanner: &Arc<crate::scan::Scanner>, watch: bool) -> Result<Onboard> {
    if watch {
        return Ok(Onboard::Proceed);
    }
    let roots: Vec<String> = scanner
        .roots()
        .iter()
        .map(|r| crate::ui::abbrev_home(r))
        .collect();
    launch(scanner, &roots, false)
}

/// Make sure Trunk (the WASM bundler) is available, installing it via Cargo when
/// missing (unless `install` is false). Falls back to pointing at a binary
/// install when Cargo isn't present (a prebuilt-binary, non-Rust setup).
fn ensure_trunk(install: bool) -> Result<()> {
    if trunk_available() {
        return Ok(());
    }
    if !install {
        bail!(
            "the web app needs Trunk (the WASM bundler). Install it with:\n\
             \n    cargo install trunk      # or: brew install trunk\n\n\
             …or just run `cohors web` (it installs Trunk for you unless you pass --no-install)."
        );
    }
    if cargo_available() {
        eprintln!(
            "Trunk (the WASM bundler the web app needs) isn't installed — installing it with \
             `cargo install trunk` (one-time, a few minutes)…"
        );
        let status = std::process::Command::new("cargo")
            .args(["install", "trunk"])
            .status()
            .context("running `cargo install trunk`")?;
        if !status.success() {
            bail!(
                "`cargo install trunk` failed — install it manually (`brew install trunk`), then retry"
            );
        }
        Ok(())
    } else {
        bail!(
            "the web app needs Trunk, and Cargo isn't available to install it automatically.\n\
             Install Trunk with `brew install trunk` (or see https://trunkrs.dev), then re-run `cohors web`."
        )
    }
}

/// The first free loopback port at or after `preferred` (scanning a small range),
/// so a busy port doesn't sink `cohors web`. Falls back to `preferred` if none
/// in range bind (then the server reports the real error).
fn pick_port(preferred: u16) -> u16 {
    (preferred..preferred.saturating_add(20))
        .find(|&p| std::net::TcpListener::bind(("127.0.0.1", p)).is_ok())
        .unwrap_or(preferred)
}

/// Poll until `path` exists, or the timeout elapses (waiting for Trunk's first build).
fn wait_for_file(path: &Utf8Path, timeout: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    false
}

/// Walk up from the current directory to find the `cohors-web` crate.
fn find_web_crate() -> Option<Utf8PathBuf> {
    let cwd = Utf8PathBuf::from_path_buf(std::env::current_dir().ok()?).ok()?;
    cwd.ancestors()
        .map(|d| d.join("crates/cohors-web"))
        .find(|d| d.join("Cargo.toml").exists())
}

/// Is the `trunk` CLI on PATH?
fn trunk_available() -> bool {
    std::process::Command::new("trunk")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Is `cargo` on PATH? (Used to decide whether we can auto-install Trunk, or must
/// point the user at a binary install instead — e.g. a non-Rust, prebuilt-binary
/// distribution.)
fn cargo_available() -> bool {
    std::process::Command::new("cargo")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Poll loopback `port` until it accepts a TCP connection (the server is up), or
/// the timeout elapses. Used to open the browser only once the page will load.
fn wait_for_port(port: u16, timeout: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    false
}

/// Open a URL in the user's default browser (best-effort, non-blocking).
fn open_url(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", ""]);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(url).spawn().map(|_| ())
}

/// Bare `cohors` — launch the interactive dashboard.
pub fn run_tui(cli: &Cli) -> Result<()> {
    let scanner = Arc::new(crate::scan::from_cli(cli)?);
    let configured = config_path(cli).map(|p| p.exists()).unwrap_or(false);

    // A first run (no `--root`, no config) typed inside a repository that has
    // linked worktrees opens that repository: its checkouts are what there is
    // to see, more than a scan of the home folder would show (ADR-077). It
    // says how to see every repository. Once a config exists, plain `cohors`
    // is the fleet, wherever it is typed.
    if cli.root.is_empty()
        && !configured
        && let Some(main) = repository_here()
    {
        let config = cli.config.as_deref().map(Utf8Path::new);
        let here = Arc::new(crate::scan::Scanner::new_allowing_missing_config(
            config,
            &[main.to_string()],
        )?);
        if !cli.watch {
            let color = wants_color(std::io::stdout().is_terminal());
            print!(
                "{}",
                opened_here_note(main.file_name().unwrap_or("it"), color)
            );
        }
        return match scoped_onboard(&here, cli.watch)? {
            // The cache holds whichever fleet was scanned last, not this one.
            Onboard::Proceed => crate::tui::run(here, cli, false, cli.watch),
            Onboard::Quit => Ok(()),
        };
    }

    // The launch screen lives in the plain terminal, not the alt-screen. `--root`
    // gets the scoped-view greeting; a bare first run (no `--root`, no config)
    // gets the super-fleet one; a user who's already configured a config file gets
    // no greeting, only the leftovers screen when there is something on it.
    // `--watch` opts out of both entirely — see [`onboard`].
    let scanner = if !cli.root.is_empty() {
        match scoped_onboard(&scanner, cli.watch)? {
            Onboard::Proceed => scanner,
            Onboard::Quit => return Ok(()),
        }
    } else if configured {
        // The daily path. Before the dashboard, a look at what agents left
        // behind: when something was left that nobody is writing in right now,
        // that is what opens first (`d` goes on to the dashboard). Nothing
        // left, and the dashboard opens as it always has.
        if !leftovers::open_at_launch(cli, &scanner)? {
            return Ok(());
        }
        scanner
    } else {
        match onboard(&scanner, cli)? {
            (Onboard::Proceed, scanner) => scanner,
            (Onboard::Quit, _) => return Ok(()),
        }
    };

    crate::tui::run(scanner, cli, !cli.no_cache, cli.watch)
}

/// The repository the command was typed in, when it has linked worktrees.
fn repository_here() -> Option<Utf8PathBuf> {
    let folder = std::env::current_dir().ok()?;
    let folder = Utf8PathBuf::from_path_buf(folder).ok()?;
    cohors_fleet::repository_with_worktrees_at(&folder)
}

/// Said above the start screen when a first run opened the repository it was
/// typed in: why this one, and how to see the rest.
fn opened_here_note(name: &str, color: bool) -> String {
    format!(
        "\n  {}\n  {}\n",
        bold(
            color,
            &format!(
                "Showing {}, the repository you are in, and its worktrees.",
                crate::ui::text::safe(name)
            )
        ),
        dim(
            color,
            "For every repository: cohors --root <folder>, or cohors init."
        ),
    )
}

/// `cohors demo` — launch the dashboard on a built-in sample fleet. No config,
/// no scanning, no disk access; a zero-setup way to try the tool.
pub fn run_demo() -> Result<()> {
    crate::tui::run_demo()
}

/// What `cohors mcp --allow-open` prints on stderr. The flag was meant for an
/// `open` tool that was never built, so it never did anything; it is still
/// accepted so a server registered with it keeps starting.
pub const ALLOW_OPEN_DEPRECATED: &str = "cohors: --allow-open is deprecated and does nothing (there is no `open` tool: an agent gets a repo's folder from `repo_path`). Remove it from the server's registration; a later release will refuse it.";

/// What `cohors mcp` prints when a human runs it at a terminal: what the server
/// is, why nothing appeared to happen, and the copy-pasteable line that registers
/// it. The absolute path matters — agents spawn with a stripped `PATH`, so a bare
/// `cohors mcp` often fails to resolve and the agent silently ends up with no
/// tools at all.
fn mcp_guide(exe: &str, caps: cohors_mcp::Caps, roots: &[String], color: bool) -> String {
    let (writes, run, launchpad) = (caps.allow_writes, caps.allow_run, caps.allow_launchpad);
    let mut out = masthead(
        "mcp: your fleet, for a coding agent",
        "it speaks JSON-RPC over stdio, so a client spawns it, not you",
        color,
    );

    out.push_str(&section(
        "nothing is broken",
        "run by hand it just waits on a client that is never going to speak",
        color,
    ));
    out.push('\n');

    out.push_str(&section(
        "wire it up",
        "use the absolute path: agents spawn with a stripped PATH, so a bare `cohors` may not resolve",
        color,
    ));
    // Claude Code has a registration CLI; every other stdio client (Claude
    // Desktop, Cursor, Zed, Windsurf, …) takes the same command and args as a
    // JSON block instead, so offer both rather than assuming one client.
    // The registration carries the flags this was run with, so pasting it
    // gives the client the server that was just described.
    let mut args: Vec<String> = vec!["mcp".to_string()];
    for (on, flag) in [
        (caps.allow_writes, "--allow-writes"),
        (caps.allow_run, "--allow-run"),
        (caps.allow_launchpad, "--allow-launchpad"),
    ] {
        if on {
            args.push(flag.to_string());
        }
    }
    for root in roots {
        args.push("--root".to_string());
        args.push(root.clone());
    }
    let shell_args = args
        .iter()
        .map(|a| {
            if a.chars()
                .any(|c| c.is_whitespace() || "'\"$`\\".contains(c))
            {
                format!("'{}'", a.replace('\'', "'\\''"))
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let json_args = args
        .iter()
        .map(|a| serde_json::to_string(a).unwrap_or_default())
        .collect::<Vec<_>>()
        .join(", ");
    let ways = [
        (
            format!("claude mcp add cohors -- {exe} {shell_args}"),
            "Claude Code, in your shell",
        ),
        (
            format!("\"cohors\": {{ \"command\": \"{exe}\", \"args\": [{json_args}] }}"),
            "any other client, in mcpServers",
        ),
    ];
    let w = ways
        .iter()
        .map(|(c, _)| c.chars().count())
        .max()
        .unwrap_or(0);
    for (cmd, why) in &ways {
        out.push_str(&guide_row(cmd, why, w, color));
    }
    out.push('\n');

    let state = |on: bool| if on { "on now" } else { "off, opt-in" };
    let rows: Vec<(String, String)> = vec![
        (
            "reads".to_string(),
            "overview, next, list_repos, get_repo, fleet_summary, standup, search, changes, repo_path, discover, list_prs, ci_status"
                .to_string(),
        ),
        (
            "prompts".to_string(),
            "setup-repo, declare-flows, add-agent, track-tasks, plan-day".to_string(),
        ),
        (
            "launchpad reads".to_string(),
            "launchpad, read_contract, read_board".to_string(),
        ),
        (
            "--allow-launchpad".to_string(),
            format!(
                "write_repo_contribution, write_board, record_activity ({})",
                state(launchpad)
            ),
        ),
        (
            "--allow-writes".to_string(),
            format!("fetch, pull, push, commit, stash ({})", state(writes)),
        ),
        (
            "--allow-run".to_string(),
            format!("run shell commands across repos ({})", state(run)),
        ),
    ];
    let w = rows
        .iter()
        .map(|(c, _)| c.chars().count())
        .max()
        .unwrap_or(0);
    out.push_str(&section(
        "what an agent gets",
        "reads and prompts are always on, anything that writes is opt-in",
        color,
    ));
    for (what, why) in &rows {
        out.push_str(&guide_row(what, why, w, color));
    }
    out.push('\n');
    out
}

/// `cohors mcp` — speak the Model Context Protocol over stdio. Read-only unless
/// the matching `--allow-*` flags are passed.
pub fn run_mcp(cli: &Cli, caps: cohors_mcp::Caps) -> Result<()> {
    // An MCP client always pipes stdin. A terminal on stdin therefore means a
    // human ran this by hand, and would otherwise stare at a blank line forever
    // waiting for a client that is never going to speak. Explain and leave.
    if std::io::stdin().is_terminal() {
        let color = wants_color(std::io::stdout().is_terminal());
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.to_str().map(str::to_string))
            .unwrap_or_else(|| "cohors".to_string());
        print!("{}", mcp_guide(&exe, caps, &cli.root, color));
        return Ok(());
    }

    // The client that started this server owns the terminal (an agent's own
    // screen, usually): git must never write a question into it.
    cohors_actions::never_prompt();
    let scanner = crate::scan::from_cli(cli)?;
    let roots = scanner.roots();
    let config_path = scanner.config_path();
    let token = scanner.github_token();
    let actions_config = scanner.actions_config();
    let scan = || scanner.scan();
    // The server only reports a newer cohors; installing is left to the
    // dashboard or `cohors update` (an agent starting a server must never set
    // off an install). It looks in the background, now and every few minutes,
    // so an agent-only user hears about new releases too.
    let mode = crate::update::effective_mode(scanner.updates_mode());
    crate::update::watch(mode, false, |_| true);
    let update = move || crate::update::remembered(mode);
    // `next` ends with the setup tips, as `cohors next --json` does. Like the
    // JSON output, the server never counts a tip as shown: only a person
    // reading the list does.
    let tip_env = cohors_fleet::tips::TipEnv::from_env();
    let tips = |now: i64| {
        tip_env
            .as_ref()
            .map(|env| cohors_fleet::tips::current(env, now, cohors_core::suggest::TIPS_AT_ONCE))
            .unwrap_or_default()
    };
    let user_home = cohors_config::paths::home_dir().ok();
    let cwd = std::env::current_dir().ok();
    // The `discover` tool may only look: its deep search never remembers
    // anything (only the user's own `cohors discover --deep` does).
    let discover = |deep: bool| scanner.discover_read_only(deep);
    // Started by the Claude Code plugin, the server lives exactly as long as
    // the session, so it notes the session's start and end on the launchpad's
    // activity log itself (the plugin ships no hooks). Best-effort: a failure
    // is logged and never stops the server.
    let note = |phase: &str| {
        if caps.plugin
            && let Err(err) = launchpad::record(phase, "claude-code", None, None)
        {
            tracing::warn!("recording the session {phase} failed: {err:#}");
        }
    };
    note("start");
    let served = cohors_mcp::serve_stdio(
        &scan,
        token.as_deref(),
        &roots,
        &config_path,
        caps,
        &actions_config.run_allowlist,
        actions_config.max_action_targets,
        scanner.author_email().as_deref(),
        cohors_mcp::Sources {
            update: &update,
            tips: &tips,
            user_home: user_home.as_deref().map(|h| h.as_std_path()),
            cwd: cwd.as_deref(),
            discover: &discover,
            root_overrides: &cli.root,
        },
    );
    note("end");
    served
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A first run without a config scans the folders `cohors init` would
    /// propose (one function picks them for both), and never the home folder,
    /// a dotfile folder or a tool's.
    #[test]
    fn a_first_run_scans_exactly_the_folders_init_proposes() {
        let tmp = tempfile::tempdir().unwrap();
        let home = Utf8Path::from_path(tmp.path()).unwrap();
        for dir in [
            "code/app",
            "code/org/lib",
            "work/clients/acme/api",
            ".oh-my-zsh",
            ".nvm",
            ".tmux/plugins/tpm",
            ".vim/plugged/ale",
            "Library/tool",
            "node_modules/dep",
        ] {
            std::fs::create_dir_all(tmp.path().join(dir).join(".git")).unwrap();
        }
        let roots = first_run_roots(Some(home));
        // The list init's picker shows, in its order.
        assert_eq!(roots, folder_labels(found_folders(Some(home))));
        assert_eq!(roots[..2], ["~/code", "~/work/clients/acme"]);
        // Nothing that is the home folder or a tool's.
        for root in &roots {
            assert_ne!(root, "~");
            assert!(
                !root.starts_with("~/.")
                    && !root.contains("Library")
                    && !root.contains("node_modules"),
                "{root}"
            );
        }
    }

    /// The agents are asked about after the start screen and the leftovers
    /// screen, never before them, and not of someone who has quit.
    #[test]
    fn the_agents_are_asked_about_last_and_only_on_a_first_run_that_goes_on() {
        assert!(asks_for_agents(true, &Onboard::Proceed, true));
        assert!(
            !asks_for_agents(true, &Onboard::Quit, true),
            "a quit is done"
        );
        assert!(
            !asks_for_agents(false, &Onboard::Proceed, true),
            "once, on the first run"
        );
        assert!(
            !asks_for_agents(true, &Onboard::Proceed, false),
            "never off a terminal"
        );
    }

    #[test]
    fn json_passthrough() {
        let sel = parse_selector(r#"{"behind": true, "name": "api"}"#).unwrap();
        assert!(sel.behind);
        assert_eq!(sel.name.as_deref(), Some("api"));
    }

    #[test]
    fn unknown_token_errors() {
        assert!(parse_selector("frobnicate").is_err());
        assert!(parse_selector("ci:sideways").is_err());
    }

    #[test]
    fn web_setup_hint_guides_to_root_and_super_fleet() {
        // Plain (color = false) so we assert on content, not escapes.
        let hint = web_setup_hint(&["/home/me/projects".to_string()], false);
        assert!(hint.contains("No git repositories found"));
        assert!(hint.contains("looked under /home/me/projects")); // where it looked
        assert!(hint.contains("cohors web --root ~/code")); // the sample command
        assert!(hint.contains("cohors init") && hint.contains("cohors demo"));
        assert!(hint.contains("super fleet")); // the model note
        assert!(!hint.contains('\x1b')); // no ANSI when color is off
    }

    #[test]
    fn tui_welcome_guides_to_root_and_super_fleet() {
        let w = tui_welcome(&["/home/me/projects".to_string()], false);
        assert!(w.contains("No git repositories found"));
        assert!(w.contains("looked under /home/me/projects"));
        assert!(!w.contains("cohors web")); // the bare-cohors variant, not web
        assert!(w.contains("cohors --root ~/code"));
        assert!(w.contains("super fleet"));
        assert!(!w.contains('\x1b'));
    }

    #[test]
    fn hint_ansi_is_gated_on_color() {
        assert!(web_setup_hint(&["p".to_string()], true).contains('\x1b')); // styled…
        assert!(!web_setup_hint(&["p".to_string()], false).contains('\x1b')); // …only when asked
    }

    /// The launch screen reports what the scan found and the first things
    /// worth doing, in the dashboard's own words, before any key is pressed.
    /// The start screen in every look (ADR-060), Unicode and ASCII, colour off
    /// so the snapshot shows the structure each look draws with characters.
    #[test]
    fn snapshot_launch_screen_in_every_look() {
        let now = 1_700_000_000;
        let fleet = cohors_core::demo::fleet(now);
        let (entries, board) = cohors_core::launchpad::demo();
        let o = cohors_core::overview(&fleet, &entries, &board, now);
        let roots = [("~/code".to_string(), "~/code".to_string())];
        for style in look::Style::ALL {
            for ascii in [false, true] {
                let current = look::Look {
                    style,
                    ascii,
                    width: 80,
                };
                let screen = look::with(current, || {
                    launch_screen(&o, &roots, false, None, None, false)
                });
                let glyphs = if ascii { "ascii" } else { "unicode" };
                insta::assert_snapshot!(format!("launch_screen_{}_{glyphs}", style.name()), screen);
            }
        }
    }

    /// The first-run start screen lists the folders it gathered, in a list
    /// the look draws (a bullet per folder), in the default look.
    #[test]
    fn snapshot_first_run_launch_screen() {
        let now = 1_700_000_000;
        let fleet = cohors_core::demo::fleet(now);
        let o = cohors_core::overview(&fleet, &[], &Default::default(), now);
        let roots = [
            ("~/code".to_string(), "~/code".to_string()),
            ("~/work".to_string(), "~/work".to_string()),
        ];
        let current = look::Look {
            style: look::DEFAULT_STYLE,
            ascii: false,
            width: 80,
        };
        let screen = look::with(current, || {
            launch_screen(&o, &roots, true, None, None, false)
        });
        insta::assert_snapshot!("launch_screen_first_run", screen);
    }

    #[test]
    fn a_full_screen_sits_in_the_middle_and_pins_its_band_when_too_tall() {
        let width = look::get().width as u16;
        // 10 rows of body, a gap and a 3-row band on a 200x40 terminal.
        let at = Place::centred(10, 1, 3, 200, 40);
        assert_eq!(at.left, (200 - width) / 2);
        assert_eq!((at.top, at.band), (13, 24));
        assert!(at.on_band(24, 3) && at.on_band(26, 3) && !at.on_band(27, 3));
        assert_eq!(at.column(at.left + 5), Some(5));
        assert_eq!(at.column(at.left - 1), None, "left of the screen");
        // Taller than the terminal: from the top, the band on the last rows.
        let at = Place::centred(50, 1, 3, 80, 24);
        assert_eq!((at.top, at.band), (0, 21));
    }

    #[test]
    fn the_launch_screen_leaves_a_short_summary_behind() {
        let now = 1_700_000_000;
        let fleet = cohors_core::demo::fleet(now);
        let o = cohors_core::overview(&fleet, &[], &Default::default(), now);
        let r = launch_receipt(&o, &["~/code", "~/work"], false);
        let lines: Vec<&str> = r.lines().collect();
        assert_eq!(lines.len(), 3, "{r}");
        assert!(
            lines[0].contains("cohors") && lines[0].contains("in ~/code, ~/work"),
            "{r}"
        );
        assert!(lines[1].contains(&o.headline), "{r}");
        assert!(
            lines[2].contains("next") && lines[2].contains(&o.actions[0].title),
            "{r}"
        );
        assert!(!r.contains('\x1b'));
    }

    #[test]
    fn launch_screen_shows_the_headline_next_steps_and_keys() {
        let now = 1_700_000_000;
        let fleet = cohors_core::demo::fleet(now);
        let (entries, board) = cohors_core::launchpad::demo();
        let o = cohors_core::overview(&fleet, &entries, &board, now);
        let roots = [("~/code".to_string(), "~/code".to_string())];

        let w = launch_screen(&o, &roots, false, None, None, false);
        assert!(w.contains(&o.headline)); // real counts, not just a folder name
        assert!(w.contains("in ~/code")); // where it looked
        // What was found there: the count, and the repos by name.
        assert!(
            w.contains(&format!("Repositories  {}", o.repos.len())),
            "{w}"
        );
        // Why cohors is installed is said first: what it checked for.
        assert!(
            w.contains("Checked") && w.find("Checked") < w.find("Do next"),
            "{w}"
        );
        assert!(o.repos.iter().take(3).all(|r| w.contains(&r.name)), "{w}");
        assert!(w.contains("Do next"));
        // The first steps are listed, most urgent first, with a shape mark…
        for action in o.actions.iter().take(LAUNCH_STEPS) {
            assert!(w.contains(&action.title), "{}", action.title);
        }
        assert!(w.find(&o.actions[0].title) < w.find(&o.actions[1].title));
        assert!(w.contains("RISK")); // the severity block, as in the dashboard
        // …and the rest are counted, not dumped.
        let more = o.actions.len() - LAUNCH_STEPS;
        assert!(w.contains(&format!("and {more} more in the dashboard")));
        assert!(w.contains("open the dashboard") && w.contains("quit"));
        assert!(!w.contains("Looking in")); // only the first run lists folders
        assert!(!w.contains('\x1b'));
        assert!(launch_screen(&o, &roots, false, None, None, true).contains('\x1b'));
    }

    /// A setup tip is one line above the keys, with how to hide it when that
    /// fits, and nothing else on the screen moves for it.
    #[test]
    fn the_start_screen_has_one_tip_line_above_the_keys() {
        use cohors_core::suggest::{ClaudeFacts, SetupFacts, setup_tips};
        let now = 1_700_000_000;
        let o = cohors_core::overview(
            &cohors_core::demo::fleet(now),
            &[],
            &Default::default(),
            now,
        );
        let roots = [("~/code".to_string(), "~/code".to_string())];
        let facts = SetupFacts {
            claude: Some(ClaudeFacts {
                cli: "claude".into(),
                has_cohors: Some(false),
            }),
            cohors_path: Some("/opt/homebrew/bin/cohors".into()),
            ..Default::default()
        };
        let tips = setup_tips(&facts);
        let current = look::Look {
            style: look::DEFAULT_STYLE,
            ascii: false,
            width: 96,
        };
        let without = look::with(current, || {
            launch_screen(&o, &roots, false, None, None, false)
        });
        let with = look::with(current, || {
            launch_screen(&o, &roots, false, Some(&tips[0]), None, false)
        });
        let line = with.lines().find(|l| l.contains("Tip:")).expect("{with}");
        assert_eq!(
            line,
            "  Tip: Open your fleet in the browser   cohors web \u{b7} cohors next --dismiss web hides it"
        );
        let keys = with
            .lines()
            .position(|l| l.contains("open the dashboard"))
            .unwrap();
        let tip_at = with.lines().position(|l| l.contains("Tip:")).unwrap();
        assert!(tip_at < keys, "{with}");
        assert_eq!(with.replace(&format!("{line}\n\n"), ""), without);

        // Too long for the line: the command is left to `cohors next`.
        let claude = look::with(current, || {
            launch_screen(&o, &roots, false, Some(&tips[1]), None, false)
        });
        let line = claude.lines().find(|l| l.contains("Tip:")).unwrap();
        assert!(
            line.contains("Let Claude Code see your fleet")
                && line.contains("`cohors next` shows how"),
            "{line}"
        );
        assert!(line.chars().count() <= 96, "{line}");

        // A first-run tip about the dashboard's keys says where they work,
        // and nothing about hiding it (it retires after a day by itself).
        let learn = cohors_core::suggest::learn_tips();
        let keys = look::with(current, || {
            launch_screen(&o, &roots, false, Some(&learn[2]), None, false)
        });
        let line = keys.lines().find(|l| l.contains("Tip:")).unwrap();
        assert_eq!(
            line,
            "  Tip: Filter the repositories by name as you type   press / in the dashboard"
        );
    }

    /// A newer cohors is one line above the keys, where the tip would be: it
    /// takes the tip's place, so the screen is never a line taller for it.
    #[test]
    fn a_newer_cohors_takes_the_tips_place_on_the_start_screen() {
        let now = 1_700_000_000;
        let o = cohors_core::overview(
            &cohors_core::demo::fleet(now),
            &[],
            &Default::default(),
            now,
        );
        let roots = [("~/code".to_string(), "~/code".to_string())];
        let tip = &cohors_core::suggest::learn_tips()[2];
        let notice = "Update available: 0.9.0 — run cohors update";
        let current = look::Look {
            style: look::DEFAULT_STYLE,
            ascii: false,
            width: 96,
        };
        let (plain, tipped, updated) = look::with(current, || {
            (
                launch_screen(&o, &roots, false, None, None, false),
                launch_screen(&o, &roots, false, Some(tip), None, false),
                launch_screen(&o, &roots, false, Some(tip), Some(notice), false),
            )
        });
        let line = updated.lines().find(|l| l.contains("0.9.0")).unwrap();
        assert_eq!(line, format!("  {notice}"));
        assert!(!updated.contains("Tip:"), "{updated}");
        // Above the keys, and the same height as the screen with a tip.
        let keys = updated
            .lines()
            .position(|l| l.contains("open the dashboard"))
            .unwrap();
        let at = updated.lines().position(|l| l.contains("0.9.0")).unwrap();
        assert!(at < keys, "{updated}");
        assert_eq!(updated.lines().count(), tipped.lines().count());
        assert_eq!(updated.replace(&format!("{line}\n\n"), ""), plain);
        // A long command is cut to the screen, never wrapped.
        let long = format!("Update available: 0.9.0 — run {}", "x".repeat(200));
        let cut = look::with(current, || {
            launch_screen(&o, &roots, false, None, Some(&long), false)
        });
        assert!(cut.lines().all(|l| l.chars().count() <= 96), "{cut}");
    }

    /// A first run (no config) also says which folders were gathered and how
    /// to look in just one of them.
    #[test]
    fn first_run_launch_screen_lists_the_folders_it_gathered() {
        let now = 1_700_000_000;
        let o = cohors_core::overview(
            &cohors_core::demo::fleet(now),
            &[],
            &Default::default(),
            now,
        );
        let roots = [
            ("~/projects".to_string(), "~/projects".to_string()),
            ("~/code".to_string(), "~/code".to_string()),
        ];
        let w = launch_screen(&o, &roots, true, None, None, false);
        // Only folders where something was found are listed, with counts.
        assert!(w.contains("Repositories"), "{w}");
        assert!(w.contains("~/code") && w.contains("folders"), "{w}");
        assert!(w.contains("cohors --root <dir>")); // the scoped alternative
        assert!(w.contains("enter") && w.contains("open the dashboard"));
    }

    /// Repos are grouped under the folder that holds them, nested ones are
    /// counted, at-risk ones come first and are marked, and each step names
    /// the repos it is about.
    #[test]
    fn the_start_screen_says_what_was_found_where() {
        let now = 1_700_000_000;
        let fleet = cohors_core::demo::fleet(now);
        let mut o = cohors_core::overview(&fleet, &[], &Default::default(), now);
        // Move two repos to a second folder, one of them nested in the other.
        let (a, b) = (o.repos[0].name.clone(), o.repos[1].name.clone());
        o.repos[0].path = Some("~/work/outer".to_string());
        o.repos[1].path = Some("~/work/outer/inner".to_string());
        let roots = [
            ("~/code".to_string(), "~/code".to_string()),
            ("~/work".to_string(), "~/work".to_string()),
        ];
        let w = launch_screen(&o, &roots, false, None, None, false);
        assert!(w.contains("in ~/code, ~/work"), "{w}");
        assert!(
            w.contains("in 2 folders") && w.contains("1 inside another repository"),
            "{w}"
        );
        assert!(w.contains(&a) && w.contains(&b), "{w}");
        // A repo that needs something has a line of its own, on a branch of
        // its folder's tree, saying why in words.
        let risky = o.repos.iter().find(|r| r.at_risk).expect("demo has risk");
        assert!(
            w.lines().any(|l| l.trim_start().starts_with("|- ")
                && l.contains(&risky.name)
                && l.contains(&risky.reasons[0])),
            "{w}"
        );
        // A step names its repos.
        let step = &o.actions[0];
        let first = o.repos.iter().find(|r| r.id == step.repos[0]).unwrap();
        let row = w.lines().find(|l| l.contains(&step.title)).unwrap();
        assert!(row.contains(&first.name), "{row}");
    }

    /// `cohors --help` lists every command once, in a group that says what it
    /// is for; a subcommand's own help is left as clap writes it.
    #[test]
    fn the_help_groups_every_command_once() {
        use clap::CommandFactory;
        let command = crate::cli::Cli::command();
        let mut listed: Vec<&str> = COMMAND_GROUPS
            .iter()
            .flat_map(|(_, _, names)| names.iter().copied())
            .collect();
        let visible: Vec<String> = command
            .get_subcommands()
            .filter(|s| !s.is_hide_set())
            .map(|s| s.get_name().to_string())
            .chain(["help".to_string()])
            .collect();
        for name in &visible {
            assert!(listed.contains(&name.as_str()), "`{name}` is in no group");
        }
        listed.sort_unstable();
        let total = listed.len();
        listed.dedup();
        assert_eq!(listed.len(), total, "a command is in two groups");
        assert!(
            listed.iter().all(|n| visible.iter().any(|v| v == n)),
            "{listed:?}"
        );

        let grouped = grouped_commands(&command);
        let help = command.clone().render_help().to_string();
        let regrouped = regroup_help(&help, &grouped).expect("the top-level help");
        assert!(!regrouped.contains("\nCommands:\n"), "{regrouped}");
        for (title, purpose, _) in COMMAND_GROUPS {
            assert!(regrouped.contains(title) && regrouped.contains(purpose));
        }
        assert!(
            regrouped.contains("Options:") || regrouped.contains("options"),
            "{regrouped}"
        );
        let agent = command
            .clone()
            .find_subcommand_mut("agent")
            .unwrap()
            .render_help()
            .to_string();
        assert!(regroup_help(&agent, &grouped).is_none());
    }

    /// Only a plain yes goes ahead: Enter alone, a no, or anything unclear
    /// changes nothing.
    #[test]
    fn only_y_or_yes_goes_ahead() {
        for answer in ["y", "Y", "yes", "YES\n", " y \n"] {
            assert!(is_yes(answer), "{answer:?}");
        }
        for answer in ["", "\n", "n", "no", "yep", "sure", "y es"] {
            assert!(!is_yes(answer), "{answer:?}");
        }
        assert_eq!(capitalize("pull"), "Pull");
        // Asking needs a person: never with --dry-run, --json or --yes.
        assert!(!should_ask(true, false, false));
        assert!(!should_ask(false, true, false));
        assert!(!should_ask(false, false, true));
    }

    /// A fleet with nothing to do still gets a launch screen that says so.
    #[test]
    fn launch_screen_with_nothing_to_do_says_so() {
        let o = cohors_core::overview(&[], &[], &Default::default(), 0);
        let w = launch_screen(
            &o,
            &[("~/code".to_string(), "~/code".to_string())],
            false,
            None,
            None,
            false,
        );
        assert!(w.contains("nothing needs you right now"));
        assert!(w.contains("enter") && w.contains("open the dashboard"));
    }

    /// The report groups by urgency: anything wanting attention is listed by
    /// name, calm repos collapse to a count, and actionable counts become the
    /// command that clears them.
    #[test]
    fn scan_report_sections_by_urgency_and_suggests_next_steps() {
        use cohors_core::Severity as S;
        let now = 1_700_000_000;
        let took = std::time::Duration::from_millis(840);
        let snaps = cohors_core::demo::fleet(now);
        let roots = ["/home/me/projects".to_string()];
        let r = scan_report(&snaps, &[], &roots, took, now, 140, false, None);

        assert!(r.contains("cohors")); // branded masthead
        // The report says what it actually did, not just what it found.
        assert!(r.contains(&format!("scanned {} repositories in 840ms", snaps.len())));
        let mut calm = 0;
        for s in &snaps {
            let a = cohors_core::assess(s, now);
            if a.severity == S::Ok {
                calm += 1;
            } else {
                assert!(
                    r.contains(&s.name),
                    "{} wants attention, should be listed",
                    s.name
                );
            }
        }
        // Calm repos collapse instead of repeating "up to date" a dozen times.
        assert_eq!(r.contains("up to date, nothing to do"), calm > 0);

        // Each "Do next" step from the shared model appears as the command
        // that starts it, and only the steps this fleet actually has.
        let overview = cohors_core::overview(&snaps, &[], &Default::default(), now);
        assert!(!overview.actions.is_empty());
        for action in &overview.actions {
            assert!(r.contains(&action_command(action)), "{}", action.title);
            assert!(r.contains(&action.title));
        }
        use cohors_core::ActionKind as K;
        let has = |kind: K| overview.actions.iter().any(|a| a.kind == kind);
        assert_eq!(
            r.contains("cohors pull --select 'behind,!diverged'"),
            has(K::Pull)
        );
        assert_eq!(
            r.contains("cohors push --select 'ahead,!diverged'"),
            has(K::Push)
        );

        // The command a step suggests selects exactly the repos the step
        // counted: no more (a repo with no remote must not be "published"),
        // no fewer.
        for action in &overview.actions {
            let command = action_command(action);
            let Some(query) = command.split("--select ").nth(1) else {
                continue; // a step with no selector, e.g. `cohors launchpad`
            };
            if action.verb.is_none() {
                continue; // a listing to look at, not an exact target set
            }
            let selector = parse_selector(query.trim_matches('\'')).unwrap();
            let mut picked: Vec<String> =
                cohors_core::resolve(&snaps, &selector, SortMode::Name, now)
                    .into_iter()
                    .map(|id| id.0)
                    .collect();
            let mut wanted = action.repos.clone();
            picked.sort();
            wanted.sort();
            assert_eq!(picked, wanted, "`{query}` vs the step \"{}\"", action.title);
        }
        // The sync column says what is true in words (the old report printed
        // "local" for anything without an upstream).
        for line in overview.repos.iter().filter(|l| !l.reasons.is_empty()) {
            let words = sync_words(line);
            assert!(words.is_empty() || r.contains(&words), "{words}");
        }
        assert!(r.contains("level") || r.contains("ahead") || r.contains("behind"));
        assert!(r.contains("Work at risk") && r.contains("Do next"));
        // A repo with several reasons lists all of them.
        let busy = overview.repos.iter().find(|l| l.reasons.len() > 1).unwrap();
        assert!(r.contains(&busy.reasons.join("; ")));

        // No line is ever wider than the terminal, at any width: a wrapped
        // table cannot be read. Narrow terminals drop the branch column.
        for width in [60, 80, 100, 110, 140, 200] {
            let report = scan_report(&snaps, &[], &roots, took, now, width, false, None);
            for line in report.lines() {
                assert!(
                    line.chars().count() <= width,
                    "{} columns at width {width}: {line}",
                    line.chars().count()
                );
            }
        }
        let branch = &overview
            .repos
            .iter()
            .find(|l| l.branch.contains('/'))
            .unwrap()
            .branch;
        assert!(
            scan_report(&snaps, &[], &roots, took, now, 200, false, None).contains(branch.as_str())
        );
        assert!(
            !scan_report(&snaps, &[], &roots, took, now, 80, false, None).contains(branch.as_str())
        );
        assert!(!r.contains('\x1b')); // no ANSI when colour is off
        assert!(scan_report(&snaps, &[], &roots, took, now, 140, true, None).contains('\x1b')); // …and some when it is
    }

    /// `cohors scan` draws its "do next" from the same overview as `cohors
    /// overview`, so its step about a worktree is the recommendation `cohors
    /// options` gives: with the conversation on disk, hand the work back; not a
    /// second opinion ("commit and push") that contradicts the other surfaces.
    #[test]
    fn the_scan_guides_a_worktree_the_way_the_options_engine_does() {
        let now = 1_700_000_000;
        let took = std::time::Duration::from_millis(5);
        let roots = ["/home/me/projects".to_string()];
        let mut snaps = cohors_core::demo::fleet(now);
        snaps.retain(|r| r.name == "web-app");
        snaps[0].worktrees.retain(|w| w.name == "empty-cart");
        // Quiet for two hours: nobody is writing in it.
        snaps[0].worktrees[0].touched = Some(now - 7_200);
        let session = cohors_core::suggest::AgentSession {
            runner: "claude-code".to_string(),
            id: "aaaa1111-2222-4333-8444-555566667777".to_string(),
            repo: snaps[0].id.0.clone(),
            cwd: snaps[0].worktrees[0].path.to_string(),
            branch: None,
            title: "finish the empty cart".to_string(),
            last_active: now - 3_600,
        };

        // What `cohors options` recommends for that worktree, with and without
        // the conversation.
        let target = cohors_core::options::find_target(&snaps, "web-app/empty-cart").unwrap();
        let handed = &cohors_core::options::options(&target, Some(&session), now)[0];
        let saved = &cohors_core::options::options(&target, None, now)[0];
        assert_eq!(handed.kind, cohors_core::OptionKind::HandBack);
        assert_ne!(handed.command, saved.command);
        // The hand-back flow (which shows the request), never a bare resume.
        assert_eq!(handed.command, "cohors handback web-app/empty-cart");

        let with = scan_report(
            &snaps,
            std::slice::from_ref(&session),
            &roots,
            took,
            now,
            220,
            false,
            None,
        );
        assert!(with.contains(&handed.command), "{with}");
        assert!(!with.contains(&saved.command), "{with}");
        let without = scan_report(&snaps, &[], &roots, took, now, 220, false, None);
        assert!(without.contains(&saved.command), "{without}");
    }

    /// A missing selector teaches instead of erroring: what the verb does, the
    /// whole selector vocabulary wired to that verb, and a safe place to start.
    #[test]
    fn action_guide_explains_the_verb_and_how_to_select() {
        let g = action_guide(
            "fetch",
            "",
            "git fetch across the repos you pick",
            "safe anywhere: it never touches your working tree",
            false,
        );
        assert!(g.contains("cohors")); // masthead
        assert!(g.contains("fetch: git fetch across the repos you pick"));
        assert!(g.contains("Pick what to act on")); // sentence-case headings
        assert!(g.contains("never touches your working tree")); // the safety note
        for (sel, _) in SELECTORS {
            assert!(
                g.contains(&format!("cohors fetch --select {sel}")),
                "selector `{sel}` should be offered for this verb"
            );
        }
        assert!(g.contains("cohors scan")); // the read-only starting point
        assert!(g.contains("--dry-run")); // look before you leap
        assert!(!g.contains('\x1b'));
    }

    /// Verbs that need more than a selector carry that argument through every
    /// worked example, so `commit` and `run` show a usable command, not a stub.
    #[test]
    fn action_guide_carries_the_extra_argument_into_examples() {
        let commit = action_guide("commit", "-m \"your message\"", "does", "safe", false);
        assert!(commit.contains("cohors commit -m \"your message\" --select dirty"));
        assert!(commit.contains("cohors commit -m \"your message\" --select dirty --dry-run"));

        let run = action_guide("run", "\"your command\"", "does", "safe", false);
        assert!(run.contains("cohors run \"your command\" --select all"));
    }

    /// The overview report leads with what to do, names the command that does
    /// it, and stays free of ANSI when colour is off.
    #[test]
    fn overview_report_leads_with_actions_and_names_the_command() {
        let now = 1_700_000_000;
        let fleet = cohors_core::demo::fleet(now);
        let (entries, board) = cohors_core::launchpad::demo();
        let o = cohors_core::overview(&fleet, &entries, &board, now);
        let plain = overview_report(&o, &["/code".to_string()], now, 120, false);
        assert!(!plain.contains('\x1b'), "no ANSI without colour");
        let do_next = plain.find("Do next").expect("a do-next section");
        let glance = plain.find("At a glance").expect("an at-a-glance section");
        assert!(do_next < glance, "actions come before figures");
        assert!(plain.contains(&o.headline));
        assert!(plain.contains(&o.actions[0].title));
        assert!(plain.contains("not backed up") && plain.contains("commits, 7 days"));
        // Every step shows the command that starts it.
        for action in &o.actions {
            assert!(plain.contains(&action_command(action)), "{}", action.title);
        }
        // It fits the terminal at any width: long reasons wrap, nothing spills.
        for width in [60, 80, 100, 140] {
            for line in overview_report(&o, &["/code".to_string()], now, width, false).lines() {
                assert!(
                    line.chars().count() <= width,
                    "{} columns at width {width}: {line}",
                    line.chars().count()
                );
            }
        }
        assert_eq!(wrap("one two three four", 9), ["one two", "three", "four"]);
        assert_eq!(wrap("", 9), Vec::<String>::new());
        assert!(overview_report(&o, &[], now, 120, true).contains('\x1b'));
    }

    #[test]
    fn overview_report_handles_an_empty_fleet() {
        let o = cohors_core::overview(&[], &[], &Default::default(), 0);
        let plain = overview_report(&o, &["/code".to_string()], 0, 120, false);
        assert!(plain.contains("No repositories found."));
        assert!(plain.contains("cohors init"));
    }

    #[test]
    fn scan_report_handles_an_empty_fleet() {
        let took = std::time::Duration::from_millis(3);
        let r = scan_report(
            &[],
            &[],
            &["/home/me/projects".to_string()],
            took,
            0,
            140,
            false,
            None,
        );
        assert!(r.contains("scanned 0 repositories in 3ms"));
        assert!(r.contains("nothing to report"));
        assert!(!r.contains("Do next")); // no sections at all for an empty fleet
        assert!(!r.contains('\x1b'));
    }

    /// `cohors discover` (ADR-058): repos listed under their root, the root
    /// itself when it is a repo, nested and deep-only ones marked, plain text
    /// with color off.
    #[test]
    fn discover_report_lists_repos_by_root_and_marks_nested_ones() {
        let p = |s: &str| Utf8PathBuf::from(s);
        let found = cohors_fleet::Discovery {
            repos: vec![
                p("/home/me/code"),
                p("/home/me/code/archive/old-site"),
                p("/home/me/code/archive/old-site/tools/linter"),
                p("/home/me/code/projects/api-dashboard"),
                p("/home/me/oss/rg"),
            ],
            deep_only: vec![p("/home/me/code/archive/old-site/tools/linter")],
        };
        let roots = [p("/home/me/code"), p("/home/me/oss")];
        let took = std::time::Duration::from_millis(4);
        let r = discover_report(&found, &roots, took, false, false);
        assert!(!r.contains('\x1b'), "no ANSI with color off");
        assert!(r.contains("found 5 repositories in 4ms"), "{r}");
        assert!(r.contains("4 repositories"), "{r}");
        assert!(
            r.contains(". ") && r.contains("this folder is a repo"),
            "{r}"
        );
        assert!(
            r.contains("projects/api-dashboard") && r.contains("inside code"),
            "{r}"
        );
        assert!(r.contains("deep  inside old-site"), "{r}");
        assert!(r.contains("Includes 1 repository remembered"), "{r}");

        let deep = discover_report(&found, &roots, took, true, false);
        assert!(deep.contains(", searching deep"), "{deep}");
        assert!(
            deep.contains("the dashboard shows it from now on"),
            "{deep}"
        );
    }

    /// A folder name is repository-controlled: an escape sequence in it must
    /// not reach the terminal through the human list.
    #[test]
    fn discover_report_strips_control_characters_from_paths() {
        let p = |s: &str| Utf8PathBuf::from(s);
        let found = cohors_fleet::Discovery {
            repos: vec![p("/c"), p("/c/evil\x1b[2J\x07name")],
            deep_only: vec![],
        };
        let took = std::time::Duration::from_millis(1);
        let r = discover_report(&found, &[p("/c")], took, false, false);
        assert!(!r.contains('\x1b') && !r.contains('\x07'), "{r:?}");
        assert!(r.contains("evil[2Jname"), "{r}");
    }

    /// Under --select the masthead counts both what was scanned and what
    /// matched, and a clean match is listed by name rather than as a count.
    #[test]
    fn scan_report_under_select_counts_both_and_lists_clean_matches() {
        let now = 1_700_000_000;
        let took = std::time::Duration::from_millis(5);
        let fleet = cohors_core::demo::fleet(now);
        let clean: Vec<_> = fleet
            .iter()
            .filter(|s| !s.is_dirty() && s.error.is_none() && s.ahead() == 0 && s.behind() == 0)
            .take(1)
            .cloned()
            .collect();
        assert_eq!(clean.len(), 1, "the demo fleet has a calm repo");
        let roots = ["/home/me/code".to_string()];
        let r = scan_report(
            &clean,
            &[],
            &roots,
            took,
            now,
            140,
            false,
            Some(("name:x", 24)),
        );
        assert!(
            r.contains("scanned 24 repositories in 5ms, 1 matches --select name:x"),
            "{r}"
        );
        assert!(r.contains(&clean[0].name), "the match is named: {r}");

        let none = scan_report(
            &[],
            &[],
            &roots,
            took,
            now,
            140,
            false,
            Some(("conflicted", 24)),
        );
        assert!(none.contains("0 match --select conflicted") && none.contains("nothing matched"));
    }

    /// The registration lines carry the flags `cohors mcp` was run with, so
    /// pasting them registers the server that the guide just described.
    #[test]
    fn allow_open_still_parses_but_is_hidden_and_explained() {
        use clap::{CommandFactory, Parser};
        // A registration that passes it must keep starting the server.
        let cli = crate::cli::Cli::try_parse_from(["cohors", "mcp", "--allow-open"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(crate::cli::Command::Mcp {
                allow_open: true,
                ..
            })
        ));
        // But nobody is offered it any more.
        let mut cmd = crate::cli::Cli::command();
        let help = cmd
            .find_subcommand_mut("mcp")
            .unwrap()
            .render_long_help()
            .to_string();
        assert!(!help.contains("allow-open"), "{help}");
        let guide = mcp_guide("/bin/cohors", cohors_mcp::Caps::default(), &[], false);
        assert!(
            !guide.contains("--allow-open") && !guide.contains("open tool"),
            "{guide}"
        );
        assert!(ALLOW_OPEN_DEPRECATED.contains("deprecated and does nothing"));
    }

    #[test]
    fn mcp_guide_registers_the_flags_it_was_given() {
        let caps = cohors_mcp::Caps {
            allow_writes: true,
            ..Default::default()
        };
        let g = mcp_guide("/bin/cohors", caps, &["~/my code".to_string()], false);
        assert!(
            g.contains(
                "claude mcp add cohors -- /bin/cohors mcp --allow-writes --root '~/my code'"
            ),
            "{g}"
        );
        assert!(
            g.contains(r#""args": ["mcp", "--allow-writes", "--root", "~/my code"]"#),
            "{g}"
        );
    }

    #[test]
    fn deep_note_suggests_the_deep_search_when_nothing_is_remembered() {
        let n = deep_note(false, 0, "scan", false);
        assert!(n.contains("cohors scan --deep"));
        assert!(deep_note(true, 0, "scan", false).contains("nothing a normal search misses"));
        assert!(deep_note(true, 3, "scan", false).contains("Remembered 3 repositories"));
    }

    #[test]
    fn since_takes_yesterday_days_and_dates() {
        let now = 1_700_000_000; // 2023-11-14T22:13:20Z
        let midnight = 1_699_920_000; // 2023-11-14T00:00:00Z
        assert_eq!(parse_since("yesterday", now).unwrap(), midnight - 86_400);
        assert_eq!(parse_since("3d", now).unwrap(), now - 3 * 86_400);
        assert_eq!(parse_since("2023-11-14", now).unwrap(), midnight);
        assert_eq!(parse_since("1970-01-02", now).unwrap(), 86_400);
        assert!(parse_since("last tuesday", now).is_err());
    }

    /// A repo a guard left alone is skipped, never ok: a summary that says
    /// "3 of 3 ok" after nothing was done is the bug this line replaces.
    #[test]
    fn the_summary_never_counts_work_that_was_left_alone_as_done() {
        assert_eq!(summary_line(3, 3, 0, 0), "3 of 3 ok");
        assert_eq!(summary_line(3, 1, 2, 0), "1 of 3 ok, 2 skipped");
        assert_eq!(
            summary_line(3, 0, 3, 0),
            "nothing done: all 3 repositories left alone (3 skipped)"
        );
        assert_eq!(
            summary_line(1, 0, 1, 0),
            "nothing done: the repository left alone (1 skipped)"
        );
        assert_eq!(summary_line(3, 1, 1, 1), "1 of 3 ok, 1 skipped, 1 failed");
        // A failure alongside skips is still said to be one.
        assert_eq!(summary_line(2, 0, 1, 1), "0 of 2 ok, 1 skipped, 1 failed");
        assert_eq!(summary_line(2, 0, 0, 2), "0 of 2 ok, 2 failed");
    }

    /// Every bulk verb names its own question, and a removal says what it is
    /// about to do rather than "Remove-worktree 2 repositories?".
    #[test]
    fn each_verb_asks_its_own_question() {
        assert_eq!(CliAction::Push.question(2), "Push 2 repositories?");
        assert_eq!(CliAction::Stash.question(1), "Stash 1 repository?");
        let remove = CliAction::RemoveWorktree(cohors_actions::RemoveOptions::default());
        assert_eq!(
            remove.question(3),
            "Remove the worktrees listed in 3 repositories?"
        );
        assert_eq!(remove.verb(), "remove-worktree");
    }

    /// The commands the help groups are the commands there are, and the new
    /// ones are listed where a person would look for them.
    #[test]
    fn the_new_commands_are_grouped_in_the_help() {
        let group = |name: &str| {
            COMMAND_GROUPS
                .iter()
                .find(|(_, _, commands)| commands.contains(&name))
                .map(|(heading, _, _)| *heading)
        };
        assert_eq!(group("options"), Some("See what needs you"));
        assert_eq!(group("remove-worktree"), Some("Change your repositories"));
    }
}
