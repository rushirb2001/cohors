//! Where the person is, and how to open a new tab there that runs a command.
//!
//! A hand-back ([`cohors_core::handback`]) reopens an agent's conversation, and
//! it should open where the person already is: a new tab in the terminal app
//! they are using, not a window in some other app. This module is the terminal
//! side of that:
//!
//! - [`detect`] reads the environment (`TERM_PROGRAM` and the variables each
//!   terminal sets) and says which [`Launcher`] applies. It is a pure function
//!   of an environment map, so every case is unit-tested.
//! - [`invocation`] turns a launcher and a [`Job`] into the process to spawn,
//!   also pure (and tested), so what would be run is checked without opening
//!   anything.
//! - [`open`] spawns it, and [`copy`] puts text on the clipboard. Those two are
//!   thin shells around a `Command` and are not tested by design: a test must
//!   never open a real person's terminal windows.
//!
//! # No shell string with someone else's words in it
//!
//! Where the terminal takes an argument list (WezTerm, kitty) the runner is
//! started with exactly that: the request is one argument and no shell exists
//! to read it. Where the terminal can only be TYPED into (Apple Terminal,
//! iTerm, cmux) the line typed carries only values cohors made (the folder, the
//! runner, a session id and the path of a file cohors wrote the request to);
//! the shell reads the request from the file as one quoted word, so its text can
//! never be interpreted. Everywhere else the command is copied for the person
//! to paste, and cohors says so.

use std::collections::HashMap;
use std::io::Write;
use std::process::{Command, Stdio};

/// The environment, as a map (so detection can be tested with made-up ones).
pub type Env = HashMap<String, String>;

/// The real environment.
pub fn current_env() -> Env {
    std::env::vars().collect()
}

/// Where the person is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Launcher {
    /// macOS Terminal.app.
    AppleTerminal,
    ITerm,
    WezTerm,
    Kitty,
    Cmux,
    /// VS Code's integrated terminal (or a fork that reports itself the same
    /// way). The editor extension opens terminals there; this prints and
    /// copies.
    VsCode,
    /// Ghostty: it has no command that opens a tab running a command that
    /// could be verified, so it is copied rather than guessed at.
    Ghostty,
    /// Connected over ssh: a window opened here would appear on the other
    /// machine's screen.
    Remote,
    /// A terminal cohors does not know how to open a tab in.
    Other,
}

/// How a launcher gets a command running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mechanism {
    /// The terminal takes the program and its arguments: no shell involved.
    Argv,
    /// The terminal is typed into: a line is sent to a new shell.
    TypedLine,
    /// Nothing is opened; the command is copied.
    Copy,
}

