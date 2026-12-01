//! What agents left behind: the checkouts that hold work nobody saved, and
//! the ones that hold nothing and could go.
//!
//! This is the list the leftovers screen (`cohors leftovers`, and what a bare
//! `cohors` opens when there is something on it) shows. It decides nothing
//! about what to *do*: every row carries the [`OptionsReport`] the options
//! engine ([`crate::options`]) gives for that checkout, so the screen, the CLI
//! and every other surface offer the same options in the same order.
//!
//! Two groups:
//!
//! - **Left behind by agents**: each linked worktree that holds work (files
//!   nobody committed, commits no remote has) or that holds nothing and is
//!   already on a remote, so removing it is the recommended option.
//! - **Only on this laptop**: repositories with commits and no remote at all.
//!   Nothing else has them.
//!
//! Like the rest of `cohors-core` it is pure: it reads the model, the agent
//! sessions an adapter found, and the current time, and nothing else.

use serde::{Deserialize, Serialize};

use crate::model::RepoSnapshot;
use crate::options::{OptionKind, OptionsReport, Target, WorkOption, report, worktrees_of};
use crate::suggest::AgentSession;

/// Which of the two lists a row belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    /// A linked worktree an agent left work (or nothing) in.
    LeftBehind,
    /// A repository whose commits exist only on this machine.
    OnlyHere,
}

/// One checkout on the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Leftover {
    pub group: Group,
    /// What the options engine says about it: its address, maker, state and
    /// the options, the recommended one first.
    pub report: OptionsReport,
    /// Uncommitted files.
    pub files: u32,
    /// Commits on no remote (always 0 for [`Group::OnlyHere`], where every
    /// commit is local and the model does not count them).
    pub commits: u32,
    /// Seconds since its files or its newest commit last changed; `None`
    /// when neither is known.
    pub age_secs: Option<i64>,
    /// The repository has a remote (or an upstream): "not pushed" means
    /// something there.
    pub has_remote: bool,
    /// The short state a row shows: `4 files  2 commits`, `1 file  not
    /// pushed`, `nothing left, stale`.
    pub short: String,
}

impl Leftover {
    /// The option cohors recommends for it (the engine's list is never empty
    /// for a checkout with a folder).
    pub fn recommended(&self) -> Option<&WorkOption> {
        self.report.options.first()
    }

    /// The kind of the recommended option.
    pub fn recommended_kind(&self) -> Option<OptionKind> {
        self.recommended().map(|o| o.kind)
    }

    /// Nothing left in it: it holds no files and no commits that are not
    /// already somewhere else, so removing it is all there is to do.
    pub fn is_stale(&self) -> bool {
        self.group == Group::LeftBehind && self.files == 0 && self.commits == 0
    }
}

/// Every leftover, in the two groups the screen shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Leftovers {
    /// Left behind by agents: work first (the most at stake on top), then
    /// the ones with nothing left, oldest first.
    pub behind: Vec<Leftover>,
    /// Only on this laptop: repositories with commits and no remote.
    pub here: Vec<Leftover>,
}

impl Leftovers {
    /// The places agents left work in: the number the screen's title bar
    /// states.
    pub fn places(&self) -> usize {
        self.behind.len()
    }

    pub fn is_empty(&self) -> bool {
        self.behind.is_empty() && self.here.is_empty()
    }

    /// Every row in the order the screen lists them: left behind, then only
    /// on this laptop. A row's position here is the number the cursor holds.
    pub fn items(&self) -> impl Iterator<Item = &Leftover> {
        self.behind.iter().chain(self.here.iter())
    }

    /// How many rows there are in all.
    pub fn len(&self) -> usize {
        self.behind.len() + self.here.len()
    }

    /// The row at position `index` of [`Leftovers::items`].
    pub fn get(&self, index: usize) -> Option<&Leftover> {
        match index.checked_sub(self.behind.len()) {
            None => self.behind.get(index),
            Some(rest) => self.here.get(rest),
        }
    }

