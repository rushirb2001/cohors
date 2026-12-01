//! Choosing a commit message at the command line.
//!
//! `cohors commit` without `-m`, typed at a terminal, does not refuse and does
//! not pick a message behind the person's back: it offers the same three
//! messages the leftovers screen's confirmation offers (the one cohors drafted
//! from the work, a safe placeholder, and a blank to write their own), and
//! asks which. A script or an agent has no terminal, and still has to pass an
//! explicit `-m`.
//!
//! [`ask`] reads and writes through the streams it is given, so the prompt is
//! unit-tested with a made-up keyboard.

use std::io::{self, BufRead, Write};

use camino::Utf8Path;
use cohors_core::commit_message::{MessageChoice, MessageKind, choices, draft};
use cohors_core::{Branch, RepoSnapshot};

use super::{bold, dim};
use crate::ui::text::safe;

/// The messages offered for one repository.
#[derive(Debug, Clone)]
pub struct Offer {
    /// The repository, as it is named on screen.
    pub name: String,
    /// Drafted message first, then the placeholder, then a blank.
    pub choices: Vec<MessageChoice>,
}

/// The messages offered for committing in `row`.
///
/// The options engine is asked first: it knows who made the work and what the
/// conversation was about, and it is the very list the leftovers screen and the
/// MCP `options` tool give, so all of them offer the same message. A checkout
/// the engine has no save for (a paused merge, say) is drafted from what is
/// on disk instead.
pub fn offer_for(snapshots: &[RepoSnapshot], row: &RepoSnapshot, now: i64) -> Offer {
    let home = cohors_config::paths::home_dir().ok();
    let home = home.as_deref().map(|h| h.as_std_path());
    let keys = row
        .path
        .iter()
        .map(|p| p.to_string())
        .chain(std::iter::once(row.name.clone()));
    for key in keys {
        if let Ok(report) = cohors_fleet::options_report(snapshots, &key, home, now)
            && let Some(option) = report.options.iter().find(|o| o.needs_message())
        {
            return Offer {
                name: row.name.clone(),
                choices: report.message_choices(option),
            };
        }
    }
    let has_remote = row.remote_url.is_some() || row.upstream.is_some();
    let basis = row.path.as_deref().map_or_else(Default::default, |path| {
        cohors_fleet::message_basis(Utf8Path::new(path.as_str()), has_remote, None)
    });
    let branch = match &row.branch {
        Branch::Named(name) => Some(name.as_str()),
        _ => None,
    };
    Offer {
        name: row.name.clone(),
        choices: choices(&draft(&basis), None, branch),
    }
}

/// A line the person typed, safe to commit with: trimmed, with control
/// characters dropped (a pasted escape sequence is not part of a message).
fn typed(line: &str) -> String {
    line.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

/// One line of input. `None` when the input is closed.
fn read_line(input: &mut dyn BufRead) -> io::Result<Option<String>> {
    let mut line = String::new();
    Ok(match input.read_line(&mut line)? {
        0 => None,
        _ => Some(line),
    })
}

/// What a choice is called beside its message.
fn tag(kind: MessageKind) -> &'static str {
    match kind {
        MessageKind::Drafted => "drafted from the work",
        MessageKind::Wip => "safe placeholder",
        MessageKind::Own => "",
    }
}

/// Ask which message to commit with, for each of `offers`.
///
/// One repository shows its three messages and asks which: Enter takes the
/// first, `2` or `3` take that one, `e` edits the first (`e2` the second), and
/// `3` asks for the person's own words. Several repositories list the message
/// each will use and ask once: Enter goes ahead, `e1` edits the first one's.
/// `n` (or a closed input) cancels, and the answer is then `None`.
pub fn ask(
    offers: &[Offer],
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    color: bool,
) -> io::Result<Option<Vec<String>>> {
    match offers {
        [] => Ok(Some(Vec::new())),
        [one] => ask_one(one, input, out, color),
        many => ask_many(many, input, out, color),
    }
}

/// The text of the offer's `n`th choice, for the editing prompts.
fn text_of(offer: &Offer, n: usize) -> String {
    offer
        .choices
        .get(n)
        .map(|c| c.message.clone())
        .unwrap_or_default()
}

