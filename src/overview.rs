//! `ccp overview`: everything worth knowing about a project on one screen:
//! git state, languages, layout, manifests, and every dotfile / config file
//! with its key names but never its values.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::env::{EnvFile, is_env_name};
use crate::lang::Lang;
use crate::symbols::truncate;
use crate::walk::source_files;

/// Directories never worth listing (caches, vendored code, VCS internals).
const SKIP_DIRS: &[&str] = &[
    ".git", "node_modules", "target", "dist", "build", "__pycache__", ".venv", "venv",
    ".vite", ".next", ".nuxt", ".cache", ".turbo", ".parcel-cache", ".mypy_cache",
    ".pytest_cache", ".ruff_cache", ".tox", ".gradle", ".idea", "coverage", ".svelte-kit",
];

/// Version pins whose whole content is harmless and useful.
const SHOW_CONTENT: &[&str] = &[".nvmrc", ".node-version", ".python-version", ".ruby-version", ".tool-versions", "rust-toolchain"];

const IGNORE_LISTS: &[&str] = &[".gitignore", ".dockerignore", ".prettierignore", ".eslintignore", ".npmignore", ".gitattributes"];

const LOCKFILES: &[&str] = &["package-lock.json", "yarn.lock", "pnpm-lock.yaml", "Cargo.lock", "poetry.lock", "uv.lock", "Pipfile.lock", "bun.lockb", "composer.lock", "Gemfile.lock"];

const MANIFESTS: &[&str] = &["package.json", "Cargo.toml", "pyproject.toml", "requirements.txt", "go.mod"];

/// Keys listed per object level before `…+N`.
const MAX_KEYS: usize = 14;

pub fn overview(root: &Path, is_generated: impl Fn(&str) -> bool) -> anyhow::Result<String> {
    let mut out = String::new();
    let abs = root.canonicalize()?;
    let _ = writeln!(out, "project: {}", abs.display());
    git_summary(root, &mut out);

    // Languages and layout, from source files.
    let sources = source_files(root);
    let mut langs: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut dirs: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut generated: BTreeMap<String, usize> = BTreeMap::new();
    for f in &sources {
        let Ok(text) = std::fs::read_to_string(f) else { continue };
        let lines = text.lines().count();
        let rel = f.strip_prefix(root).unwrap_or(f);
        let dir = rel.parent().map(|d| d.components().take(2).collect::<PathBuf>()).unwrap_or_default();
        let dir = if dir.as_os_str().is_empty() { ".".into() } else { dir.display().to_string() };
        if is_generated(&text) {
            *generated.entry(dir).or_default() += 1;
            continue;
        }
        let lang = match Lang::from_path(f) {
            Some(Lang::Rust) => "Rust",
            Some(Lang::Ts) => "TypeScript",
            Some(Lang::Tsx) if f.extension().is_some_and(|e| e == "tsx") => "TSX",
            Some(Lang::Tsx) => "JavaScript",
            Some(Lang::Python) => "Python",
            None => continue,
        };
        let l = langs.entry(lang).or_default();
        l.0 += 1;
        l.1 += lines;
        let d = dirs.entry(dir).or_default();
        d.0 += 1;
        d.1 += lines;
    }
    let langs: Vec<String> = langs.iter().map(|(l, (f, n))| format!("{l} {f} files/{n}L")).collect();
    let _ = writeln!(out, "languages: {}", if langs.is_empty() { "none supported".into() } else { langs.join(", ") });
    if !generated.is_empty() {
        let g: Vec<String> = generated.iter().map(|(d, n)| format!("{d}/ {n}")).collect();
        let _ = writeln!(out, "generated code (files): {}", g.join(", "));
    }
    if !dirs.is_empty() {
        let _ = writeln!(out, "source layout (files, lines):");
        for (d, (f, n)) in &dirs {
            let _ = writeln!(out, "  {d}/ {f}, {n}L");
        }
    }

    // Config and dotfiles.
    let mut manifests = Vec::new();
    let mut configs = Vec::new();
    let mut dot_dirs: BTreeMap<String, usize> = BTreeMap::new();
    let mut lockfiles = Vec::new();
    let mut other_root = Vec::new();
    collect_files(root, root, 0, &mut |path, rel, depth| {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let in_dot_dir = rel.components().count() > 1
            && rel.components().next().is_some_and(|c| c.as_os_str().to_string_lossy().starts_with('.'));
        if LOCKFILES.contains(&name) {
            lockfiles.push(rel.display().to_string());
        } else if MANIFESTS.contains(&name) {
            manifests.push(path.to_path_buf());
        } else if in_dot_dir {
            // Big dot dirs (skills, caches) are summarised by their first two levels.
            let key: PathBuf = rel.components().take(2).collect();
            *dot_dirs.entry(key.display().to_string()).or_default() += 1;
            configs.push(path.to_path_buf());
        } else if name.starts_with('.') || is_config_name(name) && depth <= 1 {
            configs.push(path.to_path_buf());
        } else if depth == 0 && Lang::from_path(path).is_none() {
            other_root.push(name.to_string());
        }
    });

    if !manifests.is_empty() {
        let _ = writeln!(out, "manifests:");
        for m in &manifests {
            manifest(root, m, &mut out);
        }
    }

    // Dot dirs with many files are summarised instead of listed.
    let crowded: Vec<&String> = dot_dirs.iter().filter(|(_, n)| **n > 8).map(|(d, _)| d).collect();
    let _ = writeln!(out, "config & dotfiles (names only, values never shown):");
    for c in &configs {
        let rel = c.strip_prefix(root).unwrap_or(c);
        if crowded.iter().any(|d| rel.starts_with(d.as_str())) {
            continue;
        }
        let _ = writeln!(out, "  {}{}", rel.display(), describe(c));
    }
    for d in crowded {
        let _ = writeln!(out, "  {d}/ ({} files)", dot_dirs[d]);
    }
    if !lockfiles.is_empty() {
        let _ = writeln!(out, "lockfiles: {}", lockfiles.join(", "));
    }
    if !other_root.is_empty() {
        let _ = writeln!(out, "other root files: {}", other_root.join(", "));
    }
    let _ = writeln!(out, "next: `ccp map` for code, `ccp deps` for wiring, `ccp env check` for env files");
    Ok(out)
}

