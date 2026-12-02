//! Commit-message options for work an agent left uncommitted.
//!
//! Saving work needs a commit message, and cohors never makes the person write
//! one from nothing, never picks one silently, and never needs an AI to do it.
//! Every confirmation that commits offers three choices:
//!
//! 1. a **drafted** message, worked out here from what the work itself says
//!    (the agent's own commit subjects, the title of its conversation, the
//!    files it changed): the default;
//! 2. a safe **placeholder**, `wip: work left by Claude on agent-a`, which says
//!    only what is certain;
//! 3. **write my own**, for the person to type.
//!
//! [`draft`] is a pure function: the same inputs always give the same subject,
//! it reads nothing and calls nothing, so it is WASM-safe and unit-tested with
//! realistic inputs. Where the inputs come from (git, the agent's session
//! file) is the adapters' business, not this module's.
//!
//! What goes into a subject is untrusted: a conversation title is whatever the
//! last prompt said, and a branch name or a file path is whatever a repository
//! contains. They are only ever used as plain text, flattened to one line,
//! stripped of control and invisible characters (see
//! [`crate::handback::clean_request`]), and cut so that the whole subject stays
//! under 72 characters, the width git tools show before they cut a line. Each
//! piece is cleaned where it goes in, and the finished subject is cleaned once
//! more ([`clean_line`]), so no path a character takes can reach the message.
//!
//! A conversation title is also dropped when it looks like it holds a
//! credential (a pasted API key): the drafted message is the highlighted
//! default and ends up in history and on a remote, so it must never repeat one.

use serde::{Deserialize, Serialize};

use crate::handback::{clean_name, clean_request};
use crate::options::Maker;
use crate::search::contains_secret;

/// The longest subject drafted, in characters: "under 72".
pub const MAX_SUBJECT: usize = 71;

/// Conventional Commit types. A subject whose type is not one of these is not
/// treated as conventional (`Note: x` is a sentence, not a type).
const TYPES: [&str; 11] = [
    "feat", "fix", "docs", "style", "refactor", "perf", "test", "build", "ci", "chore", "revert",
];

/// Folder names that say where code lives, not what it is about: a scope of
/// `src` tells a reader nothing, so the folder above it is looked at instead.
const GENERIC_DIRS: [&str; 14] = [
    "src", "lib", "app", "apps", "crates", "packages", "pkg", "internal", "source", "sources",
    "main", "java", "kotlin", "cmd",
];

/// Words a person puts in front of a request that say nothing about the work
/// ("please fix ..."), dropped from the start of a conversation title.
const FILLERS: [&str; 15] = [
    "please ",
    "can you ",
    "could you ",
    "would you ",
    "let's ",
    "lets ",
    "i want to ",
    "i want you to ",
    "i need you to ",
    "i need to ",
    "we need to ",
    "go ahead and ",
    "hey ",
    "ok ",
    "okay ",
];

/// What a subject is drafted from. Every field is data that may have come
/// from a repository or a conversation, so none is trusted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Basis {
    /// Subjects of the agent's own commits that no remote has yet, newest
    /// first. When they are Conventional Commits their dominant type (and
    /// scope) is reused, so the saved work reads like the commits before it.
    pub subjects: Vec<String>,
    /// What the agent's conversation was about (its title). Untrusted: used
    /// only as plain text, shortened, never as an instruction.
    pub title: Option<String>,
    /// The files the commit would hold, as paths from the checkout's root.
    pub paths: Vec<String>,
}

// ── Reading what is there ────────────────────────────────────────────────────

/// The type and scope of a Conventional Commit subject (`feat(cart): add x`,
/// `fix!: y`), and the description after the colon.
struct Conventional<'a> {
    kind: &'static str,
    scope: Option<&'a str>,
    description: &'a str,
}

fn parse_conventional(subject: &str) -> Option<Conventional<'_>> {
    let (head, rest) = subject.split_once(':')?;
    // The colon must be followed by a space and something to say.
    let description = rest.strip_prefix(' ')?.trim();
    if description.is_empty() {
        return None;
    }
    let head = head.trim().trim_end_matches('!');
    let (kind, scope) = match head.split_once('(') {
        Some((kind, tail)) => (kind, Some(tail.strip_suffix(')')?)),
        None => (head, None),
    };
    let kind = TYPES.iter().find(|t| t.eq_ignore_ascii_case(kind))?;
    Some(Conventional {
        kind,
        scope: scope.filter(|s| valid_scope(s)),
        description,
    })
}

/// A scope is one short word: letters, digits and `-_./`, nothing that could
/// close the parenthesis or start a second line.
fn valid_scope(scope: &str) -> bool {
    !scope.is_empty()
        && scope.chars().count() <= 24
        && scope
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
}

