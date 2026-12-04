//! File-to-file dependencies: which project files a file imports.
//! TS/JS resolution follows codegraph (../codegraph); Rust and Python added.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use tree_sitter::Node;

use crate::lang::{Lang, Parsed, walk};

/// One resolved dependency of a file.
#[derive(Debug, Clone)]
pub struct Dep {
    pub target: PathBuf,
    /// Names taken from the target (`*` for wildcard / namespace).
    pub symbols: Vec<String>,
}

/// Facts about the project needed for resolution.
pub struct Project {
    pub root: PathBuf,
    files: HashSet<PathBuf>,
    /// Rust crate name (underscored) -> crate root file (lib.rs).
    crates: HashMap<String, PathBuf>,
}

impl Project {
    /// `files` should be canonical paths.
    pub fn new(root: &Path, files: &[PathBuf]) -> Project {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let files: HashSet<PathBuf> = files.iter().cloned().collect();
        let mut crates = HashMap::new();
        let manifests: HashSet<PathBuf> = files
            .iter()
            .filter(|f| f.extension().is_some_and(|e| e == "rs"))
            .filter_map(|f| crate_dir(f))
            .collect();
        for dir in manifests {
            if let Some(name) = crate_name(&dir) {
                let lib = dir.join("src/lib.rs");
                if files.contains(&lib) {
                    crates.insert(name, lib);
                }
            }
        }
        Project { root, files, crates }
    }

    fn known(&self, p: &Path) -> Option<PathBuf> {
        // `Path` equality ignores `.` components, so return the stored,
        // normalised path rather than `p`.
        if let Some(f) = self.files.get(p) {
            return Some(f.clone());
        }
        let c = p.canonicalize().ok()?;
        self.files.contains(&c).then_some(c)
    }

    pub fn deps(&self, file: &Parsed) -> Vec<Dep> {
        let raw = match file.lang {
            Lang::Rust => self.rust_deps(file),
            Lang::Ts | Lang::Tsx => self.ts_deps(file),
            Lang::Python => self.py_deps(file),
        };
        // Merge by target, keep first-seen order of symbols.
        let mut merged: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
        for (target, symbols) in raw {
            if target == file.path {
                continue;
            }
            let entry = merged.entry(target).or_default();
            for s in symbols {
                if !entry.contains(&s) {
                    entry.push(s);
                }
            }
        }
        merged
            .into_iter()
            .map(|(target, symbols)| Dep { target, symbols })
            .collect()
    }

    /* -------------------------- TypeScript -------------------------- */

    fn ts_deps(&self, file: &Parsed) -> Vec<(PathBuf, Vec<String>)> {
        let mut out = Vec::new();
        walk(file.root(), |node| {
            let (spec, symbols) = match node.kind() {
                "import_statement" | "export_statement" => {
                    let Some(spec) = node
                        .child_by_field_name("source")
                        .and_then(|s| string_value(file, s))
                    else {
                        return;
                    };
                    (spec, ts_symbols(file, node))
                }
                "call_expression" => {
                    let Some(f) = node.child_by_field_name("function") else { return };
                    if !(f.kind() == "import" || file.text(f) == "require") {
                        return;
                    }
                    let Some(spec) = node
                        .child_by_field_name("arguments")
                        .and_then(|a| a.named_child(0))
                        .and_then(|a| string_value(file, a))
                    else {
                        return;
                    };
                    (spec, Vec::new())
                }
                _ => return,
            };
            if let Some(target) = self.resolve_ts(&file.path, &spec) {
                out.push((target, symbols));
            }
        });
        out
    }

