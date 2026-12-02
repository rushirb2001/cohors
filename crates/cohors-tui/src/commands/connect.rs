//! Connecting cohors to the AI agents on this machine, so a person can ask
//! any of them about their repositories without setting anything up by hand,
//! and taking it out again.
//!
//! cohors knows six agents (Claude Code, Codex, Gemini CLI, VS Code, Cursor,
//! Windsurf) and lists every one of them, so the list reads the same on every
//! machine. An agent that is not installed says `not installed` and cannot be
//! ticked; so does one that already has cohors. Nothing is ticked to start
//! with: the person chooses, and only what they tick is touched. Each ticked
//! agent is registered the way that agent documents: its own `mcp add` command
//! where it has one, otherwise one entry added to its MCP settings file (the
//! old file kept as `.bak`). The server registered is read-only: no write or
//! run flags.
//!
//! `cohors connect --remove` is the way back: the same list, but of the agents
//! that have cohors, and what is ticked has its cohors entry taken out (the
//! agent's own `mcp remove` command, or the entry deleted from its settings
//! file with the old one kept as `.bak`).
//!
//! `cohors init` and `cohors connect` ask every time; the first plain `cohors`
//! asks once, after the screens that show what it found, and a marker in the
//! cache folder keeps it from asking again whatever the answer was. Nothing is
//! asked away from a terminal.
//!
//! The first-run offer is unasked, so turning the tips off (`COHORS_NO_TIPS`)
//! silences it and it stays quiet when it cannot start. `cohors connect` is
//! asked for, so the tips switch does not apply to it, and when it cannot start
//! (no home folder, cohors cannot tell where its own program is), cannot show
//! its list, or leaves a ticked agent unchanged, it says why and exits non-zero
//! rather than finishing with no output or with a success it did not have.
//!
//! Nothing printed here names a program's internal path: errors say the
//! program's own name, never the folder an installer put a shim in.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use cohors_fleet::tips::TipEnv;

use super::{dim, pick, sgr};

/// The marker that says the first run has asked.
const ASKED: &str = "agents-offered";

/// What to type to undo the connecting, said wherever it is offered.
pub const REMOVE_HINT: &str = "cohors connect --remove takes cohors out of an agent again.";

/// When the offer is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// `cohors init`: whenever an agent can be connected.
    Always,
    /// The first plain `cohors`: once, ever.
    Once,
}

/// Whether the list adds cohors to agents or takes it out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Add,
    Remove,
}

/// How an agent is told about cohors (or told to forget it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum How {
    /// Run its own command.
    Command { program: String, args: Vec<String> },
    /// Add a server to its MCP settings file, under `mcpServers`, or take it out.
    File(PathBuf),
}

/// One agent that can be connected (or disconnected).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub name: &'static str,
    pub how: How,
    /// This agent is having cohors taken out, not put in.
    pub removes: bool,
}

impl Agent {
    /// What the list says beside the name: the command it runs, or the file
    /// it changes.
    pub fn note(&self, home: &Path) -> String {
        match &self.how {
            How::Command { program, args } => {
                let program = bare_name(program);
                // The command's name, not its arguments (VS Code's is JSON).
                let words: Vec<&str> = args
                    .iter()
                    .take(2)
                    .map(String::as_str)
                    .take_while(|a| !a.starts_with('{'))
                    .collect();
                format!("{program} {}", words.join(" "))
            }
            How::File(file) => format!(
                "{} {}",
                if self.removes {
                    "removes from"
                } else {
                    "adds to"
                },
                tilde(file, home)
            ),
        }
    }
}

/// A program as its own name (`claude`), never the folder it was found in: an
/// installer's shim folder is internal and means nothing to the person.
fn bare_name(program: &str) -> String {
    Path::new(program)
        .file_name()
        .map_or_else(|| program.to_string(), |n| n.to_string_lossy().into_owned())
}

/// Claude Code, as the setup tips read it from its own settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claude {
    NotInstalled,
    /// Installed: its program, and whether it has cohors (`None`: its settings
    /// could not be read reliably, so nothing is assumed either way).
    Installed {
        program: String,
        connected: Option<bool>,
    },
}

/// Where cohors looks: the home folder and the program search path.
pub struct Machine {
    pub home: PathBuf,
    pub path: std::ffi::OsString,
    pub claude: Claude,
}

/// `program` on the search path, as a full path.
fn on_path(program: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|dir| dir.join(program))
        .find(|p| p.is_file())
}

/// Whether `file` already names a server called cohors. A file that cannot
/// be read counts as not having it; one that mentions it counts as having it.
fn names_cohors(file: &Path, needle: &str) -> bool {
    std::fs::read_to_string(file).is_ok_and(|text| text.contains(needle))
}

/// VS Code's user settings folder.
fn vscode_user(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Code/User")
    } else {
        home.join(".config/Code/User")
    }
}

/// One agent as found on the machine: whether it is there, whether it has
/// cohors, and what each direction would do.
struct Probe {
    name: &'static str,
    installed: bool,
    /// `None`: could not tell.
    connected: Option<bool>,
    add: How,
    remove: How,
}

fn command(program: &str, args: &[&str]) -> How {
    How::Command {
        program: program.to_string(),
        args: strings(args),
    }
}