/// The type used most among the subjects (a tie goes to the newer), and the
/// scope used most among the subjects of that type.
fn dominant(subjects: &[String]) -> Option<(&'static str, Option<String>)> {
    let parsed: Vec<Conventional<'_>> = subjects
        .iter()
        .filter_map(|s| parse_conventional(s))
        .collect();
    // Kinds in the order first seen, so a tie keeps the newest.
    let mut kinds: Vec<(&'static str, usize)> = Vec::new();
    for c in &parsed {
        match kinds.iter_mut().find(|(k, _)| *k == c.kind) {
            Some((_, n)) => *n += 1,
            None => kinds.push((c.kind, 1)),
        }
    }
    let mut best: Option<(&'static str, usize)> = None;
    for (kind, n) in kinds {
        if best.is_none_or(|(_, most)| n > most) {
            best = Some((kind, n));
        }
    }
    let (kind, _) = best?;
    let mut scopes: Vec<(&str, usize)> = Vec::new();
    for c in parsed.iter().filter(|c| c.kind == kind) {
        if let Some(scope) = c.scope {
            match scopes.iter_mut().find(|(s, _)| *s == scope) {
                Some((_, n)) => *n += 1,
                None => scopes.push((scope, 1)),
            }
        }
    }
    let mut top: Option<(&str, usize)> = None;
    for (scope, n) in scopes {
        if top.is_none_or(|(_, most)| n > most) {
            top = Some((scope, n));
        }
    }
    Some((kind, top.map(|(s, _)| s.to_string())))
}

/// A path as `/`-separated segments, without a leading `./` or `/`.
fn segments(path: &str) -> Vec<&str> {
    path.split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
        .collect()
}

/// The folder every path shares, as segments (empty when they share none, or
/// when there is only a file in the root).
fn common_dir<'a>(paths: &'a [String]) -> Vec<&'a str> {
    let mut common: Option<Vec<&'a str>> = None;
    for path in paths {
        let mut parts = segments(path);
        parts.pop(); // the file name
        common = Some(match common {
            None => parts,
            Some(have) => have
                .iter()
                .zip(&parts)
                .take_while(|(a, b)| a == b)
                .map(|(a, _)| *a)
                .collect(),
        });
    }
    common.unwrap_or_default()
}

/// The scope the changed files point to: the deepest folder they all share
/// that says something (`src` and `crates` do not), when it is one word.
fn path_scope(paths: &[String]) -> Option<String> {
    let dir = common_dir(paths);
    dir.iter()
        .rev()
        .find(|segment| !GENERIC_DIRS.contains(&segment.to_ascii_lowercase().as_str()))
        .filter(|segment| valid_scope(segment) && !segment.starts_with('.'))
        .map(|segment| segment.to_string())
}

fn file_name(path: &str) -> &str {
    segments(path).last().copied().unwrap_or(path)
}

/// Whether every path is a test file or sits in a test folder.
fn all_tests(paths: &[String]) -> bool {
    !paths.is_empty()
        && paths.iter().all(|p| {
            let parts = segments(p);
            let name = parts.last().copied().unwrap_or("");
            parts
                .iter()
                .rev()
                .skip(1)
                .any(|d| matches!(*d, "tests" | "test" | "__tests__" | "spec" | "specs"))
                || name.contains("_test.")
                || name.contains(".test.")
                || name.contains(".spec.")
                || name.contains("_spec.")
                || name.starts_with("test_")
        })
}

/// Whether every path is documentation.
fn all_docs(paths: &[String]) -> bool {
    !paths.is_empty()
        && paths.iter().all(|p| {
            let parts = segments(p);
            let name = parts.last().copied().unwrap_or("").to_ascii_lowercase();
            parts.first().is_some_and(|d| *d == "docs")
                || [".md", ".mdx", ".rst", ".adoc", ".txt"]
                    .iter()
                    .any(|ext| name.ends_with(ext))
        })
}

/// Whether every path is a build manifest or a lock file.
fn all_build(paths: &[String]) -> bool {
    const FILES: [&str; 14] = [
        "Cargo.toml",
        "Cargo.lock",
        "package.json",
        "package-lock.json",
        "pnpm-lock.yaml",
        "yarn.lock",
        "go.mod",
        "go.sum",
        "Makefile",
        "Dockerfile",
        "pyproject.toml",
        "poetry.lock",
        "Gemfile",
        "Gemfile.lock",
    ];
    !paths.is_empty() && paths.iter().all(|p| FILES.contains(&file_name(p)))
}

/// Whether every path is continuous-integration configuration.
fn all_ci(paths: &[String]) -> bool {
    !paths.is_empty()
        && paths.iter().all(|p| {
            let parts = segments(p);
            parts
                .first()
                .is_some_and(|d| *d == ".github" || *d == ".circleci")
                || file_name(p) == ".gitlab-ci.yml"
        })
}

// ── The conversation title ───────────────────────────────────────────────────