/// What opening does, for the confirmation's "Opens in" line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Way {
    /// Opens `0`, e.g. `a new iTerm tab`.
    Opens(&'static str),
    /// Opens nothing; the command is copied, and `0` says why in a clause
    /// that follows "cohors cannot open a tab here: ".
    Copies(&'static str),
}

impl Way {
    /// The line the confirmation shows after "Opens in".
    pub fn say(&self) -> String {
        match self {
            Way::Opens(place) => (*place).to_string(),
            Way::Copies(why) => format!("your clipboard ({why})"),
        }
    }
}

fn set(env: &Env, key: &str) -> bool {
    env.get(key).is_some_and(|v| !v.is_empty())
}

fn term_program(env: &Env) -> &str {
    env.get("TERM_PROGRAM").map(String::as_str).unwrap_or("")
}

/// Which launcher applies to this environment. The order matters: the app the
/// person is actually typing into wins, so VS Code's terminal is checked
/// before the terminal that started VS Code, and cmux (which reports itself as
/// Ghostty) before Ghostty.
pub fn detect(env: &Env) -> Launcher {
    let program = term_program(env);
    if program == "vscode" {
        Launcher::VsCode
    } else if set(env, "SSH_CONNECTION") || set(env, "SSH_CLIENT") || set(env, "SSH_TTY") {
        Launcher::Remote
    } else if ["CMUX_WORKSPACE_ID", "CMUX_SURFACE_ID", "CMUX_SOCKET_PATH"]
        .iter()
        .any(|key| set(env, key))
    {
        Launcher::Cmux
    } else if set(env, "WEZTERM_PANE") || program == "WezTerm" {
        Launcher::WezTerm
    } else if set(env, "KITTY_WINDOW_ID") {
        Launcher::Kitty
    } else if program == "iTerm.app" {
        Launcher::ITerm
    } else if program == "Apple_Terminal" {
        Launcher::AppleTerminal
    } else if program == "ghostty" || set(env, "GHOSTTY_RESOURCES_DIR") {
        Launcher::Ghostty
    } else {
        Launcher::Other
    }
}

impl Launcher {
    pub fn mechanism(self) -> Mechanism {
        match self {
            Launcher::WezTerm | Launcher::Kitty => Mechanism::Argv,
            Launcher::AppleTerminal | Launcher::ITerm | Launcher::Cmux => Mechanism::TypedLine,
            Launcher::VsCode | Launcher::Ghostty | Launcher::Remote | Launcher::Other => {
                Mechanism::Copy
            }
        }
    }

    /// What opening does here, in words.
    pub fn way(self) -> Way {
        match self {
            Launcher::AppleTerminal => Way::Opens("a new Terminal window"),
            Launcher::ITerm => Way::Opens("a new iTerm tab"),
            Launcher::WezTerm => Way::Opens("a new WezTerm tab"),
            Launcher::Kitty => Way::Opens("a new kitty tab"),
            Launcher::Cmux => Way::Opens("a new cmux workspace"),
            Launcher::VsCode => Way::Copies(
                "this is VS Code's terminal: the cohors extension opens one for you, or paste it here",
            ),
            Launcher::Ghostty => Way::Copies(
                "Ghostty has no command that opens a tab running one, so paste it in a new tab",
            ),
            Launcher::Remote => Way::Copies(
                "you are connected over ssh, so a window opened here would appear on the other machine",
            ),
            Launcher::Other => Way::Copies(
                "cohors does not know how to open a tab in this terminal, so paste it in a new one",
            ),
        }
    }
}

/// What to run in a new tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// The tab's name.
    pub title: String,
    /// The folder to start in.
    pub cwd: String,
    /// The program for a terminal that takes an argument list (the runner,
    /// as an absolute path when it was found) and its arguments.
    pub program: String,
    pub args: Vec<String>,
    /// The line to type for a terminal that is typed into, WITHOUT the move
    /// into the folder (for a terminal that has a folder option).
    pub typed: String,
    /// The same line preceded by the move into the folder.
    pub typed_in_folder: String,
}

/// A process to spawn: no shell, every word its own argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    pub program: String,
    pub args: Vec<String>,
}