/// The six agents, in a fixed order, as this machine has them.
fn probes(machine: &Machine, cohors: &Path) -> Vec<Probe> {
    let exe = cohors.display().to_string();
    let home = &machine.home;
    let mut found = Vec::new();

    let (claude_program, claude_installed, claude_connected) = match &machine.claude {
        Claude::NotInstalled => ("claude".to_string(), false, Some(false)),
        Claude::Installed { program, connected } => (program.clone(), true, *connected),
    };
    found.push(Probe {
        name: "Claude Code",
        installed: claude_installed,
        connected: claude_connected,
        add: command(
            &claude_program,
            &["mcp", "add", "--scope", "user", "cohors", "--", &exe, "mcp"],
        ),
        remove: command(
            &claude_program,
            &["mcp", "remove", "--scope", "user", "cohors"],
        ),
    });

    let codex = on_path("codex", &machine.path);
    found.push(Probe {
        name: "Codex",
        installed: codex.is_some(),
        connected: Some(names_cohors(
            &home.join(".codex/config.toml"),
            "[mcp_servers.cohors]",
        )),
        add: command(
            &codex
                .as_ref()
                .map_or("codex".into(), |p| p.display().to_string()),
            &["mcp", "add", "cohors", "--", &exe, "mcp"],
        ),
        remove: command(
            &codex
                .as_ref()
                .map_or("codex".into(), |p| p.display().to_string()),
            &["mcp", "remove", "cohors"],
        ),
    });

    let gemini = on_path("gemini", &machine.path);
    let gemini_program = gemini
        .as_ref()
        .map_or("gemini".into(), |p| p.display().to_string());
    found.push(Probe {
        name: "Gemini CLI",
        installed: gemini.is_some(),
        connected: Some(names_cohors(
            &home.join(".gemini/settings.json"),
            "\"cohors\"",
        )),
        add: command(
            &gemini_program,
            &["mcp", "add", "-s", "user", "cohors", &exe, "mcp"],
        ),
        remove: command(&gemini_program, &["mcp", "remove", "-s", "user", "cohors"]),
    });

    let code = on_path("code", &machine.path);
    let vscode_file = vscode_user(home).join("mcp.json");
    let server = serde_json::json!({ "name": "cohors", "command": exe, "args": ["mcp"] });
    found.push(Probe {
        name: "VS Code",
        installed: code.is_some(),
        connected: Some(names_cohors(&vscode_file, "\"cohors\"")),
        add: How::Command {
            program: code
                .as_ref()
                .map_or("code".into(), |p| p.display().to_string()),
            args: vec!["--add-mcp".into(), server.to_string()],
        },
        // VS Code has a command to add a server and none to remove one.
        remove: How::File(vscode_file),
    });

    for (name, folder, file) in [
        ("Cursor", ".cursor", "mcp.json"),
        ("Windsurf", ".codeium/windsurf", "mcp_config.json"),
    ] {
        let folder = home.join(folder);
        let file = folder.join(file);
        found.push(Probe {
            name,
            installed: folder.is_dir(),
            connected: Some(names_cohors(&file, "\"cohors\"")),
            add: How::File(file.clone()),
            remove: How::File(file),
        });
    }
    found
}

/// What one line of the list is: an agent that can be ticked, or one that
/// cannot, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Ready(Agent),
    Unavailable(&'static str),
}

/// One line of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: &'static str,
    pub state: State,
}

/// Every agent cohors knows, each ready or saying why not, for `mode`.
pub fn entries(machine: &Machine, cohors: &Path, mode: Mode) -> Vec<Entry> {
    probes(machine, cohors)
        .into_iter()
        .map(|p| {
            let state = if !p.installed {
                State::Unavailable("not installed")
            } else {
                match (mode, p.connected) {
                    (_, None) => State::Unavailable("its settings could not be read"),
                    (Mode::Add, Some(false)) => State::Ready(Agent {
                        name: p.name,
                        how: p.add,
                        removes: false,
                    }),
                    (Mode::Add, Some(true)) => State::Unavailable("already connected"),
                    (Mode::Remove, Some(true)) => State::Ready(Agent {
                        name: p.name,
                        how: p.remove,
                        removes: true,
                    }),
                    (Mode::Remove, Some(false)) => State::Unavailable("cohors is not in it"),
                }
            };
            Entry {
                name: p.name,
                state,
            }
        })
        .collect()
}

/// The agents that can be connected to `cohors` (an absolute path): installed
/// and without it, in a fixed order. (The tests' shorthand for the ready
/// entries of [`entries`].)
#[cfg(test)]
fn agents(machine: &Machine, cohors: &Path) -> Vec<Agent> {
    entries(machine, cohors, Mode::Add)
        .into_iter()
        .filter_map(|e| match e.state {
            State::Ready(agent) => Some(agent),
            State::Unavailable(_) => None,
        })
        .collect()
}

/// The list's rows: nothing ticked, and the agents that cannot be picked
/// shown with why and locked.
pub fn rows(entries: &[Entry], home: &Path) -> Vec<pick::Row> {
    entries
        .iter()
        .map(|e| match &e.state {
            State::Ready(agent) => pick::Row {
                label: e.name.to_string(),
                note: agent.note(home),
                on: false,
                locked: false,
            },
            State::Unavailable(why) => pick::Row {
                label: e.name.to_string(),
                note: (*why).to_string(),
                on: false,
                locked: true,
            },
        })
        .collect()
}