    /// Whether a bare `cohors` should open the leftovers screen before the
    /// dashboard: something agents left that nobody is writing in right now.
    /// A worktree whose recommended option is "wait" is work in progress, not
    /// work left, so it never opens the screen by itself. Repositories that
    /// are only on this laptop do not either: plenty of people keep scratch
    /// repositories with no remote, on purpose.
    pub fn worth_opening(&self) -> bool {
        self.behind
            .iter()
            .any(|l| l.recommended_kind() != Some(OptionKind::Wait))
    }
}

/// The short state a row shows. A worktree with both files and commits says
/// both (`4 files  2 commits`); with only one of them it adds `not pushed`
/// (`1 file  not pushed`), since that is what the work is; with neither it is
/// `nothing left, stale`. `conflicts` replaces `not pushed` when the files
/// are conflicted, because that is the thing to know first.
pub fn short_state(files: u32, commits: u32, conflicted: bool) -> String {
    let n = |count: u32, one: &str, many: &str| {
        format!("{count} {}", if count == 1 { one } else { many })
    };
    let tail = if conflicted {
        "conflicts"
    } else {
        "not pushed"
    };
    match (files, commits) {
        (0, 0) => "nothing left, stale".to_string(),
        (f, 0) => format!("{}  {tail}", n(f, "file", "files")),
        (0, c) => format!("{}  {tail}", n(c, "commit", "commits")),
        (f, c) => format!("{}  {}", n(f, "file", "files"), n(c, "commit", "commits")),
    }
}

/// The short state of a repository that is only on this laptop: its files, if
/// any, and the fact that no remote has anything.
fn laptop_state(files: u32) -> String {
    match files {
        0 => "no remote".to_string(),
        1 => "1 file  no remote".to_string(),
        n => format!("{n} files  no remote"),
    }
}

/// Seconds since `newest` (a Unix timestamp), never negative.
fn age(newest: Option<i64>, now: i64) -> Option<i64> {
    newest.map(|t| (now - t).max(0))
}

