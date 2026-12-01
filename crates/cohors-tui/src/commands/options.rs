//! `cohors options <repo>[/<worktree>]` — what can be done with one checkout,
//! best first, each with the command that does it.
//!
//! The list is not decided here. `cohors_core::options` decides it, the fleet
//! facade gathers what it needs ([`cohors_fleet::options_report`]), and the MCP
//! `options` tool returns the same record, so a person at a terminal and an
//! agent are told the same thing. This module only lays it out: a report for
//! a person, and (piped, or with `--json`) the record itself.

use anyhow::Result;
use cohors_core::OptionsReport;
use cohors_core::options::TargetError;

use super::{
    ExitCode, bold, brand, dim, masthead, now_secs, reads, report_on_a_pipe, wants_color,
    wants_report, wrap_whole,
};
use crate::cli::Cli;
use crate::ui::text::safe;

/// Where an option's text starts: under its label, past the number.
const INDENT: usize = 5;

pub fn run(cli: &Cli, target: &str, json: bool) -> Result<()> {
    let human = wants_report(json);
    let color = wants_color(human);
    let report = load(cli, target)?;
    if !human {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    // A page has a width to fit; a program reading `--report` on a pipe has
    // none and gets each line whole.
    let width = (!report_on_a_pipe()).then(|| super::look::get().width.max(40));
    print!("{}", render(&report, width, color));
    Ok(())
}

/// The options record for the checkout `target` names, or the explanation a
/// person needs when it names nothing (close names, or the worktrees the
/// repository has). A miss exits with the status that explanation carries, so
/// `cohors options` and `cohors handback` fail the same way.
pub(super) fn load(cli: &Cli, target: &str) -> Result<OptionsReport> {
    let scanner = crate::scan::from_cli(cli)?;
    let snapshots = scanner.scan();
    let home = cohors_config::paths::home_dir().ok();
    let found = cohors_fleet::options_report(
        &snapshots,
        target,
        home.as_deref().map(|h| h.as_std_path()),
        now_secs(),
    );
    match found {
        Ok(report) => Ok(report),
        Err(TargetError::NoWorktree { .. } | TargetError::Ambiguous(_) | TargetError::NoRepo)
            if matches!(
                cohors_core::find_target(&snapshots, target),
                Err(TargetError::NoRepo | TargetError::Ambiguous(_))
            ) =>
        {
            // The usual explanation: close names, or the repos that fit.
            reads::resolve_or_explain(&snapshots, target, &scanner.roots())?;
            eprintln!("cohors: no repository matches `{}`", safe(target));
            Err(ExitCode(1).into())
        }
        Err(err) => {
            // A worktree the repository does not have: say which it has.
            eprintln!("cohors: {}", safe(&err.to_string()));
            Err(ExitCode(2).into())
        }
    }
}

/// How far a step's continuation lines are pushed in, so a long step reads as
/// one item under its number (`1. push: ...` and then the rest under `push`).
const HANG: usize = 3;

/// `text` as lines of an option's text column, broken between words to fit
/// `width` (`None`: whole). A word wider than the column (a folder) is never
/// cut: it stands on a line of its own, whole, because a clipped path is a
/// path nobody can use. `hang` columns of every line after the first are left
/// blank.
fn lines(text: &str, width: Option<usize>, hang: usize) -> Vec<String> {
    let text = safe(text);
    let wrapped = match width.map(|w| w.saturating_sub(INDENT + 1 + hang)) {
        Some(room) if text.chars().count() > room => wrap_whole(&text, room),
        _ => vec![text],
    };
    let blank = " ".repeat(hang);
    wrapped
        .into_iter()
        .enumerate()
        .map(|(i, line)| {
            if i == 0 {
                line
            } else {
                format!("{blank}{line}")
            }
        })
        .collect()
}

/// The report: a heading naming the checkout and what it holds, then each
/// option numbered, the recommended one first and marked, with why, its steps
/// and its command. The command is never broken, so it always pastes.
pub fn render(report: &OptionsReport, width: Option<usize>, color: bool) -> String {
    let who = report
        .maker
        .map(|m| format!("made by {}, ", m.label()))
        .unwrap_or_default();
    let mut out = masthead(
        &format!("options: {}", safe(&report.target)),
        &format!("{who}{}", safe(&report.state)),
        color,
    );
    if report.options.is_empty() {
        out.push_str(&format!(
            "  {}\n",
            dim(
                color,
                "this repository has no folder on this machine, so there is nothing to do with it"
            )
        ));
        return out;
    }
    let pad = " ".repeat(INDENT);
    for (i, option) in report.options.iter().enumerate() {
        let mark = if option.recommended {
            format!("  {}", brand(color, "recommended"))
        } else {
            String::new()
        };
        out.push_str(&format!(
            "  {}  {}{mark}\n",
            bold(color, &format!("{:>2}", i + 1)),
            bold(color, &safe(&option.label)),
        ));
        for line in lines(&option.why, width, 0) {
            out.push_str(&format!("{pad}{}\n", dim(color, &line)));
        }
        for (n, step) in option.steps.iter().enumerate() {
            let text = format!("{}. {}: {}", n + 1, step.verb, step.touches);
            for line in lines(&text, width, HANG) {
                out.push_str(&format!("{pad}{}\n", dim(color, &line)));
            }
        }
        // The commit message cohors drafted, for an option that commits. The
        // command's `<message>` is the person's to fill in: this is a start.
        if let Some(message) = &option.message {
            for line in lines(
                &format!("message drafted from the work: {message}"),
                width,
                0,
            ) {
                out.push_str(&format!("{pad}{}\n", dim(color, &line)));
            }
        }
        // What it can change, so nothing is a surprise.
        let mut flags = Vec::new();
        if option.writes {
            flags.push("changes the repository");
        }
        if option.touches_remote {
            flags.push("talks to the remote");
        }
        if option.removes_files {
            flags.push("deletes a folder");
        }
        if !flags.is_empty() {
            for line in lines(&flags.join(", "), width, 0) {
                out.push_str(&format!("{pad}{}\n", dim(color, &line)));
            }
        }
        out.push_str(&format!(
            "{pad}{}\n\n",
            brand(color, &safe(&option.command))
        ));
    }
    out.push_str(&super::key_bar(
        &[
            ("run a command", "to do it"),
            ("--json", "for scripts and agents"),
        ],
        color,
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::look::{self, Look, Style};

    const NOW: i64 = 1_700_000_000;

    fn report_for(key: &str) -> OptionsReport {
        let fleet = cohors_core::demo::fleet(NOW);
        cohors_fleet::options_report(&fleet, key, None, NOW).unwrap()
    }

    /// The demo's worktrees hold work: the report says whose it is, what it
    /// holds, and lists the options best first with a command each.
    #[test]
    fn the_report_names_the_work_and_lists_the_options_best_first() {
        let r = report_for("web-app/empty-cart");
        let text = render(&r, None, false);
        assert!(text.contains("options: web-app/empty-cart"), "{text}");
        assert!(text.contains("made by Claude"), "{text}");
        assert!(text.contains("uncommitted files"), "{text}");
        // The first option is the recommended one, and says so once.
        let first = text.find(" 1  ").expect("a first option");
        let mark = text.find("recommended").expect("a recommendation");
        assert!(
            mark > first && text.matches("recommended").count() == 1,
            "{text}"
        );
        // Every option carries its exact command, unbroken.
        for option in &r.options {
            assert!(text.contains(&option.command), "{}: {text}", option.label);
        }
        // What a step touches is visible before anything runs.
        assert!(text.contains("1. "), "{text}");
    }

    /// An option that commits says which message was drafted for it, and one
    /// that does not says nothing of the kind.
    #[test]
    fn an_option_that_commits_shows_the_message_drafted_for_it() {
        let r = report_for("web-app/empty-cart");
        let text = render(&r, None, false);
        let drafted = r
            .options
            .iter()
            .filter_map(|o| o.message.as_deref())
            .collect::<Vec<_>>();
        assert!(!drafted.is_empty(), "a save carries a message: {r:?}");
        for message in &drafted {
            assert!(
                text.contains(&format!("message drafted from the work: {message}")),
                "{text}"
            );
        }
        // Once per option that commits, and for no other.
        assert_eq!(
            text.matches("message drafted from the work").count(),
            r.options.iter().filter(|o| o.needs_message()).count()
        );
    }

    #[test]
    fn what_an_option_can_change_is_said() {
        let r = report_for("web-app/cart-drawer");
        let text = render(&r, None, false);
        assert!(text.contains("talks to the remote"), "{text}");
        assert!(text.contains("changes the repository"), "{text}");
    }

    /// The CLI's JSON is the record the MCP tool returns, and its option list
    /// is exactly the core function's, for every checkout of the demo fleet.
    #[test]
    fn the_json_carries_exactly_the_core_functions_list_for_every_checkout() {
        let fleet = cohors_core::demo::fleet(NOW);
        let mut seen = 0;
        for repo in &fleet {
            let keys = std::iter::once(repo.name.clone()).chain(
                repo.worktrees
                    .iter()
                    .map(|w| format!("{}/{}", repo.name, w.name)),
            );
            for key in keys {
                let mut report = cohors_fleet::options_report(&fleet, &key, None, NOW).unwrap();
                // Only the drafted message is added to the core's list.
                for option in &mut report.options {
                    option.message = None;
                }
                let value = serde_json::to_value(&report).unwrap();
                let target = cohors_core::find_target(&fleet, &key).unwrap();
                let want = serde_json::to_value(cohors_core::options::options(&target, None, NOW))
                    .unwrap();
                assert_eq!(value["options"], want, "{key}: the CLI drifted from core");
                seen += 1;
            }
        }
        assert!(seen > fleet.len(), "the demo's worktrees are checked too");
    }

    #[test]
    fn a_checkout_with_no_folder_says_so() {
        let mut fleet = cohors_core::demo::fleet(NOW);
        fleet[0].path = None;
        let name = fleet[0].name.clone();
        let r = cohors_fleet::options_report(&fleet, &name, None, NOW).unwrap();
        assert!(r.options.is_empty());
        assert!(render(&r, None, false).contains("no folder on this machine"));
    }

    /// A folder longer than the text column at 80 columns, as a worktree
    /// kept deep inside a client's tree has.
    const DEEP: &str = "/Users/someone/Work/clients/acme-payments-platform/services/billing/.claude/worktrees/fix-login-redirect-loop";

    /// `web-app/empty-cart` (3 uncommitted files, quiet) with its folder
    /// moved to [`DEEP`], and the same worktree made clean and pushed, so its
    /// removal names the folder too.
    fn deep_reports() -> Vec<OptionsReport> {
        let mut dirty = cohors_core::demo::fleet(NOW);
        let web = dirty.iter_mut().find(|r| r.name == "web-app").unwrap();
        let wt = web
            .worktrees
            .iter_mut()
            .find(|w| w.name == "empty-cart")
            .unwrap();
        wt.path = DEEP.into();
        let mut clean = dirty.clone();
        let web = clean.iter_mut().find(|r| r.name == "web-app").unwrap();
        let wt = web
            .worktrees
            .iter_mut()
            .find(|w| w.name == "empty-cart")
            .unwrap();
        wt.status = cohors_core::WorktreeStatus::default();
        wt.unpushed = 0;
        wt.unpushed_unique = 0;
        wt.touched = None;
        [&dirty, &clean]
            .into_iter()
            .map(|fleet| {
                cohors_fleet::options_report(fleet, "web-app/empty-cart", None, NOW).unwrap()
            })
            .collect()
    }

    /// The report the way `run` lays it out for a terminal `columns` wide: the
    /// look drawn to the shared width, the text wrapped to the same.
    fn at(report: &OptionsReport, columns: usize) -> String {
        let width = look::drawing_width(columns);
        look::with(
            Look {
                style: Style::Panel,
                ascii: true,
                width,
            },
            || render(report, Some(width.max(40)), false),
        )
    }

    /// At 80, 100 and 140 columns the report takes the terminal's width (as
    /// the other reports do, up to the frame's widest), cuts nothing with an
    /// ellipsis, keeps a folder whole, and never breaks a command: a command
    /// or a folder wider than the page stands on a line of its own, unboxed,
    /// for the terminal to wrap and a copy to take whole.
    #[test]
    fn the_report_fits_80_100_and_140_columns_and_cuts_nothing() {
        for columns in [80, 100, 140] {
            let drawn = look::drawing_width(columns);
            for report in deep_reports() {
                let text = at(&report, columns);
                assert!(
                    !text.contains('…') && !text.contains("..."),
                    "{columns}: {text}"
                );
                // The folder is whole where it is named, and every command is.
                assert!(text.contains(DEEP), "{columns}: {text}");
                for option in &report.options {
                    assert!(text.contains(&option.command), "{columns}: {text}");
                }
                for line in text.lines() {
                    let wide = line.chars().count() > drawn;
                    let one_token = line.split_whitespace().count() <= 1;
                    let command = line.trim_start().starts_with("cohors ");
                    assert!(
                        !wide || one_token || command,
                        "{columns} columns, {} wide, drawn to {drawn}: {line}",
                        line.chars().count()
                    );
                }
                // The frame is the terminal's width, not a fixed narrow one.
                let rule = text
                    .lines()
                    .find(|l| l.trim_start().starts_with("--") && l.contains("cohors v"))
                    .unwrap();
                assert_eq!(rule.chars().count(), drawn, "{columns}: {rule}");
            }
        }
    }

    /// What each width looks like, so a change to the layout is seen and
    /// reviewed rather than slipped in.
    #[test]
    fn snapshot_the_report_at_80_100_and_140_columns() {
        let reports = deep_reports();
        insta::assert_snapshot!("options_dirty_80", at(&reports[0], 80));
        insta::assert_snapshot!("options_dirty_100", at(&reports[0], 100));
        insta::assert_snapshot!("options_dirty_140", at(&reports[0], 140));
        insta::assert_snapshot!("options_clean_80", at(&reports[1], 80));
        insta::assert_snapshot!("options_clean_140", at(&reports[1], 140));
    }

    /// A step that runs to a second line is indented under its verb.
    #[test]
    fn a_long_step_continues_under_its_verb() {
        let reports = deep_reports();
        let text = at(&reports[0], 80);
        let open = text
            .lines()
            .position(|l| l.contains("open: worktree empty-cart at"))
            .expect("the open step");
        let next = text.lines().nth(open + 1).unwrap();
        assert!(
            next.starts_with("        ") && next.trim() == DEEP,
            "{next:?}"
        );
    }

    #[test]
    fn long_text_is_wrapped_but_the_command_is_not() {
        let r = report_for("web-app/empty-cart");
        let text = render(&r, Some(48), false);
        for option in &r.options {
            assert!(text.contains(&option.command), "{}", option.label);
        }
        // The text under each option fits the page; only a command, or a
        // single word that is wider than the page (a folder, kept whole
        // rather than cut), may not.
        assert!(
            text.lines()
                .filter(|l| l.starts_with("     ") && !l.contains("cohors "))
                .all(|l| l.chars().count() <= 48 || l.split_whitespace().count() == 1),
            "{text}"
        );
    }
}