fn strings(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

/// `text` (an MCP settings file, or `None` when there is none) with a
/// read-only cohors server added under `mcpServers`. An error, and nothing
/// to write, when the file is not a JSON object.
pub fn add_server(text: Option<&str>, cohors: &str) -> Result<String, String> {
    let mut doc: serde_json::Value = match text.map(str::trim) {
        None | Some("") => serde_json::json!({}),
        Some(text) => serde_json::from_str(text).map_err(|e| format!("not valid JSON ({e})"))?,
    };
    let root = doc.as_object_mut().ok_or("not a JSON object")?;
    let servers = root
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or("its mcpServers is not an object")?;
    servers.insert(
        "cohors".into(),
        serde_json::json!({ "command": cohors, "args": ["mcp"] }),
    );
    serde_json::to_string_pretty(&doc)
        .map(|s| s + "\n")
        .map_err(|e| e.to_string())
}

/// `text` (an MCP settings file) without its cohors server, under `mcpServers`
/// and under `servers` (VS Code's own key). `Ok(None)` when it had none, so
/// there is nothing to write; an error, and nothing to write, when the file is
/// not a JSON object. Every other entry and setting is kept.
pub fn remove_server(text: &str) -> Result<Option<String>, String> {
    let mut doc: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("not valid JSON ({e})"))?;
    let root = doc.as_object_mut().ok_or("not a JSON object")?;
    let mut removed = false;
    for key in ["mcpServers", "servers"] {
        if let Some(servers) = root.get_mut(key).and_then(|v| v.as_object_mut()) {
            removed |= servers.remove("cohors").is_some();
        }
    }
    if !removed {
        return Ok(None);
    }
    serde_json::to_string_pretty(&doc)
        .map(|s| Some(s + "\n"))
        .map_err(|e| e.to_string())
}

/// The backup name of `file`: `mcp.json.bak`.
fn backup_of(file: &Path) -> PathBuf {
    let mut bak = file.to_path_buf().into_os_string();
    bak.push(".bak");
    PathBuf::from(bak)
}

