mod check;
mod edit;
mod env;
mod hook;
mod impact;
mod imports;
mod lang;
mod live;
mod overview;
mod script;
mod symbols;
mod target;
mod ui;
mod walk;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use rayon::prelude::*;

use lang::{Parsed, walk as walk_tree};
use symbols::{Symbol, collapse, truncate};
use walk::{display, source_files};

/// Token-efficient code understanding for Claude Code.
/// Languages: Rust, TypeScript/JavaScript, Python. Honours .gitignore.
#[derive(Parser)]
#[command(name = "ccp", version)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Repo map: every file with its definitions as one-line signatures
    /// prefixed by line number. Bodies and fields are left out.
    Map {
        /// Files or directories (default: .)
        paths: Vec<PathBuf>,
        /// Only public / exported symbols.
        #[arg(long = "pub")]
        public: bool,
        /// Add the first doc-comment line of each symbol.
        #[arg(long)]
        docs: bool,
        /// Stop after this many output lines (0 = no limit).
        #[arg(long, default_value_t = 400)]
        limit: usize,
        /// Include generated files ("do not edit" headers); skipped by default.
        #[arg(long)]
        generated: bool,
    },
    /// Every symbol in the given files, fields included, with line ranges
    /// and first doc line.
    Outline {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Only public / exported symbols.
        #[arg(long = "pub")]
        public: bool,
        /// Stop after this many output lines (0 = no limit).
        #[arg(long, default_value_t = 400)]
        limit: usize,
    },
    /// Print the source of symbols: `name`, `Type::method`, `Class.method`,
    /// or `file:line` for the innermost symbol around a line. Several
    /// targets are printed one after another.
    Show {
        #[arg(required = true, add = clap_complete::ArgValueCompleter::new(complete_symbol))]
        symbols: Vec<String>,
        /// Where to search (default: .)
        #[arg(long = "in", default_value = ".")]
        within: PathBuf,
        /// Print every match in full even when there are many, and whole
        /// file/directory outlines without cutting them off.
        #[arg(long)]
        all: bool,
    },
    /// Where an identifier is used, from the syntax tree (no hits in
    /// comments or strings). Definition lines are marked `def`. Several
    /// names are reported one after another.
    Refs {
        #[arg(required = true, add = clap_complete::ArgValueCompleter::new(complete_symbol))]
        names: Vec<String>,
        #[arg(long = "in", default_value = ".")]
        within: PathBuf,
        /// Stop after this many hits (0 = no limit).
        #[arg(long, default_value_t = 80)]
        limit: usize,
    },
    /// File dependencies. With FILE: what it imports and who imports it.
    /// Without: the whole project graph plus the most-imported files.
    Deps {
        file: Option<PathBuf>,
        /// Project root used for resolution (default: .)
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// List imported names on each edge of the whole-project graph.
        #[arg(long)]
        symbols: bool,
    },
    /// Project at a glance: git state, languages, layout, manifests, and every
    /// dotfile / config file with key names only (values are never shown).
    Overview {
        #[arg(default_value = ".")]
        root: PathBuf,
    },
    /// Manage .env files without seeing values: list, check, set (generated,
    /// stdin, or copied), rename, unset.
    Env {
        #[command(subcommand)]
        cmd: Option<EnvCmd>,
    },
    /// Replace a symbol (as `ccp show` prints it, docs included) or a line
    /// range `file:A-B` with code read from stdin. Refuses syntax-breaking edits.
    Replace {
        /// `Name`, `Type::method`, `file:line`, or `file:A-B`
        target: String,
        #[arg(long = "in", default_value = ".")]
        within: PathBuf,
        /// Write even if the result has new syntax errors.
        #[arg(long)]
        force: bool,
        /// Report what would change without writing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Apply an edit script from stdin: `@ <target> <op> [args]` headers
    /// (ops: end, start, after "m", before "m", replace "m", delete "m",
    /// sub "old" "new"), each followed by the new lines. All or nothing.
    Edit {
        #[arg(long = "in", default_value = ".")]
        within: PathBuf,
        /// Write even if the result has new syntax errors.
        #[arg(long)]
        force: bool,
        /// Print a diff instead of writing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Insert code from stdin before or after a symbol (blank line between).
    Insert {
        #[arg(long, conflicts_with = "before", required_unless_present = "before")]
        after: Option<String>,
        #[arg(long)]
        before: Option<String>,
        #[arg(long = "in", default_value = ".")]
        within: PathBuf,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Keep the codegraph live feed (~/.cache/ccp/live.json) updated with file
    /// changes and commits, whoever makes them. Runs until stopped.
    Watch {
        /// Seconds between scans.
        #[arg(long, default_value_t = 1.0)]
        interval: f64,
    },
    /// Name the work of this Claude session (or shell) in the live view, e.g.
    /// `ccp agent auth-review --task "check token refresh"`. No name: print it.
    Agent {
        name: Option<String>,
        /// What this agent is doing, shown in the live view.
        #[arg(long)]
        task: Option<String>,
        /// This agent is finished: it leaves the live view (and its name
        /// registration is dropped). Run it as the agent's last command.
        #[arg(long, conflicts_with_all = ["name", "task", "prune"])]
        done: bool,
        /// Clear agents idle for --idle minutes (default 2) from the view.
        #[arg(long, conflicts_with_all = ["name", "task"])]
        prune: bool,
        #[arg(long, default_value_t = 2.0, requires = "prune")]
        idle: f64,
    },
    /// Run the project's type checkers and linters (tsc, eslint, cargo
    /// clippy, ruff, mypy) and print each finding as one line with its source
    /// line, errors first.
    Check {
        /// Only findings under these files or directories.
        paths: Vec<PathBuf>,
        /// Only these tools (tsc, eslint, cargo, ruff, mypy); repeatable.
        #[arg(long = "tool")]
        #[arg(value_parser = ["tsc", "eslint", "cargo", "ruff", "mypy"])]
        tools: Vec<String>,
        /// Only findings in files changed since HEAD (plus untracked); errors elsewhere are still shown, since the change likely caused them.
        #[arg(long)]
        changed: bool,
        /// Findings to print; the rest are counted by code.
        #[arg(long, default_value_t = 40)]
        limit: usize,
        /// Also list warnings when there are errors.
        #[arg(long)]
        warnings: bool,
    },
    /// Clear the live view's history (activity) for this project, or --all.
    Clear {
        #[arg(long)]
        all: bool,
    },
    /// Serve the live view (built codegraph UI + feed) on localhost.
    Ui {
        /// Port (default 6001, or $CCP_UI_PORT; browsers refuse 6000).
        #[arg(long)]
        port: Option<u16>,
        /// Start it in the background unless something already listens there.
        #[arg(long)]
        ensure: bool,
    },
    /// Claude Code hooks: session-start, pre-tool, post-tool, or install /
    /// uninstall them in ~/.claude/settings.json.
    Hook { event: String },
}

#[derive(Subcommand)]
enum EnvCmd {
    /// Key names per file (default: every .env* here); `(empty)` marked.
    List { files: Vec<PathBuf> },
    /// Compare files: key x file matrix of set / empty / missing; equal values
    /// share a letter.
    Check { files: Vec<PathBuf> },
    /// Set KEY without the value passing through the terminal.
    Set {
        key: String,
        #[arg(long, default_value = ".env")]
        file: PathBuf,
        /// Generate: hex[:bytes] (default 32), sha256, sha512, base64[:bytes],
        /// base64url[:bytes], alnum[:chars], uuid
        #[arg(long = "gen", value_name = "SPEC", conflicts_with_all = ["stdin", "from"])]
        generate: Option<String>,
        /// Read the value from stdin.
        #[arg(long, conflicts_with = "from")]
        stdin: bool,
        /// Copy from another file: FILE:KEY
        #[arg(long)]
        from: Option<String>,
        /// Leave an existing non-empty value alone.
        #[arg(long)]
        if_missing: bool,
    },
    /// Rename a key, keeping its value.
    Rename {
        old: String,
        new: String,
        #[arg(long, default_value = ".env")]
        file: PathBuf,
    },
    /// Remove a key.
    Unset {
        key: String,
        #[arg(long, default_value = ".env")]
        file: PathBuf,
    },
}

fn main() {
    // Shell completion: `source <(COMPLETE=zsh ccp)` (bash, fish, ...).
    clap_complete::CompleteEnv::with_factory(<Cli as clap::CommandFactory>::command).complete();
    let cli = Cli::parse();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let name = args.first().cloned().unwrap_or_default();
    let result = match cli.cmd {
        Cmd::Map { paths, public, docs, limit, generated } => map(&paths, public, docs, limit, generated),
        Cmd::Outline { files, public, limit } => outline(&files, public).map(|o| cap_lines(o, limit, "--limit 0")),
        Cmd::Show { symbols, within, all } => each(&symbols, |s| show(s, &within, all)),
        Cmd::Refs { names, within, limit } => each(&names, |n| refs(n, &within, limit, names.len() > 1)),
        Cmd::Deps { file, root, symbols } => deps(file.as_deref(), &root, symbols),
        Cmd::Overview { root } => overview::overview(&root, is_generated),
        Cmd::Env { cmd } => env_cmd(cmd),
        Cmd::Replace { target, within, force, dry_run } => edit::read_stdin()
            .and_then(|code| edit::apply(edit::Place::Replace, &target, &within, &code, force, dry_run)),
        Cmd::Edit { within, force, dry_run } => edit::read_stdin().and_then(|s| script::run(&s, &within, force, dry_run)),
        Cmd::Insert { after, before, within, force, dry_run } => {
            let (place, target) = match (after, before) {
                (Some(a), _) => (edit::Place::After, a),
                (None, Some(b)) => (edit::Place::Before, b),
                (None, None) => unreachable!("clap requires one"),
            };
            edit::read_stdin().and_then(|code| edit::apply(place, &target, &within, &code, force, dry_run))
        }
        Cmd::Watch { interval } => live::watch(std::time::Duration::from_secs_f64(interval.max(0.2))),
        Cmd::Agent { done: true, .. } => hook::agent_done(),
        Cmd::Agent { prune: true, idle, .. } => live::prune((idle.max(0.0) * 60_000.0) as u64),
        Cmd::Agent { name, task, .. } => hook::agent(name, task),
        Cmd::Clear { all } => live::clear(all),
        Cmd::Check { paths, tools, changed, limit, warnings } => check::check(&paths, &tools, changed, limit, warnings),
        Cmd::Ui { port, ensure } => {
            let port = port.unwrap_or_else(ui::port);
            if ensure { ui::ensure(port).map(|u| format!("live view: {u}\n")) } else { ui::serve(port) }
        }
        Cmd::Hook { event } => match hook::hook(&event) {
            Ok(out) => Ok(out),
            // A failing hook must not get in Claude's way.
            Err(e) if !matches!(event.as_str(), "install" | "uninstall") => {
                eprintln!("ccp hook: {e:#}");
                Ok(String::new())
            }
            Err(e) => Err(e),
        },
    };
    match result {
        // A closed pipe (`ccp ... | head`) is not an error.
        Ok(out) => {
            use std::io::Write;
            let _ = std::io::stdout().lock().write_all(out.as_bytes());
            let _ = std::io::stdout().flush();
            // not activity: plumbing, pruning, and `ccp agent` asking for the name
            let quiet = matches!(name.as_str(), "hook" | "ui" | "watch" | "clear")
                || args.iter().any(|a| a == "--prune")
                || (name == "agent" && args.len() == 1);
            if !quiet {
                live::update(&name, &args[1..], out.len());
            }
        }
        Err(e) => {
            eprintln!("ccp: {e:#}");
            std::process::exit(1);
        }
    }
}

/// Parses `files` in parallel, keeping those whose source passes `keep`.
fn parse_all(files: &[PathBuf], keep: impl Fn(&str) -> bool + Sync) -> Vec<Parsed> {
    files
        .par_iter()
        .filter_map(|f| {
            let lang = lang::Lang::from_path(f)?;
            let source = std::fs::read_to_string(f).ok()?;
            if !keep(&source) {
                return None;
            }
            Parsed::from_source(f, lang, source)
        })
        .collect()
}

fn files_in(paths: &[PathBuf]) -> anyhow::Result<Vec<PathBuf>> {
    let default = [PathBuf::from(".")];
    let paths = if paths.is_empty() { &default[..] } else { paths };
    let mut files = Vec::new();
    for p in paths {
        if !p.exists() {
            bail!("no such file or directory: {}", p.display());
        }
        files.extend(source_files(p));
    }
    Ok(files)
}

/* ------------------------------------------------------------ */
/* MAP / OUTLINE                                                */
/* ------------------------------------------------------------ */

struct Render {
    public_only: bool,
    fields: bool,
    docs: bool,
    ranges: bool,
    /// Deepest nesting level printed (0 = top-level symbols only).
    max_depth: usize,
}

fn render(sym: &Symbol, depth: usize, r: &Render, out: &mut String) {
    if r.public_only && !sym.public {
        return;
    }
    if !r.fields && matches!(sym.kind, "field" | "var" | "const" | "inner") && depth > 0 {
        return;
    }
    let indent = "  ".repeat(depth + 1);
    let lines = if r.ranges && sym.end_line > sym.start_line {
        format!("{}-{}", sym.start_line, sym.end_line)
    } else {
        sym.start_line.to_string()
    };
    let _ = writeln!(out, "{indent}{lines} {}", sym.sig);
    if r.docs
        && let Some(doc) = &sym.doc {
            let _ = writeln!(out, "{indent}  // {doc}");
        }
    // Test modules: one line in the map, members in `outline`.
    let is_tests = sym.kind == "mod" && sym.name == "tests";
    if depth < r.max_depth && (!is_tests || r.fields) {
        for c in &sym.children {
            render(c, depth + 1, r, out);
        }
    }
}

/// `a, b, Type{m1, m2}`: names only, for the most compact map tier. A
/// type and its impl blocks merge into one entry.
fn names(syms: &[Symbol], public_only: bool) -> String {
    let mut order: Vec<&str> = Vec::new();
    let mut methods: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    // SCREAMING_CASE constants are detail, not structure.
    let is_constant = |s: &Symbol| {
        matches!(s.kind, "const" | "static" | "var")
            && s.name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    };
    for s in syms.iter().filter(|s| (!public_only || s.public) && !is_constant(s)) {
        if !methods.contains_key(s.name.as_str()) {
            order.push(&s.name);
        }
        let kids = methods.entry(&s.name).or_default();
        if s.name == "tests" {
            continue;
        }
        for c in &s.children {
            if c.kind == "method" && (!public_only || c.public) && !kids.contains(&c.name.as_str()) {
                kids.push(&c.name);
            }
        }
    }
    order
        .iter()
        .map(|n| match methods[n].as_slice() {
            [] => n.to_string(),
            kids => format!("{n}{{{}}}", kids.join(", ")),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Clone, Copy, PartialEq)]
enum Tier {
    Full,
    TopLevel,
    Names,
    Dirs,
}

/// Generated code (OpenAPI clients, protobuf, ...) announces itself near the top.
fn is_generated(source: &str) -> bool {
    let head: String = source.chars().take(500).collect::<String>().to_lowercase();
    ["do not edit", "@generated", "auto-generated", "autogenerated", "generated by", "generated using", "code generated"]
        .iter()
        .any(|m| head.contains(m))
}

struct Entry {
    name: String,
    lines: usize,
    syms: Vec<Symbol>,
}

/// Number of comma-separated items outside braces.
fn top_level_items(s: &str) -> usize {
    let mut depth = 0i32;
    1 + s.chars().filter(|c| {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        *c == ',' && depth == 0
    }).count()
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn dir_of(name: &str) -> String {
    Path::new(name).parent().map_or(String::new(), |d| d.display().to_string())
}

fn map(paths: &[PathBuf], public: bool, docs: bool, limit: usize, generated: bool) -> anyhow::Result<String> {
    let files = files_in(paths)?;
    let mut parsed = parse_all(&files, |_| true);
    parsed.sort_by(|a, b| a.path.cmp(&b.path));
    let all: Vec<(Entry, bool)> = parsed
        .par_iter()
        .map(|f| {
            let e = Entry { name: display(&f.path), lines: f.line_count(), syms: symbols::extract(f) };
            (e, is_generated(&f.source))
        })
        .collect();
    // Keep generated files only when asked, or when that is all there is.
    let keep_generated = generated || all.iter().all(|(_, g)| *g);
    let mut gen_entries = Vec::new();
    let mut entries = Vec::new();
    for (e, g) in all {
        if g && !keep_generated {
            gen_entries.push(e);
        } else {
            entries.push(e);
        }
    }

    // Degrade detail until the whole project fits in `limit` lines.
    let mut empty = Vec::new();
    let mut blocks = Vec::new();
    let mut tier = Tier::Full;
    for t in [Tier::Full, Tier::TopLevel, Tier::Names, Tier::Dirs] {
        tier = t;
        empty.clear();
        blocks = match t {
            Tier::Dirs => dir_blocks(&entries, public, 400),
            _ => file_blocks(&entries, t, public, docs, &mut empty),
        };
        let total: usize = blocks.iter().map(|b| b.lines().count()).sum();
        if limit == 0 || total <= limit {
            break;
        }
    }

    let mut out = String::new();
    match tier {
        Tier::Full => {}
        Tier::TopLevel => out.push_str("(large: top-level symbols only; map a subdirectory or file for members)\n"),
        Tier::Names => out.push_str("(large: names only, Type{methods}; map a subdirectory for signatures)\n"),
        Tier::Dirs => out.push_str("(very large: one line per directory, file{names}; map a subdirectory for more)\n"),
    }
    let mut used = 0;
    let mut truncated: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for block in &blocks {
        let n = block.lines().count();
        if limit > 0 && (!truncated.is_empty() || used + n > limit) {
            let name = block.split(" (").next().unwrap_or("");
            let e = truncated.entry(dir_of(name)).or_default();
            e.0 += 1;
            e.1 += n - 1;
            continue;
        }
        used += n;
        out.push_str(block);
    }
    if !empty.is_empty() {
        let _ = writeln!(out, "(no definitions: {})", truncate(empty.join(", "), 600));
    }
    if !gen_entries.is_empty() {
        // Generated code: its API surface in names only (services and their
        // methods, model names), one line per directory.
        let _ = writeln!(out, "generated code (do-not-edit headers; names only, --generated for signatures):");
        for b in dir_blocks(&gen_entries, public, 1200) {
            out.push_str(&b);
        }
    }
    if !truncated.is_empty() {
        let files: usize = truncated.values().map(|v| v.0).sum();
        let _ = writeln!(out, "… limit reached; {files} more entries by directory (map one, or raise --limit):");
        for (dir, (n, lines)) in coarsen(&truncated, 15) {
            let dir = if dir.is_empty() { ".".to_string() } else { dir };
            let _ = writeln!(out, "  {dir}/ {n} entries, {lines} lines");
        }
    }
    Ok(out)
}

fn file_blocks(entries: &[Entry], t: Tier, public: bool, docs: bool, empty: &mut Vec<String>) -> Vec<String> {
    let r = Render {
        public_only: public,
        fields: false,
        docs: docs && t == Tier::Full,
        ranges: false,
        max_depth: if t == Tier::Full { usize::MAX } else { 0 },
    };
    let mut blocks = Vec::new();
    for e in entries {
        let body = if t == Tier::Names {
            let n = names(&e.syms, public);
            if n.is_empty() { n } else { format!("  {}\n", truncate(n, 300)) }
        } else {
            let mut b = String::new();
            e.syms.iter().for_each(|s| render(s, 0, &r, &mut b));
            b
        };
        if body.is_empty() {
            empty.push(e.name.clone());
        } else {
            blocks.push(format!("{} ({}L)\n{body}", e.name, e.lines));
        }
    }
    blocks
}

/// One block per directory: `dir/ (N files, L lines)` and a line of
/// `stem{names}` items (just `Name` when a file defines only its namesake).
fn dir_blocks(entries: &[Entry], public: bool, max_chars: usize) -> Vec<String> {
    let mut dirs: BTreeMap<String, (usize, usize, Vec<String>)> = BTreeMap::new();
    for e in entries {
        let d = dirs.entry(dir_of(&e.name)).or_default();
        d.0 += 1;
        d.1 += e.lines;
        let n = names(&e.syms, public);
        if n.is_empty() {
            continue;
        }
        let stem = Path::new(&e.name).file_stem().and_then(|s| s.to_str()).unwrap_or("");
        // A file defining just its namesake (with members) needs no wrapper.
        let single = n.eq_ignore_ascii_case(stem) || (n.starts_with(&format!("{stem}{{")) && top_level_items(&n) == 1);
        d.2.push(if single { n } else { format!("{stem}{{{n}}}") });
    }
    dirs.into_iter()
        .map(|(dir, (files, lines, items))| {
            let dir = if dir.is_empty() { ".".to_string() } else { dir };
            let mut b = format!("{dir}/ ({files} file{}, {lines}L)\n", plural(files));
            if !items.is_empty() {
                let _ = writeln!(b, "  {}", truncate(items.join(", "), max_chars));
            }
            b
        })
        .collect()
}

/// Groups per-directory counts by the deepest path prefix that still gives
/// at most `max` groups.
fn coarsen(dirs: &BTreeMap<String, (usize, usize)>, max: usize) -> BTreeMap<String, (usize, usize)> {
    let deepest = dirs.keys().map(|d| d.split('/').count()).max().unwrap_or(1);
    let mut best = BTreeMap::new();
    for depth in 1..=deepest {
        let mut groups: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for (dir, (n, l)) in dirs {
            let key = dir.split('/').take(depth).collect::<Vec<_>>().join("/");
            let e = groups.entry(key).or_default();
            e.0 += n;
            e.1 += l;
        }
        if groups.len() > max && !best.is_empty() {
            break;
        }
        best = groups;
    }
    best
}

fn outline(files: &[PathBuf], public: bool) -> anyhow::Result<String> {
    let r = Render { public_only: public, fields: true, docs: true, ranges: true, max_depth: usize::MAX };
    let mut out = String::new();
    for f in files_in(files)? {
        let file = Parsed::load(&f).with_context(|| format!("cannot parse {}", f.display()))?;
        live::touch(&f, None);
        live::alternative_read(&f);
        let _ = writeln!(out, "{} ({}L)", display(&f), file.line_count());
        for s in symbols::extract(&file) {
            render(&s, 0, &r, &mut out);
        }
    }
    Ok(out)
}

/* ------------------------------------------------------------ */
/* SHOW                                                         */
/* ------------------------------------------------------------ */

/// Runs `f` on each target and concatenates the outputs in order; a target
/// that fails prints its error in place. Fails only if every target failed.
/// With one target this is exactly `f`.
fn each(items: &[String], f: impl Fn(&str) -> anyhow::Result<String>) -> anyhow::Result<String> {
    if let [one] = items {
        return f(one);
    }
    let mut out = String::new();
    let mut failed = Vec::new();
    for item in items {
        match f(item) {
            Ok(o) => out.push_str(&o),
            Err(e) => {
                let _ = writeln!(out, "ccp: {e:#}");
                failed.push(format!("{e:#}"));
            }
        }
    }
    if failed.len() == items.len() {
        bail!("{}", failed.join("\nccp: "));
    }
    Ok(out)
}

/// The first `limit` lines of `out` (0 = all) and a footer counting the rest.
fn cap_lines(out: String, limit: usize, how: &str) -> String {
    let total = out.lines().count();
    if limit == 0 || total <= limit {
        return out;
    }
    let mut kept: String = out.split_inclusive('\n').take(limit).collect();
    let _ = writeln!(kept, "… {} more lines (use {how})", total - limit);
    kept
}

/// Lines `show` prints of a file or directory outline before cutting off (`--all` prints
/// everything). Definitions are always printed whole.
const SHOW_LINES: usize = 400;
/// Definitions `show` lists when a name is ambiguous.
const SHOW_LIST: usize = 30;

fn show(query: &str, within: &Path, all: bool) -> anyhow::Result<String> {
    // a file or directory: its outline is what showing it means
    let as_path = Path::new(query);
    if as_path.exists() && !query.contains("::") {
        let files = if as_path.is_dir() { source_files(as_path) } else { vec![as_path.to_path_buf()] };
        let mut out = outline(&files, false)?;
        if as_path.is_dir() {
            out = format!("{query} is a directory; outline of its files:\n{out}");
        }
        return Ok(if all { out } else { cap_lines(out, SHOW_LINES, "--all, or ccp outline on fewer files") });
    }
    let hits = target::resolve(query, within)?;
    if hits.is_empty() {
        let last = query.rsplit([':', '.']).next().unwrap_or(query);
        bail!("no definition of `{query}` under {} (try `ccp refs {last}`)", within.display());
    }
    let mut out = String::new();
    if hits.len() > 3 && !all {
        let _ = writeln!(out, "{} definitions of `{query}`; narrow with Type::name, --in, or --all:", hits.len());
        for h in hits.iter().take(SHOW_LIST) {
            let _ = writeln!(out, "  {}:{} {} {}", display(&h.path), h.start_line, h.label, h.sig);
        }
        if hits.len() > SHOW_LIST {
            let _ = writeln!(out, "  … {} more (use --in DIR)", hits.len() - SHOW_LIST);
        }
        return Ok(out);
    }
    let mut read: Vec<&Path> = Vec::new();
    for h in &hits {
        let src = std::fs::read_to_string(&h.path)?;
        live::touch(&h.path, Some(&h.label));
        if !read.contains(&h.path.as_path()) {
            read.push(&h.path);
            live::alternative(src.len() as u64);
        }
        let _ = writeln!(out, "== {}:{}-{} {} ({})", display(&h.path), h.start_line, h.end_line, h.label, h.kind);
        out.push_str(&src[h.start..h.end]);
        out.push('\n');
    }
    // definitions are never cut: they were asked for by name, and `replace` takes them back whole
    Ok(out)
}

fn env_cmd(cmd: Option<EnvCmd>) -> anyhow::Result<String> {
    match cmd.unwrap_or(EnvCmd::List { files: Vec::new() }) {
        EnvCmd::List { files } => env::list(files),
        EnvCmd::Check { files } => env::check(files),
        EnvCmd::Set { key, file, generate, stdin, from, if_missing } => {
            let source = match (generate, stdin, from) {
                (Some(g), _, _) => env::Source::Generate(g),
                (_, true, _) => env::Source::Stdin,
                (_, _, Some(f)) => env::Source::From(f),
                _ => bail!("say where the value comes from: --gen SPEC, --stdin, or --from FILE:KEY"),
            };
            env::set(&file, &key, source, if_missing)
        }
        EnvCmd::Rename { old, new, file } => env::rename(&file, &old, &new),
        EnvCmd::Unset { key, file } => env::unset(&file, &key),
    }
}

/* ------------------------------------------------------------ */
/* REFS                                                         */
/* ------------------------------------------------------------ */

const IDENT_KINDS: &[&str] = &[
    "identifier",
    "type_identifier",
    "field_identifier",
    "property_identifier",
    "shorthand_property_identifier",
    "shorthand_property_identifier_pattern",
    "private_property_identifier",
    "primitive_type",
];

/// `named`: start the header with the name (when several are asked for).
fn refs(name: &str, within: &Path, limit: usize, named: bool) -> anyhow::Result<String> {
    let files = source_files(within);
    // `import.meta.env`, `process.env.X`, `"some text"`: not one identifier,
    // so match the text on each line instead.
    let textual = !name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$');
    let mut parsed = parse_all(&files, |src| src.contains(name));
    parsed.sort_by(|a, b| a.path.cmp(&b.path));

    let mut out = String::new();
    let mut total = 0;
    let mut files_hit = 0;
    for file in &parsed {
        let mut def_lines = Vec::new();
        collect_def_lines(&symbols::extract(file), name, &mut def_lines);

        let mut lines = std::collections::BTreeSet::new();
        if textual {
            for (i, l) in file.source.lines().enumerate() {
                if l.contains(name) {
                    lines.insert(i + 1);
                }
            }
        } else {
            walk_tree(file.root(), |n| {
                if n.child_count() == 0 && IDENT_KINDS.contains(&n.kind()) && file.text(n) == name {
                    lines.insert(n.start_position().row + 1);
                }
            });
        }
        if lines.is_empty() {
            continue;
        }
        files_hit += 1;
        live::touch(&file.path, Some(name));
        // The alternative: `grep -n name` over the same files.
        let path_len = display(&file.path).len() as u64;
        let grep: u64 = file
            .source
            .lines()
            .enumerate()
            .filter(|(_, l)| l.contains(name))
            .map(|(i, l)| path_len + (i + 1).to_string().len() as u64 + 3 + l.len() as u64)
            .sum();
        live::alternative(grep);
        let src_lines: Vec<&str> = file.source.lines().collect();
        let mut body = String::new();
        for l in &lines {
            total += 1;
            if limit > 0 && total > limit {
                continue;
            }
            let text = truncate(collapse(src_lines.get(l - 1).unwrap_or(&"")), 140);
            let mark = if def_lines.contains(l) { " def" } else { "" };
            let _ = writeln!(body, "  {l}{mark}: {text}");
        }
        if !body.is_empty() {
            let _ = writeln!(out, "{}", display(&file.path));
            out.push_str(&body);
        }
    }
    if total == 0 {
        let close = similar_identifiers(&files, name);
        let hint = if close.is_empty() { String::new() } else { format!("; did you mean: {}", close.join(", ")) };
        bail!("no references to `{name}` under {}{hint}", within.display());
    }
    let mut head = format!("{total} refs in {files_hit} file{}", if files_hit == 1 { "" } else { "s" });
    if named {
        head = format!("`{name}`: {head}");
    }
    if limit > 0 && total > limit {
        let _ = write!(head, " (first {limit} shown; use --in or --limit)");
        let _ = writeln!(out, "… {} more (use --in DIR or --limit 0)", total - limit);
    }
    Ok(format!("{head}\n{out}"))
}

fn collect_def_lines(syms: &[Symbol], name: &str, out: &mut Vec<usize>) {
    for s in syms {
        if s.name == name {
            out.push(s.name_line);
        }
        collect_def_lines(&s.children, name, out);
    }
}

/* ------------------------------------------------------------ */
/* DEPS                                                         */
/* ------------------------------------------------------------ */

fn deps(file: Option<&Path>, root: &Path, with_symbols: bool) -> anyhow::Result<String> {
    let files: Vec<PathBuf> = source_files(root)
        .into_iter()
        .filter_map(|f| f.canonicalize().ok())
        .collect();
    let project = imports::Project::new(root, &files);
    let rel = |p: &Path| -> String {
        p.strip_prefix(&project.root)
            .map(|r| r.display().to_string())
            .unwrap_or_else(|_| display(p))
    };
    let fmt_syms = |s: &[String]| -> String {
        if s.is_empty() { String::new() } else { format!(" {{{}}}", s.join(", ")) }
    };

    let mut out = String::new();
    match file {
        Some(file) => {
            let target = file.canonicalize().with_context(|| format!("no such file: {}", file.display()))?;
            let parsed = Parsed::load(&target).with_context(|| format!("cannot parse {}", file.display()))?;
            live::touch(&target, None);
            live::alternative_read(&target);
            let _ = writeln!(out, "{} imports:", rel(&target));
            for d in project.deps(&parsed) {
                let _ = writeln!(out, "  {}{}", rel(&d.target), fmt_syms(&d.symbols));
            }
            let key = prefilter_key(&target);
            let others: Vec<PathBuf> = files.iter().filter(|f| **f != target).cloned().collect();
            let parsed = parse_all(&others, |src| key.as_deref().is_none_or(|k| src.contains(k)));
            let mut users: Vec<(String, Vec<String>)> = parsed
                .par_iter()
                .filter_map(|p| {
                    let d = project.deps(p).into_iter().find(|d| d.target == target)?;
                    Some((rel(&p.path), d.symbols))
                })
                .collect();
            users.sort();
            let _ = writeln!(out, "imported by ({}):", users.len());
            for (u, s) in users {
                let _ = writeln!(out, "  {u}{}", fmt_syms(&s));
            }
        }
        None => {
            let parsed = parse_all(&files, |_| true);
            let mut graph: BTreeMap<String, Vec<(String, Vec<String>)>> = parsed
                .par_iter()
                .map(|p| {
                    let deps = project.deps(p).into_iter().map(|d| (rel(&d.target), d.symbols)).collect();
                    (rel(&p.path), deps)
                })
                .collect();
            let mut indeg: BTreeMap<&str, usize> = BTreeMap::new();
            for deps in graph.values() {
                for (t, _) in deps {
                    *indeg.entry(t.as_str()).or_default() += 1;
                }
            }
            let mut ranked: Vec<(&str, usize)> = indeg.into_iter().collect();
            ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            let _ = writeln!(out, "most imported:");
            for (f, n) in ranked.iter().take(10) {
                let _ = writeln!(out, "  {n:>3} {f}");
            }
            let _ = writeln!(out, "graph (file -> deps):");
            let mut isolated = Vec::new();
            for (f, deps) in std::mem::take(&mut graph) {
                if deps.is_empty() {
                    isolated.push(f);
                    continue;
                }
                let list: Vec<String> = deps
                    .iter()
                    .map(|(t, s)| if with_symbols { format!("{t}{}", fmt_syms(s)) } else { t.clone() })
                    .collect();
                let _ = writeln!(out, "  {f} -> {}", list.join(", "));
            }
            if !isolated.is_empty() {
                let _ = writeln!(out, "no project imports: {}", isolated.join(", "));
            }
        }
    }
    Ok(out)
}

/// A string every importer of `file` must contain, if there is a cheap one.
fn prefilter_key(file: &Path) -> Option<String> {
    let stem = file.file_stem()?.to_str()?;
    let stem = stem.strip_suffix(".d").unwrap_or(stem);
    match stem {
        "lib" | "main" => None,
        "mod" | "index" | "__init__" => file.parent()?.file_name()?.to_str().map(str::to_string),
        s => Some(s.to_string()),
    }
}

/// Identifiers in `files` that look like `name` (case, a letter or two off,
/// one containing the other), most used first. For "no references" hints.
fn similar_identifiers(files: &[PathBuf], name: &str) -> Vec<String> {
    let want = name.to_lowercase();
    if want.len() < 3 {
        return vec![];
    }
    let counts: BTreeMap<String, usize> = files
        .par_iter()
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .map(|src| {
            let mut m: BTreeMap<String, usize> = BTreeMap::new();
            for w in src.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')) {
                if w.len() < 3 || w == name || w.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                    continue;
                }
                let l = w.to_lowercase();
                let close = l == want
                    || (want.len() >= 4 && (l.contains(&want) || (l.len() >= 4 && want.contains(&l))))
                    || (l.len().abs_diff(want.len()) <= 2 && edit_distance(&l, &want) <= 2);
                if close {
                    *m.entry(w.to_string()).or_default() += 1;
                }
            }
            m
        })
        .reduce(BTreeMap::new, |mut a, b| {
            for (k, v) in b {
                *a.entry(k).or_default() += v;
            }
            a
        });
    let mut list: Vec<(String, usize)> = counts.into_iter().collect();
    // closest spelling first, then most used
    list.sort_by_key(|(k, n)| (edit_distance(&k.to_lowercase(), &want), std::cmp::Reverse(*n)));
    list.into_iter().take(6).map(|(k, _)| k).collect()
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            cur.push((prev[j] + usize::from(ca != *cb)).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Tab completion for symbol arguments: symbol names (and Type::method) of
/// the project under the cwd, or file paths once the word contains a '/'.
fn complete_symbol(current: &std::ffi::OsStr) -> Vec<clap_complete::CompletionCandidate> {
    use clap_complete::CompletionCandidate;
    let cur = current.to_string_lossy().to_string();
    if cur.contains('/') || cur.starts_with('.') {
        let (dir, _) = cur.rsplit_once('/').unwrap_or((".", &cur));
        let dir = if dir.is_empty() { "/" } else { dir };
        return std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                let full = if cur.contains('/') { format!("{dir}/{name}") } else { name };
                let full = if e.path().is_dir() { format!("{full}/") } else { full };
                full.starts_with(&cur).then(|| CompletionCandidate::new(full))
            })
            .collect();
    }
    let files = source_files(Path::new("."));
    let parsed = parse_all(&files, |src| cur.is_empty() || src.contains(cur.split("::").next().unwrap_or(&cur)));
    let mut names = std::collections::BTreeSet::new();
    for f in &parsed {
        for s in symbols::extract(f) {
            names.insert(s.name.clone());
            for c in &s.children {
                names.insert(format!("{}::{}", s.name, c.name));
            }
        }
    }
    names.into_iter().filter(|n| n.starts_with(&cur)).take(400).map(CompletionCandidate::new).collect()
}
