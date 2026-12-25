//! Argument checks for commands that are read-only only with certain flags.
//!
//! These work from allowlists: a flag that is not listed, or cannot be parsed,
//! makes the command ask for approval instead of being guessed harmless.

use crate::ai_tools::paths::TreeScope;

/// Flags known to be harmless for one command. Short flags are single
/// characters and may be clustered or carry an attached value; long names
/// exclude the leading dashes.
struct FlagSpec {
    short: &'static str,
    short_value: &'static str,
    long: &'static [&'static str],
    long_value: &'static [&'static str],
}

struct ParsedArgs<'a> {
    flags: Vec<(&'a str, &'a str)>,
    positionals: Vec<&'a str>,
}

impl<'a> ParsedArgs<'a> {
    fn values<'b>(&'b self, names: &'b [&str]) -> impl Iterator<Item = &'a str> + 'b {
        self.flags
            .iter()
            .filter(move |(name, _)| names.contains(name))
            .map(|(_, value)| *value)
    }

    fn has(&self, names: &[&str]) -> bool {
        self.values(names).next().is_some()
    }
}

impl FlagSpec {
    /// Returns `None` when any flag is unknown or lacks its value.
    fn parse<'a>(&self, args: &'a [String]) -> Option<ParsedArgs<'a>> {
        let mut parsed = ParsedArgs {
            flags: Vec::new(),
            positionals: Vec::new(),
        };
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            if arg == "--" {
                parsed.positionals.extend(args);
                break;
            }
            if let Some(long) = arg.strip_prefix("--") {
                let (name, inline) = match long.split_once('=') {
                    Some((name, value)) => (name, Some(value)),
                    None => (long, None),
                };
                if self.long.contains(&name) {
                    parsed.flags.push((name, inline.unwrap_or("")));
                } else if self.long_value.contains(&name) {
                    let value = match inline {
                        Some(value) => value,
                        None => args.next()?,
                    };
                    parsed.flags.push((name, value));
                } else {
                    return None;
                }
            } else if arg.len() > 1 && arg.starts_with('-') {
                for (start, flag) in arg.char_indices().skip(1) {
                    let end = start + flag.len_utf8();
                    if self.short.contains(flag) {
                        parsed.flags.push((&arg[start..end], ""));
                    } else if self.short_value.contains(flag) {
                        let value = match &arg[end..] {
                            "" => args.next()?,
                            attached => attached,
                        };
                        parsed.flags.push((&arg[start..end], value));
                        break;
                    } else {
                        return None;
                    }
                }
            } else {
                parsed.positionals.push(arg);
            }
        }
        Some(parsed)
    }
}

/// Whether a single-dash argument contains one of `flags`, alone or clustered.
pub(super) fn short_flag_present(args: &[String], flags: &[char]) -> bool {
    args.iter()
        .any(|arg| arg.starts_with('-') && !arg.starts_with("--") && arg.contains(flags))
}

pub(super) fn sort_is_read_only(args: &[String]) -> bool {
    const SPEC: FlagSpec = FlagSpec {
        short: "bCcdfghiMmnRrsuVz",
        short_value: "kSt",
        long: &[
            "check",
            "dictionary-order",
            "general-numeric-sort",
            "help",
            "human-numeric-sort",
            "ignore-case",
            "ignore-leading-blanks",
            "ignore-nonprinting",
            "merge",
            "month-sort",
            "numeric-sort",
            "random-sort",
            "reverse",
            "stable",
            "unique",
            "version",
            "version-sort",
            "zero-terminated",
        ],
        long_value: &["buffer-size", "field-separator", "key", "parallel", "sort"],
    };
    SPEC.parse(args).is_some()
}

/// `uniq IN OUT` writes its second operand.
pub(super) fn uniq_is_read_only(args: &[String]) -> bool {
    const SPEC: FlagSpec = FlagSpec {
        short: "cdDiuz",
        short_value: "fsw",
        long: &[
            "all-repeated",
            "count",
            "help",
            "ignore-case",
            "repeated",
            "unique",
            "version",
            "zero-terminated",
        ],
        long_value: &["check-chars", "skip-chars", "skip-fields"],
    };
    SPEC.parse(args)
        .is_some_and(|parsed| parsed.positionals.len() < 2)
}

fn method_is_read_only(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD")
}

