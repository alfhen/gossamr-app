//! Best-effort removal of secrets from text an agent produced, before it is stored or shown.
//!
//! It catches the usual token shapes and `NAME=value` pairs with a secret-looking name. It cannot know a secret that
//! looks like ordinary text, so it limits damage rather than guaranteeing anything.

use std::ops::Range;

pub const MASK: &str = "[redacted]";
const SECRET_NAMES: [&str; 8] = ["secret", "token", "password", "passwd", "api_key", "api-key", "apikey", "private"];
const HEADERS: [&str; 4] = ["authorization:", "cookie:", "x-api-key:", "x-auth-token:"];

pub fn redact(text: &str) -> String {
    text.split_inclusive('\n').map(redact_line).collect()
}

/// `redact`, and the value of a spaced `name = value` too. For words a person or Pip wrote: in an agent's report
/// `let token = next()` is code, so `redact` leaves it.
pub fn redact_spaced(text: &str) -> String {
    let masked = text.split_inclusive('\n').map(|line| {
        let mut spans = Vec::new();
        for word in words(line) {
            let name = line[word.clone()].split('=').next().unwrap_or_default();
            let (after, spaced) = (&line[word.start + name.len()..], line[word.start + name.len()..].trim_start_matches([' ', '\t']));
            let Some(value) = spaced.strip_prefix('=').filter(|value| is_secret_name(name) && !value.starts_with('=')) else { continue };
            let from = word.start + name.len() + after.len() - value.trim_start_matches([' ', '\t']).len();
            match line[from..].starts_with(['"', '\'']) {
                true => quoted_value(line, from, &mut spans),
                false => spans.extend(words(&line[from..]).first().filter(|next| next.start == 0).map(|next| from..from + next.end)),
            }
        }
        apply(line, spans)
    });
    redact(&masked.collect::<String>())
}

fn redact_line(line: &str) -> String {
    let body = line.trim_end_matches(['\n', '\r']);
    let mut spans = Vec::new();
    header_spans(body, &mut spans);
    word_spans(body, &mut spans);
    let mut out = apply(body, spans);
    out.push_str(&line[body.len()..]);
    out
}

fn header_spans(body: &str, spans: &mut Vec<Range<usize>>) {
    let lower = body.to_ascii_lowercase();
    for header in HEADERS {
        if let Some(at) = lower.find(header) {
            let after = at + header.len();
            let start = after + (body[after..].len() - body[after..].trim_start().len());
            if start < body.len() {
                spans.push(start..body.len());
            }
        }
    }
}

fn is_delimiter(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '&' | '|')
}

fn words(s: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in s.char_indices() {
        match (is_delimiter(c), start) {
            (true, Some(st)) => {
                out.push(st..i);
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    if let Some(st) = start {
        out.push(st..s.len());
    }
    out
}

fn is_secret_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SECRET_NAMES.iter().any(|n| lower.contains(n))
}

/// Whether a JSON key names a secret: a secret-looking name, or a header that carries one (`Authorization`, `Cookie`).
/// The text rules see a header only with its colon, so a key holding the header's name alone needs this.
pub(super) fn is_secret_key(key: &str) -> bool {
    let header = key.trim().trim_end_matches(':');
    is_secret_name(key) || HEADERS.iter().map(|h| h.trim_end_matches(':')).chain(["set-cookie", "proxy-authorization"]).any(|h| h.eq_ignore_ascii_case(header))
}

fn word_spans(body: &str, spans: &mut Vec<Range<usize>>) {
    let words = words(body);
    for (i, word) in words.iter().enumerate() {
        let text = &body[word.clone()];
        if text.eq_ignore_ascii_case("bearer") {
            spans.extend(words.get(i + 1).cloned());
            continue;
        }
        if text.starts_with('-') && !text.contains('=') && is_secret_name(text.trim_start_matches('-')) {
            // `--token abc123`: the value is the next word, unless that is another flag.
            spans.extend(words.get(i + 1).filter(|next| !body[(*next).clone()].starts_with("--")).cloned());
            continue;
        }
        match text.split_once('=') {
            Some((name, value)) if is_secret_name(name) => {
                if value.is_empty() {
                    quoted_value(body, word.end, spans);
                } else {
                    spans.push(word.start + name.len() + 1..word.end);
                }
            }
            Some((name, value)) => known_shapes(value, word.start + name.len() + 1, spans),
            None => {
                known_shapes(text, word.start, spans);
                if is_jwt(text) {
                    spans.push(word.clone());
                }
            }
        }
    }
}

/// `NAME="two words"`: the quote is a delimiter, so the value is found here, up to the closing quote.
fn quoted_value(body: &str, after_equals: usize, spans: &mut Vec<Range<usize>>) {
    let Some(quote) = body[after_equals..].chars().next().filter(|c| matches!(c, '"' | '\'')) else { return };
    let from = after_equals + 1;
    let to = body[from..].find(quote).map_or(body.len(), |n| from + n);
    if to > from {
        spans.push(from..to);
    }
}

fn is_jwt(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    s.len() >= 20
        && parts.len() == 3
        && parts[0].starts_with("eyJ")
        && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'=')))
}

