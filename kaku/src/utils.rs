use anyhow::Context;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Parses JSON or JSONC text.
///
/// This supports comments and trailing commas, then returns standard JSON data.
pub fn parse_json_or_jsonc(input: &str) -> serde_json::Result<serde_json::Value> {
    parse_jsonc_as(input)
}

fn parse_jsonc_as<T: serde::de::DeserializeOwned>(input: &str) -> serde_json::Result<T> {
    serde_json::from_str(input).or_else(|_| {
        let stripped = strip_jsonc_comments(input);
        let normalized = strip_jsonc_trailing_commas(&stripped);
        serde_json::from_str(&normalized)
    })
}

/// Pretty-prints `value` with object keys in the order `original` has them and
/// new keys last. `serde_json::Value` sorts keys, and its `preserve_order`
/// feature would change every crate in the workspace.
pub fn to_json_in_original_order(
    value: &serde_json::Value,
    original: &str,
) -> serde_json::Result<String> {
    let order: KeyOrder = parse_jsonc_as(original)?;
    serde_json::to_string_pretty(&Ordered {
        value,
        order: Some(&order),
    })
}

/// The key order of a JSON document, without its scalar values.
enum KeyOrder {
    Object(Vec<(String, KeyOrder)>),
    Array(Vec<KeyOrder>),
    Scalar,
}

impl<'de> serde::Deserialize<'de> for KeyOrder {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = KeyOrder;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_bool<E>(self, _: bool) -> Result<KeyOrder, E> {
                Ok(KeyOrder::Scalar)
            }
            fn visit_i64<E>(self, _: i64) -> Result<KeyOrder, E> {
                Ok(KeyOrder::Scalar)
            }
            fn visit_u64<E>(self, _: u64) -> Result<KeyOrder, E> {
                Ok(KeyOrder::Scalar)
            }
            fn visit_f64<E>(self, _: f64) -> Result<KeyOrder, E> {
                Ok(KeyOrder::Scalar)
            }
            fn visit_str<E>(self, _: &str) -> Result<KeyOrder, E> {
                Ok(KeyOrder::Scalar)
            }
            fn visit_unit<E>(self) -> Result<KeyOrder, E> {
                Ok(KeyOrder::Scalar)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<KeyOrder, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(KeyOrder::Array(items))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<KeyOrder, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(KeyOrder::Object(entries))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

struct Ordered<'a> {
    value: &'a serde_json::Value,
    order: Option<&'a KeyOrder>,
}

impl serde::Serialize for Ordered<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match (self.value, self.order) {
            (serde_json::Value::Object(object), Some(KeyOrder::Object(order))) => {
                let mut left: std::collections::BTreeMap<_, _> = object.iter().collect();
                let mut entries = Vec::with_capacity(object.len());
                // `remove` also skips the repeats of a duplicated key.
                for (key, order) in order {
                    if let Some(value) = left.remove(key) {
                        let order = Some(order);
                        entries.push((key, Ordered { value, order }));
                    }
                }
                entries.extend(
                    left.into_iter()
                        .map(|(key, value)| (key, Ordered { value, order: None })),
                );
                serializer.collect_map(entries)
            }
            (serde_json::Value::Array(items), Some(KeyOrder::Array(order))) => serializer
                .collect_seq(items.iter().enumerate().map(|(i, value)| Ordered {
                    value,
                    order: order.get(i),
                })),
            (value, _) => value.serialize(serializer),
        }
    }
}

pub fn write_atomic(path: &Path, contents: &[u8]) -> anyhow::Result<()> {
    // Write through symlinks so a linked config (e.g. from a dotfiles repo) stays a link.
    // A dangling link writes its target, relative to the link's directory.
    let resolved = match std::fs::canonicalize(path) {
        Ok(resolved) => resolved,
        Err(_) => {
            let mut current = path.to_path_buf();
            let mut hops = 0;
            while let Ok(target) = std::fs::read_link(&current) {
                // macOS MAXSYMLINKS; this also ends a link cycle.
                if hops == 32 {
                    anyhow::bail!("too many levels of symbolic links at {}", path.display());
                }
                hops += 1;
                current = current.parent().unwrap_or(Path::new("")).join(target);
            }
            current
        }
    };
    let path = resolved.as_path();
    let parent = path
        .parent()
        .context("atomic write requires a parent directory")?;

    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("tempfile {}", path.display()))?;

    if let Ok(meta) = std::fs::metadata(path) {
        let _ = temp.as_file().set_permissions(meta.permissions());
    }

    temp.write_all(contents)
        .with_context(|| format!("write temp file for {}", path.display()))?;
    temp.as_file()
        .sync_all()
        .with_context(|| format!("sync temp file for {}", path.display()))?;

    temp.persist(path)
        .map_err(|e| anyhow::Error::from(e.error))
        .with_context(|| format!("persist {}", path.display()))?;

    Ok(())
}