/// Rejects headers read from a file and headers that change the method.
fn header_is_harmless(header: &str) -> bool {
    !header.starts_with('@') && !header.to_ascii_lowercase().contains("method-override")
}

/// curl expands `{}` and `[]` in a URL and reads a list of them from `@file`,
/// so only a literal web address or a plain host counts.
fn url_is_web(url: &str) -> bool {
    let url = url.to_ascii_lowercase();
    if url.starts_with("http://") || url.starts_with("https://") {
        return true;
    }
    let host = url.split(['/', '?', '#']).next().unwrap_or_default();
    let (name, port) = host.split_once(':').unwrap_or((host, "80"));
    !name.is_empty()
        && !url.contains("://")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c))
        && !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
}

pub(super) fn curl_is_read_only(args: &[String]) -> bool {
    const SPEC: FlagSpec = FlagSpec {
        short: "#01234afgIijkLlNpqRSsv",
        short_value: "ACemrUuwXHyYz",
        long: &[
            "compressed",
            "disable",
            "fail",
            "fail-early",
            "fail-with-body",
            "get",
            "globoff",
            "head",
            "help",
            "http1.0",
            "http1.1",
            "http2",
            "http3",
            "include",
            "insecure",
            "ipv4",
            "ipv6",
            "location",
            "no-buffer",
            "no-progress-meter",
            "progress-bar",
            "retry-all-errors",
            "retry-connrefused",
            "show-error",
            "silent",
            "tlsv1.2",
            "tlsv1.3",
            "verbose",
            "version",
        ],
        long_value: &[
            "connect-timeout",
            "header",
            "max-filesize",
            "max-redirs",
            "max-time",
            "oauth2-bearer",
            "range",
            "referer",
            "request",
            "resolve",
            "retry",
            "retry-delay",
            "retry-max-time",
            "url",
            "user",
            "user-agent",
            "write-out",
        ],
    };
    let Some(parsed) = SPEC.parse(args) else {
        return false;
    };
    // `-w` can read its format from a file and redirect output into one.
    let format_is_plain = |format: &str| !format.starts_with('@') && !format.contains("output{");

    parsed.values(&["X", "request"]).all(method_is_read_only)
        && parsed.values(&["H", "header"]).all(header_is_harmless)
        && parsed.values(&["w", "write-out"]).all(format_is_plain)
        && parsed.values(&["url"]).all(url_is_web)
        && parsed.positionals.iter().all(|url| url_is_web(url))
}

/// `args` follow `gh api`. Adding a field turns the request into a POST unless
/// the method is given; `-F` and `--input` can also send local files.
pub(super) fn gh_api_is_read_only(args: &[String]) -> bool {
    const SPEC: FlagSpec = FlagSpec {
        short: "ih",
        short_value: "fHpqtX",
        long: &["help", "include", "paginate", "silent", "slurp", "verbose"],
        long_value: &[
            "cache",
            "header",
            "hostname",
            "jq",
            "method",
            "preview",
            "raw-field",
            "template",
        ],
    };
    let Some(parsed) = SPEC.parse(args) else {
        return false;
    };
    let method = ["X", "method"];
    parsed.values(&method).all(method_is_read_only)
        && parsed.values(&["H", "header"]).all(header_is_harmless)
        && (parsed.has(&method) || !parsed.has(&["f", "raw-field"]))
}

/// `args` follow `git branch` or `git tag`: listing only.
pub(super) fn git_ref_listing(args: &[String]) -> bool {
    const SPEC: FlagSpec = FlagSpec {
        short: "ailnqrv0123456789",
        short_value: "",
        long: &[
            "abbrev",
            "all",
            "color",
            "column",
            "contains",
            "ignore-case",
            "list",
            "merged",
            "no-abbrev",
            "no-color",
            "no-column",
            "no-contains",
            "no-merged",
            "remotes",
            "show-current",
            "verbose",
        ],
        long_value: &["format", "points-at", "sort"],
    };
    SPEC.parse(args)
        .is_some_and(|parsed| parsed.has(&["l", "list"]) || parsed.positionals.is_empty())
}

