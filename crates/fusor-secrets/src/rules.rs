//! The format rules: published token shapes (Ruling S9).
//!
//! Each rule is a literal prefix and a body of one character class, written as data and
//! checked by hand rather than compiled from a pattern at run time, so a malformed rule is
//! a build error and never a skipped rule. Every bound is checked at compile time against
//! [`MAX_SECRET_BYTES`], the stream redactor's look-back.
//!
//! Every rule needs a byte that is not ASCII alphanumeric (or the start of the text) just
//! before its prefix, so a prefix in the middle of a longer word or a base64 run is not a
//! token. The last byte of an escape counts as not alphanumeric (`\n`, `\t`, `%3D`, `\x3d`,
//! `\u003d`, quoted-printable `=3D`, and an ANSI CSI sequence such as `ESC[1m`): JSON,
//! URL-encoded, mail and coloured terminal output put such a letter or digit right before a
//! token whose own bytes are intact.
//!
//! A rule whose length is fixed also needs the byte after the body to be outside its class;
//! a rule whose length varies takes the longest body up to its maximum.

use crate::MAX_SECRET_BYTES;

/// The bytes a token body may hold.
#[derive(Clone, Copy)]
pub(crate) enum Class {
    /// `[A-Z0-9]`
    UpperDigit,
    /// `[A-Za-z0-9]`
    Alnum,
    /// `[A-Za-z0-9_]`
    AlnumUnderscore,
    /// `[A-Za-z0-9-]`
    AlnumDash,
    /// `[A-Za-z0-9_-]`
    Url64,
    /// `[0-9a-f]`
    LowerHex,
}

impl Class {
    pub(crate) fn has(self, b: u8) -> bool {
        match self {
            Class::UpperDigit => b.is_ascii_uppercase() || b.is_ascii_digit(),
            Class::Alnum => b.is_ascii_alphanumeric(),
            Class::AlnumUnderscore => b.is_ascii_alphanumeric() || b == b'_',
            Class::AlnumDash => b.is_ascii_alphanumeric() || b == b'-',
            Class::Url64 => b.is_ascii_alphanumeric() || b == b'_' || b == b'-',
            Class::LowerHex => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        }
    }
}

/// One token shape: any of `prefixes`, then `min..=max` bytes of `body`. When `min == max`
/// the length is fixed and the next byte must fall outside `body`.
pub(crate) struct Rule {
    pub(crate) name: &'static str,
    pub(crate) prefixes: &'static [&'static str],
    pub(crate) body: Class,
    pub(crate) min: usize,
    pub(crate) max: usize,
}

/// AWS access key IDs: `AKIA` (long-term) or `ASIA` (temporary) and 16 upper-case letters
/// and digits. Shape from "IAM identifiers", unique ID prefixes:
/// <https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_identifiers.html#identifiers-unique-ids>.
const AWS_ACCESS_KEY_ID: Rule = Rule {
    name: "aws_access_key_id",
    prefixes: &["AKIA", "ASIA"],
    body: Class::UpperDigit,
    min: 16,
    max: 16,
};

/// GitHub tokens: `ghp_`, `gho_`, `ghu_`, `ghs_` and `ghr_` then letters and digits (36
/// today; GitHub says the length may grow), and fine-grained personal access tokens,
/// `github_pat_` then letters, digits and `_`. Shapes from "GitHub's token formats":
/// <https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/about-authentication-to-github#githubs-token-formats>
/// and <https://github.blog/engineering/platform-security/behind-githubs-new-authentication-token-formats/>.
const GITHUB_TOKEN: Rule = Rule {
    name: "github_token",
    prefixes: &["ghp_", "gho_", "ghu_", "ghs_", "ghr_"],
    body: Class::Alnum,
    min: 36,
    max: 255,
};

/// The fine-grained form of [`GITHUB_TOKEN`], under the same name.
const GITHUB_PAT: Rule = Rule {
    name: "github_token",
    prefixes: &["github_pat_"],
    body: Class::AlnumUnderscore,
    min: 22,
    max: 255,
};

