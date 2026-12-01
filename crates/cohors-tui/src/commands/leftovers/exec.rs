//! Carrying out an option from the leftovers screen: its steps, in order,
//! through the same action layer every other surface writes with.
//!
//! The options engine ([`cohors_core::options`]) says what an option's steps
//! are (`commit`, `push`, `remove_worktree`, ...) and this module runs exactly
//! those, so what the confirmation listed is what happens. Three rules keep it
//! safe:
//!
//! - **Fresh state before every step.** The model the screen was drawn from
//!   can be minutes old, and an earlier step changes it (a commit leaves the
//!   worktree clean, a push moves its remote-tracking branch). So each step
//!   reads the checkout again just before it acts, and the guards judge that,
//!   not the stale picture: the action layer's own for a linked worktree (an
//!   agent writing, a merge paused) and for a removal (nothing lost), and
//!   [`cohors_actions::worktree_block`] for a commit or stash in a main
//!   checkout (conflicts, a merge or rebase in progress), which the action
//!   layer does not guard itself.
//! - **A step that does not finish stops the rest.** If a commit is refused,
//!   left alone or fails, nothing after it runs: a worktree is never removed
//!   after a save that did not happen.
//! - **Nothing here removes a main checkout, forces anything or runs a step
//!   the engine did not list.** An option whose steps are not all writes the
//!   action layer does (`resume`, `open`, `wait`) is not run from here.

use std::sync::mpsc::Sender;

use camino::Utf8PathBuf;
use cohors_actions::{CommitOptions, Outcome, RemoveOptions};
use cohors_core::leftovers::Leftover;
use cohors_core::options::{OptionKind, Target, WorkOption};

/// How one step or one whole item ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// It did something, or found there was nothing to do.
    Ok,
    /// It was left alone on purpose (a guard, an earlier step that did not
    /// finish, or an option that is not run in bulk).
    Skipped,
    /// It was tried and did not work.
    Failed,
}

/// One step's end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepResult {
    /// The step's verb (`commit`, `push`, `remove_worktree`).
    pub verb: String,
    pub status: Status,
    /// What happened, or why it did not.
    pub message: String,
}

/// One item's end: its steps, and the worst of them as the item's status
/// (failed over skipped over ok), so a summary never counts work that was left
/// alone as done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemResult {
    /// The checkout, as people type it: `api/agent-a`.
    pub address: String,
    /// The option that was run.
    pub label: String,
    pub status: Status,
    pub steps: Vec<StepResult>,
}

impl ItemResult {
    /// An item that was not run at all, with the reason.
    pub fn skipped(address: &str, label: &str, verb: &str, reason: &str) -> Self {
        ItemResult {
            address: address.to_string(),
            label: label.to_string(),
            status: Status::Skipped,
            steps: vec![StepResult {
                verb: verb.to_string(),
                status: Status::Skipped,
                message: reason.to_string(),
            }],
        }
    }
}

/// Whether `option` can be run from the screen: every step is a write the
/// action layer carries out. `resume`, `open` and `wait` are not.
pub fn runs_here(option: &WorkOption) -> bool {
    !option.steps.is_empty()
        && option.steps.iter().all(|s| {
            matches!(
                s.verb.as_str(),
                "commit" | "push" | "stash" | "remove_worktree"
            )
        })
}

/// Why `option` is not run in bulk by "clear all", or `None` when it is.
/// "Clear all" only ever does what needs no one: it never hands work back,
/// never opens anything, and never touches work an agent may be writing.
pub fn bulk_blocker(option: &WorkOption) -> Option<&'static str> {
    match option.kind {
        OptionKind::HandBack => Some("handing back needs you: run its command yourself"),
        OptionKind::Open => Some("only a look: there is nothing to clear"),
        OptionKind::Wait => Some("an agent may still be writing here: left alone for now"),
        _ if !runs_here(option) => Some("not a step cohors runs from here"),
        _ => None,
    }
}

