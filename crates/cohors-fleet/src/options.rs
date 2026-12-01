//! The read path behind "what can I do with this checkout?".
//!
//! `cohors_core::options` decides; this module only gathers what it decides
//! from: the one repository's snapshot and, when the user's home folder is
//! known, the agent conversations that ran in it. The CLI (`cohors options`)
//! and the MCP `options` tool both call [`options_report`], so a person and
//! an agent get one and the same list.

use std::path::Path;

use cohors_core::RepoSnapshot;
use cohors_core::options::{OptionsReport, TargetError, find_target, report};
use cohors_core::suggest::AgentSession;

/// The agent conversations that ran in `repo` (its folder or a worktree of
/// it), newest first. Only this repository is searched, so asking about one
/// checkout never reads every agent transcript on the machine.
pub fn sessions_of(repo: &RepoSnapshot, home: Option<&Path>, now: i64) -> Vec<AgentSession> {
    home.map(|home| crate::agent_sessions(std::slice::from_ref(repo), home, now))
        .unwrap_or_default()
}

/// Whether any repository holds work in a linked worktree, which is when the
/// agent conversations are worth reading at all.
fn any_worktree_work(snapshots: &[RepoSnapshot]) -> bool {
    snapshots
        .iter()
        .any(|s| s.worktrees.iter().any(|w| !w.missing && w.holds_work()))
}

/// The conversations the overview's guidance needs: those of the whole fleet,
/// but only read when some worktree holds work for them to be about.
pub fn sessions_for_guidance(
    snapshots: &[RepoSnapshot],
    home: Option<&Path>,
    now: i64,
) -> Vec<AgentSession> {
    match home {
        Some(home) if any_worktree_work(snapshots) => crate::agent_sessions(snapshots, home, now),
        _ => Vec::new(),
    }
}

/// The options for the checkout `key` names (`api`, `api/agent-a`, or a
/// worktree's folder), with everything a surface shows about it. `home` is
/// where the agents keep their sessions; `None` means none are known.
pub fn options_report(
    snapshots: &[RepoSnapshot],
    key: &str,
    home: Option<&Path>,
    now: i64,
) -> Result<OptionsReport, TargetError> {
    let target = find_target(snapshots, key)?;
    // Only this repository is searched: its main row, and, when its worktrees
    // are rows of the fleet (a lone repository's, or ones kept beside it),
    // those rows too, so a conversation that ran in one is found.
    let rows: Vec<RepoSnapshot> = snapshots
        .iter()
        .filter(|s| s.main_checkout() == target.repo.main_checkout())
        .cloned()
        .collect();
    let sessions = home
        .map(|home| crate::agent_sessions(&rows, home, now))
        .unwrap_or_default();
    let mut report = report(&target, &sessions, now);
    // What the model cannot hold: ignored files a removal would delete.
    note_ignored_files(&mut report);
    // The commit message each saving option would use, drafted offline from
    // what the checkout holds (read only when an option commits).
    let has_remote = target.repo.remote_url.is_some() || target.repo.upstream.is_some();
    crate::message::draft_messages(&mut report, has_remote);
    Ok(report)
}