    fn resolve_ts(&self, from: &Path, spec: &str) -> Option<PathBuf> {
        const EXTS: [&str; 6] = ["ts", "tsx", "d.ts", "js", "jsx", "mjs"];
        let bases: Vec<PathBuf> = if spec.starts_with('.') {
            vec![from.parent()?.join(spec)]
        } else {
            // Path aliases like `@/x`, `~/x` or a `src` baseUrl.
            let rest = spec
                .strip_prefix("@/")
                .or_else(|| spec.strip_prefix("~/"))
                .unwrap_or(spec);
            if !rest.contains('/') && rest == spec {
                return None; // bare package name
            }
            vec![self.root.join("src").join(rest), self.root.join(rest)]
        };
        for base in bases {
            let mut candidates = vec![base.clone()];
            // ESM style: `./foo.js` written for `foo.ts`.
            let s = base.to_string_lossy();
            if let Some(stem) = s.strip_suffix(".js").or_else(|| s.strip_suffix(".jsx")) {
                candidates.extend(EXTS.iter().map(|e| PathBuf::from(format!("{stem}.{e}"))));
            }
            candidates.extend(EXTS.iter().map(|e| PathBuf::from(format!("{s}.{e}"))));
            candidates.extend(EXTS.iter().map(|e| base.join(format!("index.{e}"))));
            if let Some(found) = candidates.iter().filter(|c| c.is_file()).find_map(|c| self.known(c)) {
                return Some(found);
            }
        }
        None
    }

    /* ----------------------------- Rust ----------------------------- */

    fn rust_deps(&self, file: &Parsed) -> Vec<(PathBuf, Vec<String>)> {
        let mut out = Vec::new();
        let here = rust_module_path(&file.path);
        walk(file.root(), |node| match node.kind() {
            "mod_item" if node.child_by_field_name("body").is_none() => {
                let Some(name) = node.child_by_field_name("name") else { return };
                let dir = rust_child_dir(&file.path);
                let name = file.text(name);
                for c in [dir.join(format!("{name}.rs")), dir.join(name).join("mod.rs")] {
                    if let Some(found) = self.known(&c) {
                        out.push((found, vec!["mod".to_string()]));
                        break;
                    }
                }
            }
            "use_declaration" => {
                let Some(arg) = node.child_by_field_name("argument") else { return };
                let mut paths = Vec::new();
                expand_use(file, arg, Vec::new(), &mut paths);
                for path in paths {
                    if let Some(dep) = self.resolve_rust(&here, &path) {
                        out.push(dep);
                    }
                }
            }
            _ => {}
        });
        out
    }

    fn resolve_rust(&self, here: &RustModule, path: &[String]) -> Option<(PathBuf, Vec<String>)> {
        let first = path.first()?.as_str();
        let (root_file, base, rest): (PathBuf, Vec<String>, &[String]) = match first {
            "crate" => (here.root.clone(), Vec::new(), &path[1..]),
            "self" => (here.root.clone(), here.path.clone(), &path[1..]),
            "super" => {
                let mut base = here.path.clone();
                let mut i = 0;
                while path.get(i).is_some_and(|s| s == "super") {
                    base.pop();
                    i += 1;
                }
                (here.root.clone(), base, &path[i..])
            }
            name if self.crates.contains_key(name) => {
                (self.crates[name].clone(), Vec::new(), &path[1..])
            }
            // 2018 relative path to a child module.
            _ => (here.root.clone(), here.path.clone(), path),
        };
        let relative = !matches!(first, "crate" | "self" | "super") && !self.crates.contains_key(first);
        // Longest module prefix that is a file of its own.
        for i in (0..=rest.len()).rev() {
            if relative && i == 0 {
                return None; // e.g. `use std::...`: nothing below us matched
            }
            let mut module = base.clone();
            module.extend_from_slice(&rest[..i]);
            if let Some(found) = rust_module_file(&root_file, &module).and_then(|f| self.known(&f)) {
                let symbol = rest.get(i).cloned().unwrap_or_else(|| "*".to_string());
                return Some((found, vec![symbol]));
            }
        }
        None
    }

    /* ---------------------------- Python ---------------------------- */