/// What a failing program said, as one line that names no internal path.
///
/// A path to the program itself, through a `shim` folder, or inside a hidden
/// folder (`~/.claude/local/...`, where an installer keeps its own files)
/// becomes just its file name, so the person reads `claude`, not where the
/// installer hid it. Any other path under the home folder reads `~/...`.
fn plain_error(said: &str, program: &str, home: &Path) -> String {
    let home = home.display().to_string();
    said.split_whitespace()
        .map(|word| {
            // Punctuation after a path (`claude:`, `(see x)`) is not part of it.
            let path = word.trim_end_matches([':', ',', ';', ')', '\'', '"', '.']);
            let tail = &word[path.len()..];
            if !path.contains(['/', '\\']) {
                return word.to_string();
            }
            let internal = path == program
                || path.to_ascii_lowercase().contains("shim")
                || path
                    .split(['/', '\\'])
                    .any(|part| part.len() > 1 && part.starts_with('.') && part != "..");
            if internal {
                format!("{}{tail}", bare_name(path))
            } else if !home.is_empty() && path.contains(&home) {
                format!("{}{tail}", path.replace(&home, "~"))
            } else {
                word.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Do `agent`'s change. `Ok` with what was done, or `Err` with why not (said
/// in the program's own name, never an internal path).
fn apply(agent: &Agent, cohors: &Path, home: &Path) -> Result<String, String> {
    let done = if agent.removes { "removed" } else { "added" };
    match &agent.how {
        How::Command { program, args } => {
            let out = std::process::Command::new(program)
                .args(args)
                .output()
                .map_err(|e| {
                    plain_error(
                        &format!("could not start {} ({e})", bare_name(program)),
                        program,
                        home,
                    )
                })?;
            if out.status.success() {
                Ok(done.into())
            } else {
                let err = String::from_utf8_lossy(&out.stderr);
                let line = err.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                Err(format!(
                    "it said: {}",
                    plain_error(line.trim(), program, home)
                ))
            }
        }
        How::File(file) => {
            let old = std::fs::read_to_string(file).ok();
            let new = if agent.removes {
                match remove_server(old.as_deref().unwrap_or("{}"))? {
                    Some(new) => new,
                    None => return Ok("was not in it".into()),
                }
            } else {
                add_server(old.as_deref(), &cohors.display().to_string())?
            };
            if old.is_some() {
                std::fs::copy(file, backup_of(file))
                    .map_err(|e| format!("could not keep a backup ({e})"))?;
            }
            std::fs::write(file, new).map_err(|e| format!("could not write it ({e})"))?;
            Ok(done.into())
        }
    }
}

/// What a person types to do it themselves: the program by its own name.
fn by_hand(agent: &Agent, cohors: &Path) -> String {
    match &agent.how {
        How::Command { program, args } => {
            let quote = |s: &str| {
                if s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "/._-~:".contains(c))
                {
                    s.to_string()
                } else {
                    format!("'{}'", s.replace('\'', r"'\''"))
                }
            };
            std::iter::once(bare_name(program))
                .chain(args.iter().cloned())
                .map(|w| quote(&w))
                .collect::<Vec<_>>()
                .join(" ")
        }
        How::File(file) if agent.removes => format!(
            "delete the \"cohors\" entry under mcpServers in {}",
            file.display()
        ),
        How::File(file) => format!(
            "add \"cohors\": {{\"command\": \"{}\", \"args\": [\"mcp\"]}} under mcpServers in {}",
            cohors.display(),
            file.display()
        ),
    }
}

fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// The words on the agents list.
const LIST: pick::Labels = pick::Labels {
    frame: "cohors",
    title: "Connect your AI agents",
    note: "each can then ask cohors, read-only",
    band: "Connect",
};

/// The words on the list for taking cohors out.
const REMOVE_LIST: pick::Labels = pick::Labels {
    frame: "cohors connect --remove",
    title: "Disconnect your AI agents",
    note: "tick the ones to take cohors out of",
    band: "Disconnect",
};

/// Said when there is no home folder to look in.
const NO_HOME: &str =
    "cohors could not find your home folder, so it cannot tell which agents are installed.";

/// Said when cohors cannot tell where its own program is, so it has nothing
/// to register.
const NO_PROGRAM: &str =
    "cohors could not tell where its own program is, so it cannot register it with an agent.";

/// What a run needs from this machine before it can list anything.
struct Setup {
    machine: Machine,
    /// The cohors program to register. Taking cohors out needs none, so it is
    /// empty then.
    cohors: PathBuf,
    /// The marker that says the first run has asked (`None`: no cache folder).
    marker: Option<PathBuf>,
}

/// This machine's environment for a run. What is offered unasked (`Once`)
/// honours the tips switch; a command the person typed (`Always`) does not,
/// because someone who turned the tips off still wants `cohors connect
/// --remove` to work. `machine` reads the environment, and is not called when
/// the switch says not to.
fn read_env(
    when: When,
    tips_off: bool,
    machine: impl FnOnce() -> Option<TipEnv>,
) -> Option<TipEnv> {
    if when == When::Once && tips_off {
        None
    } else {
        machine()
    }
}

/// This machine's agents, as the setup tips read them. `Err` says why there is
/// nothing to list.
fn setup(mode: Mode, env: Option<TipEnv>) -> Result<Setup, String> {
    let env = env.ok_or_else(|| NO_HOME.to_string())?;
    // Taking cohors out needs no path to it; putting it in does.
    let cohors = match (mode, env.cohors.clone()) {
        (_, Some(path)) => path,
        (Mode::Remove, None) => PathBuf::new(),
        (Mode::Add, None) => return Err(NO_PROGRAM.to_string()),
    };
    let claude = match cohors_fleet::tips::detect(&env).claude {
        None => Claude::NotInstalled,
        Some(c) => Claude::Installed {
            program: c.cli,
            connected: c.has_cohors,
        },
    };
    let marker = env.cache_dir.as_ref().map(|dir| dir.join(ASKED));
    Ok(Setup {
        machine: Machine {
            home: env.home,
            path: env.path,
            claude,
        },
        cohors,
        marker,
    })
}

/// What a run that could not start tells the person. An offer made in passing
/// (`Once`) was never asked for, so it says nothing; a command the person typed
/// (`Always`) must not end without a word, so it hands the reason back.
fn why_not(when: When, why: String) -> Result<(), String> {
    match when {
        When::Once => Ok(()),
        When::Always => Err(why),
    }
}

/// Read this machine and work out whether a run can start: `Ok(Some(setup))`
/// when it can, `Ok(None)` when an unasked offer (`When::Once`) quietly does
/// not, and `Err(reason)` when a command the person typed (`When::Always`)
/// cannot, so that it never ends with no output. This is the whole of what
/// `COHORS_NO_TIPS` (`tips_off`) decides: it silences the offer, and nothing
/// else.
fn begin(
    mode: Mode,
    when: When,
    tips_off: bool,
    machine: impl FnOnce() -> Option<TipEnv>,
) -> Result<Option<Setup>, String> {
    match setup(mode, read_env(when, tips_off, machine)) {
        Ok(setup) => Ok(Some(setup)),
        Err(why) => why_not(when, why).map(|()| None),
    }
}

/// How a run ends once the agents that were ticked have been tried. Each line
/// above already said what happened to each one; when a command the person typed
/// (`When::Always`) left any of them unchanged it also says so as an error, so
/// its exit code is non-zero and a script can tell. An offer made in passing
/// (`When::Once`) never fails the command that asked.
fn finish(when: When, failed: &[&str]) -> Result<(), String> {
    if failed.is_empty() || when == When::Once {
        return Ok(());
    }
    let names = failed.join(", ");
    Err(format!(
        "cohors could not change {names}. The line under each says how to do it by hand."
    ))
}

/// Offer to connect the agents on this machine, and connect the ones the
/// person ticks. A failure while connecting is reported in a line and never
/// stops the command that asked from trying the rest. `Err` is only for a run
/// that could not even start, or left an agent unchanged, when it was asked for
/// (`When::Always`): the reason, for the caller to say. The first-run offer
/// (`When::Once`) is always `Ok`.
pub fn offer(when: When, color: bool) -> Result<(), String> {
    run(Mode::Add, when, color)
}

/// `cohors connect --remove`: list the agents that have cohors, and take it out
/// of the ones the person ticks. `Err` is why it could not start.
pub fn remove(color: bool) -> Result<(), String> {
    run(Mode::Remove, When::Always, color)
}

fn run(mode: Mode, when: When, color: bool) -> Result<(), String> {
    // Away from a terminal there is nothing to tick. `cohors connect` says so
    // before it gets here; `cohors init` in a script stays quiet.
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        return Ok(());
    }
    let Some(Setup {
        machine,
        cohors,
        marker,
    }) = begin(
        mode,
        when,
        cohors_fleet::tips::tips_off(),
        TipEnv::of_this_machine,
    )?
    else {
        // An unasked offer that cannot start says nothing.
        return Ok(());
    };
    if mode == Mode::Add && when == When::Once && marker.as_ref().is_some_and(|m| m.exists()) {
        return Ok(());
    }
    let listed = entries(&machine, &cohors, mode);
    let ready = listed
        .iter()
        .filter(|e| matches!(e.state, State::Ready(_)))
        .count();
    if ready == 0 {
        // Asked for by name, it says why there is nothing to pick; a setup
        // that asks in passing says nothing.
        if when == When::Always {
            println!(
                "\n  {}",
                dim(
                    color,
                    match mode {
                        Mode::Add =>
                            "No agent to connect: none is installed, or each has cohors already.",
                        Mode::Remove => "No agent has cohors connected.",
                    }
                )
            );
        }
        return Ok(());
    }
    if mode == Mode::Add
        && let Some(marker) = &marker
    {
        if let Some(dir) = marker.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(marker, "");
    }

    // Nothing is ticked to start with: the person chooses.
    let mut picker = pick::Picker::new(rows(&listed, &machine.home)).noun("agent");
    let count = super::plural(ready, "AI agent", "AI agents");
    let head = || match mode {
        Mode::Add => super::masthead(
            &format!("{count} can ask about your repositories"),
            "connect them to cohors",
            color,
        ),
        Mode::Remove => super::masthead(
            &format!("{count} with cohors connected"),
            "take it out of the ones you tick",
            color,
        ),
    };
    let labels = match mode {
        Mode::Add => LIST,
        Mode::Remove => REMOVE_LIST,
    };
    let chosen = if color {
        pick::run_full(&mut picker, &head, labels)
    } else {
        print!(
            "\n{}",
            super::section(
                match mode {
                    Mode::Add => "connect your AI agents",
                    Mode::Remove => "disconnect your AI agents",
                },
                labels.note,
                color
            )
        );
        pick::run(&mut picker, color, "")
    };
    let chosen = match chosen {
        Ok(Some(chosen)) => chosen,
        Ok(None) => {
            println!(
                "\n  {}",
                dim(
                    color,
                    match mode {
                        Mode::Add => "No agents connected. `cohors connect` offers this again.",
                        Mode::Remove => "Nothing was changed.",
                    }
                )
            );
            println!("  {}", dim(color, REMOVE_HINT));
            return Ok(());
        }
        Err(e) => {
            // Asked for by name, a list that cannot be shown is an error with
            // an exit code; an offer made in passing only mentions it.
            let why = format!("could not show the list of agents: {e}");
            return match when {
                When::Always => Err(format!("cohors {why}")),
                When::Once => {
                    println!("\n  Cohors {why}.");
                    Ok(())
                }
            };
        }
    };

    print!(
        "\n{}",
        super::section(
            "agents",
            match mode {
                Mode::Add => "connected",
                Mode::Remove => "disconnected",
            },
            color
        )
    );
    // The agents that were ticked and could not be changed.
    let mut failed: Vec<&str> = Vec::new();
    for entry in listed.iter().filter(|e| chosen.iter().any(|c| c == e.name)) {
        let State::Ready(agent) = &entry.state else {
            continue;
        };
        match apply(agent, &cohors, &machine.home) {
            Ok(_) => println!(
                "  {} {}",
                sgr(color, "38;2;120;190;130", "\u{2713}"),
                agent.name
            ),
            Err(why) => {
                failed.push(agent.name);
                println!(
                    "  {} {}: {why}",
                    sgr(color, "38;2;214;96;84", "\u{2717}"),
                    agent.name
                );
                println!(
                    "    {}",
                    dim(color, &format!("by hand: {}", by_hand(agent, &cohors)))
                );
            }
        }
    }
    // The closing hints say what to do next, which only makes sense when
    // something changed: each agent that failed has already said so.
    let changed = chosen.len() > failed.len();
    match mode {
        Mode::Add if changed => {
            println!(
                "\n  {}",
                dim(
                    color,
                    "Start a new session in any of them and ask what your agents left behind. They can look, not change anything."
                )
            );
            println!("  {}", dim(color, REMOVE_HINT));
        }
        Mode::Remove if changed => println!(
            "\n  {}",
            dim(color, "cohors connect puts it back whenever you like.")
        ),
        _ => {}
    }
    finish(when, &failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(dir: &Path) -> Machine {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        Machine {
            home: dir.to_path_buf(),
            path: bin.into_os_string(),
            claude: Claude::NotInstalled,
        }
    }

    fn install(m: &Machine, program: &str) {
        let bin = PathBuf::from(&m.path).join(program);
        std::fs::write(bin, "").unwrap();
    }

    fn ready(list: &[Entry]) -> Vec<&Agent> {
        list.iter()
            .filter_map(|e| match &e.state {
                State::Ready(a) => Some(a),
                State::Unavailable(_) => None,
            })
            .collect()
    }

    #[test]
    fn each_installed_agent_is_offered_with_its_own_command_and_full_path() {
        let tmp = tempfile::tempdir().unwrap();
        let mut m = machine(tmp.path());
        m.claude = Claude::Installed {
            program: "claude".into(),
            connected: Some(false),
        };
        for p in ["codex", "gemini", "code"] {
            install(&m, p);
        }
        std::fs::create_dir_all(tmp.path().join(".cursor")).unwrap();
        let found = agents(&m, Path::new("/opt/bin/cohors"));
        let names: Vec<&str> = found.iter().map(|a| a.name).collect();
        assert_eq!(
            names,
            ["Claude Code", "Codex", "Gemini CLI", "VS Code", "Cursor"]
        );
        let line = |i: usize| by_hand(&found[i], Path::new("/opt/bin/cohors"));
        assert_eq!(
            line(0),
            "claude mcp add --scope user cohors -- /opt/bin/cohors mcp"
        );
        // The program by its own name: where it was found is not what a
        // person types.
        assert!(line(1).starts_with("codex mcp add cohors -- /opt/bin/cohors mcp"));
        assert!(line(2).starts_with("gemini mcp add -s user cohors /opt/bin/cohors mcp"));
        let How::Command { args, .. } = &found[3].how else {
            panic!("VS Code runs a command")
        };
        let server: serde_json::Value = serde_json::from_str(&args[1]).unwrap();
        assert_eq!(args[0], "--add-mcp");
        assert_eq!(server["name"], "cohors");
        assert_eq!(server["command"], "/opt/bin/cohors");
        assert_eq!(server["args"][0], "mcp");
        assert_eq!(found[4].how, How::File(tmp.path().join(".cursor/mcp.json")));
        // Read-only: nothing turns on writes or runs.
        assert!(
            found
                .iter()
                .all(|a| !format!("{:?}", a.how).contains("--allow"))
        );
    }

    /// Every agent cohors knows is on the list, installed or not, so the list
    /// reads the same everywhere; one that is not installed says so and cannot
    /// be ticked.
    #[test]
    fn every_agent_is_listed_and_one_that_is_not_installed_says_so_and_is_locked() {
        let tmp = tempfile::tempdir().unwrap();
        let m = machine(tmp.path());
        install(&m, "codex");
        let list = entries(&m, Path::new("/c"), Mode::Add);
        let names: Vec<&str> = list.iter().map(|e| e.name).collect();
        assert_eq!(
            names,
            [
                "Claude Code",
                "Codex",
                "Gemini CLI",
                "VS Code",
                "Cursor",
                "Windsurf"
            ]
        );
        assert_eq!(ready(&list).len(), 1);
        let rows = rows(&list, tmp.path());
        for (row, entry) in rows.iter().zip(&list) {
            match entry.name {
                "Codex" => assert!(!row.locked && row.note.starts_with("codex mcp"), "{row:?}"),
                _ => assert!(row.locked && row.note == "not installed", "{row:?}"),
            }
        }
    }

    #[test]
    fn nothing_is_ticked_to_start_with() {
        let tmp = tempfile::tempdir().unwrap();
        let mut m = machine(tmp.path());
        m.claude = Claude::Installed {
            program: "claude".into(),
            connected: Some(false),
        };
        install(&m, "codex");
        std::fs::create_dir_all(tmp.path().join(".cursor")).unwrap();
        let list = entries(&m, Path::new("/c"), Mode::Add);
        assert_eq!(ready(&list).len(), 3);
        let picker = pick::Picker::new(rows(&list, tmp.path()));
        assert!(
            picker.chosen().is_empty(),
            "no agent is ticked until the person ticks it"
        );
    }

    #[test]
    fn an_agent_that_already_has_cohors_is_not_offered_and_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let m = machine(tmp.path());
        install(&m, "codex");
        std::fs::create_dir_all(tmp.path().join(".codex")).unwrap();
        std::fs::write(
            tmp.path().join(".codex/config.toml"),
            "[mcp_servers.cohors]\ncommand = \"cohors\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join(".cursor")).unwrap();
        std::fs::write(
            tmp.path().join(".cursor/mcp.json"),
            r#"{"mcpServers":{"cohors":{}}}"#,
        )
        .unwrap();
        assert!(agents(&m, Path::new("/c")).is_empty());
        let list = entries(&m, Path::new("/c"), Mode::Add);
        let why = |name: &str| match &list.iter().find(|e| e.name == name).unwrap().state {
            State::Unavailable(why) => *why,
            State::Ready(_) => "ready",
        };
        assert_eq!(why("Codex"), "already connected");
        assert_eq!(why("Cursor"), "already connected");
        assert_eq!(why("Windsurf"), "not installed");
    }

    #[test]
    fn claude_whose_settings_could_not_be_read_is_not_assumed_either_way() {
        let tmp = tempfile::tempdir().unwrap();
        let mut m = machine(tmp.path());
        m.claude = Claude::Installed {
            program: "claude".into(),
            connected: None,
        };
        for mode in [Mode::Add, Mode::Remove] {
            let list = entries(&m, Path::new("/c"), mode);
            assert_eq!(
                list[0].state,
                State::Unavailable("its settings could not be read")
            );
        }
    }

    #[test]
    fn a_settings_file_gains_cohors_and_keeps_everything_else() {
        let added = add_server(
            Some(r#"{"theme":"dark","mcpServers":{"other":{"command":"x"}}}"#),
            "/c",
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&added).unwrap();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(v["mcpServers"]["cohors"]["command"], "/c");
        assert_eq!(v["mcpServers"]["cohors"]["args"][0], "mcp");
        // No file, or an empty one, starts fresh.
        assert!(add_server(None, "/c").unwrap().contains("\"cohors\""));
        assert!(add_server(Some("  "), "/c").unwrap().contains("\"cohors\""));
        // A file that is not a JSON object is left alone.
        assert!(add_server(Some("{ nope"), "/c").is_err());
        assert!(add_server(Some("[1]"), "/c").is_err());
        assert!(add_server(Some(r#"{"mcpServers":[]}"#), "/c").is_err());
    }

    #[test]
    fn a_file_agent_is_connected_with_a_backup_of_the_old_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("mcp.json");
        std::fs::write(&file, r#"{"mcpServers":{}}"#).unwrap();
        let agent = Agent {
            name: "Cursor",
            how: How::File(file.clone()),
            removes: false,
        };
        assert_eq!(
            apply(&agent, Path::new("/c"), tmp.path()),
            Ok("added".into())
        );
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("\"cohors\"")
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("mcp.json.bak")).unwrap(),
            r#"{"mcpServers":{}}"#
        );
    }

    // ── taking cohors out again ──────────────────────────────────────────────

    #[test]
    fn a_settings_file_loses_only_the_cohors_entry() {
        let text = r#"{"theme":"dark","mcpServers":{"other":{"command":"x"},"cohors":{"command":"/c","args":["mcp"]}}}"#;
        let removed = remove_server(text).unwrap().unwrap();
        let v: serde_json::Value = serde_json::from_str(&removed).unwrap();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert!(v["mcpServers"].get("cohors").is_none());
        // VS Code keeps its servers under `servers`.
        let vs = remove_server(r#"{"servers":{"cohors":{},"keep":{}},"inputs":[]}"#)
            .unwrap()
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&vs).unwrap();
        assert!(v["servers"].get("cohors").is_none() && v["servers"].get("keep").is_some());
        assert_eq!(v["inputs"], serde_json::json!([]));
        // Nothing to remove is not an error and writes nothing.
        assert_eq!(remove_server(r#"{"mcpServers":{"other":{}}}"#), Ok(None));
        assert_eq!(remove_server("{}"), Ok(None));
        // A file that is not a JSON object is left alone.
        assert!(remove_server("{ nope").is_err());
        assert!(remove_server("[1]").is_err());
    }

    #[test]
    fn removing_from_a_file_agent_keeps_a_backup_and_leaves_the_others() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("mcp.json");
        let old = r#"{"mcpServers":{"cohors":{"command":"/c"},"other":{"command":"x"}}}"#;
        std::fs::write(&file, old).unwrap();
        let agent = Agent {
            name: "Cursor",
            how: How::File(file.clone()),
            removes: true,
        };
        assert_eq!(
            apply(&agent, Path::new("/c"), tmp.path()),
            Ok("removed".into())
        );
        let now: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert!(now["mcpServers"].get("cohors").is_none());
        assert_eq!(now["mcpServers"]["other"]["command"], "x");
        // The old file is kept, as `add_server` keeps it.
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("mcp.json.bak")).unwrap(),
            old
        );
        // Again: it is not there, nothing is written, and the backup is not
        // replaced by the already-clean file.
        assert_eq!(
            apply(&agent, Path::new("/c"), tmp.path()),
            Ok("was not in it".into())
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("mcp.json.bak")).unwrap(),
            old
        );
    }

    #[test]
    fn the_remove_list_is_the_agents_that_have_cohors() {
        let tmp = tempfile::tempdir().unwrap();
        let mut m = machine(tmp.path());
        m.claude = Claude::Installed {
            program: "/home/me/.claude/local/claude".into(),
            connected: Some(true),
        };
        install(&m, "codex");
        std::fs::create_dir_all(tmp.path().join(".cursor")).unwrap();
        std::fs::write(
            tmp.path().join(".cursor/mcp.json"),
            r#"{"mcpServers":{"cohors":{}}}"#,
        )
        .unwrap();
        let list = entries(&m, Path::new("/c"), Mode::Remove);
        let who: Vec<&str> = ready(&list).iter().map(|a| a.name).collect();
        assert_eq!(who, ["Claude Code", "Cursor"]);
        let claude = ready(&list)[0];
        assert!(claude.removes);
        // Its own command, named plainly: never the folder it was found in.
        assert_eq!(claude.note(tmp.path()), "claude mcp remove");
        assert_eq!(
            by_hand(claude, Path::new("/c")),
            "claude mcp remove --scope user cohors"
        );
        let cursor = ready(&list)[1];
        assert_eq!(cursor.note(tmp.path()), "removes from ~/.cursor/mcp.json");
        // Codex is installed but has none of cohors in it.
        assert!(matches!(
            list[1].state,
            State::Unavailable("cohors is not in it")
        ));
        // Nothing is pre-ticked here either.
        assert!(
            pick::Picker::new(rows(&list, tmp.path()))
                .chosen()
                .is_empty()
        );
    }

    #[test]
    fn the_offer_says_how_to_undo_it() {
        assert!(REMOVE_HINT.contains("cohors connect --remove"));
    }

    // ── errors never name an internal path ───────────────────────────────────

    #[test]
    fn an_error_names_the_program_not_the_folder_an_installer_put_it_in() {
        let home = Path::new("/Users/ada");
        let program = "/Users/ada/.claude/shims/claude";
        let said = plain_error(
            "/Users/ada/.claude/shims/claude: line 3: exec: /Users/ada/.claude/local/node_modules/.bin/claude: not found (see /Users/ada/notes)",
            program,
            home,
        );
        assert!(!said.contains("shims"), "{said}");
        assert!(!said.contains(".claude"), "{said}");
        assert_eq!(
            said,
            "claude: line 3: exec: claude: not found (see ~/notes)"
        );
        // A plain message is left as it was.
        assert_eq!(
            plain_error("unknown option --scope", "claude", home),
            "unknown option --scope"
        );
    }

    #[test]
    fn a_program_that_will_not_start_is_reported_without_its_path() {
        let tmp = tempfile::tempdir().unwrap();
        let program = tmp.path().join(".claude/shims/claude");
        let agent = Agent {
            name: "Claude Code",
            how: How::Command {
                program: program.display().to_string(),
                args: strings(&["mcp", "add"]),
            },
            removes: false,
        };
        let why = apply(&agent, Path::new("/c"), tmp.path()).unwrap_err();
        assert!(!why.contains("shims"), "{why}");
        assert!(!why.contains(&tmp.path().display().to_string()), "{why}");
        assert!(why.contains("claude"), "{why}");
        // And the hand-written line names the program, not where it hides.
        assert!(by_hand(&agent, Path::new("/c")).starts_with("claude mcp add"));
    }

    /// A tips environment over a temporary folder: no agent installed, and
    /// `cohors` as the program to register (or none).
    fn tip_env(dir: &Path, cohors: Option<&str>) -> TipEnv {
        TipEnv {
            home: dir.to_path_buf(),
            path: std::ffi::OsString::new(),
            cache_dir: Some(dir.join("cache")),
            claude_dir: dir.join(".claude"),
            claude_json: dir.join(".claude.json"),
            app_dirs: Vec::new(),
            cohors: cohors.map(PathBuf::from),
        }
    }

    /// `COHORS_NO_TIPS` silences what is offered unasked, but not a command the
    /// person typed: `cohors connect --remove` has to work for someone who
    /// turned the tips off.
    #[test]
    fn the_tips_switch_silences_the_first_run_offer_and_not_the_command() {
        let tmp = tempfile::tempdir().unwrap();
        let read = || Some(tip_env(tmp.path(), Some("/opt/bin/cohors")));
        // Tips off: the unasked offer reads nothing, the asked-for command does.
        assert!(read_env(When::Once, true, read).is_none());
        assert!(read_env(When::Always, true, read).is_some());
        // Tips on: both read the machine.
        assert!(read_env(When::Once, false, read).is_some());
        assert!(read_env(When::Always, false, read).is_some());
        // And when the switch says no, the machine is not even looked at.
        let never = || -> Option<TipEnv> { panic!("the tips are off: nothing is read") };
        assert!(read_env(When::Once, true, never).is_none());
    }

    /// With `COHORS_NO_TIPS` set and nothing to read, `cohors connect` and
    /// `cohors connect --remove` end with a reason, not with no output.
    #[test]
    fn a_command_that_cannot_start_says_why_and_the_first_run_offer_stays_quiet() {
        for mode in [Mode::Add, Mode::Remove] {
            // No home folder: tips off, or not.
            let env = read_env(When::Always, true, || None);
            let why = setup(mode, env).err().expect("no home folder, no setup");
            assert!(why.contains("home folder"), "{why}");
            assert_eq!(why_not(When::Always, why.clone()), Err(why.clone()));
            assert_eq!(why_not(When::Once, why), Ok(()));
        }

        // Tips off and no way to tell where cohors itself is: putting cohors in
        // has nothing to register, and says so.
        let tmp = tempfile::tempdir().unwrap();
        let env = read_env(When::Always, true, || Some(tip_env(tmp.path(), None)));
        let why = setup(Mode::Add, env).err().expect("nothing to register");
        assert!(why.contains("its own program"), "{why}");
        assert_eq!(why_not(When::Always, why.clone()), Err(why.clone()));
        assert_eq!(why_not(When::Once, why), Ok(()));
    }

    /// The whole of what a run decides before it lists anything, with
    /// `COHORS_NO_TIPS` set: a command that was typed starts, or says why not,
    /// in both directions; the unasked offer is quiet.
    #[test]
    fn with_the_tips_off_a_typed_command_starts_or_explains_and_the_offer_is_quiet() {
        let tmp = tempfile::tempdir().unwrap();
        let never = || -> Option<TipEnv> { panic!("the tips are off: nothing is read") };
        let no_program = || Some(tip_env(tmp.path(), None));
        let with_program = || Some(tip_env(tmp.path(), Some("/opt/bin/cohors")));

        for mode in [Mode::Add, Mode::Remove] {
            // Nothing to read: both directions explain, in words about the
            // home folder, and neither is silent.
            let why = begin(mode, When::Always, true, || None)
                .err()
                .expect("no home folder, no run");
            assert!(why.contains("home folder"), "{why}");
            // The offer made in passing says nothing, whatever the reason; with
            // the tips off it does not even look.
            assert!(begin(mode, When::Once, true, never).unwrap().is_none());
            assert!(begin(mode, When::Once, false, || None).unwrap().is_none());
            // With a program to register, a typed command starts, tips off or on.
            assert!(
                begin(mode, When::Always, true, with_program)
                    .unwrap()
                    .is_some()
            );
            assert!(
                begin(mode, When::Always, false, with_program)
                    .unwrap()
                    .is_some()
            );
        }

        // Putting cohors in has nothing to register without its program, and
        // says so; taking it out needs none and starts.
        let why = begin(Mode::Add, When::Always, true, no_program)
            .err()
            .expect("nothing to register");
        assert!(why.contains("its own program"), "{why}");
        assert!(
            begin(Mode::Remove, When::Always, true, no_program)
                .unwrap()
                .is_some()
        );
        // And the unasked offer in that state is quiet.
        assert!(
            begin(Mode::Add, When::Once, false, no_program)
                .unwrap()
                .is_none()
        );
    }

    /// A ticked agent that could not be changed fails a command that was typed,
    /// naming each, so the exit code can tell; an offer made in passing never
    /// fails the command that asked.
    #[test]
    fn an_agent_left_unchanged_fails_the_typed_command_and_not_the_offer() {
        assert_eq!(finish(When::Always, &[]), Ok(()));
        assert_eq!(finish(When::Once, &[]), Ok(()));
        let why = finish(When::Always, &["Cursor", "Codex"]).unwrap_err();
        assert!(why.contains("Cursor, Codex"), "{why}");
        assert!(why.contains("by hand"), "{why}");
        assert_eq!(finish(When::Once, &["Cursor"]), Ok(()));
    }

    /// Taking cohors out needs no path to cohors, so it still works without one;
    /// putting it in works with one.
    #[test]
    fn removing_needs_no_program_path_and_adding_needs_one() {
        let tmp = tempfile::tempdir().unwrap();
        let removing = setup(Mode::Remove, Some(tip_env(tmp.path(), None))).unwrap();
        assert_eq!(removing.cohors, PathBuf::new());
        assert_eq!(removing.machine.home, tmp.path());

        let adding = setup(
            Mode::Add,
            Some(tip_env(tmp.path(), Some("/opt/bin/cohors"))),
        )
        .unwrap();
        assert_eq!(adding.cohors, Path::new("/opt/bin/cohors"));
        // The marker that keeps the first-run offer from asking twice.
        assert_eq!(adding.marker, Some(tmp.path().join("cache").join(ASKED)));
    }
}