pub fn open_path_in_editor(path: &Path) -> anyhow::Result<()> {
    let mut errors = Vec::new();

    for var in ["VISUAL", "EDITOR"] {
        match try_env_editor(var, path) {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(err) => errors.push(err.to_string()),
        }
    }

    match try_vscode(path) {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(err) => errors.push(err.to_string()),
    }

    #[cfg(target_os = "macos")]
    {
        match try_open_text(path) {
            Ok(()) => return Ok(()),
            Err(err) => errors.push(err.to_string()),
        }

        match try_reveal_in_finder(path) {
            Ok(()) => return Ok(()),
            Err(err) => errors.push(err.to_string()),
        }
    }

    if errors.is_empty() {
        anyhow::bail!("failed to open {}", path.display());
    }

    anyhow::bail!(
        "failed to open {} in an editor: {}",
        path.display(),
        errors.join("; ")
    );
}

fn try_env_editor(var: &str, path: &Path) -> anyhow::Result<bool> {
    let Some(raw) = std::env::var_os(var) else {
        return Ok(false);
    };

    let raw = raw.to_string_lossy();
    let (program, args) =
        parse_editor_command(raw.trim()).with_context(|| format!("parse ${var}"))?;

    run_editor_command(&program, &args, path)
        .with_context(|| format!("launch ${var} editor `{program}`"))?;
    Ok(true)
}

fn parse_editor_command(raw: &str) -> anyhow::Result<(String, Vec<String>)> {
    let parts = shell_words::split(raw).context("invalid shell quoting")?;
    let Some((program, args)) = parts.split_first() else {
        anyhow::bail!("editor command is empty");
    };
    Ok((program.clone(), args.to_vec()))
}

fn try_vscode(path: &Path) -> anyhow::Result<bool> {
    let mut candidates = vec![
        "code".to_string(),
        "/usr/local/bin/code".to_string(),
        "/opt/homebrew/bin/code".to_string(),
        "/opt/local/bin/code".to_string(),
        "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code".to_string(),
    ];

    if let Some(home) = std::env::var_os("HOME") {
        let mut remote_candidate = std::path::PathBuf::from(home);
        remote_candidate.push(".vscode/bin/code");
        candidates.push(remote_candidate.to_string_lossy().into_owned());
    }

    for candidate in &candidates {
        match run_editor_command(candidate, &["-g".to_string()], path) {
            Ok(()) => return Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(err).with_context(|| format!("launch VSCode candidate `{candidate}`"))
            }
        }
    }

    Ok(false)
}

#[cfg(target_os = "macos")]
fn try_open_text(path: &Path) -> anyhow::Result<()> {
    run_editor_command("open", &["-t".to_string()], path).context("launch macOS text editor")?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn try_reveal_in_finder(path: &Path) -> anyhow::Result<()> {
    run_editor_command("open", &["-R".to_string()], path).context("reveal file in Finder")?;
    Ok(())
}

fn run_editor_command(program: &str, args: &[String], path: &Path) -> std::io::Result<()> {
    let status = Command::new(program)
        .args(args)
        .arg(path)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;

    if status.success() {
        return Ok(());
    }

    Err(std::io::Error::other(format!(
        "`{program}` exited with status {status}"
    )))
}

/// Strips JSONC (JSON with Comments) comments from the input string.
/// Handles both single-line (//) and multi-line (/* */) comments,
/// while preserving comments inside string literals.
pub fn strip_jsonc_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;

    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if c == '\\' {
                if let Some(&next) = chars.peek() {
                    out.push(next);
                    chars.next();
                }
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }

        if c == '"' {
            in_string = true;
            out.push(c);
            continue;
        }

        if c == '/' {
            if let Some(&next) = chars.peek() {
                if next == '/' {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        match ch {
                            '\n' => {
                                out.push('\n');
                                break;
                            }
                            '\r' => {
                                out.push('\r');
                                if chars.peek() == Some(&'\n') {
                                    out.push('\n');
                                    chars.next();
                                }
                                break;
                            }
                            _ => {}
                        }
                    }
                    continue;
                }
                if next == '*' {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '*' && chars.peek() == Some(&'/') {
                            chars.next();
                            break;
                        }
                    }
                    continue;
                }
            }
        }

        out.push(c);
    }

    out
}

