//! Server mode: container output made safe to show and to keep: no terminal codes, no secrets.

/// GitHub's own token prefixes.
const PREFIXES: [&str; 6] = ["ghp_", "gho_", "ghs_", "ghu_", "ghr_", "github_pat_"];
/// Options whose next word is a secret.
const OPTIONS: [&str; 3] = ["--token", "--pat", "--jitconfig"];
/// Variables whose value is a secret, as `NAME=value` or `NAME: value`.
const VARIABLES: [&str; 7] = ["RUNNER_TOKEN", "ACCESS_TOKEN", "GH_TOKEN", "GITHUB_TOKEN", "TUNNEL_TOKEN", "CLOUDFLARE_API_TOKEN", "CF_API_TOKEN"];
/// The length of a runner registration/removal token: capital letters and digits.
const REGISTRATION_LEN: usize = 29;
const MASK: &str = "***";

/// `text` without terminal codes and secrets. `known` are values that must not appear at all.
pub fn clean(text: &str, known: &[String]) -> String {
    let mut text = strip_codes(text);
    for k in known.iter().filter(|k| k.len() >= 8) {
        text = text.replace(k.as_str(), MASK);
    }
    text.lines().map(redact_line).collect::<Vec<_>>().join("\n")
}

/// Removes escape sequences and control characters; a lone carriage return becomes a new line.
fn strip_codes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\u{1b}' => match it.next() {
                Some('[') => while it.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                Some(']') => {
                    // a title or link: ends with BEL or ESC \ ; never runs past the line
                    while let Some(&c) = it.peek() {
                        if c == '\n' {
                            break;
                        }
                        it.next();
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            it.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' if it.peek() != Some(&'\n') => out.push('\n'),
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// The length of the leading part of `s` made of characters `ok` accepts.
fn run_len(s: &str, ok: impl Fn(char) -> bool) -> usize {
    s.find(|c| !ok(c)).unwrap_or(s.len())
}

fn redact_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut prev = ' ';
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        // (what stays readable, what is hidden)
        let hit = option_value(rest).or_else(|| github_token(rest, prev)).or_else(|| registration_token(rest, prev)).or_else(|| json_token(rest, prev));
        if let Some((keep, secret)) = hit {
            out.push_str(&rest[..keep]);
            out.push_str(MASK);
            rest = &rest[keep + secret..];
            prev = '*';
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
            prev = c;
        }
    }
    out
}

/// `--token X`, `--token=X`, `RUNNER_TOKEN=X`, `"RUNNER_TOKEN": "X"`.
fn option_value(s: &str) -> Option<(usize, usize)> {
    let starts = |k: &&&str| s.get(..k.len()).is_some_and(|h| h.eq_ignore_ascii_case(k));
    let sep_after = |k: &str| run_len(&s[k.len()..], |c| c.is_whitespace() || "=:'\",".contains(c));
    let (key, sep) = if let Some(k) = OPTIONS.iter().find(starts) {
        (k.len(), sep_after(k))
    } else {
        let k = VARIABLES.iter().find(starts)?;
        let sep = sep_after(k);
        if !s[k.len()..][..sep].contains(['=', ':']) {
            return None;
        }
        (k.len(), sep)
    };
    let value = run_len(&s[key + sep..], |c| !c.is_whitespace() && !"'\"".contains(c));
    (sep > 0 && value > 0).then_some((key + sep, value))
}

fn github_token(s: &str, prev: char) -> Option<(usize, usize)> {
    let p = PREFIXES.iter().find(|p| s.starts_with(**p))?;
    let n = run_len(&s[p.len()..], |c| c.is_ascii_alphanumeric() || "_-.".contains(c));
    // inside a word ("highs_low") only when it is as long as a token
    (n > 0 && (!prev.is_alphanumeric() || n >= 20)).then_some((0, p.len() + n))
}

fn registration_token(s: &str, prev: char) -> Option<(usize, usize)> {
    if prev.is_ascii_alphanumeric() || prev == '_' {
        return None;
    }
    let n = run_len(s, |c| c.is_ascii_alphanumeric() || c == '_');
    let w = &s[..n];
    let shape = w.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && w.contains(|c: char| c.is_ascii_digit())
        && w.contains(|c: char| c.is_ascii_uppercase());
    (n == REGISTRATION_LEN && shape).then_some((0, n))
}

/// The token of a tunnel, Cloudflare's certificate, a JWT: base64 of something that begins with `{"`.
fn json_token(s: &str, prev: char) -> Option<(usize, usize)> {
    if prev.is_ascii_alphanumeric() || !s.starts_with("eyJ") {
        return None;
    }
    let n = run_len(s, |c| c.is_ascii_alphanumeric() || "_-.+/=".contains(c));
    (n >= 40).then_some((0, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REG: &str = "AABF3JGZDX3P5PMEXLND6TS6FCWO6";

    #[test]
    fn hides_secrets() {
        let c = |s: &str| clean(s, &[]);
        assert_eq!(c("config.sh --url https://github.com/o/r --token abc123 --name x"), "config.sh --url https://github.com/o/r --token *** --name x");
        assert_eq!(c("--token=abc --TOKEN 'abc' --pat x"), "--token=*** --TOKEN '***' --pat ***");
        assert_eq!(c("+ RUNNER_TOKEN=abc ./run.sh"), "+ RUNNER_TOKEN=*** ./run.sh");
        assert_eq!(c(r#"{"RUNNER_TOKEN": "abc", "x": 1}"#), r#"{"RUNNER_TOKEN": "***", "x": 1}"#);
        for p in PREFIXES {
            assert_eq!(c(&format!("a {p}Abc123_x b")), "a *** b");
        }
        assert_eq!(c("https://x-access-token:ghs_12_eyJh.eyJp-x@github.com/o/r"), "https://x-access-token:***@github.com/o/r");
        assert_eq!(c(r"line\nghp_abcdefghij0123456789xyz"), r"line\n***");
        assert_eq!(c(&format!("got {REG}, ok")), "got ***, ok");
        // a colour in between does not help
        assert_eq!(c("\u{1b}[32mghp_abc\u{1b}[0m done"), "*** done");
        assert_eq!(c("--token \u{1b}[1mabc\u{1b}[0m"), "--token ***");
        assert_eq!(clean("x my-secret-value y\nabc", &["my-secret-value".into(), "abc".into()]), "x *** y\nabc");
        assert_eq!(c(&format!("token eyJ{}== x eyJabc", "aB3_".repeat(15))), "token *** x eyJabc");
        assert_eq!(c("CLOUDFLARE_API_TOKEN=abc"), "CLOUDFLARE_API_TOKEN=***");
        // twice is the same as once
        let once = c(&format!("--token abc RUNNER_TOKEN=q ghp_abc {REG}"));
        assert_eq!(c(&once), once);
    }

    #[test]
    fn leaves_normal_text_alone() {
        for s in [
            "2026-12-29T10:00:00.123456789Z √ Connected to GitHub",
            "RUNNER_TOKEN is not set, use --token-file x or --token",
            "highs_low ghp_ 0123456789abcdef0123456789abc ABCDEFGHIJKLMNOPQRSTUVWXYZABC",
            "Läuft … 日本語",
        ] {
            assert_eq!(clean(s, &[]), s);
        }
        assert_eq!(clean("a\r\nb\u{1b}]0;title\u{7}c\r10%\r20%\u{8}", &[]), "a\nbc\n10%\n20%");
        assert_eq!(clean("cut \u{1b}", &[]), "cut ");
        assert_eq!(clean("cut \u{1b}[3", &[]), "cut ");
    }
}