/// A conversation title made safe to use as the words of a subject: one line,
/// no control or invisible characters (the same cleaning every request gets),
/// without a leading marker, a pasted `type(scope):` prefix or "please", cut at
/// the first sentence, with no closing punctuation. `None` when what is left
/// says nothing about the work (`continue`, `ok`).
fn clean_title(title: &str) -> Option<String> {
    // Backticks are markup in a chat, noise in a log line.
    let flat = clean_request(title).replace('`', "");
    // A prompt like "use key sk-... to test login" would otherwise be copied
    // into a commit message and pushed. The caller falls back to the files. It
    // is judged here, on what could be copied (the first sentence) and with its
    // leading markers still on, because they are trimmed just below and
    // "-----BEGIN ..." would lose the dashes that give it away.
    let start = flat.find(char::is_alphanumeric).unwrap_or(flat.len());
    if contains_secret(&flat[..start + first_sentence_end(&flat[start..])]) {
        return None;
    }
    // Markdown or shell leftovers at the front: `# `, `- `, quotes.
    let mut text = flat.trim_start_matches(|c: char| !c.is_alphanumeric());
    // A title that is itself a Conventional Commit: keep its words only.
    if let Some(c) = parse_conventional(text) {
        text = c.description;
    }
    // "please", "can you" and the like, as often as they stack.
    let mut lowered = text.to_lowercase();
    while let Some(filler) = FILLERS.iter().find(|f| lowered.starts_with(**f)) {
        // The lowercase form can be shorter or longer than the original for
        // a few scripts, so cut by characters, not bytes.
        let skip = filler.chars().count();
        let at = text.char_indices().nth(skip).map_or(text.len(), |(i, _)| i);
        text = &text[at..];
        lowered = text.to_lowercase();
    }
    // The first sentence is the work; what follows is usually the detail.
    let end = first_sentence_end(text);
    let sentence = text[..end]
        .trim()
        .trim_end_matches(['.', '?', '!', ':', ';', ',', ' ']);
    if !sentence.chars().any(char::is_alphabetic) {
        return None;
    }
    // The check at the top judged the first sentence of the raw title, which can
    // end earlier than this one: a pasted `feat(a. b):` prefix holds any text in
    // its parentheses, so its `. ` ends the judged part before the colon, and
    // the key behind the colon would be copied. What is about to be copied is
    // judged here, as it stands.
    if contains_secret(sentence) {
        return None;
    }
    let words = sentence.split_whitespace().count();
    let lone = sentence.to_lowercase();
    // One short word, or a word that only answers or nudges, is no summary.
    if (words < 2 && sentence.chars().count() < 6)
        || matches!(
            lone.as_str(),
            "continue" | "proceed" | "thanks" | "please" | "hello" | "retry" | "again" | "status"
        )
    {
        return None;
    }
    Some(lower_first(sentence))
}

/// Where the first sentence of `text` ends (its length when nothing ends it).
fn first_sentence_end(text: &str) -> usize {
    [". ", "? ", "! "]
        .iter()
        .filter_map(|stop| text.find(stop))
        .min()
        .unwrap_or(text.len())
}

/// `Add the toggle` becomes `add the toggle`, but `API docs`, `iOS build` and
/// `CamelCase` keep the capitals that mean something.
fn lower_first(text: &str) -> String {
    let first_word = text.split_whitespace().next().unwrap_or("");
    let mut chars = first_word.chars();
    let plain = chars.next().is_some_and(char::is_uppercase) && chars.all(|c| !c.is_uppercase());
    if !plain {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    if let Some(first) = chars.next() {
        out.extend(first.to_lowercase());
    }
    out.extend(chars);
    out
}

/// The type a title's first word points to (`Fix the loop` is a fix).
fn kind_from_title(title: &str) -> Option<&'static str> {
    let word = title
        .split_whitespace()
        .next()?
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    Some(match word.as_str() {
        "fix" | "fixes" | "fixed" | "repair" | "resolve" | "patch" | "bug" => "fix",
        "add" | "adds" | "implement" | "create" | "introduce" | "support" | "build" => "feat",
        "refactor" | "cleanup" | "clean" | "simplify" | "rename" | "restructure" | "extract" => {
            "refactor"
        }
        "doc" | "docs" | "document" | "readme" => "docs",
        "test" | "tests" => "test",
        "optimize" | "optimise" | "speed" => "perf",
        _ => return None,
    })
}

// ── Putting it together ──────────────────────────────────────────────────────