    fn py_deps(&self, file: &Parsed) -> Vec<(PathBuf, Vec<String>)> {
        let mut out = Vec::new();
        walk(file.root(), |node| match node.kind() {
            "import_statement" => {
                for name in node.children_by_field_name("name", &mut node.walk()) {
                    let dotted = match name.kind() {
                        "aliased_import" => name.child_by_field_name("name").map(|n| file.text(n)),
                        _ => Some(file.text(name)),
                    };
                    if let Some(found) = dotted.and_then(|d| self.resolve_py_abs(&file.path, d)) {
                        out.push((found, vec!["*".to_string()]));
                    }
                }
            }
            "import_from_statement" => {
                let Some(module) = node.child_by_field_name("module_name") else { return };
                let module = file.text(module);
                let names: Vec<String> = node
                    .children_by_field_name("name", &mut node.walk())
                    .map(|n| match n.kind() {
                        "aliased_import" => n
                            .child_by_field_name("name")
                            .map(|n| file.text(n).to_string())
                            .unwrap_or_default(),
                        _ => file.text(n).to_string(),
                    })
                    .collect();
                let base = self.resolve_py_module_dir(&file.path, module);
                let wildcard = names.is_empty();
                for name in &names {
                    // `from pkg import submodule`
                    let sub = base.as_ref().and_then(|(dir, _)| py_module_file(self, &dir.join(name.replace('.', "/"))));
                    match sub {
                        Some(found) => out.push((found, vec!["*".to_string()])),
                        None => {
                            if let Some((_, Some(f))) = &base {
                                out.push((f.clone(), vec![name.clone()]));
                            }
                        }
                    }
                }
                if wildcard
                    && let Some((_, Some(f))) = &base {
                        out.push((f.clone(), vec!["*".to_string()]));
                    }
            }
            _ => {}
        });
        out
    }

    /// For `from <module> import ...`: the module's path without extension
    /// and its file, if any.
    fn resolve_py_module_dir(&self, from: &Path, module: &str) -> Option<(PathBuf, Option<PathBuf>)> {
        if module.starts_with('.') {
            let dots = module.chars().take_while(|c| *c == '.').count();
            let mut dir = from.parent()?.to_path_buf();
            for _ in 1..dots {
                dir = dir.parent()?.to_path_buf();
            }
            let rest = &module[dots..];
            let p = if rest.is_empty() { dir } else { dir.join(rest.replace('.', "/")) };
            let file = py_module_file(self, &p);
            return Some((p, file));
        }
        for base in self.py_bases(from) {
            let p = base.join(module.replace('.', "/"));
            if let Some(f) = py_module_file(self, &p) {
                return Some((p, Some(f)));
            }
        }
        None
    }

    fn resolve_py_abs(&self, from: &Path, dotted: &str) -> Option<PathBuf> {
        self.py_bases(from)
            .into_iter()
            .find_map(|b| py_module_file(self, &b.join(dotted.replace('.', "/"))))
    }

    /// Import roots: project root, `src/`, and the directory above the
    /// file's top-level package.
    fn py_bases(&self, from: &Path) -> Vec<PathBuf> {
        let mut bases = vec![self.root.clone(), self.root.join("src")];
        let mut dir = from.parent();
        while let Some(d) = dir {
            if !d.join("__init__.py").is_file() {
                bases.push(d.to_path_buf());
                break;
            }
            dir = d.parent();
        }
        bases
    }
}

fn py_module_file(project: &Project, p: &Path) -> Option<PathBuf> {
    let s = p.to_string_lossy();
    [
        PathBuf::from(format!("{s}.py")),
        PathBuf::from(format!("{s}.pyi")),
        p.join("__init__.py"),
    ]
    .iter()
    .find_map(|c| project.known(c))
}

fn string_value(file: &Parsed, node: Node) -> Option<String> {
    if node.kind() != "string" {
        return None;
    }
    let t = file.text(node);
    t.get(1..t.len().checked_sub(1)?).map(str::to_string)
}

/// Names a TS import/export takes from its source, as exported there.
fn ts_symbols(file: &Parsed, node: Node) -> Vec<String> {
    let mut out = Vec::new();
    walk(node, |n| match n.kind() {
        "import_clause" => {
            for c in n.named_children(&mut n.walk()) {
                match c.kind() {
                    "identifier" => out.push("default".to_string()),
                    "namespace_import" => out.push("*".to_string()),
                    _ => {}
                }
            }
        }
        "import_specifier" | "export_specifier" => {
            if let Some(name) = n.child_by_field_name("name") {
                out.push(file.text(name).to_string());
            }
        }
        "namespace_export" => out.push("*".to_string()),
        "*" if n.parent().is_some_and(|p| p.kind() == "export_statement") => out.push("*".to_string()),
        _ => {}
    });
    out
}