/// Whether a read-only git subcommand is told to write a file or run a
/// program. Git accepts any unambiguous abbreviation of a long option. A `--`
/// does not end the scan, since it can be the value of an earlier flag.
pub(super) fn git_flag_writes_or_executes(subcommand: &str, args: &[String]) -> bool {
    const UNSAFE: [&str; 4] = [
        "--output",
        "--ext-diff",
        "--open-files-in-pager",
        "--no-index",
    ];
    (subcommand == "grep" && short_flag_present(args, &['O']))
        || args.iter().any(|arg| {
            let name = arg.split('=').next().unwrap_or_default();
            name.len() > 2
                && (UNSAFE.iter().any(|flag| flag.starts_with(name))
                    || (subcommand == "grep" && "--untracked".starts_with(name)))
        })
}

/// `args` follow `git config`. One read action, or a lone `section.key`; any
/// flag not listed may write.
pub(super) fn git_config_reads(args: &[String]) -> bool {
    const SPEC: FlagSpec = FlagSpec {
        short: "lz",
        short_value: "f",
        long: &[
            "bool",
            "get",
            "get-all",
            "get-regexp",
            "get-urlmatch",
            "global",
            "includes",
            "int",
            "list",
            "local",
            "name-only",
            "null",
            "path",
            "show-origin",
            "show-scope",
            "system",
            "worktree",
        ],
        long_value: &["default", "file", "type"],
    };
    let args = match args.first().map(String::as_str) {
        Some("list") => return args[1..].iter().all(|arg| arg.starts_with("--show-")),
        Some("get") => return !args.iter().any(|arg| arg.starts_with('-')),
        _ => args,
    };
    let Some(parsed) = SPEC.parse(args) else {
        return false;
    };
    // Git stops reading flags at the first plain word: `a.b x --get` writes.
    let names = &args[args.len() - parsed.positionals.len()..];
    if names != parsed.positionals {
        return false;
    }
    let reads = parsed.has(&["l", "list", "get", "get-all", "get-regexp", "get-urlmatch"]);
    reads || matches!(parsed.positionals[..], [key] if key.contains('.'))
}

/// `args` follow `gh auth status`, which prints the token when asked to.
pub(super) fn gh_auth_status_hides_token(args: &[String]) -> bool {
    args.iter().all(|arg| {
        !arg.starts_with('-') || matches!(arg.as_str(), "--active" | "-a" | "--hostname" | "-h")
    })
}

/// Cargo subcommands that only read or build the current project.
pub(super) fn cargo_is_routine(args: &[String]) -> bool {
    const FLAGS_THAT_REACH_FURTHER: [&str; 8] = [
        "--artifact-dir",
        "--config",
        "--fix",
        "--lockfile-path",
        "--manifest-path",
        "--open",
        "--out-dir",
        "--target-dir",
    ];
    let mut args = match args.first().and_then(|arg| arg.strip_prefix('+')) {
        Some("stable" | "beta" | "nightly") => &args[1..],
        Some(version) if version.chars().all(|c| c.is_ascii_digit() || c == '.') => &args[1..],
        _ => args,
    };
    while let Some("-q" | "-v" | "--quiet" | "--verbose" | "--locked" | "--offline" | "--frozen") =
        args.first().map(String::as_str)
    {
        args = &args[1..];
    }
    let Some(subcommand) = args.first() else {
        return true;
    };
    if subcommand == "fmt" {
        return args[1..].iter().any(|arg| arg == "--check")
            && args[1..]
                .iter()
                .all(|arg| matches!(arg.as_str(), "--check" | "--all" | "-q"));
    }
    let end = args.iter().position(|arg| arg == "--");
    let (args, passed_on) = args.split_at(end.unwrap_or(args.len()));
    matches!(
        subcommand.as_str(),
        "b" | "build"
            | "c"
            | "check"
            | "clippy"
            | "d"
            | "doc"
            | "bench"
            | "info"
            | "locate-project"
            | "pkgid"
            | "search"
            | "metadata"
            | "t"
            | "test"
            | "tree"
            | "help"
            | "version"
            | "--version"
            | "-V"
            | "--help"
            | "--list"
    ) && !short_flag_present(&args[1..], &['C', 'Z'])
        && !args[1..].iter().any(|arg| {
            FLAGS_THAT_REACH_FURTHER
                .iter()
                .any(|flag| arg.starts_with(flag))
        })
        && passed_on.iter().skip(1).all(|arg| test_or_lint_arg(arg))
}