/// What agents left behind, from the whole fleet.
///
/// `sessions` are the agent conversations an adapter found (they decide the
/// maker label and whether "hand back" is offered, exactly as for
/// `cohors options`); `now` is Unix seconds.
pub fn leftovers(repos: &[RepoSnapshot], sessions: &[AgentSession], now: i64) -> Leftovers {
    let mut out = Leftovers::default();
    // Main checkouts only: a worktree that is a row of the fleet in its own
    // right is found through its main checkout (`worktrees_of`), so it is
    // listed once however the scanner saw it.
    for repo in repos
        .iter()
        .filter(|r| r.linked.is_none() && !r.has_error() && r.path.is_some())
    {
        for wt in worktrees_of(repos, repo) {
            if wt.missing {
                // Its folder is gone: nothing to look at or act on.
                continue;
            }
            let target = Target {
                repo,
                worktree: Some(wt.clone()),
            };
            let report = report(&target, sessions, now);
            let recommended = report.options.first().map(|o| o.kind);
            let has_work = wt.holds_work();
            // Work, or nothing left and the engine says it can go.
            if !has_work && recommended != Some(OptionKind::Remove) {
                continue;
            }
            let files = wt.status.total();
            let commits = wt.unpushed;
            out.behind.push(Leftover {
                group: Group::LeftBehind,
                short: short_state(files, commits, wt.status.has_conflicts()),
                report,
                files,
                commits,
                age_secs: age(
                    wt.touched
                        .into_iter()
                        .chain(wt.last_commit.as_ref().map(|c| c.timestamp))
                        .max(),
                    now,
                ),
                has_remote: repo.remote_url.is_some() || repo.upstream.is_some(),
            });
        }

        // Commits and no remote at all: nothing else has them. Not a bare
        // repository: that is the far end of other clones (`origin.git`), the
        // remote itself, and "it has no remote" does not make its commits
        // only-here. The model does not say a repository is bare, so this goes
        // by the name git's own convention gives one (`<name>.git`).
        let has_remote = repo.remote_url.is_some() || repo.upstream.is_some();
        let bare = repo
            .path
            .as_ref()
            .is_some_and(|p| p.extension() == Some("git"));
        if !has_remote && !bare && repo.last_commit.is_some() {
            let target = Target::main(repo);
            let files = repo.worktree.total();
            out.here.push(Leftover {
                group: Group::OnlyHere,
                report: report(&target, sessions, now),
                files,
                commits: 0,
                age_secs: age(repo.last_commit.as_ref().map(|c| c.timestamp), now),
                has_remote: false,
                short: laptop_state(files),
            });
        }
    }

    // The most at stake first (commits weigh more than files, as in the
    // engine's own "guide"), the ones with nothing left after them, oldest
    // first; ties by address so the order never shuffles between scans.
    out.behind.sort_by(|a, b| {
        let weight = |l: &Leftover| u64::from(l.commits) * 1_000 + u64::from(l.files);
        a.is_stale()
            .cmp(&b.is_stale())
            .then_with(|| {
                if a.is_stale() {
                    // Oldest first among the stale ones.
                    b.age_secs.cmp(&a.age_secs)
                } else {
                    weight(b).cmp(&weight(a))
                }
            })
            .then_with(|| a.report.target.cmp(&b.report.target))
    });
    out.here
        .sort_by(|a, b| a.report.target.cmp(&b.report.target));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Branch, CommitMeta, LinkedWorktree, Upstream, WorktreeStatus, sample};

    const NOW: i64 = 1_800_000_000;
    const HOUR: i64 = 3600;
    const DAY: i64 = 24 * HOUR;

    /// A worktree of `api`: `files` uncommitted (quiet for two hours),
    /// `unpushed` commits on no remote, last commit two hours ago.
    fn wt(name: &str, path: &str, files: u32, unpushed: u32) -> LinkedWorktree {
        LinkedWorktree {
            name: name.to_string(),
            path: path.into(),
            branch: Branch::Named(format!("worktree-{name}")),
            status: WorktreeStatus {
                staged: 0,
                modified: files,
                untracked: 0,
                conflicted: 0,
            },
            unpushed,
            unpushed_unique: unpushed,
            last_commit: Some(CommitMeta {
                short_id: "abc1234".to_string(),
                author: "agent".to_string(),
                timestamp: NOW - 2 * HOUR,
                summary: "wip".to_string(),
            }),
            touched: (files > 0).then_some(NOW - 2 * HOUR),
            locked: false,
            missing: false,
            upstream: None,
        }
    }

    fn api(worktrees: Vec<LinkedWorktree>) -> RepoSnapshot {
        let mut r = sample("/code/api", "api", false, 0, 0, Some(NOW - 30 * DAY));
        r.path = Some("/code/api".into());
        r.remote_url = Some("git@github.com:acme/api.git".to_string());
        r.upstream = Some(Upstream {
            name: "origin/main".to_string(),
            ahead: 0,
            behind: 0,
        });
        r.worktrees = worktrees;
        r
    }

    #[test]
    fn the_short_state_says_what_the_work_is() {
        assert_eq!(short_state(4, 2, false), "4 files  2 commits");
        assert_eq!(short_state(1, 0, false), "1 file  not pushed");
        assert_eq!(short_state(0, 1, false), "1 commit  not pushed");
        assert_eq!(short_state(0, 3, false), "3 commits  not pushed");
        assert_eq!(short_state(0, 0, false), "nothing left, stale");
        // Conflicts are the first thing to know about files.
        assert_eq!(short_state(2, 0, true), "2 files  conflicts");
    }

    #[test]
    fn a_worktree_with_work_or_nothing_left_is_on_the_list_and_a_clean_one_in_use_is_not() {
        let repos = vec![api(vec![
            wt("with-work", "/code/api/.claude/worktrees/with-work", 4, 2),
            // Nothing in it, everything on a remote: it can go.
            wt("done", "/code/api/.claude/worktrees/done", 0, 0),
            // Nothing in it, but locked: git will not remove it, so it is not
            // a leftover, only a folder.
            LinkedWorktree {
                locked: true,
                ..wt("locked", "/code/api/.claude/worktrees/locked", 0, 0)
            },
            // Its folder is gone: nothing to act on.
            LinkedWorktree {
                missing: true,
                upstream: None,
                ..wt("gone", "/code/api/.claude/worktrees/gone", 3, 0)
            },
        ])];
        let found = leftovers(&repos, &[], NOW);
        let names: Vec<&str> = found
            .behind
            .iter()
            .map(|l| l.report.target.as_str())
            .collect();
        assert_eq!(names, ["api/with-work", "api/done"]);
        assert_eq!(found.places(), 2);
        assert!(found.here.is_empty());
        // The work is first and the stale one last, and each says what it is.
        assert_eq!(found.behind[0].short, "4 files  2 commits");
        assert_eq!(found.behind[1].short, "nothing left, stale");
        assert!(found.behind[1].is_stale());
        assert_eq!(found.behind[1].recommended_kind(), Some(OptionKind::Remove));
        // Both were made under `.claude/worktrees/`.
        assert!(
            found
                .behind
                .iter()
                .all(|l| l.report.maker == Some(crate::options::Maker::Claude))
        );
    }

    #[test]
    fn every_row_carries_the_options_the_engine_gives_for_it() {
        let repos = vec![api(vec![wt(
            "with-work",
            "/code/api/.claude/worktrees/with-work",
            4,
            2,
        )])];
        let found = leftovers(&repos, &[], NOW);
        let target = crate::options::find_target(&repos, "api/with-work").unwrap();
        // The same list, the same order, nothing re-decided here.
        assert_eq!(
            found.behind[0].report.options,
            crate::options::options(&target, None, NOW)
        );
        assert!(found.behind[0].recommended().unwrap().recommended);
    }

    #[test]
    fn the_most_at_stake_comes_first_and_stale_ones_oldest_first() {
        let mut old = wt("old", "/code/api/.claude/worktrees/old", 0, 0);
        old.last_commit.as_mut().unwrap().timestamp = NOW - 30 * DAY;
        let mut newer = wt("newer", "/code/api/.claude/worktrees/newer", 0, 0);
        newer.last_commit.as_mut().unwrap().timestamp = NOW - 3 * DAY;
        let repos = vec![api(vec![
            newer,
            wt("files", "/code/api/.claude/worktrees/files", 9, 0),
            old,
            wt("commits", "/code/api/.claude/worktrees/commits", 1, 1),
        ])];
        let found = leftovers(&repos, &[], NOW);
        let order: Vec<&str> = found
            .behind
            .iter()
            .map(|l| l.report.target.as_str())
            .collect();
        // One commit outweighs nine files; stale ones follow, oldest first.
        assert_eq!(order, ["api/commits", "api/files", "api/old", "api/newer"]);
        assert_eq!(found.behind[2].age_secs, Some(30 * DAY));
    }

    #[test]
    fn a_repository_with_commits_and_no_remote_is_only_on_this_laptop() {
        let mut scratch = sample("/code/scratch", "scratch", false, 0, 0, Some(NOW - 5 * DAY));
        scratch.path = Some("/code/scratch".into());
        scratch.remote_url = None;
        scratch.upstream = None;
        scratch.worktree.modified = 3;
        scratch.local_commits = 4;
        // A clean one with a single commit: only this laptop has it, so it is
        // listed, and its state says exactly that.
        let mut notes = sample("/code/notes", "notes", false, 0, 0, Some(NOW - 9 * DAY));
        notes.path = Some("/code/notes".into());
        notes.remote_url = None;
        notes.upstream = None;
        notes.local_commits = 1;
        // No commits at all: nothing to lose, not listed.
        let mut empty = sample("/code/empty", "empty", false, 0, 0, None);
        empty.path = Some("/code/empty".into());
        empty.remote_url = None;
        empty.upstream = None;
        let repos = vec![scratch, notes, empty, api(Vec::new())];
        let found = leftovers(&repos, &[], NOW);
        assert!(found.behind.is_empty());
        assert_eq!(found.here.len(), 2);
        // Listed by name: notes, then scratch.
        let notes_row = &found.here[0];
        assert_eq!(notes_row.report.target, "notes");
        assert_eq!(notes_row.group, Group::OnlyHere);
        // The group says "only on this laptop"; so does the engine's state for
        // each row in it, and its only option points at adding a remote.
        assert_eq!(
            notes_row.report.state,
            "1 commit only on this laptop, no remote"
        );
        assert!(
            notes_row.report.options[0].why.contains("add a remote"),
            "{}",
            notes_row.report.options[0].why
        );
        let row = &found.here[1];
        assert_eq!(row.group, Group::OnlyHere);
        assert_eq!(row.report.target, "scratch");
        assert_eq!(
            row.report.state,
            "3 uncommitted files, 4 commits only on this laptop, no remote"
        );
        assert_eq!(row.short, "3 files  no remote");
        assert_eq!(row.age_secs, Some(5 * DAY));
        assert!(!row.has_remote);
        // Holding only these does not open the screen at launch.
        assert!(!found.worth_opening());
        assert!(!found.is_empty());
    }

    #[test]
    fn a_bare_repository_is_a_remote_not_work_only_on_this_laptop() {
        // `origin.git` has commits and no remote of its own, because it IS
        // the remote of the clones beside it.
        let mut origin = sample(
            "/code/origin.git",
            "origin.git",
            false,
            0,
            0,
            Some(NOW - DAY),
        );
        origin.path = Some("/code/origin.git".into());
        origin.remote_url = None;
        origin.upstream = None;
        let found = leftovers(&[origin], &[], NOW);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn work_an_agent_may_still_be_writing_does_not_open_the_screen_by_itself() {
        let mut busy = wt("busy", "/code/api/.claude/worktrees/busy", 2, 0);
        busy.touched = Some(NOW - 60);
        let repos = vec![api(vec![busy])];
        let found = leftovers(&repos, &[], NOW);
        // It is listed (the work is real) ...
        assert_eq!(found.places(), 1);
        assert_eq!(found.behind[0].recommended_kind(), Some(OptionKind::Wait));
        // ... but it is in progress, not left, so it does not interrupt a launch.
        assert!(!found.worth_opening());
        // Once it has been quiet, it does.
        let later = leftovers(&repos, &[], NOW + HOUR);
        assert!(later.worth_opening());
    }

    #[test]
    fn rows_are_numbered_behind_first_then_here() {
        let mut scratch = sample("/code/scratch", "scratch", false, 0, 0, Some(NOW - DAY));
        scratch.path = Some("/code/scratch".into());
        scratch.remote_url = None;
        scratch.upstream = None;
        let repos = vec![
            scratch,
            api(vec![wt("a", "/code/api/.claude/worktrees/a", 1, 0)]),
        ];
        let found = leftovers(&repos, &[], NOW);
        assert_eq!(found.len(), 2);
        assert_eq!(found.get(0).unwrap().report.target, "api/a");
        assert_eq!(found.get(1).unwrap().report.target, "scratch");
        assert!(found.get(2).is_none());
        let order: Vec<&str> = found.items().map(|l| l.report.target.as_str()).collect();
        assert_eq!(order, ["api/a", "scratch"]);
    }

    #[test]
    fn a_worktree_that_is_only_a_row_is_listed_once() {
        // A lone repository's worktrees are rows of the fleet, not entries of
        // the main row's own list: they are found through the main checkout.
        let base = api(vec![wt("a", "/code/api/.claude/worktrees/a", 2, 1)]);
        let row = crate::options::find_target(std::slice::from_ref(&base), "api/a")
            .unwrap()
            .as_row();
        let mut main = base;
        main.worktrees.clear();
        let found = leftovers(&[main, row], &[], NOW);
        assert_eq!(found.places(), 1, "{found:?}");
        assert_eq!(found.behind[0].report.target, "api/a");
        assert_eq!(found.behind[0].short, "2 files  1 commit");
    }

    #[test]
    fn it_round_trips_through_json() {
        let repos = vec![api(vec![wt("a", "/code/api/.claude/worktrees/a", 1, 1)])];
        let found = leftovers(&repos, &[], NOW);
        let text = serde_json::to_string(&found).unwrap();
        let back: Leftovers = serde_json::from_str(&text).unwrap();
        assert_eq!(back, found);
    }
}
