use std::path::{Path, PathBuf};

/// Document and media file extensions that should open with the macOS
/// default app instead of being forced into VS Code. Text and source files
/// are intentionally excluded so they still open in the editor.
pub const NON_TEXT_FILE_EXTENSIONS: &[&str] = &[
    "xls", "xlsx", "doc", "docx", "ppt", "pptx", "pages", "numbers", "key", "odt", "ods", "odp",
    "pdf", "png", "jpg", "jpeg", "gif", "bmp", "tiff", "tif", "heic", "heif", "webp", "icns",
    "psd", "mp3", "m4a", "wav", "aac", "flac", "mp4", "mov", "avi", "mkv", "m4v", "webm", "zip",
    "dmg", "pkg", "rar", "7z", "gz", "tar", "bz2", "xz", "iso",
];

/// Returns true when the file extension is in the non-text whitelist.
pub fn has_non_text_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| NON_TEXT_FILE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Returns true when Cmd+Click should route the file to the system default app.
pub fn should_open_with_default_app(path: &Path) -> bool {
    has_non_text_extension(path)
}

/// Returns true when Cmd+Click should hand the path to Finder before any
/// editor, including `file_link_editor` and VS Code. A folder opened as an
/// editor workspace is rarely what a click on a directory path means.
pub fn should_open_in_finder(path: &Path) -> bool {
    path.is_dir()
}

#[cfg(target_os = "macos")]
pub fn open_with_default_app(path: &Path) -> anyhow::Result<bool> {
    let status = std::process::Command::new("/usr/bin/open")
        .arg(path)
        .status()?;
    Ok(status.success())
}

/// How an editor's command line takes a line and column. A plain
/// `path:line:col` argument works for Zed and Sublime but makes VS Code and
/// its forks open an empty file named `main.rs:42:10`, and Xcode and the
/// JetBrains IDEs take separate flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationStyle {
    /// `-g path:line:col`: VS Code, Cursor, Windsurf, VSCodium.
    Goto,
    /// `path:line:col`: Zed, Sublime Text, Helix, micro.
    Suffix,
    /// `--line N path`: Xcode's `xed`.
    XedLine,
    /// `--line N --column C path`: IntelliJ IDEA, RustRover, PyCharm and the rest.
    JetBrains,
    /// `+N path`: Vim, Neovim, nano, Emacs, Kakoune.
    PlusLine,
}

fn program_name(program: &str) -> String {
    Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase()
}

/// The location style for an editor named on a command line, by its program.
pub fn location_style(program: &str) -> Option<LocationStyle> {
    let name = program_name(program);
    Some(match name.as_str() {
        "code" | "code-insiders" | "cursor" | "windsurf" | "codium" | "vscodium" => {
            LocationStyle::Goto
        }
        "zed" | "zeditor" | "subl" | "hx" | "helix" | "micro" => LocationStyle::Suffix,
        "xed" => LocationStyle::XedLine,
        "idea" | "rustrover" | "pycharm" | "webstorm" | "goland" | "clion" | "phpstorm"
        | "rubymine" | "datagrip" | "rider" => LocationStyle::JetBrains,
        "vim" | "nvim" | "vi" | "nano" | "emacs" | "kak" | "mvim" => LocationStyle::PlusLine,
        _ => return None,
    })
}

/// Editors that need a terminal: launched from the GUI with no TTY they
/// would wait on input forever, so Kaku opens them in a new tab instead.
pub fn is_terminal_editor(program: &str, args: &[String]) -> bool {
    match program_name(program).as_str() {
        "vim" | "nvim" | "vi" | "nano" | "kak" | "hx" | "helix" | "micro" => true,
        // Emacs on a Mac is often the GUI build; only `-nw` asks for a terminal.
        "emacs" => args
            .iter()
            .any(|arg| matches!(arg.as_str(), "-nw" | "--no-window-system" | "-t")),
        _ => false,
    }
}

/// True when the user already wrote the editor's own location flag, so their
/// command is used exactly as written.
fn has_location_flag(style: LocationStyle, args: &[String]) -> bool {
    let flags: &[&str] = match style {
        LocationStyle::Goto => &["-g", "--goto"],
        LocationStyle::XedLine | LocationStyle::JetBrains => &["--line", "-l"],
        LocationStyle::Suffix | LocationStyle::PlusLine => return false,
    };
    args.iter().any(|arg| flags.contains(&arg.as_str()))
}