/// Arguments after `--` reach the test harness or rustc, and both can write to
/// a named file.
fn test_or_lint_arg(arg: &str) -> bool {
    const HARNESS: [&str; 11] = [
        "--color",
        "--exact",
        "--ignored",
        "--include-ignored",
        "--list",
        "--no-capture",
        "--nocapture",
        "--quiet",
        "--show-output",
        "--skip",
        "--test-threads",
    ];
    let name = arg.split('=').next().unwrap_or_default();
    let word = ["-A", "-D", "-F", "-W"]
        .iter()
        .find_map(|flag| arg.strip_prefix(flag))
        .unwrap_or(arg);
    HARNESS.contains(&name)
        || arg == "-q"
        || (!word.starts_with('-')
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_:-".contains(c)))
}

/// zsh evaluates a number argument as arithmetic, where `PATH=5` assigns, and
/// `-v` assigns by name.
pub(super) fn printf_only_prints(args: &[String]) -> bool {
    let Some((format, values)) = args.split_first() else {
        return true;
    };
    let mut kinds = format
        .split('%')
        .skip(1)
        .map(|spec| spec.trim_start_matches(|c: char| c.is_ascii_digit() || "-+ #.".contains(c)));
    let only_text = kinds
        .clone()
        .all(|kind| kind.is_empty() || kind.starts_with(['s', 'b', 'c']));
    // `%n` stores a count in the variable it is given.
    let stores = kinds.any(|kind| {
        kind.trim_start_matches(|c: char| c.is_ascii_digit() || "*.hlLjztq".contains(c))
            .starts_with('n')
    });
    !format.starts_with('-')
        && !stores
        && (only_text
            || values.iter().all(|value| {
                // The words between numbers may be text, but never an expression.
                value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || " .,:_-".contains(c))
            }))
}

/// The usual build and test targets, without a way to name other commands.
pub(super) fn make_is_routine(args: &[String]) -> bool {
    args.iter().all(|arg| {
        if let Some((name, value)) = arg.split_once('=') {
            return match name {
                "CC" | "CXX" => {
                    matches!(value, "cc" | "c++" | "gcc" | "g++" | "clang" | "clang++")
                }
                "V" | "VERBOSE" => value.chars().all(|c| c.is_ascii_digit()),
                _ => false,
            };
        }
        let jobs = arg.strip_prefix("-j").unwrap_or(arg);
        jobs.chars().all(|c| c.is_ascii_digit())
            || matches!(
                arg.as_str(),
                "-s" | "-k"
                    | "-v"
                    | "--version"
                    | "--help"
                    | "bench"
                    | "doc"
                    | "docs"
                    | "-n"
                    | "-B"
                    | "all"
                    | "app"
                    | "build"
                    | "check"
                    | "debug"
                    | "fmt-check"
                    | "help"
                    | "lint"
                    | "test"
                    | "tests"
            )
    })
}

/// `ps -E` and the BSD `e` option print each process's environment.
pub(super) fn ps_shows_environment(args: &[String]) -> bool {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flags) = arg.strip_prefix('-') else {
            if arg.contains(['e', 'E']) && arg.chars().all(|c| c.is_ascii_alphabetic()) {
                return true;
            }
            continue;
        };
        let takes_value = flags.find(['G', 'g', 'O', 'o', 'p', 't', 'U', 'u']);
        if flags[..takes_value.unwrap_or(flags.len())].contains('E') {
            return true;
        }
        if takes_value.is_some_and(|at| at + 1 == flags.len()) {
            args.next();
        }
    }
    false
}

