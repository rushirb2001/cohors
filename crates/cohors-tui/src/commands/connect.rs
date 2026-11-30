//! Connecting cohors to the AI agents on this machine, so a person can ask
//! any of them about their repositories without setting anything up by hand.
//!
//! cohors finds the agents that are installed and do not have cohors yet
//! (Claude Code, Codex, Gemini CLI, VS Code, Cursor, Windsurf) and lists them
//! as a tick-box list, all ticked; the person keeps one, some or all. Each
//! ticked agent is registered the way that agent documents: its own
//! `mcp add` command where it has one, otherwise one entry added to its MCP
//! settings file (the old file kept as `.bak`). The server registered is
//! read-only: no write or run flags.
//!
//! `cohors init` asks every time it runs; the first plain `cohors` asks once,
//! and a marker in the cache folder keeps it from asking again whatever the
//! answer was. Nothing is asked away from a terminal.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use super::{dim, pick, sgr};

/// The marker that says the first run has asked.
const ASKED: &str = "agents-offered";

/// When the offer is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// `cohors init`: whenever an agent does not have cohors yet.
    Always,
    /// The first plain `cohors`: once, ever.
    Once,
}

/// How an agent is told about cohors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum How {
    /// Run its own command.
    Command { program: String, args: Vec<String> },
    /// Add a server to its MCP settings file, under `mcpServers`.
    File(PathBuf),
}

/// One agent that can be connected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub name: &'static str,
    pub how: How,
}

impl Agent {
    /// What the list says beside the name: the command it runs, or the file
    /// it adds to.
    pub fn note(&self, home: &Path) -> String {
        match &self.how {
            How::Command { program, args } => {
                let program = Path::new(program)
                    .file_name()
                    .map_or(program.clone(), |n| n.to_string_lossy().into_owned());
                // The command's name, not its arguments (VS Code's is JSON).
                let words: Vec<&str> = args
                    .iter()
                    .take(2)
                    .map(String::as_str)
                    .take_while(|a| !a.starts_with('{'))
                    .collect();
                format!("{program} {}", words.join(" "))
            }
            How::File(file) => format!("adds to {}", tilde(file, home)),
        }
    }
}

/// Where cohors looks: the home folder and the program search path.
pub struct Machine {
    pub home: PathBuf,
    pub path: std::ffi::OsString,
    /// Claude Code's program, when it is installed and does not have cohors
    /// (from the setup tips, which read its settings carefully).
    pub claude: Option<String>,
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

/// The agents on `machine` that could be connected to `cohors` (an absolute
/// path) and are not yet, in a fixed order.
pub fn agents(machine: &Machine, cohors: &Path) -> Vec<Agent> {
    let exe = cohors.display().to_string();
    let home = &machine.home;
    let mut found = Vec::new();
    if let Some(claude) = &machine.claude {
        found.push(Agent {
            name: "Claude Code",
            how: How::Command {
                program: claude.clone(),
                args: strings(&["mcp", "add", "--scope", "user", "cohors", "--", &exe, "mcp"]),
            },
        });
    }
    if let Some(codex) = on_path("codex", &machine.path)
        && !names_cohors(&home.join(".codex/config.toml"), "[mcp_servers.cohors]")
    {
        found.push(Agent {
            name: "Codex",
            how: How::Command {
                program: codex.display().to_string(),
                args: strings(&["mcp", "add", "cohors", "--", &exe, "mcp"]),
            },
        });
    }
    if let Some(gemini) = on_path("gemini", &machine.path)
        && !names_cohors(&home.join(".gemini/settings.json"), "\"cohors\"")
    {
        found.push(Agent {
            name: "Gemini CLI",
            how: How::Command {
                program: gemini.display().to_string(),
                args: strings(&["mcp", "add", "-s", "user", "cohors", &exe, "mcp"]),
            },
        });
    }
    if let Some(code) = on_path("code", &machine.path)
        && !names_cohors(&vscode_user(home).join("mcp.json"), "\"cohors\"")
    {
        let server = serde_json::json!({ "name": "cohors", "command": exe, "args": ["mcp"] });
        found.push(Agent {
            name: "VS Code",
            how: How::Command {
                program: code.display().to_string(),
                args: vec!["--add-mcp".into(), server.to_string()],
            },
        });
    }
    for (name, folder, file) in [
        ("Cursor", ".cursor", "mcp.json"),
        ("Windsurf", ".codeium/windsurf", "mcp_config.json"),
    ] {
        let folder = home.join(folder);
        let file = folder.join(file);
        if folder.is_dir() && !names_cohors(&file, "\"cohors\"") {
            found.push(Agent {
                name,
                how: How::File(file),
            });
        }
    }
    found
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

/// Connect one agent. `Ok` with what was done, or `Err` with why not.
fn connect(agent: &Agent, cohors: &Path) -> Result<String, String> {
    match &agent.how {
        How::Command { program, args } => {
            let out = std::process::Command::new(program)
                .args(args)
                .output()
                .map_err(|e| format!("could not start it ({e})"))?;
            if out.status.success() {
                Ok("added".into())
            } else {
                let err = String::from_utf8_lossy(&out.stderr);
                let line = err.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                Err(format!("it said: {}", line.trim()))
            }
        }
        How::File(file) => {
            let old = std::fs::read_to_string(file).ok();
            let new = add_server(old.as_deref(), &cohors.display().to_string())?;
            if old.is_some() {
                let mut bak = file.clone().into_os_string();
                bak.push(".bak");
                std::fs::copy(file, &bak).map_err(|e| format!("could not keep a backup ({e})"))?;
            }
            std::fs::write(file, new).map_err(|e| format!("could not write it ({e})"))?;
            Ok("added".into())
        }
    }
}

/// What a person types to do it themselves.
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
            std::iter::once(program.as_str())
                .chain(args.iter().map(String::as_str))
                .map(quote)
                .collect::<Vec<_>>()
                .join(" ")
        }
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

/// Offer to connect the agents on this machine, and connect the ones the
/// person keeps ticked. Every failure is reported in a line and never stops
/// the command that asked.
pub fn offer(when: When, color: bool) {
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        return;
    }
    let Some(env) = cohors_fleet::tips::TipEnv::from_env() else {
        return;
    };
    let marker = env.cache_dir.as_ref().map(|dir| dir.join(ASKED));
    if when == When::Once && marker.as_ref().is_some_and(|m| m.exists()) {
        return;
    }
    let Some(cohors) = env.cohors.clone() else {
        return;
    };
    // Claude Code only when its settings say for sure that cohors is not
    // there: a question that might be wrong is worse than none.
    let claude = cohors_fleet::tips::detect(&env)
        .claude
        .filter(|c| c.has_cohors == Some(false))
        .map(|c| c.cli);
    let machine = Machine {
        home: env.home.clone(),
        path: env.path.clone(),
        claude,
    };
    let found = agents(&machine, &cohors);
    if found.is_empty() {
        return;
    }
    if let Some(marker) = &marker {
        if let Some(dir) = marker.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(marker, "");
    }