fn git_summary(root: &Path, out: &mut String) {
    let git = |args: &[&str]| -> Option<String> {
        let o = Command::new("git").arg("-C").arg(root).args(args).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let Some(branch) = git(&["rev-parse", "--abbrev-ref", "HEAD"]) else { return };
    let count = git(&["rev-list", "--count", "HEAD"]).unwrap_or_else(|| "0".into());
    let last = git(&["log", "-1", "--format=%h %cs %s"]).unwrap_or_default();
    let dirty = git(&["status", "--porcelain"]).map_or(0, |s| s.lines().count());
    let _ = writeln!(
        out,
        "git: {branch}, {count} commits, last {}{}",
        truncate(last, 90),
        if dirty > 0 { format!(", {dirty} uncommitted changes") } else { String::new() }
    );
}

fn is_config_name(name: &str) -> bool {
    let ext = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("");
    matches!(ext, "json" | "jsonc" | "yaml" | "yml" | "toml" | "ini" | "cfg" | "conf" | "env")
        || name.starts_with("Dockerfile")
        || name.starts_with("docker-compose")
        || name.starts_with("compose.")
        || name == "Makefile"
        || name == "Justfile"
}

/// Walks below `dir` visiting files, including hidden ones and ignored ones
/// (a .gitignored `.env` is exactly what we want to see), minus SKIP_DIRS.
fn collect_files(root: &Path, dir: &Path, depth: usize, f: &mut dyn FnMut(&Path, &Path, usize)) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = read.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
        if meta.is_dir() {
            if !SKIP_DIRS.contains(&name) && depth < 6 {
                collect_files(root, &p, depth + 1, f);
            }
        } else if meta.is_file() {
            let rel = p.strip_prefix(root).unwrap_or(&p).to_path_buf();
            f(&p, &rel, depth);
        }
    }
}