/// Anthropic API and Admin API keys: `sk-` and `ant-`, then a kind and version (`api03-`
/// for API keys, `admin01-` for Admin API keys) and URL-safe base64. Shape from the Admin
/// API pages, which show both forms: <https://docs.anthropic.com/en/api/administration-api>
/// and <https://docs.anthropic.com/en/api/admin-api/apikeys/get-api-key>. The prefix is
/// built with `concat!` so this source never holds it whole.
const ANTHROPIC_API_KEY: Rule = Rule {
    name: "anthropic_api_key",
    prefixes: &[concat!("sk-", "ant-")],
    body: Class::Url64,
    min: 32,
    max: 255,
};

/// OpenAI project, service-account and admin keys: `sk-proj-`, `sk-svcacct-` and
/// `sk-admin-` then URL-safe base64. Shapes from the API reference's authentication and
/// admin key pages: <https://platform.openai.com/docs/api-reference/authentication> and
/// <https://platform.openai.com/docs/api-reference/admin-api-keys>. Legacy unprefixed `sk-`
/// keys have no published shape and are not matched.
const OPENAI_API_KEY: Rule = Rule {
    name: "openai_api_key",
    prefixes: &["sk-proj-", "sk-svcacct-", "sk-admin-"],
    body: Class::Url64,
    min: 32,
    max: 255,
};

/// OpenRouter keys: `sk-or-v1-` then 64 lower-case hex digits. Shape from
/// <https://openrouter.ai/docs/api-reference/authentication>.
const OPENROUTER_API_KEY: Rule = Rule {
    name: "openrouter_api_key",
    prefixes: &["sk-or-v1-"],
    body: Class::LowerHex,
    min: 64,
    max: 64,
};

/// Slack tokens: `xoxb-` (bot), `xoxp-` (user), `xoxa-`, `xoxr-` (refresh), `xoxs-` and
/// `xoxe-` (rotating), then digits, letters and `-`. A rotating `xoxe.xoxp-…` token is
/// caught by its `xoxp-` part. Shape from <https://docs.slack.dev/authentication/tokens>.
const SLACK_TOKEN: Rule = Rule {
    name: "slack_token",
    prefixes: &["xoxb-", "xoxp-", "xoxa-", "xoxr-", "xoxs-", "xoxe-"],
    body: Class::AlnumDash,
    min: 20,
    max: 255,
};

/// Google API keys: `AIza` then 35 URL-safe base64 characters. Shape from
/// <https://cloud.google.com/docs/authentication/api-keys>.
const GOOGLE_API_KEY: Rule = Rule {
    name: "google_api_key",
    prefixes: &["AIza"],
    body: Class::Url64,
    min: 35,
    max: 35,
};

/// npm access tokens: `npm_` then 36 letters and digits. Shape from
/// <https://docs.npmjs.com/about-access-tokens> and
/// <https://github.blog/changelog/2021-09-23-npm-has-a-new-access-token-format/>.
const NPM_TOKEN: Rule = Rule {
    name: "npm_token",
    prefixes: &["npm_"],
    body: Class::Alnum,
    min: 36,
    max: 36,
};

/// PyPI API tokens: `pypi-` then a base64url macaroon whose first bytes encode the issuing
/// host, `pypi.org` (`AgEIcHlwaS5vcmc`) or `test.pypi.org` (`AgENdGVzdC5weXBpLm9yZw`).
/// Shape from <https://pypi.org/help/#apitoken>.
const PYPI_TOKEN: Rule = Rule {
    name: "pypi_token",
    prefixes: &["pypi-AgEIcHlwaS5vcmc", "pypi-AgENdGVzdC5weXBpLm9yZw"],
    body: Class::Url64,
    min: 50,
    max: 400,
};

/// Stripe live secret and restricted keys: `sk_live_` and `rk_live_` then letters and
/// digits. Test-mode and publishable keys are not secrets of this kind. Shape from
/// <https://docs.stripe.com/keys>.
const STRIPE_LIVE_KEY: Rule = Rule {
    name: "stripe_live_key",
    prefixes: &["sk_live_", "rk_live_"],
    body: Class::Alnum,
    min: 24,
    max: 255,
};

pub(crate) const RULES: &[Rule] = &[
    AWS_ACCESS_KEY_ID,
    GITHUB_TOKEN,
    GITHUB_PAT,
    ANTHROPIC_API_KEY,
    OPENAI_API_KEY,
    OPENROUTER_API_KEY,
    SLACK_TOKEN,
    GOOGLE_API_KEY,
    NPM_TOKEN,
    PYPI_TOKEN,
    STRIPE_LIVE_KEY,
];