/// Whether any step of `option` commits, and so needs a message.
pub fn needs_message(option: &WorkOption) -> bool {
    option.needs_message()
}

/// Everything one item's run needs, owned, so it can go to another thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// Where the result goes back to (the job's position in its plan).
    pub index: usize,
    /// Jobs of one repository run one after another: two removals in one
    /// repository at once would race on its worktree list.
    pub repo: String,
    pub address: String,
    /// Where the checkout is. `None` only for a repository with no folder,
    /// which the options engine gives no options for.
    pub path: Option<Utf8PathBuf>,
    /// A linked worktree (as opposed to a repository's main checkout).
    pub worktree: bool,
    pub option: WorkOption,
    pub message: String,
}

impl Job {
    pub fn new(index: usize, item: &Leftover, option: &WorkOption, message: &str) -> Self {
        Job {
            index,
            repo: item.report.repo.clone(),
            address: item.report.target.clone(),
            path: item.report.path.as_deref().map(Utf8PathBuf::from),
            worktree: item.report.worktree.is_some(),
            option: option.clone(),
            message: message.to_string(),
        }
    }
}

/// What a finished step says, as a [`StepResult`].
fn step_result(verb: &str, outcome: Outcome) -> StepResult {
    let status = match &outcome {
        Outcome::Done(_) => Status::Ok,
        Outcome::Skipped(_) => Status::Skipped,
        Outcome::Failed(_) => Status::Failed,
    };
    StepResult {
        verb: verb.to_string(),
        status,
        message: outcome.into_message(),
    }
}

/// What one step of a run leaves behind for a later step of the same run.
#[derive(Debug, Default)]
struct RunState {
    /// The short id of the newest commit this run's OWN commit step made, or
    /// `None` when it made none (the tree was already clean, or the option has
    /// no commit step). The removal at the end of a save-and-remove chain may
    /// skip its "newest commit is under ten minutes old" check only for this
    /// very commit: a commit an agent made while the confirmation was open is
    /// not ours to excuse, because that agent may still be working there.
    saved_head: Option<String>,
}

/// The newest commit's short id of the checkout `row` describes.
fn newest_commit_id(row: &cohors_core::RepoSnapshot) -> Option<String> {
    row.last_commit.as_ref().map(|c| c.short_id.clone())
}

/// The checkout of `job` read from disk right now, as a row of its own so
/// each write acts on this one checkout and nothing else (see
/// `Target::as_row`), with its repository's name. The screen's picture may be
/// old, and an earlier step of this very option has changed it, so every step
/// reads it again.
fn fresh_row(job: &Job, now: i64) -> Result<(cohors_core::RepoSnapshot, String), Outcome> {
    let Some(path) = &job.path else {
        return Err(Outcome::Failed(format!(
            "{}: has no folder on this machine",
            job.address
        )));
    };
    let Some(checkout) = cohors_fleet::checkout_at(path, now) else {
        return Err(Outcome::Failed(format!(
            "{}: is not a repository any more",
            job.address
        )));
    };
    let worktree = if job.worktree {
        let found = checkout
            .worktree
            .as_deref()
            .and_then(|name| checkout.repo.worktrees.iter().find(|w| w.name == name));
        match found {
            Some(wt) => Some(wt),
            None => {
                return Err(Outcome::Failed(format!(
                    "{}: the worktree is gone",
                    job.address
                )));
            }
        }
    } else {
        None
    };
    let target = match worktree {
        Some(wt) => Target::linked(&checkout.repo, wt),
        None => Target::main(&checkout.repo),
    };
    Ok((target.as_row(), checkout.repo.name.clone()))
}