/// ` -> keys...` describing a config file without its values.
fn describe(path: &Path) -> String {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    if size > 5_000_000 {
        return format!(" ({} MB, not read)", size / 1_000_000);
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return format!(" (binary, {size} B)");
    };
    if is_env_name(name) || matches!(name, ".npmrc" | ".pypirc" | ".netrc" | ".yarnrc" | ".pgpass") {
        let env = EnvFile::parse(path, &text);
        let keys: Vec<String> = env
            .entries
            .iter()
            .map(|e| if e.value.is_empty() { format!("{}(empty)", e.key) } else { e.key.clone() })
            .collect();
        return format!(": {}", truncate(keys.join(", "), 600));
    }
    if SHOW_CONTENT.contains(&name) {
        return format!(": {}", truncate(text.split_whitespace().collect::<Vec<_>>().join(" "), 80));
    }
    if IGNORE_LISTS.contains(&name) {
        let pats: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
        return format!(": {}", truncate(pats.join(" "), 300));
    }
    let keys = match ext {
        "json" | "jsonc" | "code-snippets" | "code-workspace" => json_keys(&text),
        "yaml" | "yml" => Some(indent_keys(&text, ':')),
        "toml" => Some(toml_keys(&text)),
        "ini" | "cfg" | "conf" | "editorconfig" => Some(toml_keys(&text)),
        _ if name.starts_with(".prettierrc") || name.starts_with(".eslintrc") || name == ".babelrc" || name == ".swcrc" => {
            json_keys(&text).or_else(|| Some(indent_keys(&text, ':')))
        }
        _ if name == ".editorconfig" => Some(toml_keys(&text)),
        _ => None,
    };
    match keys {
        Some(k) if !k.is_empty() => format!(": {}", truncate(k, 500)),
        _ => format!(" ({size} B)"),
    }
}

/* ------------------------------------------------------------ */
/* KEY STRUCTURE, NO VALUES                                     */
/* ------------------------------------------------------------ */

fn json_keys(text: &str) -> Option<String> {
    let v: Value = serde_json::from_str(text).or_else(|_| serde_json::from_str(&strip_jsonc(text))).ok()?;
    Some(shape(&v, 2))
}

/// `a{b, c[3]}, d`: keys to `depth` levels; arrays show their length.
fn shape(v: &Value, depth: usize) -> String {
    match v {
        // Keys that are data (paths, sentences, ids) rather than a schema.
        Value::Object(map) if map.len() > 40 || map.keys().any(|k| k.contains(['/', ' ', '\\'])) && map.len() > 3 => {
            format!("{{{} data keys}}", map.len())
        }
        Value::Object(map) => {
            let mut parts: Vec<String> = map
                .iter()
                .take(MAX_KEYS)
                .map(|(k, child)| {
                    let inner = match child {
                        Value::Object(m) if depth > 1 && !m.is_empty() => format!("{{{}}}", shape(child, depth - 1)),
                        Value::Array(a) => format!("[{}]", a.len()),
                        _ => String::new(),
                    };
                    format!("{k}{inner}")
                })
                .collect();
            if map.len() > MAX_KEYS {
                parts.push(format!("…+{}", map.len() - MAX_KEYS));
            }
            parts.join(", ")
        }
        Value::Array(a) => format!("[{} items]", a.len()),
        _ => "(scalar)".to_string(),
    }
}

/// Drops `//` and `/* */` comments and trailing commas (tsconfig, VS Code).
fn strip_jsonc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    // Trailing commas.
    let mut cleaned = String::with_capacity(out.len());
    let bytes: Vec<char> = out.chars().collect();
    for (i, &c) in bytes.iter().enumerate() {
        if c == ',' {
            let next = bytes[i + 1..].iter().find(|c| !c.is_whitespace());
            if matches!(next, Some('}') | Some(']')) {
                continue;
            }
        }
        cleaned.push(c);
    }
    cleaned
}

