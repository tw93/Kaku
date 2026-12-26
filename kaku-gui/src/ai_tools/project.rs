//! Project-level analysis tools: project_summary and file_tree.

use anyhow::Result;
use std::path::Path;

pub(super) fn exec_project_summary(path: &Path) -> Result<String> {
    let mut out = String::new();
    let dir_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    out.push_str(&format!("Project: {}\n", dir_name));

    if path.join(".git").exists() {
        out.push_str("VCS: git\n");
    }

    struct Marker {
        file: &'static str,
        lang: &'static str,
        build: &'static str,
    }
    let markers = [
        Marker {
            file: "Cargo.toml",
            lang: "Rust",
            build: "cargo",
        },
        Marker {
            file: "package.json",
            lang: "JavaScript/TypeScript",
            build: "npm/pnpm",
        },
        Marker {
            file: "go.mod",
            lang: "Go",
            build: "go",
        },
        Marker {
            file: "pyproject.toml",
            lang: "Python",
            build: "pip/poetry",
        },
        Marker {
            file: "setup.py",
            lang: "Python",
            build: "setuptools",
        },
        Marker {
            file: "Gemfile",
            lang: "Ruby",
            build: "bundler",
        },
        Marker {
            file: "pom.xml",
            lang: "Java",
            build: "Maven",
        },
        Marker {
            file: "build.gradle",
            lang: "Java/Kotlin",
            build: "Gradle",
        },
        Marker {
            file: "CMakeLists.txt",
            lang: "C/C++",
            build: "CMake",
        },
        Marker {
            file: "Makefile",
            lang: "",
            build: "make",
        },
        Marker {
            file: "Package.swift",
            lang: "Swift",
            build: "SwiftPM",
        },
    ];

    let mut langs: Vec<&str> = Vec::new();
    let mut builds: Vec<&str> = Vec::new();
    for m in &markers {
        if path.join(m.file).exists() {
            if !m.lang.is_empty() && !langs.contains(&m.lang) {
                langs.push(m.lang);
            }
            if !builds.contains(&m.build) {
                builds.push(m.build);
            }
        }
    }

    if !langs.is_empty() {
        out.push_str(&format!("Languages: {}\n", langs.join(", ")));
    }
    if !builds.is_empty() {
        out.push_str(&format!("Build system: {}\n", builds.join(", ")));
    }

    if let Ok(cargo) = std::fs::read_to_string(path.join("Cargo.toml")) {
        for line in cargo.lines().take(20) {
            let trimmed = line.trim();
            if trimmed.starts_with("name")
                || trimmed.starts_with("version")
                || trimmed.starts_with("description")
            {
                out.push_str(&format!("  {}\n", trimmed));
            }
        }
        if let Some(idx) = cargo.find("[workspace]") {
            for line in cargo[idx..].lines().skip(1).take(20) {
                let t = line.trim();
                if t.starts_with('[') && t != "[workspace]" {
                    break;
                }
                if t.starts_with('"') || t.starts_with("members") {
                    out.push_str(&format!("  {}\n", t));
                }
            }
        }
    }
    if let Ok(pkg) = std::fs::read_to_string(path.join("package.json")) {
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&pkg) {
            if let Some(name) = json["name"].as_str() {
                out.push_str(&format!("  name: {}\n", name));
            }
            if let Some(ver) = json["version"].as_str() {
                out.push_str(&format!("  version: {}\n", ver));
            }
        }
    }

    let key_dirs: Vec<String> = std::fs::read_dir(path)
        .ok()
        .into_iter()
        .flat_map(|rd| rd.filter_map(|e| e.ok()))
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| {
            !n.starts_with('.') && n != "node_modules" && n != "target" && n != "__pycache__"
        })
        .collect();
    if !key_dirs.is_empty() {
        let mut sorted = key_dirs;
        sorted.sort();
        out.push_str(&format!("Directories: {}\n", sorted.join(", ")));
    }

    let entry_candidates = [
        "src/main.rs",
        "src/lib.rs",
        "src/index.ts",
        "src/index.js",
        "main.go",
        "main.py",
        "app.py",
        "index.js",
        "index.ts",
    ];
    let mut entries: Vec<&str> = Vec::new();
    for e in &entry_candidates {
        if path.join(e).exists() {
            entries.push(e);
        }
    }
    if !entries.is_empty() {
        out.push_str(&format!("Entry points: {}\n", entries.join(", ")));
    }

    Ok(out)
}

pub(super) fn exec_file_tree(root: &Path, max_depth: usize) -> Result<String> {
    use ignore::WalkBuilder;
    use std::collections::BTreeMap;

    const SKIP_DIRS: &[&str] = &[
        ".git",
        "node_modules",
        "target",
        "__pycache__",
        ".next",
        "dist",
        "build",
        ".build",
        ".cache",
        "vendor",
        ".bundle",
        "venv",
        ".venv",
        "Pods",
        "DerivedData",
    ];
    const MAX_ENTRIES: usize = 500;

    #[derive(Default)]
    struct TreeNode {
        dirs: BTreeMap<String, TreeNode>,
        files: Vec<String>,
    }

    let mut tree = TreeNode::default();
    let mut collected = 0usize;
    let mut truncated = false;

    let mut walker = WalkBuilder::new(root);
    walker
        .max_depth(Some(max_depth))
        .follow_links(false)
        .hidden(true)
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            if name.starts_with('.') && name != ".github" {
                return false;
            }
            if entry.file_type().is_some_and(|t| t.is_dir()) && SKIP_DIRS.contains(&name.as_ref()) {
                return false;
            }
            let lower = name.to_ascii_lowercase();
            if lower.contains("credentials") || lower.contains("secret") {
                return false;
            }
            super::paths::reject_if_sensitive(entry.path()).is_ok()
        });

    for entry in walker.build().flatten() {
        if entry.depth() == 0 {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
        let components: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if components.is_empty() {
            continue;
        }
        if collected >= MAX_ENTRIES {
            truncated = true;
            break;
        }
        collected += 1;

        let mut cursor = &mut tree;
        for dir_part in &components[..components.len() - 1] {
            cursor = cursor.dirs.entry(dir_part.clone()).or_default();
        }
        let last = components.last().unwrap().clone();
        if is_dir {
            cursor.dirs.entry(last).or_default();
        } else {
            cursor.files.push(last);
        }
    }

    fn render_tree(node: &mut TreeNode, prefix: &str, out: &mut String) {
        for (dir_name, child) in &mut node.dirs {
            out.push_str(&format!("{}{}/\n", prefix, dir_name));
            render_tree(child, &format!("{}  ", prefix), out);
        }
        node.files.sort();
        for file_name in &node.files {
            out.push_str(&format!("{}{}\n", prefix, file_name));
        }
    }

    let mut out = String::new();
    let root_name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.to_string_lossy().into_owned());
    out.push_str(&format!("{}/\n", root_name));
    render_tree(&mut tree, "  ", &mut out);
    if truncated {
        out.push_str(&format!("[truncated at {} entries]\n", MAX_ENTRIES));
    }
    Ok(out)
}