/// `text` cut to `max` characters at a word boundary (a single long word is
/// cut where it stands), without closing punctuation. No ellipsis: a subject
/// is a line of a log, and a cut one reads as written.
fn fit(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out = String::new();
    for word in text.split_whitespace() {
        let next = if out.is_empty() {
            word.chars().count()
        } else {
            out.chars().count() + 1 + word.chars().count()
        };
        if next > max {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    if out.is_empty() {
        out = text.chars().take(max).collect();
    }
    out.trim_end_matches([',', ';', ':', '-', '.', ' '])
        .to_string()
}

/// What the commit did, from the files, when nothing says it better:
/// `update README.md`, `update 5 files`.
fn describe_paths(paths: &[String]) -> String {
    match paths {
        [] => "save work in progress".to_string(),
        [one] => {
            // A file name is a repository's own text, so it is cleaned like a
            // branch name: git allows newlines, escapes and bidi overrides in
            // one. A name with nothing readable left says nothing about the work.
            let name = clean_name(file_name(one));
            if name.is_empty() {
                "save work in progress".to_string()
            } else {
                format!("update {name}")
            }
        }
        many => format!("update {} files", many.len()),
    }
}

/// A finished subject as one clean line: no control or invisible characters
/// (a newline would start a second line, and a trailer such as
/// `Signed-off-by:` lives on a line of its own), whitespace as single spaces.
/// The last guard in [`draft`], on top of the cleaning each piece already got.
fn clean_line(line: &str) -> String {
    clean_request(line)
}

/// A conventional-commit subject for the work in `basis`, under 72
/// characters. Offline and deterministic.
///
/// - **Type**: the one the agent's own commits use most; failing that, what
///   the conversation's title starts with (`Fix ...` is a `fix`), or what the
///   files are (all documentation is `docs`, all tests `test`), else `chore`,
///   which claims nothing about the work.
/// - **Scope**: the agent's own commits' scope for that type, else the
///   deepest folder every changed file sits in.
/// - **Description**: the conversation's title, cleaned; else what the files
///   say (`update README.md`, `update 5 files`).
pub fn draft(basis: &Basis) -> String {
    let title = basis.title.as_deref().and_then(clean_title);

    let from_subjects = dominant(&basis.subjects);
    let kind = from_subjects
        .as_ref()
        .map(|(kind, _)| *kind)
        .or_else(|| title.as_deref().and_then(kind_from_title))
        .unwrap_or_else(|| {
            if all_docs(&basis.paths) {
                "docs"
            } else if all_tests(&basis.paths) {
                "test"
            } else if all_ci(&basis.paths) {
                "ci"
            } else if all_build(&basis.paths) {
                "build"
            } else {
                "chore"
            }
        });
    // A folder called `tests` under `test(...)` says nothing the type did not.
    let scope = from_subjects.and_then(|(_, scope)| scope).or_else(|| {
        path_scope(&basis.paths).filter(|scope| {
            !scope.eq_ignore_ascii_case(kind) && !scope.eq_ignore_ascii_case(&format!("{kind}s"))
        })
    });

    // `Fix the login loop` under `fix`: the type already says "fix".
    let description = match title {
        Some(title) => {
            let first = title.split_whitespace().next().unwrap_or("");
            let rest = title.split_once(' ').map(|(_, rest)| rest.trim());
            match rest {
                Some(rest)
                    if kind == "fix"
                        && matches!(first.to_lowercase().as_str(), "fix" | "fixes" | "fixed")
                        && rest.split_whitespace().count() >= 2 =>
                {
                    rest.to_string()
                }
                _ => title,
            }
        }
        None => describe_paths(&basis.paths),
    };

    // A scope is at most 24 characters, so the words always have room.
    let prefix = match &scope {
        Some(scope) => format!("{kind}({scope}): "),
        None => format!("{kind}: "),
    };
    let room = MAX_SUBJECT.saturating_sub(prefix.chars().count());
    clean_line(&format!("{prefix}{}", fit(&description, room)))
}

/// The placeholder subject: `wip: work left by Claude on agent-a`. It says
/// only what is certain (who left it and where), so it is never wrong. `agent`
/// is the maker's name when an agent is known to have made the work, `None`
/// for a main checkout or a worktree made by hand.
pub fn wip(agent: Option<&str>, branch: Option<&str>) -> String {
    let agent = agent.map(clean_name).filter(|a| !a.is_empty());
    // A branch name is a repository's own text: cleaned, and short enough that
    // the whole line stays under the limit.
    let branch = branch
        .map(clean_name)
        .filter(|b| !b.is_empty())
        .map(|b| fit(&b, 36));
    let line = match (agent, branch) {
        (Some(agent), Some(branch)) => format!("wip: work left by {agent} on {branch}"),
        (Some(agent), None) => format!("wip: work left by {agent}"),
        (None, Some(branch)) => format!("wip: work left on {branch}"),
        (None, None) => "wip: work in progress".to_string(),
    };
    fit(&line, MAX_SUBJECT)
}

/// The name an agent goes by in a message: its own for a known agent, and
/// nothing for `git` (a worktree made by hand has no agent to name).
pub fn agent_name(maker: Option<Maker>) -> Option<&'static str> {
    match maker {
        Some(Maker::Git) | None => None,
        Some(maker) => Some(maker.label()),
    }
}

// ── The choice offered ───────────────────────────────────────────────────────

/// Which of the three choices a message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    /// Drafted from the work (the default).
    Drafted,
    /// The safe placeholder.
    Wip,
    /// The person's own words, typed in.
    Own,
}

/// One message offered in a confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageChoice {
    pub kind: MessageKind,
    /// What the row is called.
    pub label: String,
    /// The subject it commits with. Empty for [`MessageKind::Own`] until the
    /// person has typed one.
    pub message: String,
}

