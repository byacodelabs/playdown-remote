//! Secret redaction for text that leaves this machine (Telegram snippets).
//!
//! Pattern based and hand written: the `regex` crate is not a dependency and
//! this binary stays small. It catches the common shapes (provider key
//! prefixes, `Bearer` headers, `name=value` assignments, passwords inside
//! URLs, PEM private keys). It does NOT promise to catch every secret.
//!
//! Prefixed tokens keep their first 4 characters (`ghp_****`) so you can tell
//! what was there. Values with no known prefix (passwords, bearer values) are
//! replaced by `****` alone: their first characters are real secret.
//!
//! Redacting twice changes nothing: every pass skips values that already
//! contain `****`.

const MASK: &str = "****";
const KEY_REMOVED: &str = "[private key removed]";

/// Redact a block of text, line by line. Keeps the line structure.
pub fn redact(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut in_key = false;
    for line in text.split('\n') {
        let is_begin = line.contains("-----BEGIN") && line.contains("PRIVATE KEY");
        let is_end = line.contains("-----END") && line.contains("PRIVATE KEY");
        if in_key {
            // Everything up to and including the END line is key material.
            if is_end {
                in_key = false;
            }
            continue;
        }
        if is_begin {
            out.push(KEY_REMOVED.to_string());
            in_key = !is_end;
            continue;
        }
        if is_end {
            // The BEGIN line scrolled off the screen: only the tail is left.
            out.push(KEY_REMOVED.to_string());
            continue;
        }
        out.push(redact_line(line));
    }
    out.join("\n")
}

fn redact_line(line: &str) -> String {
    let s = redact_url_passwords(line);
    let s = redact_tokens(&s);
    let s = redact_bearer(&s);
    redact_assignments(&s)
}

// ---- helpers ---------------------------------------------------------------

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
fn alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}
fn alnum_us(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
fn alnum_dash(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}
fn b64url(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}
fn upper_digit(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit()
}

fn run_len(b: &[u8], from: usize, ok: impl Fn(u8) -> bool) -> usize {
    b[from..].iter().take_while(|&&c| ok(c)).count()
}

/// Already a placeholder or an earlier redaction: leave it alone.
fn is_placeholder(v: &str) -> bool {
    v.contains(MASK) || v.starts_with('*') || v.starts_with('<') || v.starts_with('$') || v.starts_with('{')
}

// ---- prefixed tokens -------------------------------------------------------

struct Rule {
    prefixes: &'static [&'static str],
    /// Characters needed after the prefix.
    min: usize,
    /// The run must be exactly `min` long and not continue into a word.
    exact: bool,
    set: fn(u8) -> bool,
}

const RULES: &[Rule] = &[
    // Anthropic and OpenAI (sk-ant-..., sk-proj-...).
    Rule { prefixes: &["sk-"], min: 20, exact: false, set: b64url },
    // GitHub.
    Rule { prefixes: &["ghp_", "gho_", "ghu_", "ghs_", "ghr_"], min: 20, exact: false, set: alnum },
    Rule { prefixes: &["github_pat_"], min: 20, exact: false, set: alnum_us },
    // GitLab.
    Rule { prefixes: &["glpat-"], min: 20, exact: false, set: b64url },
    // Slack.
    Rule { prefixes: &["xoxb-", "xoxp-", "xoxa-", "xoxr-", "xoxs-"], min: 10, exact: false, set: alnum_dash },
    // AWS access key id: 4 + 16.
    Rule { prefixes: &["AKIA", "ASIA"], min: 16, exact: true, set: upper_digit },
    // Google API key: 4 + 35.
    Rule { prefixes: &["AIza"], min: 35, exact: true, set: b64url },
    // Hugging Face and npm.
    Rule { prefixes: &["hf_"], min: 30, exact: false, set: alnum },
    Rule { prefixes: &["npm_"], min: 36, exact: true, set: alnum },
];

fn token_at(b: &[u8], i: usize) -> Option<usize> {
    for rule in RULES {
        for p in rule.prefixes {
            if !b[i..].starts_with(p.as_bytes()) {
                continue;
            }
            let from = i + p.len();
            let run = run_len(b, from, rule.set);
            let ok = if rule.exact {
                run == rule.min && !b.get(from + run).is_some_and(|&c| is_word(c))
            } else {
                run >= rule.min
            };
            if ok {
                return Some(from + run);
            }
        }
    }
    sendgrid_at(b, i)
        .or_else(|| jwt_at(b, i))
        .or_else(|| telegram_bot_token_at(b, i))
}

