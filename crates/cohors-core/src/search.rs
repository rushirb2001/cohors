//! Cross-fleet search — the agent's entry point for cross-repo refactors
//! (JTBD-9). This module owns the *metadata* kinds (path / name / branch), which
//! are cheap, pure filters over snapshots. The `content` kind needs to read
//! files, so it lives in the git adapter (`cohors_git::search_content`); core
//! stays I/O-free and WASM-safe.

use camino::Utf8PathBuf;
use serde::{Deserialize, Serialize};

use crate::model::{RepoId, RepoSnapshot};

/// What a search matches against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchKind {
    /// The repo's canonical path.
    Path,
    /// The repo's alias / directory name.
    Name,
    /// The current branch label.
    Branch,
    /// File contents (handled by the git adapter, not this module).
    Content,
}

/// A single search result. For metadata kinds, `line`/`text` describe the match
/// (e.g. the matched name); for content hits (built by the adapter) they carry
/// the file line and its text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchHit {
    pub repo: RepoId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<Utf8PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Search snapshot metadata (path / name / branch) with a case-insensitive
/// substring match. `Content` returns nothing here — it's an adapter concern.
pub fn search_metadata(repos: &[RepoSnapshot], query: &str, kind: SearchKind) -> Vec<SearchHit> {
    let needle = query.to_lowercase();
    repos
        .iter()
        .filter_map(|repo| match kind {
            SearchKind::Name => contains(&repo.name, &needle).then(|| SearchHit {
                repo: repo.id.clone(),
                path: repo.path.clone(),
                line: None,
                text: Some(repo.name.clone()),
            }),
            SearchKind::Path => repo
                .path
                .as_ref()
                .filter(|p| contains(p.as_str(), &needle))
                .map(|p| SearchHit {
                    repo: repo.id.clone(),
                    path: Some(p.clone()),
                    line: None,
                    text: None,
                }),
            SearchKind::Branch => {
                let label = repo.branch.label();
                contains(&label, &needle).then(|| SearchHit {
                    repo: repo.id.clone(),
                    path: repo.path.clone(),
                    line: None,
                    text: Some(label),
                })
            }
            SearchKind::Content => None,
        })
        .collect()
}

/// Case-insensitive substring test (`haystack` raw, `needle` already lowercased).
fn contains(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(needle)
}

/// Directory names whose *contents* are secrets or repo internals — a search
/// must never descend into (or report from) these.
const SENSITIVE_DIRS: &[&str] = &[
    ".git", ".ssh", ".gnupg", ".aws", ".kube", ".gcloud", ".azure", ".docker",
];

/// Exact file names that carry credentials.
const SENSITIVE_FILES: &[&str] = &[
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    "credentials",
];

/// File extensions that are key material.
const SENSITIVE_EXTS: &[&str] = &["pem", "key", "p12", "pfx", "jks", "keystore"];

/// `.env` variants that are *templates*, not real secrets — the one exception
/// to the `.env*` block.
const ENV_TEMPLATES: &[&str] = &[".env.example", ".env.sample", ".env.template", ".env.dist"];

/// The fleet-wide privacy rule for search: whether a path (relative or
/// absolute) points at — or into — something that must never appear in search
/// results (key material, credential stores, `.env` files, repo internals).
///
/// This is the *judgment*; adapters apply it before reading a file, and any
/// surface can re-apply it defensively on hits it receives. Deliberately
/// conservative: skipping a harmless file named `server.key` costs a missed
/// hit, while surfacing a real one leaks a secret.
/// Whether a single directory *name* is a secret store nothing should descend
/// into (`.ssh`, `.aws`, `.git`, …). Narrower than [`is_sensitive_path`] on
/// purpose: discovery prunes with this, and a *project* that happens to be
/// named `credentials` must still show up in the fleet — only the well-known
/// dot-directories are off limits.
pub fn is_sensitive_dir(name: &str) -> bool {
    SENSITIVE_DIRS.contains(&name.to_lowercase().as_str())
}

pub fn is_sensitive_path(path: &str) -> bool {
    path.split(['/', '\\']).any(|component| {
        let c = component.to_lowercase();
        if c.is_empty() {
            return false;
        }
        if SENSITIVE_DIRS.contains(&c.as_str()) || SENSITIVE_FILES.contains(&c.as_str()) {
            return true;
        }
        // `.env`, `.env.local`, `.env.production`, … — but not the templates.
        if c.starts_with(".env") && !ENV_TEMPLATES.contains(&c.as_str()) {
            return true;
        }
        // Private key files by conventional name or extension.
        if c.starts_with("id_rsa")
            || c.starts_with("id_ecdsa")
            || c.starts_with("id_ed25519")
            || c.starts_with("id_dsa")
        {
            return true;
        }
        c.rsplit_once('.')
            .is_some_and(|(_, ext)| SENSITIVE_EXTS.contains(&ext))
    })
}