/// The arguments that open `path` at `line` and `col` in `program`, after the
/// user's own `args`. Unknown editors and commands that already carry a
/// location flag get `path[:line[:col]]` appended, as before.
pub fn editor_args(
    program: &str,
    args: &[String],
    path: &Path,
    line: Option<usize>,
    col: Option<usize>,
) -> Vec<String> {
    let path_text = path.to_string_lossy().into_owned();
    let suffixed = || {
        let mut location = path_text.clone();
        if let Some(line) = line {
            location.push_str(&format!(":{line}"));
            if let Some(col) = col {
                location.push_str(&format!(":{col}"));
            }
        }
        location
    };
    let mut out = args.to_vec();
    let style = location_style(program).filter(|style| !has_location_flag(*style, args));
    match (style, line) {
        (Some(LocationStyle::Goto), Some(_)) => {
            out.push("-g".to_string());
            out.push(suffixed());
        }
        (Some(LocationStyle::XedLine), Some(line)) => {
            out.extend(["--line".to_string(), line.to_string(), path_text]);
        }
        (Some(LocationStyle::JetBrains), Some(line)) => {
            out.extend(["--line".to_string(), line.to_string()]);
            if let Some(col) = col {
                out.extend(["--column".to_string(), col.to_string()]);
            }
            out.push(path_text);
        }
        (Some(LocationStyle::PlusLine), Some(line)) => {
            let name = program_name(program);
            match (name.as_str(), col) {
                ("nano" | "kak" | "emacs", Some(col)) => {
                    let sep = if name == "nano" { ',' } else { ':' };
                    out.push(format!("+{line}{sep}{col}"));
                }
                ("vim" | "nvim" | "vi" | "mvim", Some(col)) => {
                    out.push(format!("+call cursor({line},{col})"));
                }
                _ => out.push(format!("+{line}")),
            }
            out.push(path_text);
        }
        (Some(_), None) => out.push(path_text),
        (None, _) => out.push(suffixed()),
        (Some(LocationStyle::Suffix), Some(_)) => out.push(suffixed()),
    }
    out
}

/// The command line tool inside an editor's app bundle, for the editors whose
/// bundle ships one. The tool has to exist: a name match alone proves nothing.
pub fn editor_in_app_bundle(app: &Path) -> Option<PathBuf> {
    let name = app.file_stem()?.to_str()?;
    let relative: String = match name {
        "Visual Studio Code" => "Contents/Resources/app/bin/code".into(),
        "Visual Studio Code - Insiders" => "Contents/Resources/app/bin/code-insiders".into(),
        "Cursor" => "Contents/Resources/app/bin/cursor".into(),
        "Windsurf" => "Contents/Resources/app/bin/windsurf".into(),
        "VSCodium" => "Contents/Resources/app/bin/codium".into(),
        "Zed" | "Zed Preview" => "Contents/MacOS/cli".into(),
        "Sublime Text" => "Contents/SharedSupport/bin/subl".into(),
        "Xcode" | "Xcode-beta" => "Contents/Developer/usr/bin/xed".into(),
        _ => {
            const JETBRAINS: &[(&str, &str)] = &[
                ("IntelliJ IDEA", "idea"),
                ("RustRover", "rustrover"),
                ("PyCharm", "pycharm"),
                ("WebStorm", "webstorm"),
                ("GoLand", "goland"),
                ("CLion", "clion"),
                ("PhpStorm", "phpstorm"),
                ("RubyMine", "rubymine"),
                ("Rider", "rider"),
            ];
            let (_, exe) = JETBRAINS.iter().find(|(app, _)| name.starts_with(app))?;
            format!("Contents/MacOS/{exe}")
        }
    };
    let tool = app.join(relative);
    tool.is_file().then_some(tool)
}

/// The program a command line tool path stands for, so `Contents/MacOS/cli`
/// inside Zed is read as `zed` and `xed` keeps its own style.
pub fn bundle_tool_program(app: &Path, tool: &Path) -> String {
    match app.file_stem().and_then(|name| name.to_str()) {
        Some("Zed" | "Zed Preview") => "zed".to_string(),
        _ => tool.to_string_lossy().into_owned(),
    }
}

/// The app macOS opens `path` with by default, as set in Finder's Get Info.
#[cfg(target_os = "macos")]
pub fn default_app_for(path: &Path) -> Option<PathBuf> {
    use cocoa::base::{id, nil};
    use cocoa::foundation::{NSAutoreleasePool, NSString};
    use objc::*;
    let path = path.to_str()?;
    unsafe {
        let pool = NSAutoreleasePool::new(nil);
        let result = (|| {
            let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
            let text = NSString::alloc(nil).init_str(path).autorelease();
            let url: id = msg_send![class!(NSURL), fileURLWithPath: text];
            if url == nil {
                return None;
            }
            let app: id = msg_send![workspace, URLForApplicationToOpenURL: url];
            if app == nil {
                return None;
            }
            let app_path: id = msg_send![app, path];
            if app_path == nil {
                return None;
            }
            let bytes = std::ffi::CStr::from_ptr(app_path.UTF8String());
            Some(PathBuf::from(bytes.to_string_lossy().into_owned()))
        })();
        pool.drain();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{has_non_text_extension, should_open_in_finder, NON_TEXT_FILE_EXTENSIONS};
    use std::path::Path;

    #[test]
    fn directories_open_in_finder_and_files_do_not() {
        let dir = tempfile::tempdir().unwrap();
        assert!(should_open_in_finder(dir.path()));
        let file = dir.path().join("main.rs");
        std::fs::write(&file, "fn main() {}").unwrap();
        assert!(!should_open_in_finder(&file));
        assert!(!should_open_in_finder(&dir.path().join("missing")));
    }

    #[test]
    fn non_text_extension_whitelist_covers_issue_regression() {
        assert!(has_non_text_extension(Path::new("/tmp/test.xlsx")));
        assert!(has_non_text_extension(Path::new("/tmp/test.PDF")));
        assert!(!has_non_text_extension(Path::new("/tmp/demo.rs")));
        assert!(!has_non_text_extension(Path::new("/tmp/README")));
    }

    #[test]
    fn non_text_extension_whitelist_entries_are_lowercase() {
        for ext in NON_TEXT_FILE_EXTENSIONS {
            assert!(
                ext.chars().all(|c| !c.is_ascii_uppercase()),
                "extension `{ext}` should be lowercase",
                ext = ext
            );
        }
    }
}