/// One step, run against the checkout as it is right now. `now` is Unix
/// seconds, read per step because an earlier step takes time. `state` carries
/// what an earlier step of this run did to a later one.
fn run_step(job: &Job, verb: &str, now: i64, state: &mut RunState) -> Outcome {
    let (row, repo_name) = match fresh_row(job, now) {
        Ok(found) => found,
        Err(outcome) => return outcome,
    };
    match verb {
        "commit" | "stash" => {
            // A linked worktree is guarded inside `commit_row` / `stash_row`
            // (conflicts, a paused merge, an agent writing). A MAIN checkout is
            // not, so the same check every other write path makes comes first:
            // a commit here would `git add -A` the conflict markers of someone's
            // paused merge or rebase as if they were resolved.
            if !job.worktree
                && let Some(reason) = cohors_actions::worktree_block(&row)
            {
                return Outcome::Skipped(format!("{}: left alone, {reason}", job.address));
            }
            if verb == "stash" {
                return cohors_actions::stash_row(&row, now);
            }
            let before = newest_commit_id(&row);
            let outcome =
                cohors_actions::commit_row(&row, &job.message, CommitOptions::default(), &[], now);
            // Only a chain that goes on to remove the worktree needs to know
            // whether this step really committed, so only then read it again.
            let removes_after = job.option.steps.iter().any(|s| s.verb == "remove_worktree");
            if job.worktree
                && removes_after
                && matches!(outcome, Outcome::Done(_))
                && let Ok((after_row, _)) = fresh_row(job, now)
            {
                let after = newest_commit_id(&after_row);
                if after != before {
                    state.saved_head = after;
                }
            }
            outcome
        }
        "push" => cohors_actions::push_row(&row, &[]),
        "remove_worktree" => {
            if !job.worktree {
                // The engine never offers it; refuse anyway.
                return Outcome::Failed(format!(
                    "{}: a main checkout is never removed",
                    job.address
                ));
            }
            match cohors_actions::removal_scope(&row, None) {
                // Named by its repository, so the line reads `api worktree
                // agent-a: removed ...` as the command's own does.
                Some((main, picked, has_remote)) => cohors_actions::remove_worktrees(
                    &main,
                    &repo_name,
                    &picked,
                    has_remote,
                    now,
                    // Only the chain that made the newest commit ITSELF says
                    // so: the commit step recorded it, and it must still be
                    // the newest. Every other removal keeps the strict rule.
                    RemoveOptions {
                        just_saved: state.saved_head.is_some()
                            && newest_commit_id(&row) == state.saved_head,
                    },
                ),
                None => Outcome::Failed(format!("{}: has no folder", job.address)),
            }
        }
        other => Outcome::Failed(format!(
            "{}: `{other}` is not a step run from here",
            job.address
        )),
    }
}

/// Run one job's option: each step in order, each against fresh state, and
/// the first step that does not finish ends the run (the rest are reported as
/// not run). `now` gives Unix seconds.
pub fn run_job(job: &Job, now: &dyn Fn() -> i64) -> ItemResult {
    let mut steps: Vec<StepResult> = Vec::new();
    let mut stopped_by: Option<String> = None;
    let mut state = RunState::default();
    for step in &job.option.steps {
        if let Some(earlier) = &stopped_by {
            steps.push(StepResult {
                verb: step.verb.clone(),
                status: Status::Skipped,
                message: format!("not run: {earlier} did not finish"),
            });
            continue;
        }
        let result = step_result(&step.verb, run_step(job, &step.verb, now(), &mut state));
        if result.status != Status::Ok {
            stopped_by = Some(step.verb.clone());
        }
        steps.push(result);
    }
    let status = if steps.iter().any(|s| s.status == Status::Failed) {
        Status::Failed
    } else if steps.iter().any(|s| s.status == Status::Skipped) {
        Status::Skipped
    } else {
        Status::Ok
    };
    ItemResult {
        address: job.address.clone(),
        label: job.option.label.clone(),
        status,
        steps,
    }
}