/// Start of a token that is a credential on sight, because nothing else
/// begins that way: an Anthropic or OpenAI key (`sk-`), a Stripe key
/// (`sk_live_`, `sk_test_`, and the `rk_` and `pk_` forms) or webhook secret
/// (`whsec_`), a GitHub token (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`,
/// `github_pat_`), a GitLab token (`glpat-`), a Slack token (`xox`), an AWS
/// access key id (`AKIA`), a Google API key (`AIza`), a Supabase token
/// (`sbp_`), a Shopify token (`shpat_`, `shpca_`, `shppa_`), a DigitalOcean
/// token (`dop_v1_`) and a JSON Web Token (`eyJ`, the base64 of `{"`).
/// Matched case-sensitively, as the vendors issue them.
const SECRET_PREFIXES: &[&str] = &[
    "sk-",
    "sk_live_",
    "sk_test_",
    "rk_live_",
    "rk_test_",
    "pk_live_",
    "pk_test_",
    "whsec_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "xox",
    "AKIA",
    "AIza",
    "sbp_",
    "shpat_",
    "shpca_",
    "shppa_",
    "dop_v1_",
    "eyJ",
];

/// Prefixes that are also the start of ordinary snake_case names (`re_export`,
/// `sk_buff`, `npm_package_version`), so the prefix alone proves nothing: Stripe
/// (`sk_`, `rk_`, `pk_`), Resend (`re_`), Hugging Face (`hf_`) and npm (`npm_`).
/// What follows must also look random: see [`MIN_WEAK_TAIL`].
const WEAK_SECRET_PREFIXES: &[&str] = &["sk_", "rk_", "pk_", "re_", "hf_", "npm_"];

/// A token shorter than this is never taken for a prefixed credential, so
/// `sk-learn` and `xoxo` are only words. Real ones are 20 characters or more.
const MIN_PREFIXED_SECRET: usize = 12;

/// After a [weak prefix](WEAK_SECRET_PREFIXES) at least this many characters
/// must follow, with a digit or a capital among them (a real key is random, a
/// snake_case name is lower-case words), or it is only a name.
const MIN_WEAK_TAIL: usize = 16;

/// A token with this many letters and digits that mixes capitals, lower case
/// and digits is taken for a credential even without a known prefix.
const MIN_MIXED_SECRET: usize = 24;

/// When the token has `-` or `_` inside, words joined that way (a branch name,
/// `Release-Notes-2024-Draft-Version`) can mix capitals, lower case and digits
/// too, so it needs this many letters and digits (or a digit in every
/// piece, which words rarely have) to count.
const MIN_SEPARATED_SECRET: usize = 32;

/// Whether a piece of free text (a conversation title, a prompt) contains
/// something that looks like a credential, so it is kept out of anything that
/// is saved or shown as a summary. This is the *judgment*, like
/// [`is_sensitive_path`] is for paths: a heuristic, deliberately conservative
/// (a false alarm only costs a title that is not used, a miss leaks a key into
/// a commit message).
///
/// Text is cut into tokens at everything that is not a letter, a digit, `-` or
/// `_`, so `KEY=sk-ant-...` and `"ghp_..."` are found inside quotes and
/// assignments, and a path or a sentence is looked at word by word.
pub fn contains_secret(text: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .any(looks_like_secret)
}

/// One token of [`contains_secret`]: a known prefix with enough after it, or a
/// long run of letters and digits that mixes capitals, lower case and digits.
fn looks_like_secret(token: &str) -> bool {
    if token.len() >= MIN_PREFIXED_SECRET && SECRET_PREFIXES.iter().any(|p| token.starts_with(p)) {
        return true;
    }
    // `strip_prefix` hands back what follows the prefix, which is the part
    // that has to look random.
    if let Some(tail) = WEAK_SECRET_PREFIXES
        .iter()
        .find_map(|p| token.strip_prefix(p))
        && tail.len() >= MIN_WEAK_TAIL
        && tail
            .chars()
            .any(|c| c.is_ascii_digit() || c.is_ascii_uppercase())
    {
        return true;
    }
    is_mixed_secret(token)
}