fn ask_one(
    offer: &Offer,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    color: bool,
) -> io::Result<Option<Vec<String>>> {
    writeln!(
        out,
        "\n  {}",
        bold(color, &format!("Commit message for {}", offer.name))
    )?;
    for (i, choice) in offer.choices.iter().enumerate() {
        // The message can hold text from the repository (a file name, a
        // branch): control characters are dropped so an escape sequence in
        // one cannot reach the terminal.
        let shown = if choice.kind == MessageKind::Own {
            safe(&choice.label)
        } else {
            safe(&choice.message)
        };
        writeln!(
            out,
            "    {}  {shown}  {}",
            bold(color, &(i + 1).to_string()),
            dim(color, tag(choice.kind))
        )?;
    }
    loop {
        write!(
            out,
            "  {} ",
            dim(
                color,
                "enter uses 1, 2 or 3 picks one, e edits the first (e2 the second), n cancels:"
            )
        )?;
        out.flush()?;
        let Some(line) = read_line(input)? else {
            return Ok(None);
        };
        let answer = line.trim().to_ascii_lowercase();
        // Which choice, and whether it is to be edited first.
        let (n, edit) = match answer.as_str() {
            "" => (0, false),
            "n" | "no" | "q" => return Ok(None),
            "1" => (0, false),
            "2" => (1, false),
            "3" => (2, false),
            "e" | "e1" => (0, true),
            "e2" => (1, true),
            "e3" => (2, true),
            _ => {
                writeln!(out, "  Type 1, 2, 3, e or n.")?;
                continue;
            }
        };
        let Some(choice) = offer.choices.get(n) else {
            writeln!(out, "  There is no choice {}.", n + 1)?;
            continue;
        };
        // Their own message, or an edit: ask for the words.
        if edit || choice.kind == MessageKind::Own {
            if edit {
                writeln!(
                    out,
                    "  {}",
                    dim(color, &format!("now: {}", safe(&choice.message)))
                )?;
                write!(
                    out,
                    "  {} ",
                    dim(color, "type the message (enter keeps it as it is):")
                )?;
            } else {
                write!(out, "  {} ", dim(color, "type your message:"))?;
            }
            out.flush()?;
            let Some(line) = read_line(input)? else {
                return Ok(None);
            };
            let words = typed(&line);
            if words.is_empty() && choice.message.trim().is_empty() {
                // Nothing typed and nothing to keep: ask again.
                writeln!(out, "  A commit needs a message.")?;
                continue;
            }
            return Ok(Some(vec![if words.is_empty() {
                choice.message.clone()
            } else {
                words
            }]));
        }
        return Ok(Some(vec![choice.message.clone()]));
    }
}