/// YAML-ish: keys at the first two indentation levels, values dropped.
fn indent_keys(text: &str, sep: char) -> String {
    let mut top: Vec<(String, Vec<String>)> = Vec::new();
    let mut child_indent: Option<usize> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('-') {
            continue;
        }
        let Some((key, _)) = trimmed.split_once(sep) else { continue };
        let key = key.trim().trim_matches(['"', '\'']);
        if key.is_empty() || key.contains(' ') && !key.starts_with('"') {
            continue;
        }
        let indent = line.len() - trimmed.len();
        if indent == 0 {
            top.push((key.to_string(), Vec::new()));
            child_indent = None;
        } else if let Some(last) = top.last_mut() {
            let ci = *child_indent.get_or_insert(indent);
            if indent == ci && last.1.len() <= MAX_KEYS {
                last.1.push(key.to_string());
            }
        }
    }
    top.iter()
        .take(MAX_KEYS * 2)
        .map(|(k, kids)| {
            if kids.is_empty() {
                k.clone()
            } else {
                let more = if kids.len() > MAX_KEYS { ", …" } else { "" };
                format!("{k}{{{}{more}}}", kids.iter().take(MAX_KEYS).cloned().collect::<Vec<_>>().join(", "))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// TOML / INI: `[section]{keys}` and top-level keys, values dropped.
fn toml_keys(text: &str) -> String {
    let mut sections: Vec<(String, Vec<String>)> = vec![(String::new(), Vec::new())];
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') || line.starts_with(';') || line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            sections.push((line.trim_matches(['[', ']']).to_string(), Vec::new()));
        } else if let Some((k, _)) = line.split_once('=') {
            let k = k.trim();
            if !k.is_empty() && !k.contains(' ') {
                sections.last_mut().unwrap().1.push(k.to_string());
            }
        }
    }
    sections
        .iter()
        .filter(|(s, keys)| !s.is_empty() || !keys.is_empty())
        .map(|(s, keys)| {
            let k = keys.iter().take(MAX_KEYS).cloned().collect::<Vec<_>>().join(", ");
            if s.is_empty() { k } else if keys.is_empty() { format!("[{s}]") } else { format!("[{s}]{{{k}}}") }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/* ------------------------------------------------------------ */
/* MANIFESTS                                                    */
/* ------------------------------------------------------------ */

fn manifest(root: &Path, path: &Path, out: &mut String) {
    let rel = path.strip_prefix(root).unwrap_or(path).display().to_string();
    let Ok(text) = std::fs::read_to_string(path) else { return };
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    match name {
        "package.json" => {
            let Ok(v) = serde_json::from_str::<Value>(&text) else { return };
            let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let _ = writeln!(out, "  {rel}: {} {}{}", s("name"), s("version"), if s("type").is_empty() { String::new() } else { format!(" (type {})", s("type")) });
            if let Some(scripts) = v.get("scripts").and_then(Value::as_object) {
                let _ = writeln!(out, "    scripts:");
                for (k, cmd) in scripts {
                    let _ = writeln!(out, "      {k}: {}", truncate(cmd.as_str().unwrap_or("").to_string(), 120));
                }
            }
            for key in ["dependencies", "devDependencies", "peerDependencies"] {
                if let Some(deps) = v.get(key).and_then(Value::as_object) {
                    let list: Vec<String> = deps
                        .iter()
                        .map(|(d, ver)| format!("{d}@{}", ver.as_str().unwrap_or("?").trim_start_matches('^')))
                        .collect();
                    let _ = writeln!(out, "    {key} ({}): {}", list.len(), truncate(list.join(", "), 900));
                }
            }
        }
        "Cargo.toml" => {
            let mut section = String::new();
            let mut pkg = Vec::new();
            let mut deps: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for line in text.lines().map(str::trim) {
                if line.starts_with('[') {
                    section = line.trim_matches(['[', ']']).to_string();
                } else if let Some((k, v)) = line.split_once('=') {
                    let k = k.trim().to_string();
                    if section == "package" && matches!(k.as_str(), "name" | "version" | "edition") {
                        pkg.push(v.trim().trim_matches('"').to_string());
                    } else if section.ends_with("dependencies") || section == "workspace" {
                        deps.entry(section.clone()).or_default().push(if section == "workspace" { format!("{k}={}", collapse_toml(v)) } else { k });
                    }
                }
            }
            let _ = writeln!(out, "  {rel}: {}", pkg.join(" "));
            for (s, d) in deps {
                let _ = writeln!(out, "    [{s}] {}", truncate(d.join(", "), 600));
            }
        }
        "pyproject.toml" => {
            let _ = writeln!(out, "  {rel}: {}", truncate(toml_keys(&text), 400));
            let deps: Vec<&str> = text
                .lines()
                .map(str::trim)
                .filter(|l| l.starts_with('"') && l.ends_with("\","))
                .map(|l| l.trim_matches([',', '"']))
                .collect();
            if !deps.is_empty() {
                let _ = writeln!(out, "    deps: {}", truncate(deps.join(", "), 600));
            }
        }
        "requirements.txt" | "go.mod" => {
            let deps: Vec<&str> = text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('-') && *l != ")" && !l.starts_with("require ("))
                .collect();
            let _ = writeln!(out, "  {rel}: {}", truncate(deps.join(", "), 600));
        }
        _ => {}
    }
}

fn collapse_toml(v: &str) -> String {
    truncate(v.split_whitespace().collect::<Vec<_>>().join(" "), 120)
}