/// Look inside the worktree that `report` is about, for the one thing the
/// model of it cannot show: files git ignores (a `.env`, a local settings
/// file) that exist nowhere else. `git worktree remove` takes them along, so
/// the removal refuses; when it would, the options that end in a removal name
/// the files and go behind the ones that can be carried out (see
/// [`OptionsReport::hold_back_removal`]), instead of recommending a removal
/// that is certain to be refused. The listing is the write layer's own
/// ([`cohors_actions::ignored_content`]), so this and the removal cannot
/// disagree.
///
/// Reads the disk only for a linked worktree whose list holds a removal. When
/// git cannot list the folder the report is left as it is: guessing would be
/// worse than the removal's own refusal, which says why when it is tried.
pub fn note_ignored_files(report: &mut OptionsReport) {
    if report.worktree.is_none() || !report.options.iter().any(|o| o.removes_files) {
        return;
    }
    let Some(path) = report.path.as_deref() else {
        return;
    };
    if let Ok(found) = cohors_actions::ignored_content(camino::Utf8Path::new(path)) {
        report.hold_back_removal(&found.files);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use cohors_core::OptionKind;

    pub(crate) const NOW: i64 = 1_700_000_000;
    /// A session id as a runner writes one (anything else is skipped).
    pub(crate) const ID: &str = "aaaa1111-2222-4333-8444-555566667777";

    #[test]
    fn the_report_is_the_core_functions_answer_for_the_named_checkout() {
        let fleet = cohors_core::demo::fleet(NOW);
        let web = fleet.iter().find(|r| r.name == "web-app").unwrap();
        for wt in &web.worktrees {
            let key = format!("web-app/{}", wt.name);
            let mut got = options_report(&fleet, &key, None, NOW).unwrap();
            let target = find_target(&fleet, &key).unwrap();
            // The only thing added to the core's list is the drafted message.
            for option in &mut got.options {
                option.message = None;
            }
            assert_eq!(
                got.options,
                cohors_core::options::options(&target, None, NOW)
            );
            assert_eq!(got.target, key);
            assert!(got.options[0].recommended);
        }
        // The repository itself is a target too.
        let got = options_report(&fleet, "web-app", None, NOW).unwrap();
        assert_eq!(got.worktree, None);
        assert_eq!(got.maker, None);
    }

    #[test]
    fn a_name_that_fits_nothing_says_so() {
        let fleet = cohors_core::demo::fleet(NOW);
        assert_eq!(
            options_report(&fleet, "no-such-repo", None, NOW).unwrap_err(),
            TargetError::NoRepo
        );
        assert!(matches!(
            options_report(&fleet, "web-app/nope", None, NOW).unwrap_err(),
            TargetError::NoWorktree { .. }
        ));
    }

    /// The demo fleet with a Claude Code session recorded under `home`, in the
    /// folder of `web-app`'s `empty-cart` worktree (quiet for two hours, its
    /// conversation last active an hour ago). The folder is kept alive by the
    /// returned guard.
    pub(crate) fn fleet_with_a_session(
        home: &std::path::Path,
    ) -> (Vec<RepoSnapshot>, tempfile::TempDir) {
        let mut fleet = cohors_core::demo::fleet(NOW);
        let web = fleet.iter_mut().find(|r| r.name == "web-app").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let wt_path = root.join(".claude/worktrees/empty-cart");
        std::fs::create_dir_all(&wt_path).unwrap();
        let wt_path = camino::Utf8PathBuf::from_path_buf(wt_path).unwrap();
        web.path = Some(camino::Utf8PathBuf::from_path_buf(root).unwrap());
        // Put the worktree where the session ran, long enough ago to be quiet.
        let wt = web
            .worktrees
            .iter_mut()
            .find(|w| w.name == "empty-cart")
            .unwrap();
        wt.path = wt_path.clone();
        wt.touched = Some(NOW - 7200);
        let folder = cohors_launchpad::sessions::claude_folder(wt_path.as_std_path());
        let projects = home.join(".claude/projects").join(folder);
        std::fs::create_dir_all(&projects).unwrap();
        let line = serde_json::json!({
            "type": "user", "cwd": wt_path.as_str(),
            "message": { "content": "finish the empty cart" }
        });
        std::fs::write(projects.join(format!("{ID}.jsonl")), format!("{line}\n")).unwrap();
        // The file's own modification time is "when it was last active".
        let file = std::fs::File::options()
            .write(true)
            .open(projects.join(format!("{ID}.jsonl")))
            .unwrap();
        file.set_modified(
            std::time::UNIX_EPOCH + std::time::Duration::from_secs((NOW - 3600) as u64),
        )
        .unwrap();
        (fleet, dir)
    }

    #[test]
    fn a_conversation_that_ran_in_a_worktree_is_found_and_handed_back_to() {
        let home = tempfile::tempdir().unwrap();
        let (fleet, _folder) = fleet_with_a_session(home.path());
        let got = options_report(&fleet, "web-app/empty-cart", Some(home.path()), NOW).unwrap();
        assert_eq!(got.session.as_ref().map(|s| s.id.as_str()), Some(ID));
        assert_eq!(got.maker, Some(cohors_core::Maker::Claude));
        assert_eq!(got.options[0].kind, OptionKind::HandBack);
        // The option's command is the hand-back flow (which shows the request
        // and resolves this conversation itself), not a bare `agent --resume`.
        assert_eq!(got.options[0].command, "cohors handback web-app/empty-cart");
    }

    /// One hand-back, one command. Every read path that names an option's
    /// command (`cohors options`, the overview and `cohors next` behind the
    /// CLI, the MCP tools and the dashboard, and the live payload the web page
    /// and the editor extension read) says the same one, and it is
    /// `cohors handback`: the flow that shows the request and asks. It is never
    /// a bare `cohors agent --resume`, which reopens the conversation with no
    /// request at all. The option itself carries the request the flow shows.
    #[test]
    fn every_read_path_gives_the_hand_back_the_same_command_and_none_is_a_bare_resume() {
        let home = tempfile::tempdir().unwrap();
        let (mut fleet, _folder) = fleet_with_a_session(home.path());
        // Only the worktree the conversation ran in, so it is the one guided.
        fleet.retain(|r| r.name == "web-app");
        fleet[0].worktrees.retain(|w| w.name == "empty-cart");
        let target = "web-app/empty-cart";
        let want = format!("cohors handback {target}");

        // The options themselves.
        let report = options_report(&fleet, target, Some(home.path()), NOW).unwrap();
        let option = &report.options[0];
        assert_eq!(option.kind, OptionKind::HandBack);
        assert_eq!(option.command, want);
        assert_eq!(option.args, ["handback", target]);
        assert!(
            option.request.as_deref().is_some_and(|r| !r.is_empty()),
            "the option carries the request the flow shows: {option:?}"
        );

        // The overview every front-end builds, and the live payload.
        let overview = crate::overview_with_sessions(&fleet, None, Some(home.path()), NOW);
        let live = crate::live_view(
            &fleet,
            &[],
            &cohors_core::launchpad::Board::default(),
            None,
            Some(home.path()),
            NOW,
        );
        for (name, o) in [("overview", &overview), ("live", &live.overview)] {
            let guide = o
                .actions
                .iter()
                .find_map(|a| a.guide.clone())
                .unwrap_or_else(|| panic!("{name}: the worktree step carries a guide"));
            assert_eq!(guide.target, target, "{name}");
            assert_eq!(guide.kind, OptionKind::HandBack, "{name}");
            assert_eq!(guide.command, want, "{name}");
            assert_eq!(guide.args, ["handback", target], "{name}");
        }

        // No option anywhere is the plain resume.
        assert!(
            report
                .options
                .iter()
                .all(|o| !o.command.contains("--resume")),
            "{:?}",
            report.options
        );
    }

    /// A real repository `api` with a remote, and an agent's worktree
    /// `.claude/worktrees/agent-a` on its own branch, pushed: clean, saved and
    /// quiet (its commit is dated 2021), the case the engine ranks "remove"
    /// first. Everything lives in a temporary folder.
    struct Fixture {
        _tmp: tempfile::TempDir,
        main: std::path::PathBuf,
        agent: std::path::PathBuf,
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Dev")
            .env("GIT_AUTHOR_EMAIL", "dev@example.com")
            .env("GIT_COMMITTER_NAME", "Dev")
            .env("GIT_COMMITTER_EMAIL", "dev@example.com")
            .env("GIT_AUTHOR_DATE", "@1622548800 +0000")
            .env("GIT_COMMITTER_DATE", "@1622548800 +0000")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let (remote, main) = (root.join("origin.git"), root.join("api"));
            std::fs::create_dir_all(&remote).unwrap();
            git(
                &remote,
                &["-c", "init.defaultBranch=main", "init", "-q", "--bare"],
            );
            std::fs::create_dir_all(&main).unwrap();
            git(&main, &["-c", "init.defaultBranch=main", "init", "-q"]);
            git(&main, &["config", "user.name", "Dev"]);
            git(&main, &["config", "user.email", "dev@example.com"]);
            std::fs::write(main.join("a.txt"), "1\n").unwrap();
            git(&main, &["add", "."]);
            git(&main, &["commit", "-q", "-m", "init"]);
            git(
                &main,
                &["remote", "add", "origin", remote.to_str().unwrap()],
            );
            git(&main, &["push", "-q", "-u", "origin", "main"]);
            let wt = ".claude/worktrees/agent-a";
            git(
                &main,
                &["worktree", "add", "-q", wt, "-b", "worktree-agent-a"],
            );
            let agent = main.join(wt);
            git(&agent, &["push", "-q", "-u", "origin", "worktree-agent-a"]);
            Fixture {
                _tmp: tmp,
                main,
                agent,
            }
        }

        /// Make git ignore `patterns` in every worktree, leaving each one's
        /// `git status` empty (the shared `.git/info/exclude`).
        fn ignore(&self, patterns: &[&str]) {
            let exclude = self.main.join(".git/info/exclude");
            let mut text = std::fs::read_to_string(&exclude).unwrap_or_default();
            for pattern in patterns {
                text.push_str(pattern);
                text.push('\n');
            }
            std::fs::write(&exclude, text).unwrap();
        }

        /// The repository as the scan reads it, and the real clock.
        fn snapshot(&self) -> (Vec<RepoSnapshot>, i64) {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64;
            let repo = crate::snapshot_repo(
                &cohors_core::RepoRef {
                    id: cohors_core::RepoId("api".to_string()),
                    path: Some(camino::Utf8PathBuf::from_path_buf(self.main.clone()).unwrap()),
                },
                now,
            );
            (vec![repo], now)
        }
    }

    /// The options step used to say "refused while it holds other ignored files
    /// such as .env" on every worktree, which named nothing. Now the engine
    /// looks inside the folder: a pushed, quiet worktree holding a `.env` is
    /// not recommended a removal that is certain to be refused, the file is
    /// named where the removal is listed, and "look at it" leads instead. A
    /// worktree with no ignored file, or only a build folder, is still told to
    /// remove, and its step does not name a file it does not hold.
    #[test]
    fn an_ignored_file_is_named_in_the_options_and_a_certain_refusal_is_not_recommended() {
        let f = Fixture::new();
        f.ignore(&[".env", "node_modules/"]);
        let (fleet, now) = f.snapshot();
        let ask = |fleet: &[RepoSnapshot]| options_report(fleet, "api/agent-a", None, now).unwrap();

        // Nothing ignored yet: removal leads, and the step names no file.
        let clean = ask(&fleet);
        assert_eq!(
            clean.options[0].kind,
            OptionKind::Remove,
            "{:?}",
            clean.options
        );
        assert!(!clean.options[0].steps[0].touches.contains(".env"));

        // Only a build folder: still removable, and still first.
        std::fs::create_dir_all(f.agent.join("node_modules/pkg")).unwrap();
        std::fs::write(f.agent.join("node_modules/pkg/index.js"), "x").unwrap();
        let built = ask(&fleet);
        assert_eq!(
            built.options[0].kind,
            OptionKind::Remove,
            "{:?}",
            built.options
        );
        assert!(built.options[0].steps[0].touches.contains("go with it"));

        // A `.env` that exists nowhere else.
        std::fs::write(f.agent.join(".env"), "API_KEY=sekret\n").unwrap();
        let held = ask(&fleet);
        let kinds: Vec<OptionKind> = held.options.iter().map(|o| o.kind).collect();
        assert_eq!(kinds, [OptionKind::Open, OptionKind::Remove], "{kinds:?}");
        assert!(held.options[0].recommended && !held.options[1].recommended);
        assert!(
            held.options[0].why.contains(".env"),
            "{}",
            held.options[0].why
        );
        let step = &held.options[1].steps[0].touches;
        assert!(step.contains(".env") && step.contains("refused"), "{step}");
        // The generic sentence that named no file is gone from the list.
        assert!(!step.contains("such as .env"), "{step}");
        assert!(!step.contains("go with it"), "{step}");
        assert!(held.options[1].why.contains(".env"));
        // Only a linked worktree can hold a removal back: the repository's own
        // list is as the engine made it.
        let main = ask_main(&fleet, now);
        assert!(main.options.iter().all(|o| !o.removes_files));
    }

    fn ask_main(fleet: &[RepoSnapshot], now: i64) -> OptionsReport {
        options_report(fleet, "api", None, now).unwrap()
    }

    /// The leftovers screen builds its rows on its own, and its "clear all"
    /// carries out each row's recommendation, so a removal that is certain to
    /// be refused must not lead there either: the row's recommendation is the
    /// look, which "clear all" leaves for the person.
    #[test]
    fn the_leftovers_rows_agree_with_the_options_report_on_a_held_removal() {
        let f = Fixture::new();
        f.ignore(&[".env"]);
        let (fleet, now) = f.snapshot();
        let row_of = |fleet: &[RepoSnapshot]| {
            crate::leftovers(fleet, None, now)
                .behind
                .into_iter()
                .find(|l| l.report.target == "api/agent-a")
                .expect("the saved worktree is on the list")
        };
        assert_eq!(row_of(&fleet).recommended_kind(), Some(OptionKind::Remove));

        std::fs::write(f.agent.join(".env"), "API_KEY=sekret\n").unwrap();
        let row = row_of(&fleet);
        assert_eq!(row.recommended_kind(), Some(OptionKind::Open), "{row:?}");
        assert!(
            row.report
                .options
                .iter()
                .any(|o| o.kind == OptionKind::Remove)
        );
        let from_options = options_report(&fleet, "api/agent-a", None, now).unwrap();
        assert_eq!(row.report.options, from_options.options);
        // Something is waiting, so a bare `cohors` still opens the screen.
        assert!(crate::leftovers(&fleet, None, now).worth_opening());
    }

    /// The same, when the worktree is a row of the fleet in its own right (a
    /// lone repository's worktrees are) and its repository's own list holds
    /// none: the conversation is still found and handed back to.
    #[test]
    fn a_conversation_in_a_worktree_that_is_only_a_row_is_found_too() {
        let home = tempfile::tempdir().unwrap();
        let (mut fleet, _folder) = fleet_with_a_session(home.path());
        let row = find_target(&fleet, "web-app/empty-cart").unwrap().as_row();
        let web = fleet.iter_mut().find(|r| r.name == "web-app").unwrap();
        web.worktrees.retain(|w| w.name != "empty-cart");
        fleet.push(row);

        let got = options_report(&fleet, "web-app/empty-cart", Some(home.path()), NOW).unwrap();
        assert_eq!(got.target, "web-app/empty-cart");
        assert_eq!(got.session.as_ref().map(|s| s.id.as_str()), Some(ID));
        assert_eq!(got.maker, Some(cohors_core::Maker::Claude));
        assert_eq!(got.options[0].kind, OptionKind::HandBack);
        // The row's facts decide the rest: it holds work and is quiet, so it is
        // saved or handed back, never "no linked worktrees".
        assert!(got.options.iter().all(|o| o.kind != OptionKind::Wait));
        // Asking by the repository's name still finds the main checkout.
        let main = options_report(&fleet, "web-app", Some(home.path()), NOW).unwrap();
        assert_eq!(main.worktree, None);
    }
}
