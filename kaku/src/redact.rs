//! Hides secrets in text that leaves this Mac: the `kaku doctor` bundle, and
//! the terminal text the Cmd+L chat sends to a model.

use regex::{Captures, Regex};
use std::sync::LazyLock;

// The name may be a Lua `["NAME"]` index or a JSON key, whose quotes are
// backslash-escaped when a log line embeds the JSON.
const ASSIGN: &str = r#"\\?["']?\s*\]?\s*[:=]\s*"#;
const SECRET_NAME: &str = r"(?:(?i:(?:(?:api|access|private)[_-]?key|token|secret|password|passwd|passphrase)[A-Za-z0-9_]*)|[A-Z0-9]_KEY)";
static SECRET_GROUP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"{SECRET_NAME}{ASSIGN}[\[{{]")).unwrap());
// A value that starts as an expression is hidden to the end of the line, since
// a literal can follow anywhere in it.
static SECRET_ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    let value = r#"(?:(\\")(?:[^"\\\n]|\\[^"\n])+(?:\\")?|(")(?:[^"\\\n]|\\.)+"?(?:\s*\.\..*)?|(')(?:[^'\\\n]|\\.)+'?(?:\s*\.\..*)?|\[\[(?s:.*?)\]\]|\{[^}\n]*\}?|["'][ \t]*["']?[ \t]*\.\..*|\(.*|[A-Za-z_][^\n'"(]*['"(].*|[^'"\s,}]+)"#;
    Regex::new(&format!("({SECRET_NAME}{ASSIGN}){value}")).unwrap()
});
// A lower-case `*_key` is often an ordinary setting, so only a long quoted
// value without spaces counts.
static LONG_KEY_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"([A-Za-z0-9][_-]key{ASSIGN})(?:(\\?["'])[^"'\s\\]{{16,}}|[A-Za-z0-9+/=_-]{{20,}})"#
    ))
    .unwrap()
});
static AUTHORIZATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"((?i:authorization){ASSIGN})(?:(\\?["'](?:[A-Za-z]+\s+)?)[^"'\\\n]+|((?:[A-Za-z]+[ \t]+)?)[^"'\\\s].*)"#
    ))
    .unwrap()
});
static URL_USERINFO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\b([A-Za-z][A-Za-z0-9+.-]*://)[^/?#\s'"]+@"#).unwrap());
static TOKEN_LITERAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:sk-[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[abprs]-[A-Za-z0-9-]{10,}|AKIA[A-Z0-9]{16})|(?i:bearer\s+)[A-Za-z0-9._-]{16,}")
        .unwrap()
});

/// Hide every value assigned to a secret name, authorization headers, URL
/// credentials and known token shapes. For config files and logs, where hiding
/// too much costs nothing.
pub(crate) fn redact_secrets(text: &str) -> String {
    redact(text, |_, _| false, |_| false)
}

/// `redact_secrets` for what a terminal shows. Source code and compiler errors
/// that only name a token stay readable, and passwords typed as command
/// arguments are hidden too, as `kaku_redact_secrets` in `kaku.lua` does for
/// automatic fixes.
pub fn redact_terminal_text(text: &str) -> String {
    let mut out = PRIVATE_KEY.replace_all(text, HIDDEN).into_owned();
    out = SECRET_HEADER
        .replace_all(&out, |caps: &Captures| {
            let (head, quote) = match (caps.get(1), caps.get(2)) {
                (Some(head), _) => (head.as_str(), '"'),
                (_, Some(head)) => (head.as_str(), '\''),
                _ => return caps[0].to_string(),
            };
            format!("{head}{HIDDEN}{quote}")
        })
        .into_owned();
    out = CURL_USER
        .replace_all(&out, format!("${{1}}${{2}}${{3}}{HIDDEN}"))
        .into_owned();
    out = COMMAND_ARGUMENT
        .replace_all(&out, |caps: &Captures| {
            let value = &caps[2];
            if PORT_MAPPING.is_match(value) {
                return caps[0].to_string();
            }
            let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''));
            let quote = quote.map(String::from).unwrap_or_default();
            format!("{}{quote}{HIDDEN}{quote}", &caps[1])
        })
        .into_owned();
    redact(&out, names_a_secret_without_showing_it, |user| {
        !user.contains(':') && user.len() < 20
    })
}