/// `SG.` + 20+ chars + `.` + 20+ chars.
fn sendgrid_at(b: &[u8], i: usize) -> Option<usize> {
    if !b[i..].starts_with(b"SG.") {
        return None;
    }
    let a = i + 3;
    let n1 = run_len(b, a, b64url);
    if n1 < 20 || b.get(a + n1) != Some(&b'.') {
        return None;
    }
    let c = a + n1 + 1;
    let n2 = run_len(b, c, b64url);
    (n2 >= 20).then_some(c + n2)
}

/// Three base64url parts, the first two starting with `eyJ` (a JSON object).
fn jwt_at(b: &[u8], i: usize) -> Option<usize> {
    if !b[i..].starts_with(b"eyJ") {
        return None;
    }
    let n1 = run_len(b, i, b64url);
    if n1 < 10 || b.get(i + n1) != Some(&b'.') {
        return None;
    }
    let p2 = i + n1 + 1;
    if !b[p2..].starts_with(b"eyJ") {
        return None;
    }
    let n2 = run_len(b, p2, b64url);
    if n2 < 10 || b.get(p2 + n2) != Some(&b'.') {
        return None;
    }
    let p3 = p2 + n2 + 1;
    let n3 = run_len(b, p3, b64url);
    (n3 >= 10).then_some(p3 + n3)
}

/// Telegram bot token: 8-10 digits, `:`, 35 base64url chars.
fn telegram_bot_token_at(b: &[u8], i: usize) -> Option<usize> {
    let d = run_len(b, i, |c| c.is_ascii_digit());
    if !(8..=10).contains(&d) || b.get(i + d) != Some(&b':') {
        return None;
    }
    let a = i + d + 1;
    let n = run_len(b, a, b64url);
    (n >= 35).then_some(a + n)
}

fn redact_tokens(line: &str) -> String {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        // Match only at a word start, and only on an ASCII byte so every
        // slice below lands on a char boundary.
        if b[i].is_ascii() && (i == 0 || !is_word(b[i - 1])) {
            if let Some(end) = token_at(b, i) {
                out.push_str(&line[copied..i]);
                out.push_str(&line[i..i + 4]);
                out.push_str(MASK);
                copied = end;
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&line[copied..]);
    out
}

// ---- Authorization headers -------------------------------------------------

fn b64token(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-')
}

/// Plain words are not secrets ("Basic infrastructure..."): a real token has
/// a digit or mixed case.
fn looks_secret(v: &str) -> bool {
    v.bytes().any(|c| c.is_ascii_digit())
        || (v.bytes().any(|c| c.is_ascii_uppercase()) && v.bytes().any(|c| c.is_ascii_lowercase()))
}

fn redact_bearer(line: &str) -> String {
    let b = line.as_bytes();
    let lower = line.to_ascii_lowercase(); // same byte offsets as `line`
    let lb = lower.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        let hit = [b"bearer ".as_slice(), b"basic ".as_slice()]
            .into_iter()
            .find(|p| lb[i..].starts_with(p));
        if let Some(p) = hit {
            if i == 0 || !is_word(b[i - 1]) {
                let from = i + p.len();
                let n = run_len(b, from, b64token);
                let v = &line[from..from + n];
                if n >= 16 && !is_placeholder(v) && looks_secret(v) {
                    out.push_str(&line[copied..from]);
                    out.push_str(MASK);
                    copied = from + n;
                    i = from + n;
                    continue;
                }
            }
        }
        i += 1;
    }
    out.push_str(&line[copied..]);
    out
}

// ---- name=value assignments ------------------------------------------------

const KEYWORDS: &[&str] = &["api_key", "apikey", "api-key", "secret", "token", "password", "passwd"];

/// Version numbers, counts, ports: not secrets even under a "token" name.
fn is_numeric(v: &str) -> bool {
    v.bytes().all(|c| c.is_ascii_digit() || matches!(c, b',' | b'.' | b'_'))
}

