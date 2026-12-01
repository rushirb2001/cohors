//! Reading what a commit message is drafted from.
//!
//! `cohors_core::commit_message` drafts the subject and reads nothing; this
//! module reads. For a checkout that has something to commit it gathers the
//! agent's own commit subjects (the commits no remote has), the files that
//! would be committed, and the title of the agent's conversation, and hands
//! them to the pure drafter. The options report, the leftovers list and the
//! commands that commit all call [`draft_messages`], so the CLI, the MCP
//! server and the leftovers screen offer the same drafted message.

use camino::Utf8Path;
use cohors_core::commit_message::Basis;
use cohors_core::options::OptionsReport;

/// What a message for the checkout at `path` is drafted from. `title` is the
/// agent conversation's title when one is known (untrusted text: the drafter
/// cleans it). A checkout that cannot be read gives an empty basis, which
/// still drafts a valid, plain message.
pub fn message_basis(path: &Utf8Path, has_remote: bool, title: Option<&str>) -> Basis {
    let changes = cohors_git::checkout_changes(path, has_remote);
    Basis {
        subjects: changes.commits.into_iter().map(|c| c.summary).collect(),
        title: title.map(str::to_string),
        // A file that looks like a secret is named on screen but never put
        // into a message.
        paths: changes
            .files
            .into_iter()
            .filter(|f| !f.hidden)
            .map(|f| f.path)
            .collect(),
    }
}

/// Put the drafted commit message on every option of `report` that commits.
/// Reads the checkout only when there is such an option, so a list of
/// clean checkouts costs nothing.
pub fn draft_messages(report: &mut OptionsReport, has_remote: bool) {
    if !report.needs_message() {
        return;
    }
    let Some(path) = report.path.clone() else {
        return;
    };
    let title = report.session.as_ref().map(|s| s.title.clone());
    let basis = message_basis(Utf8Path::new(&path), has_remote, title.as_deref());
    report.attach_drafts(&basis);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(out.status.success(), "{args:?}: {out:?}");
    }

    #[test]
    fn the_basis_is_the_commits_no_remote_has_and_the_files_nobody_committed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-q", "-b", "main"]);
        std::fs::create_dir_all(dir.join("src/cart")).unwrap();
        std::fs::write(dir.join("src/cart/a.rs"), "1").unwrap();
        git(dir, &["add", "."]);
        git(
            dir,
            &["commit", "-q", "-m", "feat(cart): add an empty state"],
        );
        std::fs::write(dir.join("src/cart/b.rs"), "2").unwrap();
        std::fs::write(dir.join(".env"), "KEY=secret").unwrap();

        let path = Utf8Path::from_path(dir).unwrap();
        // No remote: the newest commits stand in for "not pushed".
        let basis = message_basis(path, false, Some("Finish the cart"));
        assert_eq!(basis.subjects, ["feat(cart): add an empty state"]);
        assert_eq!(basis.title.as_deref(), Some("Finish the cart"));
        assert!(basis.paths.contains(&"src/cart/b.rs".to_string()));
        assert!(
            !basis.paths.iter().any(|p| p.contains(".env")),
            "a secret's name never reaches a message: {:?}",
            basis.paths
        );
        // And what that drafts.
        assert_eq!(
            cohors_core::commit_message::draft(&basis),
            "feat(cart): finish the cart"
        );
    }

    #[test]
    fn a_folder_that_is_not_a_repository_still_drafts_a_plain_message() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Utf8Path::from_path(tmp.path()).unwrap();
        let basis = message_basis(path, true, None);
        assert_eq!(basis, Basis::default());
        assert_eq!(
            cohors_core::commit_message::draft(&basis),
            "chore: save work in progress"
        );
    }
}
