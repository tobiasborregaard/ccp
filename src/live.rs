//! Live feed for the codegraph UI (../codegraph): after every ccp call, the
//! project graph (codegraph's `{root, nodes, edges}` format) and a log of
//! what was looked at or edited go to `~/.cache/ccp/live.json`.
//!
//! The graph is rebuilt only when the source files change (fingerprint of
//! paths, sizes and mtimes); otherwise only the activity log is appended.
//! Set `CCP_LIVE=0` to turn it off.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rayon::prelude::*;
use serde_json::{Value, json};

use crate::imports::Project;
use crate::lang::Parsed;
use crate::symbols;
use crate::walk::source_files;

const MAX_ACTIVITY: usize = 200;
const MAX_FILES: usize = 20_000;

/// Files (absolute) and symbols touched by the current command.
static TOUCHED: Mutex<Vec<(PathBuf, Option<String>, bool)>> = Mutex::new(Vec::new());

/// Bytes the usual alternative to this command would have put into the
/// conversation (reading the files whole, grep output, Read + Edit), for the
/// "tokens saved" estimate. Commands without a clear alternative add nothing.
static ALTERNATIVE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Code the current command inserted, as (file, first line, text): the live
/// view pops it up next to the file.
static SNIPPETS: Mutex<Vec<(PathBuf, usize, String)>> = Mutex::new(Vec::new());
/// A popup shows at most this many lines of this many characters, and a command at most `SNIP_MAX` popups.
const SNIP_LINES: usize = 12;
const SNIP_COLS: usize = 120;
const SNIP_MAX: usize = 4;

pub fn alternative(bytes: u64) {
    ALTERNATIVE.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
}

/// Size of `file`, as reading it whole would cost.
pub fn alternative_read(file: &Path) {
    alternative(std::fs::metadata(file).map_or(0, |m| m.len()));
}

/// Records that the command looked at `file` (and `symbol` in it).
pub fn touch(file: &Path, symbol: Option<&str>) {
    push(file, symbol, false);
}

/// Records that the command changed `file`.
pub fn edited(file: &Path, symbol: Option<&str>) {
    push(file, symbol, true);
}

/// Records code the command inserted into `file` at `line` (1-based), for the
/// live view's popup: trimmed to a few lines, secret-looking values hidden,
/// never for `.env` files.
pub fn inserted(file: &Path, line: usize, text: &str) {
    if file.file_name().is_some_and(|n| n.to_string_lossy().starts_with(".env")) {
        return;
    }
    let all: Vec<&str> = text.lines().collect();
    let first = all.iter().position(|l| !l.trim().is_empty()).unwrap_or(all.len());
    let last = all.iter().rposition(|l| !l.trim().is_empty()).map_or(first, |i| i + 1);
    let body = &all[first..last.max(first)];
    if body.is_empty() {
        return;
    }
    // the common indent goes: a popup is narrow
    let indent = body.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
    let mut lines: Vec<String> = body
        .iter()
        .take(SNIP_LINES)
        .map(|l| {
            let l = symbols::hide_secret_line(l.get(indent..).unwrap_or(l.trim_start()));
            if l.chars().count() > SNIP_COLS { format!("{}…", l.chars().take(SNIP_COLS).collect::<String>()) } else { l }
        })
        .collect();
    if body.len() > SNIP_LINES {
        lines.push(format!("… {} more lines", body.len() - SNIP_LINES));
    }
    let abs = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
    if let Ok(mut s) = SNIPPETS.lock() {
        s.push((abs, line + first, lines.join("\n")));
    }
}

fn push(file: &Path, symbol: Option<&str>, edit: bool) {
    let abs = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
    if let Ok(mut t) = TOUCHED.lock() {
        t.push((abs, symbol.map(str::to_string), edit));
    }
}

/// Who ran this command: `CCP_AGENT` when set (subagents name themselves),
/// else the Claude Code session, else `you` (a person at a shell).
pub fn agent() -> String {
    if let Some(a) = std::env::var("CCP_AGENT").ok().filter(|a| !a.trim().is_empty()) {
        return a.trim().chars().take(40).collect();
    }
    if let Some(name) = crate::hook::registered_name() {
        return name;
    }
    match std::env::var("CLAUDE_CODE_SESSION_ID") {
        Ok(id) if !id.is_empty() => format!("claude-{}", id.chars().take(6).collect::<String>()),
        _ => "you".to_string(),
    }
}

/// The feed of one project: `projects/<root with / as _>.json` next to
/// live.json, which always links to the most recently active project.
pub fn project_feed(root: &Path) -> Option<PathBuf> {
    let slug: String = root
        .display()
        .to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' })
        .collect();
    Some(live_path()?.parent()?.join("projects").join(format!("{slug}.json")))
}