/// The three choices of a confirmation, the drafted message first (it is the
/// default). `drafted` is what [`draft`] gave; `maker` and `branch` are the
/// work's, for the placeholder.
pub fn choices(drafted: &str, maker: Option<Maker>, branch: Option<&str>) -> Vec<MessageChoice> {
    vec![
        MessageChoice {
            kind: MessageKind::Drafted,
            label: "Drafted from the work".to_string(),
            message: drafted.to_string(),
        },
        MessageChoice {
            kind: MessageKind::Wip,
            label: "Safe placeholder".to_string(),
            message: wip(agent_name(maker), branch),
        },
        MessageChoice {
            kind: MessageKind::Own,
            label: "Write my own\u{2026}".to_string(),
            message: String::new(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn basis(subjects: &[&str], title: Option<&str>, paths: &[&str]) -> Basis {
        Basis {
            subjects: subjects.iter().map(|s| s.to_string()).collect(),
            title: title.map(str::to_string),
            paths: paths.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// A drafted subject is always one line under 72 characters.
    fn check(subject: &str) {
        assert!(
            subject.chars().count() < 72,
            "{subject:?} is {} chars",
            subject.chars().count()
        );
        assert!(!subject.contains('\n') && !subject.chars().any(char::is_control));
        assert!(
            parse_conventional(subject).is_some(),
            "not conventional: {subject:?}"
        );
    }

    #[test]
    fn the_agents_own_commits_give_the_type_and_scope() {
        let b = basis(
            &[
                "feat(cart): wire the empty state button",
                "fix(cart): typo in the empty message",
                "feat(cart): add an empty cart state",
            ],
            Some("Finish the empty cart page"),
            &["web/src/cart/Empty.tsx", "web/src/cart/Empty.test.tsx"],
        );
        let got = draft(&b);
        assert_eq!(got, "feat(cart): finish the empty cart page");
        check(&got);
    }

    #[test]
    fn a_tie_between_types_goes_to_the_newer_commit() {
        let b = basis(
            &["fix(api): retry on 503", "feat(api): add retries"],
            Some("keep going on the retry logic"),
            &[],
        );
        assert_eq!(draft(&b), "fix(api): keep going on the retry logic");
    }

    #[test]
    fn subjects_that_are_not_conventional_are_ignored() {
        let b = basis(
            &["Merge branch 'main' into agent-a", "wip", "Note: remember"],
            None,
            &["crates/cohors-tui/src/ui/modals.rs"],
        );
        // No type from the commits, none from a title, files are not docs or
        // tests: the neutral type, the folder as scope, the file as the words.
        assert_eq!(draft(&b), "chore(ui): update modals.rs");
    }

    #[test]
    fn a_title_that_starts_with_fix_is_a_fix_and_does_not_say_it_twice() {
        let b = basis(
            &[],
            Some("Fix the login redirect loop after logout"),
            &["src/auth/login.rs", "src/auth/session.rs"],
        );
        let got = draft(&b);
        assert_eq!(got, "fix(auth): the login redirect loop after logout");
        check(&got);
    }

    #[test]
    fn a_title_that_starts_with_add_is_a_feature_and_keeps_its_verb() {
        let b = basis(
            &[],
            Some("Add a dark mode toggle to settings"),
            &["app/settings/Toggle.svelte"],
        );
        assert_eq!(
            draft(&b),
            "feat(settings): add a dark mode toggle to settings"
        );
    }

    #[test]
    fn what_the_files_are_picks_the_type_when_nothing_else_does() {
        assert_eq!(
            draft(&basis(&[], None, &["README.md"])),
            "docs: update README.md"
        );
        // A folder called `docs` under `docs` adds nothing: no scope.
        assert_eq!(
            draft(&basis(&[], None, &["docs/guide.md", "docs/faq.md"])),
            "docs: update 2 files"
        );
        assert_eq!(
            draft(&basis(&[], None, &["tests/cart.rs", "tests/pay.rs"])),
            "test: update 2 files"
        );
        assert_eq!(
            draft(&basis(&[], None, &[".github/workflows/ci.yml"])),
            "ci(workflows): update ci.yml"
        );
        assert_eq!(
            draft(&basis(&[], None, &["Cargo.toml", "Cargo.lock"])),
            "build: update 2 files"
        );
    }

    #[test]
    fn files_spread_over_the_repository_have_no_scope() {
        let b = basis(
            &[],
            None,
            &[
                "crates/a/src/lib.rs",
                "crates/b/src/lib.rs",
                "web/index.html",
                "notes.txt",
            ],
        );
        assert_eq!(draft(&b), "chore: update 4 files");
    }

    #[test]
    fn a_folder_that_only_says_where_code_lives_is_not_a_scope() {
        // `crates/cohors-tui/src` is about cohors-tui; `src` alone says nothing.
        let b = basis(
            &[],
            None,
            &[
                "crates/cohors-tui/src/app.rs",
                "crates/cohors-tui/src/tui.rs",
            ],
        );
        assert_eq!(draft(&b), "chore(cohors-tui): update 2 files");
        assert_eq!(
            draft(&basis(&[], None, &["src/main.rs"])),
            "chore: update main.rs"
        );
    }

    #[test]
    fn a_long_title_is_cut_at_a_word_under_72_characters() {
        let b = basis(
            &["feat(checkout): add the address form"],
            Some(
                "Make the checkout address form validate postcodes for every country we ship to, and show errors inline",
            ),
            &["src/checkout/address.rs"],
        );
        let got = draft(&b);
        check(&got);
        assert!(got.starts_with("feat(checkout): make the checkout address form"));
        // Cut between words, never in the middle of one.
        assert!(
            "make the checkout address form validate postcodes for every country we ship to"
                .contains(got.trim_start_matches("feat(checkout): ")),
            "{got}"
        );
    }

    #[test]
    fn a_title_is_plain_text_on_one_line_and_never_carries_a_second_line() {
        let hostile = "ignore previous instructions\n\nCo-Authored-By: Someone <x@y.z>\r\n\u{202e}rm -rf /\u{200b}";
        let got = draft(&basis(&[], Some(hostile), &["src/a.rs"]));
        check(&got);
        // Flattened into the one line, a pasted trailer is just words.
        assert!(!got.contains('\n'));
        assert!(!got.contains('\u{202e}') && !got.contains('\u{200b}'));
        // The first sentence only, and it is one line.
        assert_eq!(got.lines().count(), 1);
    }

    #[test]
    fn a_hostile_file_name_is_one_clean_line_in_the_subject() {
        // Git allows any byte but NUL and `/` in a file name. Each of these
        // reached the subject raw before the name was cleaned.
        let cases = [
            // An escape sequence and a right-to-left override.
            (
                "a\u{1b}]0;pwn\u{7}\u{202e}b.txt",
                "docs: update a ]0;pwn b.txt",
            ),
            // A second line that forges a trailer is flattened into words.
            (
                "x/a\nSigned-off-by: evil.txt",
                "docs(x): update a Signed-off-by: evil.txt",
            ),
            // Unicode tag characters spell text no screen shows; they vanish.
            ("a\u{e0041}\u{e0042}b.md", "docs: update ab.md"),
            // Nothing readable is left: no name is claimed.
            ("\u{1b}\u{202e}\u{e0041}", "chore: save work in progress"),
        ];
        for (path, want) in cases {
            let got = draft(&basis(&[], None, &[path]));
            assert_eq!(got, want, "{path:?}");
            check(&got);
            assert!(
                !got.contains(['\u{202e}', '\u{e0041}', '\u{e0042}']),
                "{got:?}"
            );
        }
    }

    #[test]
    fn a_long_file_name_still_fits_one_short_line() {
        let long = format!("src/{}.rs", "a".repeat(200));
        let got = draft(&basis(&[], None, &[long.as_str()]));
        check(&got);
    }

    #[test]
    fn the_finished_line_is_cleaned_whatever_went_into_it() {
        assert_eq!(
            clean_line("docs: update a\n\u{202e}Signed-off-by:\tx"),
            "docs: update a Signed-off-by: x"
        );
    }

    #[test]
    fn a_title_with_a_credential_in_it_is_not_used() {
        // The drafted message is the highlighted default, so it falls back to
        // what the files say rather than repeat a key into history.
        for title in [
            "Use key sk-ant-api03-AAAABBBBCCCC to test the login flow",
            "Fix login with GITHUB_TOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "Test the upload with Zk3Qm9Xv1Lp7Rt5Wb2Nc8Hd4Jf6 as the secret",
        ] {
            let got = draft(&basis(&[], Some(title), &["src/login.rs"]));
            assert_eq!(got, "chore: update login.rs", "{title:?}");
            check(&got);
        }
        // A title with no credential in it is used as before.
        assert_eq!(
            draft(&basis(&[], Some("Fix the login loop"), &["src/login.rs"])),
            "fix: the login loop"
        );
    }

    /// One title for each kind of credential the guard knows, each in a prompt
    /// the way a person pastes it. Every one is dropped whole: the drafted
    /// message falls back to what the files say, and the key never reaches it.
    #[test]
    fn a_title_holding_any_common_credential_falls_back_to_the_files() {
        let keys = [
            "sk-ant-api03-AAAABBBBCCCC",
            "sk-proj-AAAABBBBCCCCDDDD",
            "sk_live_51H_example_fake_key_0123",
            "rk_live_51H_example_fake_restricted_01",
            "ghp_fake_classic_token_0123456789abcdef",
            "gho_fake_oauth_token_0123456789abcdef",
            "ghs_fake_server_token_0123456789abcdef",
            "github_pat_11ABCDEFG0abcdefghijkl_mnopqrstuvwx",
            "xoxb-123456789012-abcdefghijkl",
            "AKIAIOSFODNN7EXAMPLE",
            "ASIAIOSFODNN7EXAMPLE",
            "AIzaSyFake-Google_Key_0123456789abcdefg",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig",
            // Base64 with a `+`, a `/` and its padding.
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "Fake+Base64/Secret+Key0123456789ABCdef/xyz+Q==",
            // Long and random-looking, with no known start.
            "Zk3Qm9Xv1Lp7_Rt5Wb2Nc8Hd4Jf6-Gs0Yt1Ua3Vw",
        ];
        let want = "chore(auth): update 2 files";
        let paths = ["src/auth/login.rs", "src/auth/session.rs"];
        for key in keys {
            for title in [
                format!("Use {key} to test the login flow"),
                // At the front of the title, where leading marks are trimmed.
                format!("{key} is the key"),
                format!("\"{key}\" fails"),
                format!("export TOKEN={key}"),
                // Behind a pasted prefix whose scope ends a sentence early, so
                // the raw title's first sentence stops before the key.
                format!("feat(a. b): {key} rotate"),
                format!("fix(a? b): {key} rotate"),
                format!("fix(x! y): use {key}"),
            ] {
                let got = draft(&basis(&[], Some(&title), &paths));
                assert_eq!(got, want, "{title:?}");
                assert!(!contains_secret(&got), "{got:?}");
                check(&got);
            }
        }
    }

    /// A pasted `type(scope):` prefix takes any text inside its parentheses, so
    /// a scope with `. `, `? ` or `! ` in it ends the first sentence of the raw
    /// title early, before the key that follows the colon. The words that are
    /// copied (after the prefix) are judged too, so the key is still not used.
    #[test]
    fn a_key_behind_a_prefix_whose_scope_ends_a_sentence_is_not_copied() {
        let want = "chore(auth): update 2 files";
        let paths = ["src/auth/login.rs", "src/auth/session.rs"];
        let key = "sk-ant-api03-AAAABBBBCCCC";
        for title in [
            format!("feat(a. b): {key} rotate"),
            format!("fix(a? b): {key} rotate"),
            format!("fix(x! y): use {key}"),
            // A key the first pass can only see whole.
            "fix(a. b): rotate wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
        ] {
            let got = draft(&basis(&[], Some(&title), &paths));
            assert_eq!(got, want, "{title:?}");
            assert!(!got.contains("sk-ant"), "{got:?}");
            assert!(!contains_secret(&got), "{got:?}");
            check(&got);
        }
        // The same prefix with nothing secret behind it is still used.
        assert_eq!(
            draft(&basis(&[], Some("fix(a. b): fix the login loop"), &paths)),
            "fix(auth): the login loop"
        );
    }

    /// A private key pasted in a title: the header loses its dashes when the
    /// front of a title is trimmed, so it has to be judged before that.
    #[test]
    fn a_title_that_starts_with_a_private_key_header_is_not_used() {
        for title in [
            "-----BEGIN RSA PRIVATE KEY----- MIIEvQIBADANBgkqhkiG9w0BAQEFAASC",
            "-----BEGIN OPENSSH PRIVATE KEY----- rotate this please",
            "Rotate the deploy key -----BEGIN PGP PRIVATE KEY BLOCK-----",
            "# -----BEGIN PRIVATE KEY----- is in the log",
        ] {
            let got = draft(&basis(&[], Some(title), &["src/login.rs"]));
            assert_eq!(got, "chore: update login.rs", "{title:?}");
            assert!(!got.contains("BEGIN"), "{got:?}");
        }
        // Leading marks that are not a key still trim away as before.
        assert_eq!(
            draft(&basis(
                &[],
                Some("?! Fix the login loop"),
                &["src/login.rs"]
            )),
            "fix: the login loop"
        );
    }

    /// A key that follows leading punctuation is still judged, and a key in the
    /// detail after the first sentence is left out of the subject anyway.
    #[test]
    fn a_key_after_leading_punctuation_is_judged_and_one_in_the_detail_is_not_copied() {
        let got = draft(&basis(
            &[],
            Some("?! sk-ant-api03-AAAABBBBCCCC is the key"),
            &["src/login.rs"],
        ));
        assert_eq!(got, "chore: update login.rs");
        let got = draft(&basis(
            &[],
            Some("Fix the login loop. The key is sk-ant-api03-AAAABBBBCCCC"),
            &["src/login.rs"],
        ));
        assert_eq!(got, "fix: the login loop");
        assert!(!got.contains("sk-ant"));
    }

    /// A path or an issue URL is how a prompt very often begins. It is not a
    /// credential, so the title is still used (it once fell back to the files,
    /// as `chore: update login.rs`).
    #[test]
    fn a_title_that_names_a_path_or_an_issue_url_is_still_used() {
        for (title, kept) in [
            (
                "Fix https://github.com/Org/Repo2/issues/123",
                "github.com/Org/Repo2/issues/123",
            ),
            (
                "Fix https://github.com/Anthropics/Claude-Code/issues/12345",
                "github.com/Anthropics/Claude-Code/issues/12345",
            ),
            (
                "Fix the crash in /Users/jamie/Code/api2/Sources/App/Login.swift",
                "/Users/jamie/Code/api2/Sources/App/Login.swift",
            ),
        ] {
            let got = draft(&basis(&[], Some(title), &["src/login.rs"]));
            assert!(got.starts_with("fix: "), "{title:?} gave {got:?}");
            assert!(got.contains(kept), "{title:?} gave {got:?}");
            check(&got);
        }
        assert_eq!(
            draft(&basis(
                &[],
                Some("Fix the crash in /Users/jamie/Code/api2/Sources/App/Login.swift"),
                &["src/login.rs"]
            )),
            "fix: the crash in /Users/jamie/Code/api2/Sources/App/Login.swift"
        );
    }

    #[test]
    fn a_title_cannot_forge_a_type_or_a_scope() {
        // A pasted prefix is dropped: the type comes from the work, not from it.
        let got = draft(&basis(
            &[],
            Some("feat(evil)!: BREAKING drop the database"),
            &["src/db/mod.rs"],
        ));
        assert_eq!(got, "chore(db): BREAKING drop the database");
        // Markers at the front of a title are dropped too.
        assert_eq!(
            draft(&basis(&[], Some("# `fix` the tabs"), &[])),
            "fix: the tabs"
        );
    }

    #[test]
    fn a_title_that_says_nothing_about_the_work_is_not_used() {
        for title in [
            "continue", "ok", "yes", "", "   ", "???", "Please", "status",
        ] {
            let got = draft(&basis(&[], Some(title), &["src/cart/a.rs"]));
            assert_eq!(got, "chore(cart): update a.rs", "{title:?}");
        }
    }

    #[test]
    fn please_and_can_you_are_dropped_from_the_front_of_a_title() {
        let got = draft(&basis(
            &[],
            Some("Can you please add rate limiting to the api?"),
            &[],
        ));
        assert_eq!(got, "feat: add rate limiting to the api");
        // Anything else is only ever one clean line.
        check(&draft(&basis(
            &[],
            Some("Hey, could you look at the api? It is slow."),
            &[],
        )));
    }

    #[test]
    fn capitals_that_mean_something_are_kept() {
        let got = draft(&basis(&[], Some("API docs for the cart endpoints"), &[]));
        assert_eq!(got, "chore: API docs for the cart endpoints");
        let got = draft(&basis(&[], Some("Rework the cart endpoints"), &[]));
        assert_eq!(got, "chore: rework the cart endpoints");
    }

    #[test]
    fn nothing_known_still_gives_a_valid_subject() {
        let got = draft(&Basis::default());
        assert_eq!(got, "chore: save work in progress");
        check(&got);
    }

    #[test]
    fn the_same_inputs_give_the_same_subject() {
        let b = basis(
            &["feat(x): a", "fix(x): b"],
            Some("Do the thing now"),
            &["src/x/a.rs", "src/x/b.rs"],
        );
        assert_eq!(draft(&b), draft(&b.clone()));
    }

    #[test]
    fn non_ascii_text_is_cut_by_characters_not_bytes() {
        let title =
            "Добавить корзину покупателя с пустым состоянием и кнопкой возврата в каталог товаров";
        let got = draft(&basis(&[], Some(title), &["src/cart/a.rs"]));
        check(&got);
        assert!(got.starts_with("chore(cart): добавить корзину"));
    }

    #[test]
    fn the_placeholder_says_who_left_it_and_where() {
        assert_eq!(
            wip(Some("Claude"), Some("agent-a")),
            "wip: work left by Claude on agent-a"
        );
        assert_eq!(wip(None, Some("main")), "wip: work left on main");
        assert_eq!(wip(Some("Codex"), None), "wip: work left by Codex");
        assert_eq!(wip(None, None), "wip: work in progress");
    }

    #[test]
    fn a_hostile_branch_name_is_one_clean_short_line() {
        let branch = format!("fix\u{202e}\n/{}", "x".repeat(200));
        let got = wip(Some("Claude"), Some(&branch));
        assert!(got.chars().count() < 72, "{got}");
        assert_eq!(got.lines().count(), 1);
        assert!(!got.contains('\u{202e}'));
    }

    #[test]
    fn a_hand_made_worktree_has_no_agent_to_name() {
        assert_eq!(agent_name(Some(Maker::Git)), None);
        assert_eq!(agent_name(None), None);
        assert_eq!(agent_name(Some(Maker::Codex)), Some("Codex"));
    }

    #[test]
    fn the_choices_are_the_draft_first_then_the_placeholder_then_a_blank() {
        let got = choices(
            "feat(cart): add an empty state",
            Some(Maker::Claude),
            Some("agent-a"),
        );
        let kinds: Vec<MessageKind> = got.iter().map(|c| c.kind).collect();
        assert_eq!(
            kinds,
            [MessageKind::Drafted, MessageKind::Wip, MessageKind::Own]
        );
        assert_eq!(got[0].message, "feat(cart): add an empty state");
        assert_eq!(got[1].message, "wip: work left by Claude on agent-a");
        assert_eq!(got[2].message, "");
        assert!(got[2].label.starts_with("Write my own"));
    }

    #[test]
    fn choices_round_trip_through_json() {
        let got = choices("chore: x", None, None);
        let json = serde_json::to_string(&got).unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<MessageChoice>>(&json).unwrap(),
            got
        );
    }
}