fn ask_many(
    offers: &[Offer],
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    color: bool,
) -> io::Result<Option<Vec<String>>> {
    // Each repository commits with its drafted message (its first choice).
    let mut messages: Vec<String> = offers.iter().map(|o| text_of(o, 0)).collect();
    let width = offers
        .iter()
        .map(|o| o.name.chars().count())
        .max()
        .unwrap_or(0);
    loop {
        writeln!(out, "\n  {}", bold(color, "Commit messages"))?;
        for (i, (offer, message)) in offers.iter().zip(&messages).enumerate() {
            writeln!(
                out,
                "    {}  {:<width$}  {}",
                bold(color, &(i + 1).to_string()),
                offer.name,
                safe(message)
            )?;
        }
        write!(
            out,
            "  {} ",
            dim(
                color,
                "enter commits with these, e1 edits the first one's, n cancels:"
            )
        )?;
        out.flush()?;
        let Some(line) = read_line(input)? else {
            return Ok(None);
        };
        let answer = line.trim().to_ascii_lowercase();
        match answer.as_str() {
            "" | "y" | "yes" => return Ok(Some(messages)),
            "n" | "no" | "q" => return Ok(None),
            other => {
                let which = other
                    .strip_prefix('e')
                    .and_then(|n| n.trim().parse::<usize>().ok())
                    .filter(|n| (1..=offers.len()).contains(n));
                let Some(which) = which else {
                    writeln!(out, "  Type enter, e and a number, or n.")?;
                    continue;
                };
                write!(
                    out,
                    "  {} ",
                    dim(color, "type the message (enter keeps it as it is):")
                )?;
                out.flush()?;
                let Some(line) = read_line(input)? else {
                    return Ok(None);
                };
                let words = typed(&line);
                if !words.is_empty() {
                    messages[which - 1] = words;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn offer(name: &str, drafted: &str) -> Offer {
        Offer {
            name: name.to_string(),
            choices: choices(drafted, Some(cohors_core::Maker::Claude), Some("agent-a")),
        }
    }

    /// Run the prompt with `typed` on the keyboard; returns the answer and what
    /// was printed.
    fn run(offers: &[Offer], typed: &str) -> (Option<Vec<String>>, String) {
        let mut out = Vec::new();
        let got = ask(offers, &mut Cursor::new(typed.to_string()), &mut out, false).unwrap();
        (got, String::from_utf8(out).unwrap())
    }

    #[test]
    fn one_repository_shows_three_messages_and_enter_takes_the_draft() {
        let (got, shown) = run(&[offer("api", "feat(cart): add an empty state")], "\n");
        assert_eq!(
            got,
            Some(vec!["feat(cart): add an empty state".to_string()])
        );
        assert!(shown.contains("Commit message for api"), "{shown}");
        assert!(shown.contains("1  feat(cart): add an empty state  drafted from the work"));
        assert!(shown.contains("2  wip: work left by Claude on agent-a  safe placeholder"));
        assert!(shown.contains("3  Write my own"), "{shown}");
    }

    #[test]
    fn two_picks_the_placeholder_and_three_asks_for_their_own_words() {
        let one = [offer("api", "feat: x")];
        assert_eq!(
            run(&one, "2\n").0,
            Some(vec!["wip: work left by Claude on agent-a".to_string()])
        );
        let (got, shown) = run(&one, "3\nfix: my words\n");
        assert_eq!(got, Some(vec!["fix: my words".to_string()]));
        assert!(shown.contains("type your message"), "{shown}");
        // Nothing typed for their own is asked again, never committed empty.
        let (got, shown) = run(&one, "3\n\n1\n");
        assert_eq!(got, Some(vec!["feat: x".to_string()]));
        assert!(shown.contains("A commit needs a message"), "{shown}");
    }

    #[test]
    fn e_edits_the_first_and_enter_keeps_it_as_it_is() {
        let one = [offer("api", "feat: x")];
        assert_eq!(
            run(&one, "e\nfeat: y\n").0,
            Some(vec!["feat: y".to_string()])
        );
        assert_eq!(run(&one, "e\n\n").0, Some(vec!["feat: x".to_string()]));
        assert_eq!(
            run(&one, "e2\n\n").0,
            Some(vec!["wip: work left by Claude on agent-a".to_string()])
        );
    }

    #[test]
    fn n_and_a_closed_input_cancel_and_nonsense_is_asked_again() {
        let one = [offer("api", "feat: x")];
        assert_eq!(run(&one, "n\n").0, None);
        assert_eq!(run(&one, "").0, None);
        let (got, shown) = run(&one, "what\n1\n");
        assert_eq!(got, Some(vec!["feat: x".to_string()]));
        assert!(shown.contains("Type 1, 2, 3, e or n."), "{shown}");
    }

    #[test]
    fn several_repositories_list_each_message_and_ask_once() {
        let two = [offer("api", "feat(api): a"), offer("web", "fix(web): b")];
        let (got, shown) = run(&two, "\n");
        assert_eq!(
            got,
            Some(vec!["feat(api): a".to_string(), "fix(web): b".to_string()])
        );
        assert!(shown.contains("1  api  feat(api): a"), "{shown}");
        assert!(shown.contains("2  web  fix(web): b"), "{shown}");
        // One message edited, the other left.
        let (got, _) = run(&two, "e2\nfix(web): better\n\n");
        assert_eq!(
            got,
            Some(vec![
                "feat(api): a".to_string(),
                "fix(web): better".to_string()
            ])
        );
        // An edit that is empty keeps the message; a bad number is asked again.
        let (got, shown) = run(&two, "e9\ne1\n\n\n");
        assert_eq!(
            got,
            Some(vec!["feat(api): a".to_string(), "fix(web): b".to_string()])
        );
        assert!(shown.contains("Type enter, e and a number"), "{shown}");
        assert_eq!(run(&two, "n\n").0, None);
    }

    #[test]
    fn what_is_typed_is_one_clean_line() {
        let one = [offer("api", "feat: x")];
        let (got, _) = run(&one, "e\n  fix: a\u{1b}[31mb  \n");
        assert_eq!(got, Some(vec!["fix: a[31mb".to_string()]));
    }

    #[test]
    fn a_message_with_an_escape_sequence_in_it_never_reaches_the_terminal() {
        // Whatever text a message was drafted from, the prompt prints it with
        // control characters dropped, in the single, the editing and the
        // several-repositories views alike.
        let hostile = "docs: update a\u{1b}]0;pwn\u{7}b.txt";
        let clean = |shown: &str| {
            assert!(
                !shown.contains(['\u{1b}', '\u{7}']),
                "control character printed: {shown:?}"
            );
            assert!(shown.contains("docs: update a]0;pwnb.txt"), "{shown:?}");
        };
        clean(&run(&[offer("api", hostile)], "\n").1);
        // The line that says what an edit starts from.
        clean(&run(&[offer("api", hostile)], "e\n\n").1);
        clean(&run(&[offer("api", hostile), offer("web", "fix: x")], "\n").1);
    }

    #[test]
    fn a_checkout_the_engine_has_no_save_for_is_drafted_from_the_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(dir)
                .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::create_dir_all(dir.join("src/cart")).unwrap();
        std::fs::write(dir.join("src/cart/a.rs"), "1").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "fix(cart): first"]);
        std::fs::write(dir.join("src/cart/b.rs"), "2").unwrap();
        let mut row = cohors_core::demo::fleet(1_700_000_000).remove(0);
        row.path = Some(camino::Utf8PathBuf::from_path_buf(dir.to_path_buf()).unwrap());
        row.name = "scratch".to_string();
        row.branch = Branch::Named("main".to_string());
        row.remote_url = None;
        row.upstream = None;
        // The row is not in the list the engine searches, so it drafts from disk.
        let got = offer_for(&[], &row, 1_700_000_000);
        assert_eq!(got.name, "scratch");
        assert_eq!(got.choices[0].message, "fix(cart): update b.rs");
        assert_eq!(got.choices[1].message, "wip: work left on main");
        assert_eq!(got.choices.len(), 3);
    }
}