/// jq reads the environment through `env` and `$ENV`, files through modules
/// and `-f`. A name after a dot is a field.
pub(super) fn jq_reads_environment(args: &[String]) -> bool {
    if short_flag_present(args, &['f', 'L']) || args.iter().any(|arg| arg.starts_with("--from")) {
        return true;
    }
    args.iter().any(|arg| {
        let mut before = "";
        arg.split_inclusive(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .any(|piece| {
                let word =
                    piece.trim_end_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
                let field = before.ends_with('.');
                before = piece;
                !field && matches!(word, "env" | "ENV" | "import" | "include")
            })
    })
}

pub(super) struct RecursiveRead {
    pub roots: Vec<String>,
    pub scope: TreeScope,
}

/// rg's short flags that take the rest of their word, or the next one.
const RG_VALUE_FLAGS: [char; 14] = [
    'A', 'B', 'C', 'E', 'M', 'T', 'd', 'e', 'f', 'g', 'j', 'm', 'r', 't',
];

/// `short_flag_present` for rg, without the value in `-trust` or `-ePAT`.
fn rg_flag_present(args: &[String], flag: char) -> bool {
    args.iter().any(|arg| {
        arg.strip_prefix('-')
            .filter(|short| !short.starts_with('-'))
            .and_then(|short| short.split(RG_VALUE_FLAGS).next())
            .is_some_and(|flags| flags.contains(flag))
    })
}

/// Whether an `rg` glob or type brings hidden or ignored files back in: rg
/// lets a matching one override both.
fn rg_selects_hidden(args: &[String]) -> bool {
    const CODE: [&str; 24] = [
        "c", "cc", "cpp", "css", "go", "h", "hpp", "html", "java", "js", "jsx", "kt", "lua", "m",
        "md", "mm", "php", "py", "rb", "rs", "swift", "ts", "tsx", "vue",
    ];
    let glob_is_plain = |glob: &str| {
        glob.starts_with('!')
            || glob.rsplit_once('.').is_some_and(|(before, extensions)| {
                let extensions = extensions
                    .strip_prefix('{')
                    .and_then(|list| list.strip_suffix('}'))
                    .unwrap_or(extensions);
                !before.contains('{')
                    && extensions
                        .split(',')
                        .all(|extension| CODE.contains(&extension))
            })
    };
    const CODE_TYPES: [&str; 12] = [
        "cs",
        "kotlin",
        "markdown",
        "objc",
        "objcpp",
        "python",
        "ruby",
        "rust",
        "sass",
        "typescript",
        "zig",
        "dart",
    ];
    let type_is_plain = |name: &str| CODE.contains(&name) || CODE_TYPES.contains(&name);
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        let (name, value) = if let Some(long) = arg.strip_prefix("--") {
            match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            }
        } else if let Some(at) = arg
            .strip_prefix('-')
            .and_then(|short| short.find(RG_VALUE_FLAGS))
        {
            let attached = &arg[at + 2..];
            let attached = attached.strip_prefix('=').unwrap_or(attached);
            (
                &arg[at + 1..at + 2],
                (!attached.is_empty()).then_some(attached),
            )
        } else {
            continue;
        };
        let plain: &dyn Fn(&str) -> bool = match name {
            "g" | "glob" | "iglob" => &glob_is_plain,
            "t" | "type" => &type_is_plain,
            "type-add" => return true,
            _ => continue,
        };
        if !value.or_else(|| args.next()).is_some_and(plain) {
            return true;
        }
    }
    false
}