/// PEM private key blocks: a `-----BEGIN <label>PRIVATE KEY-----` header through the first
/// `-----END <label>PRIVATE KEY-----` footer after it, or to the end of the text when none
/// follows. `<label>` is up to [`PEM_LABEL_MAX`] bytes of `[A-Z0-9 ]` (`RSA `, `EC `,
/// `OPENSSH `, `ENCRYPTED `, none), and an OpenPGP armour's ` BLOCK` suffix is accepted too.
/// Shapes from RFC 7468 section 10 (<https://www.rfc-editor.org/rfc/rfc7468#section-10>)
/// and RFC 4880 section 6.2 (<https://www.rfc-editor.org/rfc/rfc4880#section-6.2>).
pub(crate) const PEM_RULE: &str = "private_key";

const PEM_LABEL_MAX: usize = 40;
const PEM_BEGIN: &[u8] = b"-----BEGIN ";
const PEM_END: &[u8] = b"-----END ";
const PEM_TAILS: [&[u8]; 2] = [b"PRIVATE KEY-----", b"PRIVATE KEY BLOCK-----"];

/// The most bytes a PEM header or footer can span.
pub(crate) const PEM_LINE_MAX: usize = PEM_BEGIN.len() + PEM_LABEL_MAX + PEM_TAILS[1].len();

// The look-back must cover every rule's widest decision: prefix, longest body and the byte
// after it.
const _: () = {
    let mut i = 0;
    while i < RULES.len() {
        let rule = &RULES[i];
        assert!(0 < rule.min && rule.min <= rule.max);
        let mut j = 0;
        while j < rule.prefixes.len() {
            assert!(!rule.prefixes[j].is_empty());
            // Prefix, longest body and the byte after it, within the look-back.
            assert!(rule.prefixes[j].len() + rule.max < MAX_SECRET_BYTES);
            j += 1;
        }
        i += 1;
    }
    assert!(PEM_LINE_MAX <= MAX_SECRET_BYTES);
    assert!(PEM_TAILS[0].len() <= PEM_TAILS[1].len() && PEM_END.len() <= PEM_BEGIN.len());
};

/// Whether `b` can start a token, a PEM header or a footer.
pub(crate) fn may_start(b: u8) -> bool {
    b == b'-'
        || RULES
            .iter()
            .any(|r| r.prefixes.iter().any(|p| p.as_bytes()[0] == b))
}

/// The most input bytes before a token that [`left_boundary`] reads: enough for every escape
/// it knows and for an ANSI CSI sequence with a 24-bit colour (`ESC[38;2;255;255;255m`) and
/// more. A longer CSI sequence is still a boundary: see [`csi_end`].
pub(crate) const LEFT_MAX: usize = 32;

/// Whether a token may start after `left`, the input bytes before it (only its last
/// [`LEFT_MAX`] are read, so any longer slice gives the same answer): at the start of the
/// text, after a byte that is not ASCII alphanumeric, or after the last byte of a backslash
/// escape of one letter or digit (`\n`), a URL escape (`%3D`), a hex or Unicode escape
/// (`\x3d`, `\u003d`), a quoted-printable escape (`=3D`) or an ANSI CSI sequence (`ESC[1m`).
fn left_boundary(left: &[u8]) -> bool {
    let left = &left[left.len().saturating_sub(LEFT_MAX)..];
    let n = left.len();
    let Some(&last) = left.last() else {
        return true;
    };
    let hex = |s: &[u8]| s.iter().all(u8::is_ascii_hexdigit);
    !last.is_ascii_alphanumeric()
        || (n >= 2 && left[n - 2] == b'\\')
        || (n >= 3 && matches!(left[n - 3], b'%' | b'=') && hex(&left[n - 2..]))
        || (n >= 4 && left[n - 4..n - 2] == *b"\\x" && hex(&left[n - 2..]))
        || (n >= 6 && left[n - 6..n - 4] == *b"\\u" && hex(&left[n - 4..]))
        || csi_end(left)
}