fn redact_assignments(line: &str) -> String {
    let b = line.as_bytes();
    let lower = line.to_ascii_lowercase();
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    let mut pos = 0;
    while pos < b.len() {
        // The next keyword at or after `pos`.
        let Some((at, len)) = KEYWORDS
            .iter()
            .filter_map(|k| lower[pos..].find(k).map(|p| (pos + p, k.len())))
            .min_by_key(|&(p, _)| p)
        else {
            break;
        };
        // The rest of the name (ANTHROPIC_API_KEY, secret_access_key, ...).
        let mut j = at + len;
        j += run_len(b, j, b64url);
        // `"name": "value"` and `name = value`.
        while j < b.len() && matches!(b[j], b'"' | b'\'') {
            j += 1;
        }
        while j < b.len() && matches!(b[j], b' ' | b'\t') {
            j += 1;
        }
        if j >= b.len() || !matches!(b[j], b'=' | b':') {
            pos = at + len;
            continue;
        }
        j += 1;
        while j < b.len() && matches!(b[j], b' ' | b'\t') {
            j += 1;
        }
        if j < b.len() && matches!(b[j], b'"' | b'\'') {
            j += 1;
        }
        let end = j + b[j..]
            .iter()
            .take_while(|&&c| !matches!(c, b' ' | b'\t' | b'"' | b'\''))
            .count();
        let v = &line[j..end];
        if v.len() >= 8 && !is_placeholder(v) && !is_numeric(v) {
            out.push_str(&line[copied..j]);
            out.push_str(MASK);
            copied = end;
        }
        pos = end.max(at + len);
    }
    out.push_str(&line[copied..]);
    out
}

// ---- passwords in URLs -----------------------------------------------------

