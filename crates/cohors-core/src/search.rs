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
/// access key id (`AKIA`, or `ASIA` for a temporary one), a Google API key
/// (`AIza`), a Supabase token (`sbp_`), a Shopify token (`shpat_`, `shpca_`,
/// `shppa_`), a DigitalOcean token (`dop_v1_`) and a JSON Web Token (`eyJ`, the
/// base64 of `{"`).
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
    "ASIA",
    "AIza",
    "sbp_",
    "shpat_",
    "shpca_",
    "shppa_",
    "dop_v1_",
    "eyJ",
];

/// Text that gives a credential away wherever it stands, even as a word of its
/// own: the header of a PEM block (`-----BEGIN RSA PRIVATE KEY-----`,
/// `-----BEGIN OPENSSH PRIVATE KEY-----`, `-----BEGIN PGP PRIVATE KEY BLOCK-----`).
/// A certificate has the same header and is not secret; a false alarm costs only
/// a title that is not used.
const SECRET_MARKERS: &[&str] = &["-----BEGIN"];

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

/// When the token has a separator inside, words joined that way (a branch name,
/// `Release-Notes-2024-Draft-Version`, a path) can mix capitals, lower case and
/// digits too, so it needs this many letters and digits (or a digit in every
/// piece, which words rarely have) to count.
const MIN_SEPARATED_SECRET: usize = 32;

/// What can sit inside a token without being a letter or a digit. `-` and `_`
/// are base64url's and a snake_case name's; `+` and `/` are base64's (and a
/// path's, and a URL-encoded space's).
const SEPARATORS: [char; 4] = ['-', '_', '+', '/'];

/// A run with a `+` or `/` inside is a path, a URL or words joined by plus signs
/// (not a key) when at least this many of its pieces between separators are
/// [plain words](is_plain_word) and the words make up most of the run. Random
/// base64 almost never has even one such piece.
const MIN_PATH_WORDS: usize = 3;

/// A piece shorter than this is never counted as a word (`a/b`, `V2`, `x+y`).
const MIN_WORD: usize = 3;

/// Whether a piece of free text (a conversation title, a prompt) contains
/// something that looks like a credential, so it is kept out of anything that
/// is saved or shown as a summary. This is the *judgment*, like
/// [`is_sensitive_path`] is for paths: a heuristic, deliberately conservative
/// (a false alarm only costs a title that is not used, a miss leaks a key into
/// a commit message).
///
/// The text is judged twice. First it is cut into tokens at everything that is
/// not a letter, a digit, `-` or `_`, so `KEY=sk-ant-...` and `"ghp_..."` are
/// found inside quotes and assignments, and a path or a sentence is looked at
/// word by word. Then it is cut into runs of what base64 is made of (letters,
/// digits and `+/=_-`), because a base64 secret with a `+` or a `/` inside would
/// otherwise be cut into pieces too short to be judged. A run is split at `=`
/// (an assignment, or base64's padding) and each piece is judged whole, unless it
/// [reads as words](reads_as_words): a path or a URL has the same `/` and long
/// run of letters and digits, and is the commonest thing to open a prompt with.
pub fn contains_secret(text: &str) -> bool {
    if SECRET_MARKERS.iter().any(|marker| text.contains(marker)) {
        return true;
    }
    if text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .any(looks_like_secret)
    {
        return true;
    }
    // Pieces with no `+` or `/` are tokens of the pass above, already judged.
    // A path or URL piece is left out here, which loses nothing: the pass above
    // already judged each part of it alone, and would flag a long random part.
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '=' || SEPARATORS.contains(&c)))
        .flat_map(|run| run.split('='))
        .filter(|piece| piece.contains(['+', '/']) && !reads_as_words(piece))
        .any(is_mixed_secret)
}

/// Whether a run is a path, a URL or words joined by `+` rather than base64:
/// `/Users/jamie/Code/api2/Sources/App/Login`, `com/Org/Repo2/issues/123`.
/// Three or more of its pieces (cut at every separator) are plain words, and
/// the words are more than half of its letters and digits. The second test
/// keeps a key that happens to hold a few word-shaped pieces from passing, as
/// a key is mostly something else.
fn reads_as_words(run: &str) -> bool {
    let (mut words, mut word_chars) = (0, 0);
    for piece in run.split(SEPARATORS).filter(|piece| is_plain_word(piece)) {
        words += 1;
        word_chars += piece.len();
    }
    let all_chars = run.chars().filter(char::is_ascii_alphanumeric).count();
    words >= MIN_PATH_WORDS && word_chars * 2 > all_chars
}