fn words<const N: usize>(items: [&str; N]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// The AppleScript that opens a Terminal window running the line passed to
/// the script (`item 1 of argv`): the line is an argument, never part of the
/// script's text.
const TERMINAL_SCRIPT: [&str; 7] = [
    "on run argv",
    "set cmd to item 1 of argv",
    "tell application \"Terminal\"",
    "activate",
    "do script cmd",
    "end tell",
    "end run",
];

/// The same for iTerm: a new tab in the current window, or a new window when
/// there is none.
const ITERM_SCRIPT: [&str; 15] = [
    "on run argv",
    "set cmd to item 1 of argv",
    "tell application \"iTerm\"",
    "activate",
    "if (count of windows) = 0 then",
    "set w to (create window with default profile)",
    "tell current session of w to write text cmd",
    "else",
    "tell current window",
    "set t to (create tab with default profile)",
    "tell current session of t to write text cmd",
    "end tell",
    "end if",
    "end tell",
    "end run",
];

/// `osascript -e line -e line … <argument>`.
fn osascript(script: &[&str], argument: &str) -> Invocation {
    let mut args = Vec::new();
    for line in script {
        args.push("-e".to_string());
        args.push((*line).to_string());
    }
    args.push(argument.to_string());
    Invocation {
        program: "osascript".to_string(),
        args,
    }
}

/// The process that opens `job` in `launcher`, or `None` when the launcher
/// opens nothing (the command is copied instead).
pub fn invocation(launcher: Launcher, job: &Job, env: &Env) -> Option<Invocation> {
    match launcher {
        Launcher::AppleTerminal => Some(osascript(&TERMINAL_SCRIPT, &job.typed_in_folder)),
        Launcher::ITerm => Some(osascript(&ITERM_SCRIPT, &job.typed_in_folder)),
        Launcher::WezTerm => {
            // WezTerm sets the path of its own executable in every pane: that
            // is the one to call, whether or not it is on the PATH.
            let program = env
                .get("WEZTERM_EXECUTABLE")
                .filter(|p| !p.is_empty())
                .cloned()
                .unwrap_or_else(|| "wezterm".to_string());
            let mut args = words(["cli", "spawn", "--cwd"]);
            args.push(job.cwd.clone());
            args.push("--".to_string());
            args.push(job.program.clone());
            args.extend(job.args.iter().cloned());
            Some(Invocation { program, args })
        }
        Launcher::Kitty => {
            // Needs remote control (`allow_remote_control`); when it is off
            // kitty says so, the spawn fails and the command is copied.
            let mut args = words(["@", "launch", "--type=tab"]);
            args.push(format!("--tab-title={}", job.title));
            args.push(format!("--cwd={}", job.cwd));
            args.push(job.program.clone());
            args.extend(job.args.iter().cloned());
            Some(Invocation {
                program: "kitty".to_string(),
                args,
            })
        }
        Launcher::Cmux => {
            // cmux's own CLI, by the path cmux gives its terminals when it
            // has one, else from the PATH.
            let program = env
                .get("CMUX_BUNDLED_CLI_PATH")
                .filter(|p| !p.is_empty())
                .cloned()
                .unwrap_or_else(|| "cmux".to_string());
            let mut args = words(["new-workspace", "--name"]);
            args.push(job.title.clone());
            args.push("--cwd".to_string());
            args.push(job.cwd.clone());
            args.push("--command".to_string());
            args.push(job.typed.clone());
            args.extend(words(["--focus", "true"]));
            Some(Invocation { program, args })
        }
        Launcher::VsCode | Launcher::Ghostty | Launcher::Remote | Launcher::Other => None,
    }
}

/// The clipboard programs to try, in order, for this platform and
/// environment (`os` is `std::env::consts::OS`). Each is a program and its
/// arguments; the text goes to its standard input.
pub fn clipboard_tools(env: &Env, os: &str) -> Vec<Vec<&'static str>> {
    let mut tools: Vec<Vec<&'static str>> = Vec::new();
    match os {
        "macos" => tools.push(vec!["pbcopy"]),
        "windows" => tools.push(vec!["clip.exe"]),
        _ => {
            if set(env, "WAYLAND_DISPLAY") {
                tools.push(vec!["wl-copy"]);
            }
            if set(env, "DISPLAY") {
                tools.push(vec!["xclip", "-selection", "clipboard"]);
                tools.push(vec!["xsel", "--clipboard", "--input"]);
            }
            // Windows Subsystem for Linux reaches the Windows clipboard.
            if set(env, "WSL_DISTRO_NAME") {
                tools.push(vec!["clip.exe"]);
            }
        }
    }
    tools
}

/// How a hand-back came out, for the line that tells the person.
///
/// `Default` is "nothing happened": every field empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// What opened (`a new iTerm tab`), when something did.
    pub opened: Option<String>,
    /// What was put on the clipboard (`the command`, `the request`) and by
    /// which program, when something was.
    pub copied: Option<(String, String)>,
    /// Why nothing opened, when nothing did; or why a copy failed.
    pub note: Option<String>,
    /// A request the runner could not be given on its command line (it has no
    /// first-message argument cohors has checked) and that is NOT on the
    /// clipboard, because the clipboard holds the command or could not be
    /// reached. [`Outcome::say`] gives it in full, so it is never lost.
    pub unsent: Option<String>,
}