/// `scheme://user:pass@host`: replace `pass` only.
fn redact_url_passwords(line: &str) -> String {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    let mut search = 0;
    while let Some(rel) = line[search..].find("://") {
        let idx = search + rel;
        let start = idx + 3;
        search = start;
        // A scheme must come right before the "://".
        if idx == 0 || !b[idx - 1].is_ascii_alphanumeric() {
            continue;
        }
        let seg_end = start
            + b[start..]
                .iter()
                .take_while(|&&c| !matches!(c, b'/' | b'?' | b'#' | b' ' | b'\t' | b'"' | b'\'' | b'<' | b'>'))
                .count();
        let seg = &line[start..seg_end];
        // A password may hold an unescaped '@'; a host never does.
        let Some(at) = seg.rfind('@') else { continue };
        let Some(colon) = seg[..at].find(':') else { continue };
        let pass = &seg[colon + 1..at];
        if pass.is_empty() || is_placeholder(pass) {
            continue;
        }
        let p0 = start + colon + 1;
        out.push_str(&line[copied..p0]);
        out.push_str(MASK);
        copied = p0 + pass.len();
        search = seg_end;
    }
    out.push_str(&line[copied..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fake secrets are assembled at runtime so no full token literal sits in
    // the source (secret scanners would flag it). Bodies are obvious filler.
    fn t(prefix: &str, body: &str) -> String {
        format!("{prefix}{body}")
    }
    const FILL: &str = "0123456789abcdefghij0123456789";

    #[test]
    fn anthropic_and_openai_keys() {
        let k = t("sk-ant-api03-", FILL);
        assert_eq!(redact(&format!("key {k} end")), "key sk-a**** end");
        let k = t("sk-proj-", FILL);
        assert_eq!(redact(&k), "sk-p****");
    }

    #[test]
    fn github_gitlab_slack() {
        for p in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"] {
            assert_eq!(redact(&t(p, FILL)), format!("{p}****"));
        }
        assert_eq!(redact(&t("github_pat_", FILL)), "gith****");
        assert_eq!(redact(&t("glpat-", FILL)), "glpa****");
        assert_eq!(redact(&t("xoxb-", "0123456789-abcdef")), "xoxb****");
    }

    #[test]
    fn aws_google_sendgrid_hf_npm() {
        assert_eq!(redact("AKIAIOSFODNN7EXAMPLE"), "AKIA****");
        assert_eq!(redact(&t("ASIA", "0123456789ABCDEF")), "ASIA****");
        assert_eq!(redact(&t("AIza", "0123456789abcdefghij0123456789abcde")), "AIza****");
        let sg = format!("SG.{}.{}", "abcdefghij0123456789", "ABCDEFGHIJ0123456789");
        assert_eq!(redact(&sg), "SG.a****");
        assert_eq!(redact(&t("hf_", FILL)), "hf_0****");
        assert_eq!(redact(&t("npm_", "0123456789abcdefghij0123456789abcdef")), "npm_****");
    }

    #[test]
    fn telegram_bot_token_and_jwt() {
        let tg = format!("{}:{}", "123456789", "abcdefghij0123456789ABCDEFGHIJ01234");
        assert_eq!(redact(&format!("bot {tg}")), "bot 1234****");
        let jwt = format!("{}.{}.{}", "eyJhbGciOiJIUzI1NiJ9", "eyJzdWIiOiIxMjM0NTY3ODkwIn0", "abcdefghij0123456789");
        assert_eq!(redact(&jwt), "eyJh****");
    }

    #[test]
    fn bearer_and_basic_headers() {
        let v = "abcdef0123456789ABCDEF";
        assert_eq!(redact(&format!("Authorization: Bearer {v}")), "Authorization: Bearer ****");
        assert_eq!(redact(&format!("authorization: basic {v}")), "authorization: basic ****");
        // Plain prose is left alone.
        assert_eq!(redact("Basic internationalization support"), "Basic internationalization support");
        assert_eq!(redact("Bearer short"), "Bearer short");
    }

    #[test]
    fn assignments() {
        assert_eq!(redact("API_KEY=abcdef123456"), "API_KEY=****");
        assert_eq!(redact("ANTHROPIC_API_KEY=whatever-value-here"), "ANTHROPIC_API_KEY=****");
        assert_eq!(redact("password: hunter2hunter2"), "password: ****");
        assert_eq!(redact(r#"{"token": "abcdef123456"}"#), r#"{"token": "****"}"#);
        assert_eq!(redact("DB_PASSWD = 'correcthorse99'"), "DB_PASSWD = '****'");
        assert_eq!(redact("client_secret=abc"), "client_secret=abc"); // too short
    }

    #[test]
    fn connection_string_password_only() {
        assert_eq!(
            redact("postgres://app:s3cretpass@db.internal:5432/app"),
            "postgres://app:****@db.internal:5432/app"
        );
        assert_eq!(redact("redis://:pw0rd1234@host:6379"), "redis://:****@host:6379");
        // No credentials, or a placeholder.
        assert_eq!(redact("https://example.com/path"), "https://example.com/path");
        assert_eq!(redact("mongodb://user:${DB_PASS}@host"), "mongodb://user:${DB_PASS}@host");
        assert_eq!(redact("ssh://git@github.com/x/y"), "ssh://git@github.com/x/y");
    }

    #[test]
    fn private_key_block() {
        let text = "before\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXk\nAAAA\n-----END OPENSSH PRIVATE KEY-----\nafter";
        assert_eq!(redact(text), "before\n[private key removed]\nafter");
        // BEGIN scrolled off: only the END line is visible.
        assert_eq!(redact("AAAA\n-----END RSA PRIVATE KEY-----\nnext"), "AAAA\n[private key removed]\nnext");
        // Unterminated block: the rest is dropped.
        assert_eq!(redact("-----BEGIN PRIVATE KEY-----\nMIIE\nmore"), "[private key removed]");
    }

    #[test]
    fn leaves_ordinary_text_alone() {
        for s in [
            "just some output",
            "commit 4b825dc642cb6eb9a060e54bf8d69288fbee4904",
            "id 123e4567-e89b-12d3-a456-426614174000",
            "/Users/me/.config/skills/SKILL.md",
            "password: ********",
            "password: <your-password>",
            "token=${TOKEN_FROM_ENV}",
            "api_key=$API_KEY",
            "tokens: 12,345",
            "max_tokens=100000000",
            "https://github.com/z-alamsyah/playdown",
            "ask-for-help sk-short",
            "task-list ghp_tooshort",
        ] {
            assert_eq!(redact(s), s, "changed: {s}");
        }
    }

    #[test]
    fn token_inside_a_word_is_not_matched() {
        // `sk-` mid-word ("disk-...") must not look like a key.
        let s = format!("disk-{FILL}");
        assert_eq!(redact(&s), s);
    }

    #[test]
    fn is_idempotent() {
        let k = t("ghp_", FILL);
        let text = format!("export GITHUB_TOKEN={k}\nBearer abcdef0123456789ABCDEF\npostgres://a:secretpw99@h/db");
        let once = redact(&text);
        assert_eq!(redact(&once), once);
        assert!(!once.contains(&k));
    }

    #[test]
    fn keeps_non_ascii_text_intact() {
        // Box drawing and emoji around a secret: slicing must stay on char
        // boundaries.
        let k = t("ghp_", FILL);
        assert_eq!(redact(&format!("│ ✻ {k} │")), "│ ✻ ghp_**** │");
    }
}