/* ------------------------------------------------------------ */
/* RUST MODULE LAYOUT                                           */
/* ------------------------------------------------------------ */

pub struct RustModule {
    /// The crate root file this module belongs to (lib.rs, main.rs, ...).
    root: PathBuf,
    /// Module path below the crate root.
    path: Vec<String>,
}

fn crate_dir(file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .find(|d| d.join("Cargo.toml").is_file())
        .map(Path::to_path_buf)
}

fn crate_name(dir: &Path) -> Option<String> {
    let toml = std::fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    let mut in_package = false;
    for line in toml.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
        } else if in_package && line.starts_with("name") {
            let v = line.split_once('=')?.1.trim().trim_matches('"');
            return Some(v.replace('-', "_"));
        }
    }
    None
}

/// Where `file` sits in its crate's module tree.
fn rust_module_path(file: &Path) -> RustModule {
    let fallback = RustModule {
        root: file.to_path_buf(),
        path: Vec::new(),
    };
    let Some(dir) = crate_dir(file) else { return fallback };
    let src = dir.join("src");
    let Ok(rel) = file.strip_prefix(&src) else { return fallback };
    let mut parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.first().is_some_and(|p| p == "bin") {
        return fallback;
    }
    let last = parts.pop().unwrap_or_default();
    let stem = last.trim_end_matches(".rs");
    if parts.is_empty() && (stem == "lib" || stem == "main") {
        return fallback;
    }
    if stem != "mod" {
        parts.push(stem.to_string());
    }
    // `crate::` from a module of a binary-only crate means main.rs.
    let lib = src.join("lib.rs");
    let root = if lib.is_file() { lib } else { src.join("main.rs") };
    RustModule { root, path: parts }
}

/// The file defining `module` below `root_file`, if it is its own file.
fn rust_module_file(root_file: &Path, module: &[String]) -> Option<PathBuf> {
    if module.is_empty() {
        return Some(root_file.to_path_buf());
    }
    let mut dir = root_file.parent()?.to_path_buf();
    for m in &module[..module.len() - 1] {
        dir.push(m);
    }
    let last = module.last()?;
    [dir.join(format!("{last}.rs")), dir.join(last).join("mod.rs")]
        .into_iter()
        .find(|p| p.is_file())
}

/// Directory that holds the files of `mod x;` declared in `file`.
fn rust_child_dir(file: &Path) -> PathBuf {
    let parent = file.parent().unwrap_or(Path::new(".")).to_path_buf();
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let is_root = matches!(stem, "mod" | "lib" | "main")
        || rust_module_path(file).path.is_empty();
    if is_root { parent } else { parent.join(stem) }
}

/// `use a::{b, c::{d as e, *}}` -> [a,b], [a,c,d], [a,c,*].
fn expand_use(file: &Parsed, node: Node, prefix: Vec<String>, out: &mut Vec<Vec<String>>) {
    let segs = |n: Node| -> Vec<String> {
        file.text(n)
            .split("::")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    };
    match node.kind() {
        "use_as_clause" => {
            if let Some(p) = node.child_by_field_name("path") {
                expand_use(file, p, prefix, out);
            }
        }
        "scoped_use_list" => {
            let mut p = prefix;
            if let Some(path) = node.child_by_field_name("path") {
                p.extend(segs(path));
            }
            if let Some(list) = node.child_by_field_name("list") {
                expand_use(file, list, p, out);
            }
        }
        "use_list" => {
            for c in node.named_children(&mut node.walk()) {
                expand_use(file, c, prefix.clone(), out);
            }
        }
        "use_wildcard" => {
            let mut p = prefix;
            if let Some(path) = node.named_child(0) {
                p.extend(segs(path));
            }
            p.push("*".to_string());
            out.push(p);
        }
        "line_comment" | "block_comment" => {}
        _ => {
            let mut p = prefix;
            p.extend(segs(node));
            // `use foo::{self}` means the module itself.
            if p.last().is_some_and(|s| s == "self") && p.len() > 1 {
                p.pop();
            }
            out.push(p);
        }
    }
}