impl Outcome {
    /// One sentence for the person: exactly what happened.
    pub fn say(&self, label: &str) -> String {
        let mut parts: Vec<String> = Vec::new();
        match (&self.opened, &self.copied) {
            (Some(place), _) => parts.push(format!("opened {label} in {place}")),
            (None, Some((what, via))) => {
                parts.push(format!("copied {what} to the clipboard with {via}"))
            }
            (None, None) => parts.push("nothing was opened or copied".to_string()),
        }
        if self.opened.is_some()
            && let Some((what, via)) = &self.copied
        {
            parts.push(format!(
                "{what} is on the clipboard ({via}): paste it as its first message"
            ));
        }
        if let Some(note) = &self.note {
            parts.push(note.clone());
        }
        if let Some(request) = &self.unsent {
            parts.push(format!("once it is open, ask it: {request}"));
        }
        parts.join("; ")
    }
}

/// Put `text` on the clipboard: the platform's own program first, then the
/// library the dashboard's copy key uses. The program that did it, or why none
/// could.
pub fn copy(text: &str, env: &Env) -> Result<String, String> {
    for tool in clipboard_tools(env, std::env::consts::OS) {
        let (program, args) = tool.split_first().map_or(("", &[][..]), |(p, a)| (*p, a));
        let spawned = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = spawned else { continue };
        let wrote = child
            .stdin
            .take()
            .is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
        // The program reads to the end of its input: closing it (the drop above)
        // is what lets it finish.
        if child.wait().is_ok_and(|status| status.success()) && wrote {
            return Ok(program.to_string());
        }
    }
    crate::action::copy_to_clipboard(text)
        .map(|()| "the system clipboard".to_string())
        .map_err(|e| format!("no clipboard could be reached ({e})"))
}

/// Nothing was opened, so put `text` on the clipboard and say why. The
/// fallback of every launcher, and what an unsupported terminal does outright.
pub fn copy_instead(what: &str, text: &str, why: String, env: &Env) -> Outcome {
    match copy(text, env) {
        Ok(via) => Outcome {
            copied: Some((what.to_string(), via)),
            note: Some(why),
            ..Outcome::default()
        },
        Err(no_clipboard) => Outcome {
            note: Some(format!("{why}; {no_clipboard}")),
            ..Outcome::default()
        },
    }
}