/// Whether `left` (at most [`LEFT_MAX`] bytes) ends with the final byte of an ANSI CSI
/// sequence: `ESC [`, parameter and intermediate bytes (`0x20..=0x3F`), then a letter. When
/// the window is full and holds no start for the run of parameter bytes, the sequence may
/// have begun before it, so this answers yes (fails closed).
fn csi_end(left: &[u8]) -> bool {
    let n = left.len();
    if n == 0 || !left[n - 1].is_ascii_alphabetic() {
        return false;
    }
    let full = n == LEFT_MAX;
    let params = left[..n - 1]
        .iter()
        .rev()
        .take_while(|&&b| (0x20..=0x3F).contains(&b))
        .count();
    // The byte before the parameters, which must be `[` after an ESC.
    let Some(k) = (n - 1).checked_sub(params + 1) else {
        return full;
    };
    if left[k] != b'[' {
        return false;
    }
    match k.checked_sub(1) {
        Some(e) => left[e] == 0x1b,
        None => full,
    }
}

/// Whether `rest`, the input from some position to its end, could be the start of a format
/// token or a PEM header that more input would complete or lengthen: a prefix of one of
/// their prefixes, or a whole prefix followed by body bytes up to the end. It errs towards
/// yes. `left` is the input before `rest`, as for [`token_at`].
pub(crate) fn may_continue(rest: &[u8], left: &[u8]) -> bool {
    let pem = if rest.len() <= PEM_BEGIN.len() {
        PEM_BEGIN.starts_with(rest)
    } else {
        rest.starts_with(PEM_BEGIN) && rest.len() < PEM_LINE_MAX
    };
    if pem {
        return true;
    }
    if !left_boundary(left) {
        return false;
    }
    RULES.iter().any(|rule| {
        rule.prefixes.iter().any(|prefix| {
            let prefix = prefix.as_bytes();
            if rest.len() <= prefix.len() {
                prefix.starts_with(rest)
            } else {
                rest.starts_with(prefix) && rest[prefix.len()..].iter().all(|&b| rule.body.has(b))
            }
        })
    })
}

/// The length of the longest token any rule matches at `data[i..]`, with its rule name.
/// `left` is the input before `i` (its last [`LEFT_MAX`] bytes are enough); the end of
/// `data` is the end of the text.
pub(crate) fn token_at(data: &[u8], i: usize, left: &[u8]) -> Option<(usize, &'static str)> {
    if !left_boundary(left) {
        return None;
    }
    let rest = &data[i..];
    let mut best: Option<(usize, &'static str)> = None;
    for rule in RULES {
        for prefix in rule.prefixes {
            let prefix = prefix.as_bytes();
            if !rest.starts_with(prefix) {
                continue;
            }
            let body = &rest[prefix.len()..];
            let run = body
                .iter()
                .take(rule.max + 1)
                .take_while(|&&b| rule.body.has(b))
                .count();
            if run < rule.min || (rule.min == rule.max && run > rule.max) {
                continue;
            }
            let len = prefix.len() + run.min(rule.max);
            if best.is_none_or(|(n, _)| len > n) {
                best = Some((len, rule.name));
            }
        }
    }
    best
}

/// The length of a PEM private-key header or footer at `data[i..]`, given its opening
/// (`PEM_BEGIN` or `PEM_END`).
fn pem_line(data: &[u8], i: usize, open: &[u8]) -> Option<usize> {
    let rest = &data[i..];
    if !rest.starts_with(open) {
        return None;
    }
    let after = &rest[open.len()..];
    for label in 0..=PEM_LABEL_MAX.min(after.len()) {
        if label > 0 {
            let b = after[label - 1];
            if !(b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ') {
                return None;
            }
        }
        for tail in PEM_TAILS {
            if after[label..].starts_with(tail) {
                return Some(open.len() + label + tail.len());
            }
        }
    }
    None
}

/// The length of a PEM private-key header at `data[i..]`.
pub(crate) fn pem_header_at(data: &[u8], i: usize) -> Option<usize> {
    pem_line(data, i, PEM_BEGIN)
}

/// The length of a PEM private-key footer at `data[i..]`.
pub(crate) fn pem_footer_at(data: &[u8], i: usize) -> Option<usize> {
    pem_line(data, i, PEM_END)
}

/// Every rule name, the PEM rule's included, each once.
pub(crate) fn names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = RULES.iter().map(|r| r.name).collect();
    names.push(PEM_RULE);
    names.sort_unstable();
    names.dedup();
    names
}