/// The directories a recursive `grep`, `rg` or `diff` would print from. `git
/// diff a b` compares two directories too when it runs outside a repository. When a
/// flag may take the next word as its value, the current directory is added,
/// because the split between pattern and paths is then a guess.
pub(super) fn recursive_read(command: &str, args: &[String]) -> Option<RecursiveRead> {
    let long = |names: &[&str]| {
        args.iter()
            .any(|arg| names.iter().any(|name| arg.starts_with(name)))
    };
    let everything = |follow| TreeScope {
        hidden: true,
        ignored: true,
        follow,
    };
    let scope = match command {
        "grep" if short_flag_present(args, &['r', 'R', 'd']) || long(&["--r", "--d"]) => {
            everything(short_flag_present(args, &['R', 'S', 'O']) || long(&["--dereference"]))
        }
        "diff" => everything(true),
        "git" => {
            let words: Vec<&String> = args.iter().filter(|arg| !arg.starts_with('-')).collect();
            return match words[..] {
                [sub, a, b] if sub == "diff" => Some(RecursiveRead {
                    roots: vec![a.clone(), b.clone()],
                    scope: everything(true),
                }),
                _ => None,
            };
        }
        "rg" => {
            let selected = rg_selects_hidden(args);
            let unrestricted = rg_flag_present(args, 'u') || long(&["--unrestricted"]);
            TreeScope {
                hidden: selected
                    || unrestricted
                    || rg_flag_present(args, '.')
                    || long(&["--hidden"]),
                ignored: selected || unrestricted || long(&["--no-ignore", "--ignore-file"]),
                follow: rg_flag_present(args, 'L') || long(&["--follow"]),
            }
        }
        _ => return None,
    };
    let value_flags: &[char] = match command {
        "grep" => &['A', 'B', 'C', 'D', 'd', 'e', 'f', 'm'],
        "rg" => &RG_VALUE_FLAGS,
        _ => &[],
    };
    const LONG_WITHOUT_VALUE: [&str; 8] = [
        "--count",
        "--files-with-matches",
        "--hidden",
        "--ignore-case",
        "--line-number",
        "--no-heading",
        "--recursive",
        "--unrestricted",
    ];
    let mut guess = false;
    let mut roots: Vec<String> = Vec::new();
    let mut words = args.iter();
    while let Some(arg) = words.next() {
        if arg == "--" {
            roots.extend(words.cloned());
            break;
        }
        if arg.starts_with("--") {
            guess |= match arg.split_once('=') {
                // `--regexp=x` leaves no pattern among the other words.
                Some((name, _)) => ["--regexp", "--file"]
                    .iter()
                    .any(|flag| flag.starts_with(name)),
                None => !LONG_WITHOUT_VALUE.contains(&arg.as_str()),
            };
        } else if arg.len() > 1 && arg.starts_with('-') {
            guess |= arg.contains(value_flags);
        } else {
            roots.push(arg.clone());
        }
    }
    if command != "diff" {
        if guess {
            roots.push(".".to_string());
        } else {
            if !roots.is_empty() {
                roots.remove(0);
            }
            if roots.is_empty() {
                roots.push(".".to_string());
            }
        }
    }
    Some(RecursiveRead { roots, scope })
}

pub(super) fn sed_is_read_only(args: &[String]) -> bool {
    const SPEC: FlagSpec = FlagSpec {
        short: "Enrsuz",
        short_value: "e",
        long: &[
            "debug",
            "help",
            "null-data",
            "posix",
            "quiet",
            "regexp-extended",
            "sandbox",
            "separate",
            "silent",
            "unbuffered",
            "version",
        ],
        long_value: &["expression"],
    };
    let Some(parsed) = SPEC.parse(args) else {
        return false;
    };
    if parsed.has(&["e", "expression"]) {
        return parsed
            .values(&["e", "expression"])
            .all(sed_script_is_read_only);
    }
    parsed
        .positionals
        .first()
        .is_some_and(|script| sed_script_is_read_only(script))
}

/// Accepts a sed script only when every command in it is known not to read,
/// write or execute anything (`r`, `w`, `e` and the `w`/`e` flags of `s`).
fn sed_script_is_read_only(script: &str) -> bool {
    let mut parser = SedParser {
        chars: script.chars().collect(),
        at: 0,
    };
    loop {
        parser.skip(|c| c.is_whitespace() || c == ';');
        if parser.peek().is_none() {
            return true;
        }
        match parser.command() {
            Some(SedStep::Next) => {}
            Some(SedStep::RestIsText) => return true,
            None => return false,
        }
    }
}

enum SedStep {
    Next,
    RestIsText,
}

struct SedParser {
    chars: Vec<char>,
    at: usize,
}