pub fn live_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("ccp").join("live.json"))
}

/// The enclosing git repository, else a directory with a manifest.
fn project_root() -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?.canonicalize().ok()?;
    if let Some(git) = cwd.ancestors().find(|d| d.join(".git").exists()) {
        return Some(git.to_path_buf());
    }
    ["Cargo.toml", "package.json", "pyproject.toml"]
        .iter()
        .any(|m| cwd.join(m).is_file())
        .then_some(cwd)
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis())
}

/// Writes the live file. Errors are ignored: this must never break a command.
pub fn update(command: &str, args: &[String], printed: usize) {
    if std::env::var("CCP_LIVE").is_ok_and(|v| v == "0") {
        return;
    }
    let _ = try_update(command, args, printed);
}

/// `ccp watch`: records file and git changes every `interval` until killed.
pub fn watch(interval: std::time::Duration) -> anyhow::Result<String> {
    let root = project_root().ok_or_else(|| anyhow::anyhow!("not inside a project (git repo or manifest)"))?;
    let path = project_feed(&root).ok_or_else(|| anyhow::anyhow!("no cache directory"))?;
    eprintln!("ccp watch: {} -> {} (Ctrl-C to stop)", root.display(), path.display());
    loop {
        let _ = try_update("watch", &[], 0);
        std::thread::sleep(interval);
    }
}

/// Modification stamps of every source file, keyed by id.
fn stamps(root: &Path, files: &[PathBuf]) -> serde_json::Map<String, Value> {
    files
        .iter()
        .filter_map(|f| {
            let m = std::fs::metadata(f).ok()?;
            let t = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64;
            let id = f.strip_prefix(root).unwrap_or(f).display().to_string();
            Some((id, json!(format!("{t}:{}", m.len()))))
        })
        .collect()
}

fn git_head(root: &Path) -> Option<(String, String)> {
    let o = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["log", "-1", "--format=%h%x00%s"])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
    let (h, subject) = s.split_once('\0')?;
    Some((h.to_string(), subject.to_string()))
}