    let rows = found
        .iter()
        .map(|a| pick::Row {
            label: a.name.to_string(),
            note: a.note(&machine.home),
            on: true,
        })
        .collect();
    let mut picker = pick::Picker::new(rows);
    let count = super::plural(found.len(), "AI agent", "AI agents");
    let head = || {
        super::masthead(
            &format!("{count} can ask about your repositories"),
            "connect them to cohors",
            color,
        )
    };
    let chosen = if color {
        pick::run_full(&mut picker, &head, LIST)
    } else {
        print!(
            "\n{}",
            super::section(
                "connect your AI agents",
                "each can then ask cohors, read-only",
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
                    "No agents connected. `cohors init` offers this again."
                )
            );
            return;
        }
        Err(e) => {
            println!("\n  Could not show the list of agents: {e}");
            return;
        }
    };

    print!(
        "\n{}",
        super::section(
            "agents",
            &super::plural(chosen.len(), "connected", "connected"),
            color
        )
    );
    for agent in found.iter().filter(|a| chosen.iter().any(|c| c == a.name)) {
        match connect(agent, &cohors) {
            Ok(_) => println!(
                "  {} {}",
                sgr(color, "38;2;120;190;130", "\u{2713}"),
                agent.name
            ),
            Err(why) => {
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
    println!(
        "\n  {}",
        dim(
            color,
            "Start a new session in any of them and ask what your agents left behind. They can look, not change anything."
        )
    );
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
            claude: None,
        }
    }

    fn install(m: &Machine, program: &str) {
        let bin = PathBuf::from(&m.path).join(program);
        std::fs::write(bin, "").unwrap();
    }

    #[test]
    fn each_installed_agent_is_offered_with_its_own_command_and_full_path() {
        let tmp = tempfile::tempdir().unwrap();
        let mut m = machine(tmp.path());
        m.claude = Some("claude".into());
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
        assert!(line(1).ends_with("codex mcp add cohors -- /opt/bin/cohors mcp"));
        assert!(line(2).ends_with("gemini mcp add -s user cohors /opt/bin/cohors mcp"));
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

    #[test]
    fn an_agent_that_already_has_cohors_is_not_offered() {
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
        };
        assert_eq!(connect(&agent, Path::new("/c")), Ok("added".into()));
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
}