/// A prefix, then at least `min` characters from the allowed set, anywhere in the word (so `https://ghp_…@host` counts).
fn prefixed(word: &str, base: usize, prefix: &str, min: usize, allowed: fn(u8) -> bool, spans: &mut Vec<Range<usize>>) {
    let mut from = 0;
    while let Some(at) = word[from..].find(prefix) {
        let start = from + at;
        let run = word.as_bytes()[start + prefix.len()..].iter().take_while(|b| allowed(**b)).count();
        let end = start + prefix.len() + run;
        if run >= min {
            spans.push(base + start..base + end);
        }
        from = end.max(start + prefix.len());
    }
}

fn known_shapes(word: &str, base: usize, spans: &mut Vec<Range<usize>>) {
    let alnum = |b: u8| b.is_ascii_alphanumeric();
    prefixed(word, base, "sk-ant-", 20, |b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'), spans);
    for prefix in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"] {
        prefixed(word, base, prefix, 20, alnum, spans);
    }
    prefixed(word, base, "gsr_", 32, |b| b.is_ascii_hexdigit(), spans);
    prefixed(word, base, "github_pat_", 20, |b| b.is_ascii_alphanumeric() || b == b'_', spans);
    for prefix in ["AKIA", "ASIA"] {
        prefixed(word, base, prefix, 16, |b| b.is_ascii_uppercase() || b.is_ascii_digit(), spans);
    }
    for prefix in ["sk_live_", "sk_test_", "rk_live_", "rk_test_"] {
        prefixed(word, base, prefix, 16, alnum, spans);
    }
    prefixed(word, base, "glpat-", 20, |b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'), spans);
    prefixed(word, base, "npm_", 36, alnum, spans);
    prefixed(word, base, "AIza", 35, |b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'), spans);
    for kind in ["xoxb-", "xoxa-", "xoxp-", "xoxr-", "xoxs-"] {
        prefixed(word, base, kind, 10, |b| b.is_ascii_alphanumeric() || b == b'-', spans);
    }
}

fn apply(body: &str, mut spans: Vec<Range<usize>>) -> String {
    spans.sort_by_key(|s| s.start);
    let mut out = String::with_capacity(body.len());
    let mut at = 0;
    for span in spans {
        if span.end <= at {
            continue;
        }
        out.push_str(&body[at..span.start.max(at)]);
        out.push_str(MASK);
        at = span.end;
    }
    out.push_str(&body[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gone(input: &str, secret: &str) {
        let out = redact(input);
        assert!(!out.contains(secret), "{input:?} left {out:?}");
        assert!(out.contains(MASK), "{input:?} gave {out:?}");
    }

    #[test]
    fn github_tokens() {
        gone("pushed with ghp_abcdefghijklmnopqrstuvwxyz0123456789 today", "ghp_abcdefghijklmnopqrstuvwxyz0123456789");
        for prefix in ["gho_", "ghu_", "ghs_", "ghr_"] {
            gone(&format!("{prefix}ABCDEFGHIJKLMNOPQRSTUVWXYZ"), "ABCDEFGHIJ");
        }
        gone("github_pat_11ABCDEFG0123456789_abcdefghijklmnop", "11ABCDEFG");
        gone("git clone https://ghp_abcdefghijklmnopqrstuvwxyz0123456789@github.com/a/b", "abcdefghijklmnopqrstuvwxyz");
    }

    #[test]
    fn cloud_and_chat_tokens() {
        gone("key AKIAIOSFODNN7EXAMPLE found", "AKIAIOSFODNN7EXAMPLE");
        gone("ASIAIOSFODNN7EXAMPLE", "ASIAIOSFODNN7EXAMPLE");
        gone("slack xoxb-123456789012-abcdefghijkl", "123456789012");
        gone("xoxp-1234567890-abcdefghij", "1234567890");
    }

    #[test]
    fn stripe_gitlab_npm_and_google_keys() {
        gone("key sk_live_abcdefghijklmnop1234 here", "abcdefghijklmnop1234");
        gone("rk_test_abcdefghijklmnop1234", "abcdefghijklmnop1234");
        gone("glpat-abcdefghij0123456789_x", "abcdefghij0123456789");
        gone("npm_abcdefghijklmnopqrstuvwxyz0123456789", "abcdefghijklmnopqrstuvwxyz");
        gone("AIzaSyA-abcdefghijklmnopqrstuvwxyz01234", "abcdefghijklmnopqrstuvwxyz");
        for plain in ["npm_install runs", "sk_live alone", "pk_live_abcdefghijklmnop1234"] {
            assert_eq!(redact(plain), plain);
        }
    }

    #[test]
    fn bearer_values_and_jwt_shapes() {
        gone("curl -H 'Bearer abc123def456' x", "abc123def456");
        gone("bearer sk-live-9999", "sk-live-9999");
        gone("saw eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.c2lnbmF0dXJl in the log", "eyJhbGciOiJIUzI1NiJ9");
    }

    #[test]
    fn header_values_are_removed_to_the_end_of_the_line() {
        let out = redact("Authorization: Basic dXNlcjpwYXNz\nCookie: a=1; session=abc\nset-cookie: id=7\nHost: example.com\n");
        assert_eq!(out, "Authorization: [redacted]\nCookie: [redacted]\nset-cookie: [redacted]\nHost: example.com\n");
    }

    #[test]
    fn names_that_look_secret_lose_their_values() {
        assert_eq!(redact("export API_KEY=abc123"), "export API_KEY=[redacted]");
        assert_eq!(redact("DB_PASSWORD=hunter2 npm test"), "DB_PASSWORD=[redacted] npm test");
        assert_eq!(redact("--token=zzz9 run"), "--token=[redacted] run");
        assert_eq!(redact("GITHUB_TOKEN=\"two words\" next"), "GITHUB_TOKEN=\"[redacted]\" next");
        assert_eq!(redact("PRIVATE_KEY='k1' x"), "PRIVATE_KEY='[redacted]' x");
        assert_eq!(redact("curl 'https://x.test/a?id=1&access_token=s3cr3t&b=2'"), "curl 'https://x.test/a?id=1&access_token=[redacted]&b=2'");
        assert_eq!(redact("MY-API-KEY=k MYAPIKEY=k"), "MY-API-KEY=[redacted] MYAPIKEY=[redacted]");
        assert_eq!(redact("SECRET_SAUCE=ketchup"), "SECRET_SAUCE=[redacted]");
    }

    #[test]
    fn a_spaced_assignment_loses_its_value_in_words_a_person_or_pip_wrote() {
        assert_eq!(redact_spaced("Start a wave. client_secret = hunter2 now"), "Start a wave. client_secret = [redacted] now");
        assert_eq!(redact_spaced("token =abc and PASSWORD= x9\nAPI_KEY = \"two words\" ok"), "token =[redacted] and PASSWORD= [redacted]\nAPI_KEY = \"[redacted]\" ok");
        assert_eq!(redact_spaced("TOKEN=abc Bearer abc123def456"), "TOKEN=[redacted] Bearer [redacted]");
        for text in ["a = b", "if token == next", "the token budget", "token =", "h\u{e5}rd = \u{e9}"] {
            assert_eq!(redact_spaced(text), text);
        }
    }

    #[test]
    fn a_run_report_token_is_masked_wherever_it_appears() {
        let token = format!("gsr_{}", "0123456789abcdef".repeat(3));
        gone(&format!("claude: invalid config, Authorization: Bearer {token}"), &token[4..]);
        gone(&format!("--mcp-config {{\"headers\":{{\"Authorization\":\"Bearer {token}\"}}}}"), &token[4..]);
        gone(&format!("see {token}."), &token[4..]);
        assert_eq!(redact("gsr_ is a prefix and gsr_abc is short"), "gsr_ is a prefix and gsr_abc is short");
    }

    #[test]
    fn anthropic_keys() {
        gone("using sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-xyz now", "AbCdEfGhIjKlMnOp");
        gone("ANTHROPIC_API_KEY=sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz", "AbCdEfGh");
        assert_eq!(redact("the sk-ant- prefix and sk-ant-short"), "the sk-ant- prefix and sk-ant-short");
    }

    #[test]
    fn a_secret_flag_loses_the_value_that_follows_it() {
        assert_eq!(redact("curl --token abc123 https://x.test"), "curl --token [redacted] https://x.test");
        assert_eq!(redact("mysql --password hunter2 -u root"), "mysql --password [redacted] -u root");
        assert_eq!(redact("tool --api-key k1 --secret s2"), "tool --api-key [redacted] --secret [redacted]");
        assert_eq!(redact("tool --token --verbose"), "tool --token --verbose", "a flag after a flag is not its value");
        assert_eq!(redact("tool --token"), "tool --token");
        assert_eq!(redact("tool --token=zzz --other v"), "tool --token=[redacted] --other v");
    }

    #[test]
    fn ordinary_flag_values_are_left_alone() {
        for text in ["git log --max-count 5 --author me", "tool --name foo --output out.txt -v", "cargo test --package gossamr -- --nocapture", "the password policy and a token budget"] {
            assert_eq!(redact(text), text);
        }
    }

    #[test]
    fn more_secret_headers_are_removed_to_the_end_of_the_line() {
        assert_eq!(redact("X-Api-Key: abc123\nx-auth-token: t0k\nProxy-Authorization: Basic eA==\nAccept: */*"), "X-Api-Key: [redacted]\nx-auth-token: [redacted]\nProxy-Authorization: [redacted]\nAccept: */*");
    }

    #[test]
    fn a_known_shape_after_an_innocent_name_is_still_caught() {
        assert_eq!(redact("REMOTE=ghp_abcdefghijklmnopqrstuvwxyz0123"), "REMOTE=[redacted]");
    }

    #[test]
    fn ordinary_text_is_left_alone() {
        for text in [
            "Reading src/main.rs and running cargo test",
            "The token expired after 578k tokens; passwords are hashed.",
            "ghp_short and AKIAshort and xoxb-1 and eyJ.a.b",
            "FOO=bar BAZ=1 PATH=/usr/bin",
            "approve Bash: touch /work/example/scratch.txt",
            "a=b=c",
            "",
            "line one\nline two\r\nlast",
        ] {
            assert_eq!(redact(text), text);
        }
    }

    #[test]
    fn line_endings_and_other_lines_survive() {
        assert_eq!(redact("a\r\nTOKEN=x\r\nb\n"), "a\r\nTOKEN=[redacted]\r\nb\n");
    }

    #[test]
    fn non_ascii_text_does_not_panic_or_shift_spans() {
        assert_eq!(redact("h\u{e5}rd \u{1f512} TOKEN=ab\u{e9}c ok"), "h\u{e5}rd \u{1f512} TOKEN=[redacted] ok");
        assert_eq!(redact("\u{e6}\u{f8}\u{e5} Authorization: Bearer x\u{e9}"), "\u{e6}\u{f8}\u{e5} Authorization: [redacted]");
    }
}