/// A long token with capitals, lower case and a digit together and no known
/// prefix: a long CamelCase identifier has no digit, a long number has no
/// letters, a random key has all three.
///
/// A key can have `-` or `_` inside it (base64url, a Cloudflare token), so the
/// separators are set aside before counting. Words joined by them
/// (`Release-Notes-2024-Draft-Version`) also mix the three, so such a token
/// has to be longer, or have a digit in every piece between the separators.
fn is_mixed_secret(token: &str) -> bool {
    let letters_and_digits = token.chars().filter(char::is_ascii_alphanumeric).count();
    let mixed = token.chars().any(|c| c.is_ascii_uppercase())
        && token.chars().any(|c| c.is_ascii_lowercase())
        && token.chars().any(|c| c.is_ascii_digit());
    if letters_and_digits < MIN_MIXED_SECRET || !mixed {
        return false;
    }
    if !token.contains(['-', '_']) {
        return true;
    }
    letters_and_digits >= MIN_SEPARATED_SECRET
        || token
            .split(['-', '_'])
            .filter(|piece| !piece.is_empty())
            .all(|piece| piece.chars().any(|c| c.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Branch, sample};

    fn fleet() -> Vec<RepoSnapshot> {
        let mut detached = sample("d", "detached-repo", false, 0, 0, Some(0));
        detached.branch = Branch::Detached("a1b2c3d".into());
        vec![
            sample("api", "payments-api", false, 0, 0, Some(0)),
            sample("web", "payments-web", false, 0, 0, Some(0)),
            sample("infra", "infra", false, 0, 0, Some(0)),
            detached,
        ]
    }

    #[test]
    fn name_search_is_case_insensitive_substring() {
        let hits = search_metadata(&fleet(), "PAYMENTS", SearchKind::Name);
        assert_eq!(hits.len(), 2);
        assert!(
            hits.iter()
                .all(|h| h.text.as_deref().unwrap().contains("payments"))
        );
    }

    #[test]
    fn path_search_matches_canonical_path() {
        // sample() sets path to /repos/<id>.
        let hits = search_metadata(&fleet(), "/repos/infra", SearchKind::Path);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].repo, RepoId("infra".into()));
        assert!(hits[0].path.is_some());
    }

    #[test]
    fn branch_search_matches_label() {
        let main = search_metadata(&fleet(), "main", SearchKind::Branch);
        assert_eq!(main.len(), 3); // the three named-main repos
        let detached = search_metadata(&fleet(), "detached", SearchKind::Branch);
        assert_eq!(detached.len(), 1);
    }

    #[test]
    fn content_kind_is_empty_here() {
        assert!(search_metadata(&fleet(), "anything", SearchKind::Content).is_empty());
    }

    #[test]
    fn sensitive_paths_are_flagged() {
        for path in [
            ".env",
            ".env.local",
            "config/.env.production",
            ".git/config",
            "sub/.ssh/id_rsa",
            "id_ed25519.pub",
            "certs/server.pem",
            "keys/signing.key",
            ".aws/credentials",
            "app/credentials",
            ".npmrc",
            r"win\.ssh\key.pem",
        ] {
            assert!(is_sensitive_path(path), "{path} should be sensitive");
        }
    }

    #[test]
    fn ordinary_paths_and_env_templates_are_not_flagged() {
        for path in [
            "src/main.rs",
            "docs/environment.md", // "environment" ≠ ".env"
            ".env.example",
            "config/.env.template",
            "keyboard.rs",  // contains "key" but isn't a .key file
            "monkey.patch", // ends in neither list
            ".github/workflows/ci.yml",
        ] {
            assert!(!is_sensitive_path(path), "{path} should be fine");
        }
    }

    #[test]
    fn text_with_a_credential_in_it_is_flagged() {
        for text in [
            "Use key sk-ant-api03-AAAABBBBCCCC to test the login flow",
            "export GITHUB_TOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "token \"github_pat_11ABCDEFG0abcdefghijkl_mnopqrstuvwx\" fails",
            "slack says xoxb-123456789012-abcdefghijkl",
            "the aws key AKIAIOSFODNN7EXAMPLE leaked",
            "header is eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig",
            // No known prefix, but long and random-looking.
            "password is Zk3Qm9Xv1Lp7Rt5Wb2Nc8Hd4Jf6",
        ] {
            assert!(contains_secret(text), "{text} should be flagged");
        }
    }

    /// Credentials with a known start. Every prefix in [`SECRET_PREFIXES`] must
    /// have one here (the next test checks), so adding a prefix without a test
    /// fails. The tails are made up, with `_` inside so a secret scanner does
    /// not mistake the test file for a leak.
    const KNOWN_CREDENTIALS: &[&str] = &[
        "sk-ant-api03-AAAABBBBCCCC",
        "sk_live_51H_example_fake_key_0123",
        "sk_test_51H_example_fake_key_0123",
        "rk_live_51H_example_fake_restricted_01",
        "rk_test_51H_example_fake_restricted_01",
        "pk_live_51H_example_fake_publishable_1",
        "pk_test_51H_example_fake_publishable_1",
        "whsec_fake_webhook_signing_secret_0123",
        "ghp_fake_classic_token_0123456789abcdef",
        "gho_fake_oauth_token_0123456789abcdef",
        "ghu_fake_user_token_0123456789abcdef",
        "ghs_fake_server_token_0123456789abcdef",
        "ghr_fake_refresh_token_0123456789abcdef",
        "github_pat_11ABCDEFG0abcdefghijkl_mnopqrstuvwx",
        "glpat-fake-gitlab-token-0123",
        "xoxb-123456789012-abcdefghijkl",
        "AKIAIOSFODNN7EXAMPLE",
        "AIzaSyFake-Google_Key_0123456789abcdefg",
        "sbp_fake_supabase_token_0123456789abcdef",
        "shpat_fake_shopify_token_0123456789abc",
        "shpca_fake_shopify_token_0123456789abc",
        "shppa_fake_shopify_token_0123456789abc",
        "dop_v1_fake_digitalocean_token_0123456789",
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig",
    ];

    /// Credentials whose start is also how ordinary names begin: what follows
    /// is what gives them away (a digit or a capital among 16 or more).
    const WEAK_CREDENTIALS: &[&str] = &[
        "sk_Fake_secret_key_0123_notreal",
        "rk_Fake_restricted_key_0123_notreal",
        "pk_Fake_publishable_key_0123_notreal",
        "re_Fake1234_NotARealResendKey_0987654321",
        "hf_Fake_Hugging_Face_Token_0123",
        "npm_Fake_Npm_Token_0123456789_x",
    ];

    #[test]
    fn every_known_prefix_has_a_credential_that_is_flagged() {
        for prefix in SECRET_PREFIXES {
            let example = KNOWN_CREDENTIALS
                .iter()
                .find(|c| c.starts_with(prefix))
                .unwrap_or_else(|| panic!("no example credential starts with {prefix}"));
            assert!(contains_secret(example), "{example} should be flagged");
            // Said inside a sentence and inside an assignment, too.
            assert!(contains_secret(&format!("the key {example} fails")));
            assert!(contains_secret(&format!("SECRET=\"{example}\"")));
        }
        for prefix in WEAK_SECRET_PREFIXES {
            let example = WEAK_CREDENTIALS
                .iter()
                .find(|c| c.starts_with(prefix))
                .unwrap_or_else(|| panic!("no example credential starts with {prefix}"));
            assert!(contains_secret(example), "{example} should be flagged");
            assert!(contains_secret(&format!("the key {example} fails")));
        }
    }

    #[test]
    fn a_key_with_dashes_or_underscores_inside_is_found_without_a_known_start() {
        for text in [
            // A Cloudflare-style token: 37 letters and digits, `_` and `-` between.
            "token is Zk3Qm9Xv1Lp7_Rt5Wb2Nc8Hd4Jf6-Gs0Yt1Ua3Vw",
            // Shorter, but every piece between the separators holds a digit.
            "token is Ab1cD2eF3gH4_iJ5kL6mN7oP8-qR9s",
        ] {
            assert!(contains_secret(text), "{text} should be flagged");
        }
    }

    #[test]
    fn names_that_only_begin_like_a_key_are_not_taken_for_one() {
        for text in [
            "enable re_enable_all_features for the plugin",
            "sk_buff_head is freed twice",
            "pk_column_name_mapping_is_wrong",
            "npm_package_version is unset",
            "npm_config_registry_url_override",
            "hf_hub_download_the_model_file",
            "RE_ENABLE_ALL_FEATURES_V2",
            // Ids and hashes are lower-case or upper-case only.
            "row 550e8400-e29b-41d4-a716-446655440000 is missing",
            "reset to a1b2c3d4e5f6a7b8c9d0a1b2c3d4e5f6a7b8c9d0",
            "fix the AIza prefix check",
        ] {
            assert!(!contains_secret(text), "{text} should be fine");
        }
    }

    #[test]
    fn ordinary_sentences_are_not_taken_for_credentials() {
        for text in [
            "Fix the login loop",
            "add sk-learn to the requirements", // `sk-learn` is too short to be a key
            "xoxo in the footer",
            "rename CommitMessageDrafterService everywhere", // CamelCase, no digit
            "Release-Notes-2024-Draft-Version for the site", // hyphenated words
            "update crates/cohors-core/src/commit_message.rs",
            "bump to 1234567890123456789012345", // a long number, no letters
            "",
        ] {
            assert!(!contains_secret(text), "{text} should be fine");
        }
    }
}