/// Start `jobs` on the shared bounded action pool, reporting each finished
/// item as `(job index, result)` on `tx`. One task per repository, so its
/// items go one after another; different repositories go side by side.
pub fn spawn(jobs: Vec<Job>, tx: Sender<(usize, ItemResult)>) {
    let mut groups: Vec<(String, Vec<Job>)> = Vec::new();
    for job in jobs {
        match groups.iter_mut().find(|(repo, _)| *repo == job.repo) {
            Some((_, group)) => group.push(job),
            None => groups.push((job.repo.clone(), vec![job])),
        }
    }
    for (_, group) in groups {
        let tx = tx.clone();
        cohors_actions::spawn_bounded(move || {
            for job in group {
                let result = run_job(&job, &super::super::now_secs);
                // The screen may have gone (a quit): nobody to tell.
                let _ = tx.send((job.index, result));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Dev")
            .env("GIT_AUTHOR_EMAIL", "dev@example.com")
            .env("GIT_COMMITTER_NAME", "Dev")
            .env("GIT_COMMITTER_EMAIL", "dev@example.com")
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

    fn git_out(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .expect("git runs");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A made-up repository `api` pushed to a bare remote, with an agent's
    /// worktree under `.claude/worktrees/agent-a`.
    struct Fixture {
        _tmp: tempfile::TempDir,
        remote: std::path::PathBuf,
        main: std::path::PathBuf,
        agent: std::path::PathBuf,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let remote = root.join("origin.git");
        std::fs::create_dir_all(&remote).unwrap();
        git(
            &remote,
            &["-c", "init.defaultBranch=main", "init", "-q", "--bare"],
        );
        let main = root.join("api");
        std::fs::create_dir_all(&main).unwrap();
        git(&main, &["-c", "init.defaultBranch=main", "init", "-q"]);
        // An identity in the repository's own config (its worktrees share it).
        // The `git` helper above sets one only through the environment of its
        // own calls, but the product code under test runs git WITHOUT those
        // variables, so on a machine with no global identity (a CI runner) its
        // commit would fail with "no email was given".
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
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                ".claude/worktrees/agent-a",
                "-b",
                "worktree-agent-a",
            ],
        );
        let agent = main.join(".claude/worktrees/agent-a");
        Fixture {
            _tmp: tmp,
            remote,
            main,
            agent,
        }
    }

    /// A time far enough on that nothing in the fixture counts as "an agent
    /// may still be writing" (its files were made a moment ago).
    fn later() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + 24 * 3600
    }

    /// The leftover for `api/agent-a`, read fresh from disk, and the option of
    /// that kind from its list.
    fn leftover_with(f: &Fixture, kind: OptionKind) -> (Leftover, WorkOption) {
        let now = later();
        let checkout =
            cohors_fleet::checkout_at(camino::Utf8Path::from_path(&f.main).unwrap(), now).unwrap();
        let found = cohors_core::leftovers::leftovers(&[checkout.repo], &[], now);
        let item = found
            .behind
            .into_iter()
            .find(|l| l.report.target == "api/agent-a")
            .expect("the worktree is on the list");
        let option = item
            .report
            .options
            .iter()
            .find(|o| o.kind == kind)
            .unwrap_or_else(|| panic!("no {kind:?} in {:?}", item.report.options))
            .clone();
        (item, option)
    }

    fn run(item: &Leftover, option: &WorkOption, message: &str) -> ItemResult {
        run_job(&Job::new(0, item, option, message), &later)
    }

    #[test]
    fn only_writes_the_action_layer_does_run_from_here() {
        let f = fixture();
        std::fs::write(f.agent.join("new.txt"), "x\n").unwrap();
        let (item, _) = leftover_with(&f, OptionKind::Save);
        for option in &item.report.options {
            let all_writes = option
                .steps
                .iter()
                .all(|s| ["commit", "push", "stash", "remove_worktree"].contains(&s.verb.as_str()));
            assert_eq!(runs_here(option), all_writes, "{:?}", option.kind);
        }
        let open = item
            .report
            .options
            .iter()
            .find(|o| o.kind == OptionKind::Open)
            .unwrap();
        assert!(!runs_here(open));
        assert!(bulk_blocker(open).is_some());
        let save = item
            .report
            .options
            .iter()
            .find(|o| o.kind == OptionKind::Save)
            .unwrap();
        assert!(bulk_blocker(save).is_none());
        assert!(needs_message(save));
        assert!(!needs_message(open));
    }

    #[test]
    fn a_save_commits_then_pushes_and_the_remote_has_it() {
        let f = fixture();
        std::fs::write(f.agent.join("new.txt"), "x\n").unwrap();
        let (item, save) = leftover_with(&f, OptionKind::Save);
        let result = run(&item, &save, "wip: from the screen");
        assert_eq!(result.status, Status::Ok, "{result:?}");
        assert_eq!(
            result
                .steps
                .iter()
                .map(|s| s.verb.as_str())
                .collect::<Vec<_>>(),
            ["commit", "push"]
        );
        // The commit is on the remote's branch, with the message given.
        assert_eq!(
            git_out(&f.remote, &["log", "-1", "--format=%s", "worktree-agent-a"]),
            "wip: from the screen"
        );
        assert!(git_out(&f.agent, &["status", "--porcelain"]).is_empty());
    }

    #[test]
    fn save_and_remove_saves_first_then_removes_the_folder_and_keeps_the_branch() {
        let f = fixture();
        std::fs::write(f.agent.join("new.txt"), "x\n").unwrap();
        let (item, option) = leftover_with(&f, OptionKind::SaveAndRemove);
        let result = run(&item, &option, "wip: and gone");
        assert_eq!(result.status, Status::Ok, "{result:?}");
        assert_eq!(result.steps.len(), 3, "{result:?}");
        assert!(!f.agent.exists(), "the worktree folder is removed");
        // The work is on the remote and the branch stays.
        assert_eq!(
            git_out(&f.remote, &["log", "-1", "--format=%s", "worktree-agent-a"]),
            "wip: and gone"
        );
        assert!(
            git_out(&f.main, &["branch", "--list", "worktree-agent-a"])
                .contains("worktree-agent-a")
        );
    }

    /// Save and remove finishes the save, and then the removal keeps the
    /// folder when it holds an ignored file that lives nowhere else (git does
    /// not count it as a change, so the saved worktree looks clean): the work
    /// is on the remote and the file is still there, named in the step.
    #[test]
    fn save_and_remove_keeps_a_worktree_that_holds_an_ignored_file_found_nowhere_else() {
        let f = fixture();
        // Ignored in every worktree, through the repository's own exclude file.
        std::fs::write(f.main.join(".git/info/exclude"), ".env\n").unwrap();
        std::fs::write(f.agent.join(".env"), "TOKEN=hunter2\n").unwrap();
        std::fs::write(f.agent.join("new.txt"), "x\n").unwrap();
        let (item, option) = leftover_with(&f, OptionKind::SaveAndRemove);
        let result = run(&item, &option, "wip: saved first");
        let statuses: Vec<Status> = result.steps.iter().map(|s| s.status).collect();
        assert_eq!(
            statuses,
            [Status::Ok, Status::Ok, Status::Skipped],
            "{result:?}"
        );
        assert!(result.steps[2].message.contains(".env"), "{result:?}");
        assert!(result.steps[2].message.contains("left alone"), "{result:?}");
        // The save happened and the secret file was not touched.
        assert_eq!(
            git_out(&f.remote, &["log", "-1", "--format=%s", "worktree-agent-a"]),
            "wip: saved first"
        );
        assert_eq!(
            std::fs::read_to_string(f.agent.join(".env")).unwrap(),
            "TOKEN=hunter2\n"
        );
        assert!(f.agent.join("new.txt").exists());
    }

    #[test]
    fn a_step_that_fails_stops_the_rest_so_nothing_is_removed_after_a_save_that_did_not_happen() {
        let f = fixture();
        // A secret in the files: the commit refuses it, and the push and the
        // removal after it must not run.
        std::fs::write(f.agent.join(".env"), "TOKEN=hunter2\n").unwrap();
        let (item, option) = leftover_with(&f, OptionKind::SaveAndRemove);
        let result = run(&item, &option, "wip");
        assert_eq!(result.status, Status::Failed, "{result:?}");
        let statuses: Vec<Status> = result.steps.iter().map(|s| s.status).collect();
        assert_eq!(statuses, [Status::Failed, Status::Skipped, Status::Skipped]);
        assert!(
            result.steps[1].message.contains("commit did not finish"),
            "{result:?}"
        );
        assert!(f.agent.exists(), "nothing was removed");
        assert!(git_out(&f.remote, &["branch", "--list", "worktree-agent-a"]).is_empty());
    }

    #[test]
    fn a_worktree_an_agent_may_be_writing_in_is_left_alone_not_failed() {
        let f = fixture();
        std::fs::write(f.agent.join("new.txt"), "x\n").unwrap();
        let (item, save) = leftover_with(&f, OptionKind::Save);
        // The same save, run while the file was just written: the action
        // layer's own guard leaves it alone, and that is a skip.
        let now_real = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let result = run_job(&Job::new(0, &item, &save, "wip"), &|| now_real);
        assert_eq!(result.status, Status::Skipped, "{result:?}");
        assert!(result.steps[0].message.contains("left alone"), "{result:?}");
        assert_eq!(result.steps[1].status, Status::Skipped);
        assert!(f.agent.join("new.txt").exists());
        assert!(git_out(&f.agent, &["status", "--porcelain"]).contains("new.txt"));
    }

    #[test]
    fn a_clean_pushed_worktree_is_removed_and_a_main_checkout_never_is() {
        let f = fixture();
        let (item, remove) = leftover_with(&f, OptionKind::Remove);
        let result = run(&item, &remove, "unused");
        assert_eq!(result.status, Status::Ok, "{result:?}");
        assert!(!f.agent.exists());
        // Named by its repository, as `cohors remove-worktree` names it.
        assert!(
            result.steps[0]
                .message
                .starts_with("api worktree agent-a: removed"),
            "{result:?}"
        );

        // The same step aimed at a main checkout is refused outright.
        let (_, remove) = {
            let f2 = fixture();
            leftover_with(&f2, OptionKind::Remove)
        };
        let job = Job {
            index: 0,
            repo: "api".to_string(),
            address: "api".to_string(),
            path: Some(Utf8PathBuf::from_path_buf(f.main.clone()).unwrap()),
            worktree: false,
            option: remove,
            message: String::new(),
        };
        let result = run_job(&job, &later);
        assert_eq!(result.status, Status::Failed, "{result:?}");
        assert!(
            result.steps[0].message.contains("never removed"),
            "{result:?}"
        );
        assert!(f.main.join("a.txt").exists());
    }

    #[test]
    fn a_stash_parks_tracked_changes_and_nothing_is_thrown_away() {
        let f = fixture();
        // A tracked change (the shared a.txt, edited in the worktree).
        std::fs::write(f.agent.join("a.txt"), "edited\n").unwrap();
        let (item, stash) = leftover_with(&f, OptionKind::Stash);
        let result = run(&item, &stash, "unused");
        assert_eq!(result.status, Status::Ok, "{result:?}");
        assert!(git_out(&f.agent, &["status", "--porcelain"]).is_empty());
        assert!(!git_out(&f.agent, &["stash", "list"]).is_empty());
    }

    #[test]
    fn a_worktree_that_has_gone_since_the_screen_was_drawn_fails_instead_of_acting() {
        let f = fixture();
        std::fs::write(f.agent.join("new.txt"), "x\n").unwrap();
        let (item, save) = leftover_with(&f, OptionKind::Save);
        // Someone removes it by hand while the confirmation is open.
        git(
            &f.main,
            &["worktree", "remove", "--force", f.agent.to_str().unwrap()],
        );
        let result = run(&item, &save, "wip");
        assert_eq!(result.status, Status::Failed, "{result:?}");
        assert_eq!(result.steps[1].status, Status::Skipped);
    }

    /// The real clock, in Unix seconds.
    fn now_real() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    /// A job for the main checkout of the fixture, running `option`'s steps.
    fn main_job(f: &Fixture, option: &WorkOption) -> Job {
        Job {
            index: 0,
            repo: "api".to_string(),
            address: "api".to_string(),
            path: Some(Utf8PathBuf::from_path_buf(f.main.clone()).unwrap()),
            worktree: false,
            option: option.clone(),
            message: "wip".to_string(),
        }
    }

    #[test]
    fn a_main_checkout_in_a_paused_merge_is_left_alone_by_a_commit_and_a_stash() {
        let f = fixture();
        // The options come from a worktree that has a tracked edit and nothing
        // else, so both a save and a stash are offered (a stash is not offered
        // beside an untracked file, which it would leave behind); they are
        // then aimed at the MAIN checkout (a "only on this laptop" row runs
        // the same steps).
        std::fs::write(f.agent.join("a.txt"), "edited\n").unwrap();
        let (item, save) = leftover_with(&f, OptionKind::Save);
        let stash = item
            .report
            .options
            .iter()
            .find(|o| o.kind == OptionKind::Stash)
            .expect("a stash is offered for a tracked edit")
            .clone();

        // Put the main checkout in a paused merge: both sides changed a.txt.
        git(&f.main, &["checkout", "-q", "-b", "topic"]);
        std::fs::write(f.main.join("a.txt"), "topic\n").unwrap();
        git(&f.main, &["commit", "-q", "-am", "topic side"]);
        git(&f.main, &["checkout", "-q", "main"]);
        std::fs::write(f.main.join("a.txt"), "main\n").unwrap();
        git(&f.main, &["commit", "-q", "-am", "main side"]);
        // The merge stops on the conflict, so git exits non-zero: not `git()`.
        let merge = Command::new("git")
            .current_dir(&f.main)
            .args(["merge", "topic"])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .expect("git runs");
        assert!(!merge.status.success(), "the merge must conflict");
        assert!(f.main.join(".git/MERGE_HEAD").exists());

        for option in [&save, &stash] {
            let result = run_job(&main_job(&f, option), &later);
            assert_eq!(result.status, Status::Skipped, "{result:?}");
            assert!(result.steps[0].message.contains("left alone"), "{result:?}");
            // The steps after it did not run either.
            assert!(
                result.steps[1..]
                    .iter()
                    .all(|s| s.status == Status::Skipped),
                "{result:?}"
            );
        }
        // Nothing was committed or stashed: the conflict is still there, still
        // unresolved, and the merge is still paused.
        assert_eq!(git_out(&f.main, &["log", "-1", "--format=%s"]), "main side");
        assert!(git_out(&f.main, &["status", "--porcelain"]).contains("UU a.txt"));
        assert!(git_out(&f.main, &["stash", "list"]).is_empty());
        assert!(f.main.join(".git/MERGE_HEAD").exists());
    }

    #[test]
    fn a_commit_an_agent_made_while_the_confirmation_was_open_is_not_ours_to_excuse() {
        let f = fixture();
        std::fs::write(f.agent.join("new.txt"), "x\n").unwrap();
        // Offered while the worktree was dirty and quiet...
        let (item, option) = leftover_with(&f, OptionKind::SaveAndRemove);
        // ...then the agent commits everything while the confirmation is open.
        git(&f.agent, &["add", "."]);
        git(&f.agent, &["commit", "-q", "-m", "the agent's own commit"]);

        // Run at the real time, so that commit is a moment old.
        let result = run_job(&Job::new(0, &item, &option, "wip"), &now_real);
        let statuses: Vec<Status> = result.steps.iter().map(|s| s.status).collect();
        // The save finds nothing to commit and pushes the agent's commit, but
        // the removal keeps the strict rule: an agent may still be there.
        assert_eq!(
            statuses,
            [Status::Ok, Status::Ok, Status::Skipped],
            "{result:?}"
        );
        assert!(
            result.steps[2].message.contains("minutes ago"),
            "{result:?}"
        );
        assert!(f.agent.exists(), "the worktree was not removed");
    }

    #[test]
    fn a_commit_this_run_made_is_excused_so_the_chain_it_started_can_finish() {
        let f = fixture();
        std::fs::write(f.agent.join("new.txt"), "x\n").unwrap();
        // The file is an hour old, so nothing says an agent is writing now.
        let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(f.agent.join("new.txt"))
            .unwrap()
            .set_modified(hour_ago)
            .unwrap();
        let (item, option) = leftover_with(&f, OptionKind::SaveAndRemove);

        let result = run_job(&Job::new(0, &item, &option, "wip: ours"), &now_real);
        // The commit is seconds old, and still the chain removes the worktree,
        // because this very run made it.
        assert_eq!(result.status, Status::Ok, "{result:?}");
        assert!(!f.agent.exists());
        assert_eq!(
            git_out(&f.remote, &["log", "-1", "--format=%s", "worktree-agent-a"]),
            "wip: ours"
        );
    }

    /// The drafted message is read from the real checkout, offered on the save
    /// and its confirmation, and is what the commit then carries.
    #[test]
    fn the_drafted_message_for_real_work_is_what_a_save_commits() {
        let f = fixture();
        std::fs::create_dir_all(f.agent.join("src/cart")).unwrap();
        std::fs::write(f.agent.join("src/cart/empty.rs"), "x\n").unwrap();
        let now = later();
        let checkout =
            cohors_fleet::checkout_at(camino::Utf8Path::from_path(&f.main).unwrap(), now).unwrap();
        let found = cohors_fleet::leftovers(std::slice::from_ref(&checkout.repo), None, now);
        let item = found
            .behind
            .into_iter()
            .find(|l| l.report.target == "api/agent-a")
            .expect("the worktree is on the list");
        let save = item
            .report
            .options
            .iter()
            .find(|o| o.kind == OptionKind::Save)
            .unwrap()
            .clone();
        // One file in `src/cart`: a chore on the cart, said by the file.
        assert_eq!(
            save.message.as_deref(),
            Some("chore(cart): update empty.rs")
        );
        // Only options that commit carry one.
        assert!(
            item.report
                .options
                .iter()
                .filter(|o| o.message.is_some())
                .all(needs_message)
        );
        let choices = item.report.message_choices(&save);
        assert_eq!(choices[0].message, "chore(cart): update empty.rs");
        // The folder says Claude made it (`.claude/worktrees`).
        assert_eq!(
            choices[1].message,
            "wip: work left by Claude on worktree-agent-a"
        );
        let result = run(&item, &save, &choices[0].message);
        assert_eq!(result.status, Status::Ok, "{result:?}");
        assert_eq!(
            git_out(&f.remote, &["log", "-1", "--format=%s", "worktree-agent-a"]).trim(),
            "chore(cart): update empty.rs"
        );
    }

    #[test]
    fn items_of_one_repository_run_one_after_another_and_all_report_back() {
        let f = fixture();
        std::fs::write(f.agent.join("new.txt"), "x\n").unwrap();
        let (item, save) = leftover_with(&f, OptionKind::Save);
        let (tx, rx) = std::sync::mpsc::channel();
        // Two jobs for the same repository: grouped into one task, in order.
        let mut a = Job::new(0, &item, &save, "wip one");
        let mut b = Job::new(1, &item, &save, "wip two");
        a.option.label = "first".to_string();
        b.option.label = "second".to_string();
        spawn(vec![a, b], tx);
        let mut got: Vec<(usize, ItemResult)> = Vec::new();
        while got.len() < 2 {
            got.push(
                rx.recv_timeout(std::time::Duration::from_secs(20))
                    .expect("a result"),
            );
        }
        assert_eq!(got[0].0, 0, "the first job finishes first");
        assert_eq!(got[1].0, 1);
        assert_eq!(got[0].1.label, "first");
        assert_eq!(got[1].1.label, "second");
    }
}
