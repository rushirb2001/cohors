//! Real git fixtures for the unit tests that must run an action on disk (the
//! dashboard's pull, the confirmation that lists what a removal deletes), where
//! a made-up snapshot would prove nothing: what is asked of git and of the
//! folder is exactly what these tests are about. Only compiled for tests; every
//! repository lives in a temporary folder that is deleted with the fixture.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Run git in `dir` and return what it printed, panicking if it fails.
///
/// The identity and the dates are set through the environment, and the user's
/// own git configuration is left out, so a test behaves the same on any
/// machine. Commits are dated 2021, so every worktree here is long quiet: no
/// agent may be "still writing" unless a test makes it so.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Make `file` look as if it was last written `secs_ago` seconds ago, which is
/// what tells cohors that an agent is no longer writing in its worktree.
pub fn age_file(file: &Path, secs_ago: u64) {
    let at = std::time::SystemTime::now() - std::time::Duration::from_secs(secs_ago);
    std::fs::OpenOptions::new()
        .write(true)
        .open(file)
        .expect("the file exists")
        .set_modified(at)
        .expect("its time can be set");
}

/// Now, in Unix seconds.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after 1970")
        .as_secs() as i64
}

/// A made-up repository `api`, pushed to a bare remote, with an agent's
/// linked worktree `.claude/worktrees/agent-a` on its own branch
/// `worktree-agent-a`, which is pushed too: clean, saved and quiet.
pub struct AgentRepo {
    _tmp: tempfile::TempDir,
    pub remote: PathBuf,
    pub main: PathBuf,
    pub agent: PathBuf,
    /// A second clone, where "someone else" makes commits.
    other: PathBuf,
}

impl AgentRepo {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().expect("a temporary folder");
        // The canonical spelling, as discovery reads it (macOS: /private/var).
        let root = tmp.path().canonicalize().expect("it exists");
        let remote = root.join("origin.git");
        let main = root.join("api");
        let other = root.join("other");
        std::fs::create_dir_all(&remote).unwrap();
        git(
            &remote,
            &["-c", "init.defaultBranch=main", "init", "-q", "--bare"],
        );
        std::fs::create_dir_all(&main).unwrap();
        git(&main, &["-c", "init.defaultBranch=main", "init", "-q"]);
        // An identity in the repository's own config, which its worktrees
        // share: the code under test runs git without this module's variables.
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
        git(&agent, &["push", "-q", "-u", "origin", "worktree-agent-a"]);
        AgentRepo {
            _tmp: tmp,
            remote,
            main,
            agent,
            other,
        }
    }

    /// Put one commit (`upstream.txt`) on the remote's `worktree-agent-a`, from
    /// a second clone: the agent's worktree has something to fast-forward to.
    pub fn someone_pushes_to_the_agent_branch(&self) {
        let root = self.other.parent().expect("inside the fixture");
        git(
            root,
            &[
                "clone",
                "-q",
                self.remote.to_str().unwrap(),
                self.other.to_str().unwrap(),
            ],
        );
        git(&self.other, &["checkout", "-q", "worktree-agent-a"]);
        std::fs::write(self.other.join("upstream.txt"), "from upstream\n").unwrap();
        git(&self.other, &["add", "."]);
        git(&self.other, &["commit", "-q", "-m", "upstream work"]);
        git(&self.other, &["push", "-q", "origin", "worktree-agent-a"]);
    }

    /// Make git ignore `patterns` in every worktree, without touching a tracked
    /// file: `.git/info/exclude` is shared by the linked worktrees, so their
    /// `git status` stays empty, which is exactly what makes an ignored file
    /// easy to lose.
    pub fn ignore(&self, patterns: &[&str]) {
        let exclude = self.main.join(".git/info/exclude");
        let mut text = std::fs::read_to_string(&exclude).unwrap_or_default();
        for pattern in patterns {
            text.push_str(pattern);
            text.push('\n');
        }
        std::fs::write(&exclude, text).unwrap();
    }
}