fn try_update(command: &str, args: &[String], printed: usize) -> Option<()> {
    let root = project_root()?;
    let path = project_feed(&root)?;
    std::fs::create_dir_all(path.parent()?).ok()?;
    // Several agents may run ccp at once: one writer per project at a time.
    let lock = std::fs::File::create(path.with_extension("lock")).ok()?;
    lock.lock().ok()?;
    let files: Vec<PathBuf> = source_files(&root).into_iter().filter_map(|f| f.canonicalize().ok()).collect();
    if files.len() > MAX_FILES {
        return None;
    }
    let stamps = stamps(&root, &files);
    let fingerprint = fingerprint(&stamps);
    let root_s = root.display().to_string();

    let previous: Option<Value> = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok());
    let same_project = previous.as_ref().is_some_and(|p| p["root"] == root_s.as_str());
    let prev = if same_project { previous } else { None };
    let reuse = prev.as_ref().is_some_and(|p| p["fingerprint"] == fingerprint.as_str());

    let mut activity: Vec<Value> = prev.as_ref().and_then(|p| p["activity"].as_array().cloned()).unwrap_or_default();
    let t = now_ms() as u64;

    let id = |p: &Path| p.strip_prefix(&root).unwrap_or(p).display().to_string();
    let touched = std::mem::take(&mut *TOUCHED.lock().ok()?);
    let snippets: Vec<Value> = std::mem::take(&mut *SNIPPETS.lock().ok()?)
        .into_iter()
        .filter(|s| s.0.starts_with(&root))
        .take(SNIP_MAX)
        .map(|(f, line, text)| json!({ "file": id(&f), "line": line, "text": text }))
        .collect();
    let own_edits: Vec<String> = touched.iter().filter(|t| t.2).map(|t| id(&t.0)).collect();

    // Repo events since the last call: file changes (whoever made them) and
    // commits. This command's own edits are reported with the command.
    if let Some(old) = prev.as_ref().and_then(|p| p["stamps"].as_object()) {
        let modified: Vec<&String> = stamps
            .iter()
            .filter(|(k, v)| old.get(*k).is_some_and(|o| o != *v) && !own_edits.contains(k))
            .map(|(k, _)| k)
            .collect();
        let added: Vec<&String> = stamps.keys().filter(|k| !old.contains_key(*k)).collect();
        let removed: Vec<&String> = old.keys().filter(|k| !stamps.contains_key(*k)).collect();
        if !(modified.is_empty() && added.is_empty() && removed.is_empty()) {
            activity.push(json!({ "t": t, "cmd": "fs", "args": format!("{} modified, {} added, {} removed", modified.len(), added.len(), removed.len()),
                "files": modified.iter().chain(&added).collect::<Vec<_>>(), "modified": modified, "added": added, "removed": removed, "symbols": [], "edited": [] }));
        }
    }
    let head = git_head(&root);
    if let (Some((h, subject)), Some(p)) = (&head, &prev)
        && p["head"].as_str().is_some_and(|old| old != h) {
            activity.push(json!({ "t": t, "cmd": "git", "args": format!("HEAD {h}: {subject}"), "files": [], "symbols": [], "edited": [] }));
        }

    let quiet = command == "watch";
    if !quiet {
        activity.push(json!({
            "t": t,
            "cmd": command,
            "args": args.join(" "),
            "files": touched.iter().filter(|t| t.0.starts_with(&root)).map(|t| id(&t.0)).collect::<Vec<_>>(),
            "symbols": touched.iter().filter_map(|t| t.1.clone()).collect::<Vec<_>>(),
            "edited": touched.iter().filter(|t| t.2 && t.0.starts_with(&root)).map(|t| id(&t.0)).collect::<Vec<_>>(),
            "agent": agent(),
            "printed": printed,
            "alternative": ALTERNATIVE.load(std::sync::atomic::Ordering::Relaxed),
            "snippets": snippets,
        }));
    }
    let head_changed = head.as_ref().map(|h| h.0.as_str()) != prev.as_ref().and_then(|p| p["head"].as_str());
    if quiet && reuse && !head_changed {
        return Some(()); // watch tick with nothing new
    }
    if activity.len() > MAX_ACTIVITY {
        activity.drain(..activity.len() - MAX_ACTIVITY);
    }

    let (nodes, edges) = match (&prev, reuse) {
        (Some(p), true) => (p["nodes"].clone(), p["edges"].clone()),
        _ => build_graph(&root, &files),
    };
    // Agents that finished (`ccp agent --done`) or were pruned: name -> time.
    // The view hides an agent until it acts again after that time.
    let mut done = prev.as_ref().and_then(|p| p["done"].as_object().cloned()).unwrap_or_default();
    if command == "agent" && args.iter().any(|a| a == "--done") {
        done.insert(agent(), json!(t));
    }
    let doc = json!({
        "root": root_s,
        "done": done,
        "updated": t,
        "fingerprint": fingerprint,
        "head": head.map(|h| h.0),
        "stamps": stamps,
        "nodes": nodes,
        "edges": edges,
        "activity": activity,
    });
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(&doc).ok()?).ok()?;
    std::fs::rename(&tmp, &path).ok()?;
    // live.json follows the most recently active project.
    let live = live_path()?;
    let rel = Path::new("projects").join(path.file_name()?);
    if std::fs::read_link(&live).ok().as_deref() != Some(rel.as_path()) {
        let tmp_link = live.with_extension("json.link-tmp");
        let _ = std::fs::remove_file(&tmp_link);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&rel, &tmp_link).ok()?;
        #[cfg(not(unix))]
        std::fs::copy(&path, &tmp_link).ok()?;
        std::fs::rename(&tmp_link, &live).ok()?;
    }
    drop(lock);
    Some(())
}

fn fingerprint(stamps: &serde_json::Map<String, Value>) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for (k, v) in stamps {
        k.hash(&mut h);
        v.as_str().hash(&mut h);
    }
    format!("{:016x}", h.finish())
}

/// codegraph's format: nodes `{id, path, exports}`, edges
/// `{source, target, kind, type_only, symbols}`.
fn build_graph(root: &Path, files: &[PathBuf]) -> (Value, Value) {
    let project = Project::new(root, files);
    let id = |p: &Path| p.strip_prefix(&project.root).unwrap_or(p).display().to_string();
    let parsed: Vec<Parsed> = files.par_iter().filter_map(|f| Parsed::load(f)).collect();
    let results: Vec<(Value, Vec<Value>)> = parsed
        .par_iter()
        .map(|p| {
            let exports: Vec<String> = symbols::extract(p)
                .into_iter()
                .filter(|s| s.public && s.kind != "impl")
                .map(|s| s.name)
                .collect();
            let node = json!({ "id": id(&p.path), "path": p.path.display().to_string(), "exports": exports });
            let edges = project
                .deps(p)
                .into_iter()
                .map(|d| {
                    let kind = if d.symbols.iter().any(|s| s == "mod") { "side-effect" } else { "import" };
                    let symbols: Vec<&String> = d.symbols.iter().filter(|s| *s != "mod").collect();
                    json!({ "source": id(&p.path), "target": id(&d.target), "kind": kind, "type_only": false, "symbols": symbols })
                })
                .collect();
            (node, edges)
        })
        .collect();
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for (n, e) in results {
        nodes.push(n);
        edges.extend(e);
    }
    nodes.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    (Value::Array(nodes), Value::Array(edges))
}