const HIDDEN: &str = "<redacted>";
static PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"-----BEGIN [A-Z ]*PRIVATE KEY-----(?s:.*?)(?:-----END [A-Z ]*PRIVATE KEY-----|\z)")
        .unwrap()
});
// curl -H "X-Api-Key: value"
static SECRET_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    let head = r"\s(?:-[A-Za-z]*H|--header)[ =]*";
    let name = r"[\w-]*(?i:key|token|secret|password|cookie)[\w-]*:\s*";
    Regex::new(&format!(
        r#"({head}"{name})[^"\n]+"|({head}'{name})[^'\n]+'"#
    ))
    .unwrap()
});
// curl -u user:password
static CURL_USER: LazyLock<Regex> = LazyLock::new(|| {
    let head = r"\bcurl\s(?:[^\n]*?\s)?(?:-[A-Za-z]*u[ \t]*|--[A-Za-z-]*user[ =]+)";
    Regex::new(&format!(
        r#"({head}"[^":\n]*:)[^"\n]+|({head}'[^':\n]*:)[^'\n]+|({head}[^\s"':]*:)[^\s"']+"#
    ))
    .unwrap()
});
// `--token value`, and the tools whose short flag takes the password.
static COMMAND_ARGUMENT: LazyLock<Regex> = LazyLock::new(|| {
    let heads = [
        r"\s-[\w-]*(?i:token|secret|password|passwd|passphrase|api-?key|access-key|secret-key)[ \t]+",
        r"_(?:PASS|PWD)=",
        r"\b(?:mysql|mariadb)[\w-]*\s(?:[^\n|]*?\s)?-p",
        r"\bsshpass\s+-p[ \t]*",
        r"\bredis-cli\s(?:[^\n|]*?\s)?-a[ \t]*",
        r"\bdocker login\s(?:[^\n|]*?\s)?-p[ \t]*",
    ]
    .join("|");
    Regex::new(&format!(
        r#"({heads})("[^"\n]*"|'[^'\n]*'|[^\s"'<>|;&-][^\s"'|;&]*)"#
    ))
    .unwrap()
});
static PORT_MAPPING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+:\d+$").unwrap());
static CALL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^[&*]?(?:new |await )?[A-Za-z_][\w.:<>]*\([^'"]*$"#).unwrap());

/// Whether an assignment is code or prose about a secret, not the secret:
/// `token::Kind`, `token == other`, `let token = lexer.next();`, or a word
/// after a colon in the middle of a line.
fn names_a_secret_without_showing_it(before: &str, value: &str) -> bool {
    if value.starts_with([':', '=']) || CALL.is_match(value) {
        return true;
    }
    let line = before.rsplit('\n').next().unwrap_or(before);
    let Some(line) = line.strip_suffix(char::is_whitespace) else {
        return false;
    };
    let Some(name) = line.trim_end().strip_suffix(':') else {
        return false;
    };
    let starts_line = !name
        .trim_start_matches(|c: char| c.is_whitespace() || c == '-')
        .contains(char::is_whitespace);
    let words = value.trim_end_matches(['"', '\'', ',', ';', ')']);
    !starts_line
        && !name.to_ascii_lowercase().contains("pass")
        && words.chars().all(|c| c.is_ascii_alphabetic() || c == ' ')
}

/// `keeps_value` is given the text up to a value and the value; `keeps_user`
/// the part of a URL before its `@`.
fn redact(
    text: &str,
    keeps_value: impl Fn(&str, &str) -> bool,
    keeps_user: impl Fn(&str) -> bool,
) -> String {
    let mut out = redact_secret_groups(text);
    out = SECRET_ASSIGNMENT
        .replace_all(&out, |caps: &Captures| {
            let value = caps.get(0).unwrap().start() + caps[1].len();
            if keeps_value(&out[..value], &out[value..caps.get(0).unwrap().end()]) {
                return caps[0].to_string();
            }
            let quote = (2..=4)
                .find_map(|group| caps.get(group))
                .map_or("", |quote| quote.as_str());
            format!("{}{quote}{HIDDEN}{quote}", &caps[1])
        })
        .into_owned();
    out = LONG_KEY_VALUE
        .replace_all(&out, |caps: &Captures| {
            // A long bare word in one case without a digit is a setting's name.
            let quoted = caps.get(2).map(|quote| quote.as_str());
            let value = &caps[0][caps[1].len()..];
            let has = |kind: fn(&char) -> bool| value.chars().any(|c| kind(&c));
            let random = has(char::is_ascii_digit)
                || (has(char::is_ascii_uppercase) && has(char::is_ascii_lowercase));
            if quoted.is_none() && !random {
                return caps[0].to_string();
            }
            format!("{}{}{HIDDEN}", &caps[1], quoted.unwrap_or(""))
        })
        .into_owned();
    out = AUTHORIZATION
        .replace_all(&out, "${1}${2}${3}<redacted>")
        .into_owned();
    out = URL_USERINFO
        .replace_all(&out, |caps: &Captures| {
            let user = &caps[0][caps[1].len()..caps[0].len() - 1];
            if keeps_user(user) {
                return caps[0].to_string();
            }
            format!("{}{HIDDEN}@", &caps[1])
        })
        .into_owned();
    TOKEN_LITERAL.replace_all(&out, HIDDEN).into_owned()
}

/// Hide a table or list assigned to a secret name, up to its closing bracket
/// even when that is lines below. An unclosed one is hidden to the line's end.
fn redact_secret_groups(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = SECRET_GROUP.find_at(text, at) {
        let open = found.end() - 1;
        if text[open..].starts_with("[[") {
            out.push_str(&text[at..found.end() + 1]);
            at = found.end() + 1;
            continue;
        }
        let line_end = text[open..].find('\n').map_or(text.len(), |n| open + n);
        out.push_str(&text[at..open]);
        out.push_str("<redacted>");
        at = closing_bracket(&text[open..]).map_or(line_end, |len| open + len);
    }
    out.push_str(&text[at..]);
    out
}

/// Length of the bracketed group `text` starts with.
fn closing_bracket(text: &str) -> Option<usize> {
    const MAX_GROUP: usize = 64 * 1024;
    let mut depth = 0usize;
    let mut quote = None;
    let mut chars = text.char_indices();
    while let Some((at, c)) = chars.next() {
        if at > MAX_GROUP {
            return None;
        }
        match (quote, c) {
            (_, '\\') => {
                chars.next();
            }
            // Strings end with their line, so an apostrophe in a comment does not hide the rest.
            (Some(_), '\n') => quote = None,
            (Some(open), c) if c == open => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '{' | '[') => depth += 1,
            (None, '}' | ']') => {
                depth -= 1;
                if depth == 0 {
                    return Some(at + c.len_utf8());
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::redact_terminal_text;

    #[test]
    fn terminal_text_hides_secrets_in_output() {
        let out = redact_terminal_text(
            "OPENAI_API_KEY=sk-proj-abcdefghijklmnopqrstuvwx\n\
             GITHUB_TOKEN = ghp_abcdefghijklmnopqrstuvwxyz0123\n\
             DB_PASSWORD=\"hunter2 quoted-two\"\n\
             export STRIPE_KEY='rk_live_single'\n\
             aws_secret_access_key = wJalrXUtnFEMI/K7MDENG\n\
             {\"access_token\": \"json-value-123\"}\n\
             password: yaml-value\n\
             Temporary password: printed-1\n\
             Your password: correcthorse\n\
             Authorization: Bearer eyJhbGciOi.payload.sig\n\
             Authorization: Basic dXNlcjpwYXNz\n\
             connect postgres://admin:url-pass-789@db.local/app\n\
             aws AKIAABCDEFGHIJKLMNOP\n\
             -----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXk\n-----END OPENSSH PRIVATE KEY-----\n\
             done",
        );
        for leaked in [
            "sk-proj",
            "ghp_abc",
            "hunter2",
            "quoted-two",
            "rk_live",
            "wJalr",
            "json-value",
            "yaml-value",
            "printed-1",
            "correcthorse",
            "eyJhbGciOi",
            "dXNlcjpwYXNz",
            "url-pass",
            "AKIAABCD",
            "b3BlbnNz",
        ] {
            assert!(!out.contains(leaked), "{} in {}", leaked, out);
        }
        assert!(out.contains("OPENAI_API_KEY=<redacted>\n"));
        assert!(out.contains("@db.local/app\n"));
        assert!(out.ends_with("\ndone"));
    }

    /// The commands `fix_requests_hide_secrets_in_the_command` runs through
    /// the Lua rules for automatic fixes.
    #[test]
    fn terminal_text_hides_secrets_in_commands() {
        for command in [
            "gh api --token hunter2 user",
            "vault login -token \"hunter2\"",
            "deploy --password=hunter2 now",
            "deploy --api-key hunter2 --secret 'hunter2 two'",
            "API_KEY=hunter2 make",
            "DB_PASS=hunter2 make",
            "curl -H \"Authorization: Bearer hunter2\" https://x.io",
            "curl -H 'authorization: token hunter2' https://x.io",
            "curl -H 'Authorization: hunter2' https://x.io",
            "curl -sSH 'X-Api-Key: hunter2' https://x.io",
            "curl --header=\"PRIVATE-TOKEN: hunter2\" https://x.io",
            "curl -H 'Cookie: a=\"hunter2\"; b=hunter2' https://x.io",
            "curl -su user:hunter2 https://x.io",
            "curl --user \"user:hunter2 two\" https://x.io",
            "curl -d \"{\\\"password\\\":\\\"hunter2\\\"}\" https://x.io",
            "git clone https://user:hunter2@host/repo",
            "psql postgres://user:p@hunter2@host/db",
            "redis-cli -u redis://:hunter2@host:6379",
            "redis-cli -h host -a hunter2 ping",
            "mysql -phunter2 db",
            "mysqldump -u root -p'hunter2 two' db",
            "mariadb -uroot -p\"hunter2\" db",
            "sshpass -p hunter2 ssh host",
            "docker login -u me -p hunter2 ghcr.io",
        ] {
            let out = redact_terminal_text(&format!("$ {command}\nnext line"));
            assert!(!out.contains("hunter2"), "{}", out);
            assert!(!out.contains(" two"), "{}", out);
            assert!(out.ends_with("\nnext line"), "{}", out);
            let program = command.split([' ', '=']).next().unwrap();
            assert!(out.starts_with(&format!("$ {program}")), "{}", out);
        }
    }

    #[test]
    fn terminal_text_keeps_code_and_ordinary_output() {
        for kept in [
            "docker run --name mysql -p3306:3306 mysql",
            "docker run -u 1000:1000 -p 80:80 image",
            "docker login --password-stdin ghcr.io",
            "gh auth login --with-token < token.txt",
            "git clone git@github.com:tw93/Kaku.git",
            "git clone ssh://git@host:22/repo",
            "git commit -m \"token: fix lexer\"",
            "kubectl get secret my-secret -o yaml",
            "mysql -u root -p mydb",
            "sort --key 2 -t : file",
            "ssh -p 2222 git@host",
            "error: duplicate key: name",
            "12 |     let token = lexer.next();",
            "14 |     token: Token,",
            "use crate::token::Token;",
            "if token == other {",
            "note: primary_key = id",
            "error[E0308]: mismatched types",
        ] {
            assert_eq!(redact_terminal_text(kept), kept);
        }
    }
}