/// Open `job` in `launcher`. Nothing here panics or fails the caller: a
/// launcher that cannot be started (the program is missing, kitty's remote
/// control is off, cmux is not answering) falls back to copying `fallback`
/// (the whole command, ready to paste) and says so in the [`Outcome`].
pub fn open(launcher: Launcher, job: &Job, fallback: &str, env: &Env) -> Outcome {
    let why = match invocation(launcher, job, env) {
        Some(run) => {
            let result = Command::new(&run.program)
                .args(&run.args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output();
            match result {
                Ok(out) if out.status.success() => {
                    return Outcome {
                        opened: match launcher.way() {
                            Way::Opens(place) => Some(place.to_string()),
                            Way::Copies(_) => None,
                        },
                        ..Outcome::default()
                    };
                }
                Ok(out) => {
                    let said = String::from_utf8_lossy(&out.stderr);
                    let said = cohors_core::handback::clean_name(said.trim());
                    if said.is_empty() {
                        format!("{} did not open it", run.program)
                    } else {
                        format!("{} did not open it ({said})", run.program)
                    }
                }
                Err(e) => format!("{} could not be started ({e})", run.program),
            }
        }
        None => match launcher.way() {
            Way::Copies(why) => why.to_string(),
            Way::Opens(_) => "it could not be opened".to_string(),
        },
    };
    copy_instead("the command", fallback, why, env)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Env {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn job() -> Job {
        Job {
            title: "Hand back: api/agent-a".to_string(),
            cwd: "/code/my api/.claude/worktrees/agent-a".to_string(),
            program: "/Users/me/.local/bin/claude".to_string(),
            args: vec![
                "--resume".to_string(),
                "3f2a9c1e-7b4d-4e8a-9c0f-1a2b3c4d5e6f".to_string(),
                "You left 4 uncommitted files. $(rm -rf ~)".to_string(),
            ],
            typed: "claude --resume '3f2a' \"$(cat '/tmp/r.md')\"".to_string(),
            typed_in_folder: "cd '/code/my api' && claude --resume '3f2a' \"$(cat '/tmp/r.md')\""
                .to_string(),
        }
    }

    #[test]
    fn each_terminal_is_told_apart_by_what_it_sets() {
        let cases: &[(&[(&str, &str)], Launcher)] = &[
            (
                &[("TERM_PROGRAM", "Apple_Terminal")],
                Launcher::AppleTerminal,
            ),
            (
                &[
                    ("TERM_PROGRAM", "iTerm.app"),
                    ("ITERM_SESSION_ID", "w0t0p0"),
                ],
                Launcher::ITerm,
            ),
            (
                &[("TERM_PROGRAM", "WezTerm"), ("WEZTERM_PANE", "3")],
                Launcher::WezTerm,
            ),
            (&[("WEZTERM_PANE", "3")], Launcher::WezTerm),
            (
                &[("KITTY_WINDOW_ID", "1"), ("TERM", "xterm-kitty")],
                Launcher::Kitty,
            ),
            (&[("TERM_PROGRAM", "vscode")], Launcher::VsCode),
            (
                &[("TERM_PROGRAM", "ghostty"), ("GHOSTTY_RESOURCES_DIR", "/g")],
                Launcher::Ghostty,
            ),
            (&[("GHOSTTY_RESOURCES_DIR", "/g")], Launcher::Ghostty),
            (&[("TERM_PROGRAM", "tmux")], Launcher::Other),
            (&[("TERM", "xterm-256color")], Launcher::Other),
            (&[], Launcher::Other),
        ];
        for (pairs, want) in cases {
            assert_eq!(detect(&env(pairs)), *want, "{pairs:?}");
        }
    }

    #[test]
    fn cmux_is_not_mistaken_for_the_ghostty_it_is_built_on() {
        // cmux reports TERM_PROGRAM=ghostty and sets GHOSTTY_RESOURCES_DIR.
        let inside_cmux = env(&[
            ("TERM_PROGRAM", "ghostty"),
            ("GHOSTTY_RESOURCES_DIR", "/Applications/cmux.app/x"),
            ("CMUX_WORKSPACE_ID", "07B083E1"),
        ]);
        assert_eq!(detect(&inside_cmux), Launcher::Cmux);
        for var in ["CMUX_WORKSPACE_ID", "CMUX_SURFACE_ID", "CMUX_SOCKET_PATH"] {
            assert_eq!(detect(&env(&[(var, "x")])), Launcher::Cmux, "{var}");
        }
        // An empty variable is not a presence.
        assert_eq!(detect(&env(&[("CMUX_WORKSPACE_ID", "")])), Launcher::Other);
    }

    #[test]
    fn the_app_being_typed_into_wins_over_the_one_that_started_it() {
        // VS Code launched from cmux inherits cmux's variables but reports
        // itself as vscode.
        let env_ = env(&[
            ("TERM_PROGRAM", "vscode"),
            ("CMUX_WORKSPACE_ID", "07B083E1"),
            ("WEZTERM_PANE", "1"),
        ]);
        assert_eq!(detect(&env_), Launcher::VsCode);
    }

    #[test]
    fn over_ssh_nothing_is_opened_on_the_other_machine() {
        for var in ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"] {
            let env_ = env(&[("TERM_PROGRAM", "iTerm.app"), (var, "10.0.0.1 22")]);
            assert_eq!(detect(&env_), Launcher::Remote, "{var}");
        }
        assert_eq!(Launcher::Remote.mechanism(), Mechanism::Copy);
        // VS Code's own terminal over a remote connection still says VS Code.
        let env_ = env(&[("TERM_PROGRAM", "vscode"), ("SSH_CONNECTION", "x")]);
        assert_eq!(detect(&env_), Launcher::VsCode);
    }

    #[test]
    fn what_opens_and_what_is_copied_is_said_plainly() {
        assert_eq!(Launcher::ITerm.way().say(), "a new iTerm tab");
        assert_eq!(Launcher::Cmux.way().say(), "a new cmux workspace");
        for copy in [
            Launcher::VsCode,
            Launcher::Ghostty,
            Launcher::Remote,
            Launcher::Other,
        ] {
            assert_eq!(copy.mechanism(), Mechanism::Copy);
            assert!(copy.way().say().starts_with("your clipboard ("), "{copy:?}");
        }
        assert_eq!(Launcher::WezTerm.mechanism(), Mechanism::Argv);
        assert_eq!(Launcher::Kitty.mechanism(), Mechanism::Argv);
        for typed in [Launcher::AppleTerminal, Launcher::ITerm, Launcher::Cmux] {
            assert_eq!(typed.mechanism(), Mechanism::TypedLine);
        }
        // A mechanism that opens never says it copies, and the other way round.
        for l in [
            Launcher::AppleTerminal,
            Launcher::ITerm,
            Launcher::WezTerm,
            Launcher::Kitty,
            Launcher::Cmux,
            Launcher::VsCode,
            Launcher::Ghostty,
            Launcher::Remote,
            Launcher::Other,
        ] {
            let opens = matches!(l.way(), Way::Opens(_));
            assert_eq!(opens, l.mechanism() != Mechanism::Copy, "{l:?}");
            assert_eq!(opens, invocation(l, &job(), &Env::new()).is_some(), "{l:?}");
        }
    }

    #[test]
    fn wezterm_and_kitty_are_given_the_argument_list_with_the_request_as_one_argument() {
        let job = job();
        let run = invocation(Launcher::WezTerm, &job, &Env::new()).unwrap();
        assert_eq!(run.program, "wezterm");
        assert_eq!(
            run.args,
            [
                "cli",
                "spawn",
                "--cwd",
                "/code/my api/.claude/worktrees/agent-a",
                "--",
                "/Users/me/.local/bin/claude",
                "--resume",
                "3f2a9c1e-7b4d-4e8a-9c0f-1a2b3c4d5e6f",
                "You left 4 uncommitted files. $(rm -rf ~)",
            ]
        );
        // WezTerm's own executable is called when it says where it is.
        let with = env(&[(
            "WEZTERM_EXECUTABLE",
            "/Applications/WezTerm.app/Contents/MacOS/wezterm",
        )]);
        assert_eq!(
            invocation(Launcher::WezTerm, &job, &with).unwrap().program,
            "/Applications/WezTerm.app/Contents/MacOS/wezterm"
        );

        let run = invocation(Launcher::Kitty, &job, &Env::new()).unwrap();
        assert_eq!(run.program, "kitty");
        assert_eq!(run.args[..3], ["@", "launch", "--type=tab"]);
        assert!(
            run.args
                .contains(&"--cwd=/code/my api/.claude/worktrees/agent-a".to_string())
        );
        assert!(
            run.args
                .contains(&"--tab-title=Hand back: api/agent-a".to_string())
        );
        // The request is its own argument, last, untouched.
        assert_eq!(
            run.args.last().unwrap(),
            "You left 4 uncommitted files. $(rm -rf ~)"
        );
    }

    #[test]
    fn a_terminal_that_is_typed_into_gets_a_line_with_no_request_words_in_it() {
        let job = job();
        for launcher in [Launcher::AppleTerminal, Launcher::ITerm] {
            let run = invocation(launcher, &job, &Env::new()).unwrap();
            assert_eq!(run.program, "osascript");
            // The line is the LAST argument, handed to the script as
            // `item 1 of argv`; it is not part of any script text.
            let (line, script) = run.args.split_last().unwrap();
            assert_eq!(line, &job.typed_in_folder);
            assert!(script.chunks(2).all(|pair| pair[0] == "-e"));
            for text in script.iter().skip(1).step_by(2) {
                assert!(
                    !text.contains("cd '"),
                    "the folder leaked into the script: {text}"
                );
                assert!(
                    !text.contains("cat '"),
                    "the file leaked into the script: {text}"
                );
            }
            assert!(!script.iter().any(|a| a.contains("rm -rf")));
        }
        let terminal = invocation(Launcher::AppleTerminal, &job, &Env::new()).unwrap();
        assert!(
            terminal
                .args
                .iter()
                .any(|a| a == "tell application \"Terminal\"")
        );
        assert!(terminal.args.iter().any(|a| a == "do script cmd"));
        let iterm = invocation(Launcher::ITerm, &job, &Env::new()).unwrap();
        assert!(iterm.args.iter().any(|a| a == "tell application \"iTerm\""));
        assert!(
            iterm
                .args
                .iter()
                .any(|a| a == "set t to (create tab with default profile)")
        );
    }

    #[test]
    fn cmux_opens_a_workspace_in_the_folder_running_the_typed_line() {
        let job = job();
        let run = invocation(Launcher::Cmux, &job, &Env::new()).unwrap();
        assert_eq!(run.program, "cmux");
        assert_eq!(
            run.args,
            [
                "new-workspace",
                "--name",
                "Hand back: api/agent-a",
                "--cwd",
                "/code/my api/.claude/worktrees/agent-a",
                "--command",
                // The folder is cmux's --cwd, so the line has no `cd`.
                "claude --resume '3f2a' \"$(cat '/tmp/r.md')\"",
                "--focus",
                "true",
            ]
        );
        let with = env(&[(
            "CMUX_BUNDLED_CLI_PATH",
            "/Applications/cmux.app/Contents/Resources/bin/cmux",
        )]);
        assert_eq!(
            invocation(Launcher::Cmux, &job, &with).unwrap().program,
            "/Applications/cmux.app/Contents/Resources/bin/cmux"
        );
    }

    #[test]
    fn the_clipboard_program_follows_the_platform_and_the_display() {
        assert_eq!(clipboard_tools(&Env::new(), "macos"), vec![vec!["pbcopy"]]);
        assert_eq!(
            clipboard_tools(&Env::new(), "windows"),
            vec![vec!["clip.exe"]]
        );
        assert_eq!(
            clipboard_tools(&env(&[("WAYLAND_DISPLAY", "wayland-0")]), "linux"),
            vec![vec!["wl-copy"]]
        );
        assert_eq!(
            clipboard_tools(&env(&[("DISPLAY", ":0")]), "linux"),
            vec![
                vec!["xclip", "-selection", "clipboard"],
                vec!["xsel", "--clipboard", "--input"]
            ]
        );
        assert_eq!(
            clipboard_tools(&env(&[("WSL_DISTRO_NAME", "Ubuntu")]), "linux"),
            vec![vec!["clip.exe"]]
        );
        // A bare ssh session on Linux has no clipboard to reach.
        assert!(clipboard_tools(&Env::new(), "linux").is_empty());
    }

    #[test]
    fn the_outcome_says_exactly_what_happened() {
        let opened = Outcome {
            opened: Some("a new iTerm tab".to_string()),
            ..Outcome::default()
        };
        assert_eq!(
            opened.say("Claude Code"),
            "opened Claude Code in a new iTerm tab"
        );
        let asked_by_hand = Outcome {
            opened: Some("a new iTerm tab".to_string()),
            copied: Some(("the request".to_string(), "pbcopy".to_string())),
            ..Outcome::default()
        };
        assert_eq!(
            asked_by_hand.say("Codex"),
            "opened Codex in a new iTerm tab; the request is on the clipboard (pbcopy): paste it as its first message"
        );
        let copied = Outcome {
            copied: Some(("the command".to_string(), "pbcopy".to_string())),
            note: Some("Ghostty has no command that opens a tab running one".to_string()),
            ..Outcome::default()
        };
        assert_eq!(
            copied.say("Claude Code"),
            "copied the command to the clipboard with pbcopy; Ghostty has no command that opens a tab running one"
        );
        let nothing = Outcome {
            note: Some("no clipboard could be reached".to_string()),
            ..Outcome::default()
        };
        assert_eq!(
            nothing.say("Claude Code"),
            "nothing was opened or copied; no clipboard could be reached"
        );
        // A request the command line could not carry and the clipboard does
        // not hold is said in full, after what was copied and why.
        let unsent = Outcome {
            copied: Some(("the command".to_string(), "pbcopy".to_string())),
            note: Some("Ghostty has no command that opens a tab running one".to_string()),
            unsent: Some("You left 2 files.".to_string()),
            ..Outcome::default()
        };
        assert_eq!(
            unsent.say("Codex"),
            "copied the command to the clipboard with pbcopy; Ghostty has no command that opens a tab running one; once it is open, ask it: You left 2 files."
        );
    }
}