/// Empties the activity history of a feed (the graph stays). `feed` None:
/// the project around the current directory; with `all`, every project.
pub fn clear(all: bool) -> anyhow::Result<String> {
    let live = live_path().ok_or_else(|| anyhow::anyhow!("no cache directory"))?;
    let feeds: Vec<PathBuf> = if all {
        std::fs::read_dir(live.parent().unwrap().join("projects"))
            .map(|d| d.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")).collect())
            .unwrap_or_default()
    } else {
        let root = project_root().ok_or_else(|| anyhow::anyhow!("not inside a project (git repo or manifest)"))?;
        vec![project_feed(&root).ok_or_else(|| anyhow::anyhow!("no cache directory"))?]
    };
    let mut cleared = 0;
    for f in &feeds {
        if clear_feed(f).is_some() {
            cleared += 1;
        }
    }
    Ok(format!("cleared the history of {cleared} project feed{}\n", if cleared == 1 { "" } else { "s" }))
}

/// Clears the feed live.json points at (the live view's "clear" button).
pub fn clear_current() -> Option<()> {
    clear_feed(&live_path()?.canonicalize().ok()?)
}

fn clear_feed(path: &Path) -> Option<()> {
    let lock = std::fs::File::create(path.with_extension("lock")).ok()?;
    lock.lock().ok()?;
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    doc["activity"] = Value::Array(vec![]);
    doc["updated"] = json!(now_ms() as u64);
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string(&doc).ok()?).ok()?;
    std::fs::rename(&tmp, path).ok()?;
    Some(())
}

/// Marks agents idle for longer than `idle_ms` as done in a feed, so the
/// live view drops them. Returns their names.
fn prune_feed(path: &Path, idle_ms: u64) -> Option<Vec<String>> {
    let lock = std::fs::File::create(path.with_extension("lock")).ok()?;
    lock.lock().ok()?;
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let now = now_ms() as u64;
    let mut last: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    for a in doc["activity"].as_array()? {
        if let (Some(name), Some(t)) = (a["agent"].as_str(), a["t"].as_u64()) {
            last.insert(name.to_string(), t);
        }
    }
    let done = doc["done"].as_object().cloned().unwrap_or_default();
    let mut pruned = Vec::new();
    let mut new_done = done.clone();
    for (name, t) in last {
        let already = done.get(&name).and_then(Value::as_u64).is_some_and(|d| d >= t);
        if !already && now.saturating_sub(t) >= idle_ms {
            new_done.insert(name.clone(), json!(now));
            pruned.push(name);
        }
    }
    doc["done"] = Value::Object(new_done);
    doc["updated"] = json!(now);
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string(&doc).ok()?).ok()?;
    std::fs::rename(&tmp, path).ok()?;
    Some(pruned)
}

/// `ccp agent --prune`: idle agents of this project leave the live view.
pub fn prune(idle_ms: u64) -> anyhow::Result<String> {
    let root = project_root().ok_or_else(|| anyhow::anyhow!("not inside a project (git repo or manifest)"))?;
    let path = project_feed(&root).ok_or_else(|| anyhow::anyhow!("no cache directory"))?;
    let names = prune_feed(&path, idle_ms).ok_or_else(|| anyhow::anyhow!("no live feed for this project yet"))?;
    Ok(if names.is_empty() { "no idle agents\n".into() } else { format!("cleared {} idle agent(s): {}\n", names.len(), names.join(", ")) })
}

/// The live view's "clear idle" button: every agent not active right now.
pub fn prune_current() -> Option<Vec<String>> {
    prune_feed(&live_path()?.canonicalize().ok()?, 60_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserted_trims_caps_and_hides_secrets() {
        let f = Path::new("/nowhere/src/a.rs");
        let body: String = (0..15).map(|i| format!("let v{i} = {i};\n")).collect();
        inserted(f, 10, &format!("\n\n{body}\n"));
        inserted(f, 1, "const API_KEY: &str = \"sk-live-123\";\nlet token = \"abc\";\nlet n = 1;");
        inserted(Path::new("/nowhere/.env"), 1, "SECRET=hunter2");
        inserted(f, 1, "\n  \n");
        inserted(f, 5, "    if a {\n        b();\n    }");
        let s = std::mem::take(&mut *SNIPPETS.lock().unwrap());
        assert_eq!(s.len(), 3, "{s:?}");
        // leading blank lines move the start; 12 lines kept, then a count
        assert_eq!(s[0].1, 12);
        assert!(s[0].2.starts_with("let v0 = 0;") && s[0].2.ends_with("… 3 more lines"), "{}", s[0].2);
        assert_eq!(s[1].2, "const API_KEY: …\nlet token = …\nlet n = 1;");
        // the common indent goes, nested indent stays
        assert_eq!(s[2].2, "if a {\n    b();\n}");
    }
}