impl SedParser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn take(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += 1;
        Some(c)
    }

    fn skip(&mut self, matches: impl Fn(char) -> bool) {
        while self.peek().is_some_and(&matches) {
            self.at += 1;
        }
    }

    fn skip_blanks(&mut self) {
        self.skip(|c| c == ' ' || c == '\t');
    }

    /// One command with its addresses, or `None` when it is unsafe or unclear.
    fn command(&mut self) -> Option<SedStep> {
        if self.address()? {
            self.skip_blanks();
            if self.peek() == Some(',') {
                self.at += 1;
                self.skip_blanks();
                if matches!(self.peek(), Some('+' | '~')) {
                    self.at += 1;
                }
                if !self.address()? {
                    return None;
                }
            }
        }
        self.skip(|c| c == ' ' || c == '\t' || c == '!');
        match self.take()? {
            '{' | '}' => return Some(SedStep::Next),
            '=' | 'd' | 'D' | 'g' | 'G' | 'h' | 'H' | 'n' | 'N' | 'p' | 'P' | 'x' | 'F' | 'z' => {}
            'l' | 'q' | 'Q' => {
                self.skip_blanks();
                self.skip(|c| c.is_ascii_digit());
            }
            's' => {
                let delimiter = self.take()?;
                self.section(delimiter, true)?;
                self.section(delimiter, false)?;
                self.skip(|c| "gpiImM".contains(c) || c.is_ascii_digit());
            }
            'y' => {
                let delimiter = self.take()?;
                self.section(delimiter, false)?;
                self.section(delimiter, false)?;
            }
            ':' | 'b' | 't' | 'T' => {
                self.skip_blanks();
                self.skip(|c| !c.is_whitespace() && c != ';' && c != '}');
            }
            'a' | 'i' | 'c' if !self.chars.contains(&'\n') => return Some(SedStep::RestIsText),
            _ => return None,
        }
        self.skip_blanks();
        matches!(self.peek(), None | Some(';' | '\n' | '}')).then_some(SedStep::Next)
    }

    /// Consume one address if present.
    fn address(&mut self) -> Option<bool> {
        match self.peek() {
            Some('$') => self.at += 1,
            Some(c) if c.is_ascii_digit() => self.skip(|c| c.is_ascii_digit() || c == '~'),
            Some(c @ ('/' | '\\')) => {
                self.at += 1;
                let delimiter = if c == '\\' { self.take()? } else { c };
                self.section(delimiter, true)?;
                self.skip(|c| c == 'I' || c == 'M');
            }
            _ => return Some(false),
        }
        Some(true)
    }

    /// Consume up to and including the closing `delimiter`. Whether a
    /// delimiter inside a bracket expression ends the section differs between
    /// GNU and BSD sed, so that case is refused.
    fn section(&mut self, delimiter: char, regex: bool) -> Option<()> {
        if delimiter == '\\' || delimiter == '\n' {
            return None;
        }
        loop {
            match self.take()? {
                '\\' => {
                    self.take()?;
                }
                c if c == delimiter => return Some(()),
                '[' if regex => self.bracket(delimiter)?,
                _ => {}
            }
        }
    }

    fn bracket(&mut self, delimiter: char) -> Option<()> {
        if self.peek() == Some('^') {
            self.at += 1;
        }
        let mut first = true;
        loop {
            let c = self.take()?;
            match c {
                ']' if !first => return Some(()),
                '\\' if self.peek() == Some('\\') => return None,
                '\\' if self.peek() == Some(delimiter) => self.at += 1,
                _ if c == delimiter => return None,
                '[' => {
                    if let Some(kind @ (':' | '.' | '=')) = self.peek() {
                        self.at += 1;
                        while !(self.take()? == kind && self.peek() == Some(']')) {
                            if self.chars[self.at - 1] == delimiter {
                                return None;
                            }
                        }
                        self.at += 1;
                    }
                }
                _ => {}
            }
            first = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sed_script_is_read_only;

    #[test]
    fn sed_scripts_that_only_print_or_edit_the_stream_are_read_only() {
        for script in [
            "p",
            "1,50p",
            "$d",
            "5,10p;11q",
            "/foo/,/bar/p",
            "/foo/I,+3!d",
            "0~3p",
            "s/w/e/g",
            "s|/usr/w|x|2p",
            r"s/\/w/[/",
            "s/[[:space:]]*$//",
            "/a/{s/b/c/;p;}",
            ":a;N;$!ba;s/x/y/",
            "y/abc/wer/",
            r"\,x,p",
            "a w text; e text",
            "",
        ] {
            assert!(sed_script_is_read_only(script), "{}", script);
        }
    }

    #[test]
    fn sed_scripts_that_touch_files_or_run_commands_are_not() {
        for script in [
            "w out",
            "1w out",
            "/x/w out",
            "p;w out",
            "s/a/b/w out",
            "s/a/b/gw out",
            "s/a/b/e",
            "s/a/b/pe",
            "e",
            "1e rm x",
            "e rm x",
            "W out",
            "r /etc/passwd",
            "R file",
            "{p;w out",
            "bw out",
            "b x;w out",
            "s/a/b",
            r"s/[\\/]/w out/",
            "l 5 w out",
            // GNU and BSD sed disagree on where this pattern ends.
            "s/[^/]x/y/; p",
        ] {
            assert!(!sed_script_is_read_only(script), "{}", script);
        }
    }
}