fn strip_jsonc_trailing_commas(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;

    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                i += 1;
                out.push(chars[i]);
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if c == '"' {
            in_string = true;
            out.push(c);
            i += 1;
            continue;
        }

        if c == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && matches!(chars[j], ']' | '}') {
                i += 1;
                continue;
            }
        }

        out.push(c);
        i += 1;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn strips_comments_but_keeps_comment_like_strings() {
        let input = r#"{
  "url": "https://example.com/a//b",
  "pattern": "/* keep me */",
  // remove me
  "v": 1
}"#;
        let stripped = strip_jsonc_comments(input);
        assert!(stripped.contains("https://example.com/a//b"));
        assert!(stripped.contains("/* keep me */"));
        assert!(!stripped.contains("// remove me"));
    }

    #[test]
    fn preserves_crlf_when_stripping_line_comments() {
        let input = "{\r\n  // c\r\n  \"a\": 1\r\n}\r\n";
        let stripped = strip_jsonc_comments(input);
        assert_eq!(stripped, "{\r\n  \r\n  \"a\": 1\r\n}\r\n");
    }

    #[test]
    fn parses_jsonc_with_comments_and_trailing_commas() {
        let input = r#"{
  // comment
  "items": [
    1,
    2,
  ],
  "obj": {
    "a": 1,
  },
}"#;
        let parsed = parse_json_or_jsonc(input).expect("parse jsonc");
        assert_eq!(parsed["items"], json!([1, 2]));
        assert_eq!(parsed["obj"]["a"], json!(1));
    }

    #[test]
    fn handles_eof_line_comment() {
        let input = "{ \"a\": 1 } // eof";
        let parsed = parse_json_or_jsonc(input).expect("parse jsonc");
        assert_eq!(parsed["a"], json!(1));
    }

    #[test]
    fn atomic_write_replaces_existing_file() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("config.json");

        std::fs::write(&path, br#"{"a":1}"#).expect("seed");
        write_atomic(&path, br#"{"a":2}"#).expect("write atomic");

        let saved = std::fs::read_to_string(&path).expect("read");
        assert_eq!(saved, r#"{"a":2}"#);
    }

    fn link_to_file_elsewhere() -> (tempfile::TempDir, tempfile::TempDir, std::path::PathBuf) {
        let target_dir = tempdir().expect("target dir");
        let link_dir = tempdir().expect("link dir");
        let target = target_dir.path().join("kaku.lua");
        std::fs::write(&target, b"old").expect("seed target");
        let link = link_dir.path().join("kaku.lua");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        (target_dir, link_dir, link)
    }

    #[test]
    fn atomic_write_keeps_a_symlinked_path_a_symlink() {
        let (_target_dir, _link_dir, link) = link_to_file_elsewhere();

        write_atomic(&link, b"new").expect("write atomic");

        let meta = std::fs::symlink_metadata(&link).expect("link metadata");
        assert!(meta.file_type().is_symlink(), "symlink was replaced");
    }

    #[test]
    fn atomic_write_through_a_symlink_updates_the_link_target() {
        let (target_dir, _link_dir, link) = link_to_file_elsewhere();

        write_atomic(&link, b"new").expect("write atomic");

        let target = target_dir.path().join("kaku.lua");
        assert_eq!(std::fs::read(&target).expect("read target"), b"new");
    }

    #[test]
    fn atomic_write_creates_a_regular_file_when_the_path_is_missing() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("kaku.lua");

        write_atomic(&path, b"new").expect("write atomic");

        let meta = std::fs::symlink_metadata(&path).expect("metadata");
        assert!(meta.file_type().is_file());
        assert_eq!(std::fs::read(&path).expect("read"), b"new");
    }

    fn absolute_link_to_missing_file() -> (tempfile::TempDir, tempfile::TempDir, std::path::PathBuf)
    {
        let target_dir = tempdir().expect("target dir");
        let link_dir = tempdir().expect("link dir");
        let target = target_dir.path().join("kaku.lua");
        let link = link_dir.path().join("kaku.lua");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        (target_dir, link_dir, link)
    }

    #[test]
    fn atomic_write_keeps_a_dangling_absolute_symlink_a_symlink() {
        let (_target_dir, _link_dir, link) = absolute_link_to_missing_file();

        write_atomic(&link, b"new").expect("write atomic");

        let meta = std::fs::symlink_metadata(&link).expect("link metadata");
        assert!(meta.file_type().is_symlink(), "symlink was replaced");
    }

    #[test]
    fn atomic_write_through_a_dangling_absolute_symlink_creates_the_target() {
        let (target_dir, _link_dir, link) = absolute_link_to_missing_file();

        write_atomic(&link, b"new").expect("write atomic");

        let target = target_dir.path().join("kaku.lua");
        assert_eq!(std::fs::read(&target).expect("read target"), b"new");
    }

    #[test]
    fn atomic_write_through_a_dangling_relative_symlink_creates_the_target_beside_the_link() {
        let home = tempdir().expect("home");
        let config_dir = home.path().join(".config");
        let dotfiles = home.path().join("dotfiles");
        std::fs::create_dir(&config_dir).expect("config dir");
        std::fs::create_dir(&dotfiles).expect("dotfiles dir");
        let link = config_dir.join("kaku.lua");
        std::os::unix::fs::symlink("../dotfiles/kaku.lua", &link).expect("symlink");

        write_atomic(&link, b"new").expect("write atomic");

        assert_eq!(
            std::fs::read(dotfiles.join("kaku.lua")).expect("read target"),
            b"new"
        );
        let meta = std::fs::symlink_metadata(&link).expect("link metadata");
        assert!(meta.file_type().is_symlink(), "symlink was replaced");
    }

    #[test]
    fn atomic_write_through_a_symlink_into_a_missing_directory_fails_and_keeps_the_link() {
        let dir = tempdir().expect("tempdir");
        let link = dir.path().join("kaku.lua");
        std::os::unix::fs::symlink("missing-dir/kaku.lua", &link).expect("symlink");

        let result = write_atomic(&link, b"new");

        assert!(result.is_err(), "write into a missing directory succeeded");
        assert_eq!(
            std::fs::read_link(&link).expect("read link"),
            std::path::PathBuf::from("missing-dir/kaku.lua")
        );
    }

    fn chain_of_links_to(target_exists: bool) -> tempfile::TempDir {
        let dir = tempdir().expect("tempdir");
        if target_exists {
            std::fs::write(dir.path().join("c"), b"old").expect("seed target");
        }
        std::os::unix::fs::symlink("c", dir.path().join("b")).expect("symlink b");
        std::os::unix::fs::symlink("b", dir.path().join("a")).expect("symlink a");
        dir
    }

    fn assert_is_symlink(path: &Path) {
        let meta = std::fs::symlink_metadata(path).expect("link metadata");
        assert!(
            meta.file_type().is_symlink(),
            "{} was replaced",
            path.display()
        );
    }

    #[test]
    fn atomic_write_through_a_chain_of_dangling_links_keeps_every_link_a_symlink() {
        let dir = chain_of_links_to(false);

        write_atomic(&dir.path().join("a"), b"new").expect("write atomic");

        assert_is_symlink(&dir.path().join("a"));
        assert_is_symlink(&dir.path().join("b"));
    }

    #[test]
    fn atomic_write_through_a_chain_of_dangling_links_creates_the_final_target() {
        let dir = chain_of_links_to(false);

        write_atomic(&dir.path().join("a"), b"new").expect("write atomic");

        assert_eq!(
            std::fs::read(dir.path().join("c")).expect("read target"),
            b"new"
        );
    }

    #[test]
    fn atomic_write_through_a_symlink_cycle_fails_and_keeps_both_links() {
        let dir = tempdir().expect("tempdir");
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::os::unix::fs::symlink("b", &a).expect("symlink a");
        std::os::unix::fs::symlink("a", &b).expect("symlink b");

        let result = write_atomic(&a, b"new");

        assert!(result.is_err(), "write through a symlink cycle succeeded");
        assert_eq!(
            std::fs::read_link(&a).expect("read link a"),
            std::path::PathBuf::from("b")
        );
        assert_eq!(
            std::fs::read_link(&b).expect("read link b"),
            std::path::PathBuf::from("a")
        );
    }

    #[test]
    fn atomic_write_through_a_chain_of_links_to_an_existing_file_updates_it() {
        let dir = chain_of_links_to(true);

        write_atomic(&dir.path().join("a"), b"new").expect("write atomic");

        assert_eq!(
            std::fs::read(dir.path().join("c")).expect("read target"),
            b"new"
        );
        assert_is_symlink(&dir.path().join("a"));
        assert_is_symlink(&dir.path().join("b"));
    }

    #[test]
    fn parses_editor_command_with_flags() {
        let (program, args) =
            parse_editor_command(r#"code -g "/tmp/kaku config.lua""#).expect("parse editor");
        assert_eq!(program, "code");
        assert_eq!(args, vec!["-g", "/tmp/kaku config.lua"]);
    }

    #[test]
    fn rejects_empty_editor_command() {
        let err = parse_editor_command("   ").expect_err("empty editor command should fail");
        assert!(err.to_string().contains("empty"));
    }
}