/// A piece of ordinary text: at least [`MIN_WORD`] ASCII letters and nothing
/// else, in one of the three shapes a word is written in (`src`, `Users`, `API`).
/// A piece that mixes capitals inside (`wJalrXUtnFEMI`, `PaymentGateway`) or
/// holds a digit (`K7MDENG`, `api2`) is not one: it is not counted either way,
/// so a path of such folders is judged as a whole, as before.
fn is_plain_word(piece: &str) -> bool {
    let lower = |text: &str| text.chars().all(|c| c.is_ascii_lowercase());
    piece.len() >= MIN_WORD
        && piece.chars().all(|c| c.is_ascii_alphabetic())
        && (lower(piece)
            || piece.chars().all(|c| c.is_ascii_uppercase())
            || (piece.starts_with(|c: char| c.is_ascii_uppercase())
                && piece.get(1..).is_some_and(lower)))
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
/// A key can have separators inside it (`-` and `_` in base64url or a
/// Cloudflare token, `+` and `/` in base64), so they are set aside before
/// counting. Words joined by them (`Release-Notes-2024-Draft-Version`, a path)
/// also mix the three, so such a token has to be longer, or have a digit in
/// every piece between the separators.
fn is_mixed_secret(token: &str) -> bool {
    let letters_and_digits = token.chars().filter(char::is_ascii_alphanumeric).count();
    let mixed = token.chars().any(|c| c.is_ascii_uppercase())
        && token.chars().any(|c| c.is_ascii_lowercase())
        && token.chars().any(|c| c.is_ascii_digit());
    if letters_and_digits < MIN_MIXED_SECRET || !mixed {
        return false;
    }
    if !token.contains(SEPARATORS) {
        return true;
    }
    letters_and_digits >= MIN_SEPARATED_SECRET
        || token
            .split(SEPARATORS)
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
        "sk-proj-AAAABBBBCCCCDDDD",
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
        "ASIAIOSFODNN7EXAMPLE",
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

    /// The test above checks one example per prefix; every example here is
    /// flagged whole, in a sentence, in quotes and after an assignment, so a key
    /// that shares a prefix with another (`sk-ant-` and `sk-proj-`) is not left
    /// to the first one's luck.
    #[test]
    fn every_listed_credential_is_flagged_wherever_it_is_said() {
        for example in KNOWN_CREDENTIALS.iter().chain(WEAK_CREDENTIALS) {
            for text in [
                example.to_string(),
                format!("use {example} to test the login flow"),
                format!("\"{example}\" fails"),
                format!("export TOKEN={example}"),
                format!("{example}."),
            ] {
                assert!(contains_secret(&text), "{text} should be flagged");
            }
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

    /// A credential that is a PEM block starts with a header, however it is
    /// said. Every marker in [`SECRET_MARKERS`] must have one here.
    const MARKED_CREDENTIALS: &[&str] = &[
        "-----BEGIN RSA PRIVATE KEY-----",
        "-----BEGIN OPENSSH PRIVATE KEY-----",
        "-----BEGIN PGP PRIVATE KEY BLOCK-----",
    ];

    #[test]
    fn every_marker_has_a_credential_that_is_flagged() {
        for marker in SECRET_MARKERS {
            assert!(
                MARKED_CREDENTIALS.iter().any(|c| c.contains(marker)),
                "no example credential holds {marker}"
            );
        }
        for example in MARKED_CREDENTIALS {
            assert!(contains_secret(example), "{example} should be flagged");
            // Said in a sentence, in quotes, flattened to one line with its
            // body after it, or with the dashes first on a line of the title.
            assert!(contains_secret(&format!("my key is {example} ok")));
            assert!(contains_secret(&format!("\"{example}\"")));
            assert!(contains_secret(&format!("{example} MIIEvQIBADANBg")));
        }
    }

    #[test]
    fn base64_with_plus_slash_or_equals_is_judged_as_one_run() {
        // Cut at the `+` and `/`, every piece of these is too short to look
        // like a key; judged whole they are 32 to 44 letters and digits.
        let keys = [
            // The AWS documentation's example secret access key.
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            // A made-up 32-byte key in base64, with its padding.
            "Fake+Base64/Secret+Key0123456789ABCdef/xyz+Q==",
            // `+` only, and `/` only.
            "Zk3Qm9Xv1Lp7+Rt5Wb2Nc8Hd4Jf6+Gs0Yt1Ua3Vw",
            "Zk3Qm9Xv1Lp7/Rt5Wb2Nc8Hd4Jf6/Gs0Yt1Ua3Vw",
            // Short pieces, but a digit in every one.
            "Ab1c+D2eF/3gH4+iJ5k/L6mN+7oP8/qR9s",
        ];
        for key in keys {
            assert!(contains_secret(key), "{key} should be flagged");
            // Inside a sentence, quotes, a JSON field and an assignment.
            assert!(contains_secret(&format!("the secret {key} is wrong")));
            assert!(contains_secret(&format!("\"{key}\"")));
            assert!(contains_secret(&format!("{{\"secret\":\"{key}\"}}")));
            assert!(contains_secret(&format!("AWS_SECRET_ACCESS_KEY={key}")));
        }
    }

    #[test]
    fn a_base64_key_with_padding_or_underscores_is_still_found_inside_an_assignment() {
        for text in [
            "API_KEY=Zk3Qm9Xv1Lp7Rt5Wb2Nc8Hd4Jf6==",
            "token=Zk3Qm9Xv1Lp7_Rt5Wb2Nc8Hd4Jf6-Gs0Yt1Ua3Vw=",
            "Authorization: Basic Zk3Qm9Xv1Lp7Rt5Wb2Nc8Hd4Jf6Gs0Yt1Ua3Vw==",
        ] {
            assert!(contains_secret(text), "{text} should be flagged");
        }
    }

    #[test]
    fn slashes_and_pluses_that_join_ordinary_words_are_not_taken_for_a_key() {
        for text in [
            "support C++/Rust interop and/or Java",
            "rename src/Components/UserProfile2/Avatar", // a path under 32 letters
            "Release+Notes+2024+Draft+Version+One",      // a URL-encoded space
            "move the docs to docs/guide/getting-started/install",
            "move 2024/12/02/release/notes",
            "see https://github.com/rushirbhavsar/cohors/pull/123",
            "fix the a/b test and the x+y sum",
            "set the padding to ==",
            "a == b || c != d",
            "RE+ENABLE+ALL+FEATURES+V2+NOW+PLEASE",
        ] {
            assert!(!contains_secret(text), "{text} should be fine");
        }
    }

    /// The commonest ways to open a prompt: an absolute path, an issue or pull
    /// request URL, a module path. Each has a capital, a lower-case letter, a
    /// digit and 32 or more letters and digits, which is what a base64 key has,
    /// and none is a key. (Each was flagged once, and cost its drafted title.)
    #[test]
    fn a_path_or_a_url_in_a_prompt_is_not_taken_for_a_key() {
        for text in [
            "Fix the crash in /Users/jamie/Code/api2/Sources/App/Login.swift",
            "Fix https://github.com/Anthropics/Claude-Code/issues/12345",
            "Review https://github.com/microsoft/TypeScript/pull/57890/files",
            "Migrate Services/PaymentGateway/V2/Handlers/Refund to the new client",
            // A Windows path, and the same kinds of path on their own.
            "Open C:/Users/jamie/Code/api2/Sources/App/Login.swift",
            "C:/Users/Jamie/Documents/Projects/App2/Sources/Login.swift fails",
            "/Users/jamie/Code/api2/Sources/App/Login.swift",
            "https://github.com/Anthropics/Claude-Code/issues/12345",
            "Fix https://github.com/Org/Repo2/issues/123",
            // In quotes, after an assignment and with trailing punctuation.
            "\"/Users/jamie/Code/api2/Sources/App/Login.swift\" is missing",
            "PATH=/Users/jamie/Code/api2/Sources/App/Login.swift",
            "see (https://github.com/Anthropics/Claude-Code/issues/12345).",
            // Words joined by plus signs, as a URL-encoded query has them.
            "q=Release+Notes+For+Version+2+Of+The+Main+App+Today",
        ] {
            assert!(!contains_secret(text), "{text} should be fine");
        }
    }

    /// A key with a path's words around it, or a few word-shaped pieces inside
    /// it, is still a key: the words have to be most of the run.
    #[test]
    fn a_key_among_the_words_of_a_path_is_still_found() {
        for text in [
            // Each piece of the key is too short alone; with the folders before
            // it the run has three words, but they are a quarter of it.
            "/Users/jamie/Code/wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "Fix /Users/jamie/Code/wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            // Three word-shaped pieces (`Fake`, `Secret`, `xyz`) and a lot more.
            "Fake+Base64/Secret+Key0123456789ABCdef/xyz+Q==",
        ] {
            assert!(contains_secret(text), "{text} should be flagged");
        }
    }

    #[test]
    fn a_plain_word_is_letters_in_one_of_three_shapes() {
        for word in ["src", "Users", "API", "issues", "Claude", "UTF"] {
            assert!(is_plain_word(word), "{word} is a word");
        }
        for not_word in [
            "",
            "a",
            "V2",
            "to",
            "api2",
            "K7MDENG",
            "wJalrXUtnFEMI",
            "PaymentGateway",
            "TypeScript",
            "iPhone",
            "user's",
            "école",
        ] {
            assert!(!is_plain_word(not_word), "{not_word} is not a word");
        }
    }

    #[test]
    fn a_run_reads_as_words_only_when_words_are_most_of_it() {
        // Three words and nothing else.
        assert!(reads_as_words("com/Org/Repo2/issues/123"));
        // Words cut at every separator, hyphens and underscores too.
        assert!(reads_as_words("docs/getting-started/install_guide/Notes2"));
        // Two words are not enough, however plain.
        assert!(!reads_as_words("Users/jamie/K7MDENGbPxRfiCYEXAMPLEKEY"));
        // Three words that are under half of the run.
        assert!(!reads_as_words(
            "Fake+Base64/Secret+Key0123456789ABCdef/xyz+Q"
        ));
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
            "ASIA and Europe sales",
            "the BEGIN block of the awk script",
            "-- BEGIN section -- and ----- a divider",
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
