//! Impact hints after an edit: when a struct / class changed its fields or a
//! function changed its parameters, list the sites elsewhere that probably
//! need the same change (struct literals, call sites), so they are found
//! without a separate `ccp refs` + reading.
//!
//! Call [`report`] with the file's text before and after the edit; it returns
//! a few lines to append to the command's output, or `None`.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use tree_sitter::Node;

use crate::lang::{Lang, Parsed, walk};
use crate::symbols::{collapse, truncate};
use crate::walk::{display, source_files};

/// Site lines printed in total; the rest are counted.
const MAX_SITES: usize = 10;

/// Sites under `root` that probably need updating because the edit of `path`
/// (from `before` to `after`) changed a struct's fields or a function's
/// parameters. `after` is used for `path` itself, so this works before the
/// file is written (dry runs) as well as after. `None`: nothing structural
/// changed, or nothing else needs updating.
pub fn report(root: &Path, path: &Path, before: &str, after: &str) -> Option<String> {
    let lang = Lang::from_path(path)?;
    let old = Shapes::of(&Parsed::from_source(path, lang, before.to_string())?);
    let new = Shapes::of(&Parsed::from_source(path, lang, after.to_string())?);
    let changes = diff(&old, &new);
    if changes.is_empty() {
        return None;
    }
    let names: BTreeSet<&str> = changes.iter().map(|c| c.search_name()).collect();
    let files = scan(root, path, after, lang, &names);

    let mut out = String::new();
    let mut shown = 0;
    for c in &changes {
        let mut sites = Vec::new();
        for f in &files {
            c.sites(f, &mut sites);
        }
        if sites.is_empty() {
            continue;
        }
        let _ = writeln!(out, "may need updating: {} {} ({})", sites.len(), c.what(sites.len()), c.detail());
        let take = MAX_SITES.saturating_sub(shown).max(1).min(sites.len());
        for (file, line) in &sites[..take] {
            let text = file.source.lines().nth(line - 1).unwrap_or("");
            let _ = writeln!(out, "  {}:{line}  {}", display(&file.path), truncate(collapse(text), 120));
        }
        shown += take;
        if sites.len() > take {
            let _ = writeln!(out, "  … {} more", sites.len() - take);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Where to look for sites of an edit of `path`: the enclosing git
/// repository, else the outermost directory with a project manifest, else
/// the file's directory.
pub fn project_root(path: &Path) -> PathBuf {
    let abs = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let start = abs.parent().unwrap_or(Path::new(".")).to_path_buf();
    let mut manifest = None;
    for dir in start.ancestors() {
        if dir.join(".git").exists() {
            return dir.to_path_buf();
        }
        if ["Cargo.toml", "package.json", "pyproject.toml", "setup.py"].iter().any(|m| dir.join(m).is_file()) {
            manifest = Some(dir.to_path_buf());
        }
    }
    manifest.unwrap_or(start)
}

/* ------------------------------------------------------------ */
/* SHAPES: fields and parameters of one file                    */
/* ------------------------------------------------------------ */

#[derive(Debug, Clone, PartialEq)]
struct Fields {
    name: String,
    fields: Vec<String>,
    /// Fields without a default (Python dataclasses); all of them in Rust.
    required: usize,
}

#[derive(Debug, Clone, PartialEq)]
struct Func {
    name: String,
    /// impl type / class the function belongs to.
    owner: Option<String>,
    /// Explicit parameters, `self` / `cls` left out.
    params: Vec<String>,
    required: usize,
    variadic: bool,
    /// Called as `x.name(...)` (has `self`, or is a TS method).
    receiver: bool,
}

impl Func {
    fn key(&self) -> String {
        match &self.owner {
            Some(o) => format!("{o}::{}", self.name),
            None => self.name.clone(),
        }
    }
    fn accepts(&self, n: usize) -> bool {
        n >= self.required && (self.variadic || n <= self.params.len())
    }
}

#[derive(Default)]
struct Shapes {
    lang: Option<Lang>,
    fields: Vec<Fields>,
    funcs: Vec<Func>,
}

impl Shapes {
    fn of(file: &Parsed) -> Shapes {
        let mut s = Shapes { lang: Some(file.lang), ..Default::default() };
        walk(file.root(), |n| match file.lang {
            Lang::Rust => s.rust(file, n),
            Lang::Python => s.python(file, n),
            Lang::Ts | Lang::Tsx => s.ts(file, n),
        });
        s
    }

    fn rust(&mut self, file: &Parsed, n: Node) {
        match n.kind() {
            "struct_item" => {
                let (Some(name), Some(body)) = (n.child_by_field_name("name"), n.child_by_field_name("body")) else { return };
                if body.kind() != "field_declaration_list" {
                    return; // tuple / unit struct
                }
                let fields: Vec<String> = named(body)
                    .filter(|c| c.kind() == "field_declaration")
                    .filter_map(|c| c.child_by_field_name("name"))
                    .map(|c| file.text(c).to_string())
                    .collect();
                self.fields.push(Fields { name: file.text(name).into(), required: fields.len(), fields });
            }
            "function_item" | "function_signature_item" => {
                let (Some(name), Some(ps)) = (n.child_by_field_name("name"), n.child_by_field_name("parameters")) else { return };
                let mut receiver = false;
                let mut params = Vec::new();
                for p in named(ps) {
                    match p.kind() {
                        "self_parameter" => receiver = true,
                        "parameter" => params.push(field_text(file, p, "pattern")),
                        "variadic_parameter" => params.push("...".into()),
                        _ => {}
                    }
                }
                let owner = ancestor(n, &["impl_item", "trait_item"]).and_then(|a| {
                    let f = if a.kind() == "impl_item" { "type" } else { "name" };
                    a.child_by_field_name(f).map(|t| base_name(file.text(t)))
                });
                let required = params.len();
                self.funcs.push(Func { name: file.text(name).into(), owner, params, required, variadic: false, receiver });
            }
            _ => {}
        }
    }

    fn python(&mut self, file: &Parsed, n: Node) {
        match n.kind() {
            "class_definition" => {
                let (Some(name), Some(body)) = (n.child_by_field_name("name"), n.child_by_field_name("body")) else { return };
                // An explicit __init__ is handled as a function.
                let has_init = named(body).any(|c| {
                    let f = if c.kind() == "decorated_definition" { c.child_by_field_name("definition") } else { Some(c) };
                    f.is_some_and(|f| f.kind() == "function_definition" && field_text(file, f, "name") == "__init__")
                });
                // Annotated fields make the constructor only in these.
                let dataclass = n.parent().is_some_and(|d| d.kind() == "decorated_definition" && file.text(d).split(':').next().unwrap_or("").contains("dataclass"))
                    || n.child_by_field_name("superclasses").is_some_and(|b| {
                        ["NamedTuple", "BaseModel", "TypedDict", "Struct"].iter().any(|k| file.text(b).contains(k))
                    });
                if has_init || !dataclass {
                    return;
                }
                let mut fields = Vec::new();
                let mut required = 0;
                for st in named(body).filter(|c| c.kind() == "expression_statement") {
                    let Some(a) = st.named_child(0).filter(|a| a.kind() == "assignment") else { continue };
                    let Some(left) = a.child_by_field_name("left").filter(|l| l.kind() == "identifier") else { continue };
                    if a.child_by_field_name("type").is_none() {
                        continue; // plain class attribute, not a field
                    }
                    if a.child_by_field_name("right").is_none() {
                        required += 1;
                    }
                    fields.push(file.text(left).to_string());
                }
                if !fields.is_empty() {
                    self.fields.push(Fields { name: file.text(name).into(), fields, required });
                }
            }
            "function_definition" => {
                let (Some(name), Some(ps)) = (n.child_by_field_name("name"), n.child_by_field_name("parameters")) else { return };
                // Direct member of a class: function_definition < (decorated_definition <) block < class_definition.
                let mut up = n.parent();
                if up.is_some_and(|u| u.kind() == "decorated_definition") {
                    up = up.and_then(|u| u.parent());
                }
                let class = up.filter(|u| u.kind() == "block").and_then(|b| b.parent()).filter(|c| c.kind() == "class_definition");
                let owner = class.map(|c| field_text(file, c, "name"));
                let (mut params, mut required, mut variadic) = (Vec::new(), 0, false);
                for p in named(ps) {
                    let (pname, has_default) = match p.kind() {
                        "identifier" => (file.text(p).to_string(), false),
                        "typed_parameter" => (p.named_child(0).map_or(String::new(), |c| file.text(c).to_string()), false),
                        "default_parameter" | "typed_default_parameter" => (field_text(file, p, "name"), true),
                        "list_splat_pattern" | "dictionary_splat_pattern" => {
                            variadic = true;
                            continue;
                        }
                        _ => continue,
                    };
                    if !has_default {
                        required += 1;
                    }
                    params.push(pname);
                }
                let mut receiver = false;
                if owner.is_some() && params.first().is_some_and(|p| p == "self" || p == "cls") {
                    params.remove(0);
                    required -= 1;
                    receiver = true;
                }
                self.funcs.push(Func { name: file.text(name).into(), owner, params, required, variadic, receiver });
            }
            _ => {}
        }
    }

    fn ts(&mut self, file: &Parsed, n: Node) {
        let (name, ps, owner, receiver) = match n.kind() {
            "function_declaration" | "generator_function_declaration" => {
                (n.child_by_field_name("name"), n.child_by_field_name("parameters"), None, false)
            }
            "method_definition" => {
                let class = ancestor(n, &["class_declaration", "abstract_class_declaration", "class"])
                    .and_then(|c| c.child_by_field_name("name"))
                    .map(|c| file.text(c).to_string());
                let ctor = n.child_by_field_name("name").is_some_and(|c| file.text(c) == "constructor");
                (n.child_by_field_name("name"), n.child_by_field_name("parameters"), class, !ctor)
            }
            "variable_declarator" => {
                let Some(v) = n.child_by_field_name("value").filter(|v| matches!(v.kind(), "arrow_function" | "function_expression" | "function")) else {
                    return;
                };
                let ps = v.child_by_field_name("parameters").or_else(|| v.child_by_field_name("parameter"));
                (n.child_by_field_name("name"), ps, None, false)
            }
            _ => return,
        };
        let (Some(name), Some(ps)) = (name, ps) else { return };
        let (mut params, mut required, mut variadic) = (Vec::new(), 0, false);
        let list: Vec<Node> = if ps.kind() == "formal_parameters" { named(ps).collect() } else { vec![ps] };
        for p in list {
            let optional = match p.kind() {
                "required_parameter" => p.child_by_field_name("value").is_some(),
                "optional_parameter" | "assignment_pattern" => true,
                "rest_parameter" | "rest_pattern" => {
                    variadic = true;
                    continue;
                }
                "identifier" | "object_pattern" | "array_pattern" => false,
                _ => continue,
            };
            let text = p.child_by_field_name("pattern").or_else(|| p.child_by_field_name("left")).unwrap_or(p);
            params.push(collapse(file.text(text)));
            if !optional {
                required += 1;
            }
        }
        self.funcs.push(Func { name: file.text(name).into(), owner, params, required, variadic, receiver });
    }
}

fn named<'t>(n: Node<'t>) -> impl Iterator<Item = Node<'t>> {
    (0..n.named_child_count()).filter_map(move |i| n.named_child(i))
}

fn field_text(file: &Parsed, n: Node, field: &str) -> String {
    n.child_by_field_name(field).map_or(String::new(), |c| collapse(file.text(c)))
}

fn ancestor<'t>(n: Node<'t>, kinds: &[&str]) -> Option<Node<'t>> {
    let mut p = n.parent();
    while let Some(x) = p {
        if kinds.contains(&x.kind()) {
            return Some(x);
        }
        p = x.parent();
    }
    None
}

/// The type of the `impl` block around `n`: what `Self` means there.
fn impl_type(file: &Parsed, n: Node) -> Option<String> {
    ancestor(n, &["impl_item"]).and_then(|i| i.child_by_field_name("type")).map(|t| base_name(file.text(t)))
}

/// `a::Foo<T>` -> `Foo`.
fn base_name(ty: &str) -> String {
    let t = ty.split('<').next().unwrap_or(ty);
    t.rsplit("::").next().unwrap_or(t).trim().trim_start_matches('&').to_string()
}

/* ------------------------------------------------------------ */
/* CHANGES                                                      */
/* ------------------------------------------------------------ */

enum Change {
    Fields { old: Fields, new: Fields, lang: Lang },
    Params { old: Func, new: Func },
    Gone { old: Func },
}

fn diff(old: &Shapes, new: &Shapes) -> Vec<Change> {
    let Some(lang) = new.lang else { return Vec::new() };
    let mut out = Vec::new();
    for o in &old.fields {
        if let Some(n) = new.fields.iter().find(|n| n.name == o.name) {
            let set = |f: &Fields| f.fields.iter().cloned().collect::<BTreeSet<_>>();
            let changed = if lang == Lang::Rust { set(o) != set(n) } else { o.fields != n.fields || o.required != n.required };
            if changed {
                out.push(Change::Fields { old: o.clone(), new: n.clone(), lang });
            }
        }
    }
    for o in &old.funcs {
        let key = o.key();
        match new.funcs.iter().find(|n| n.key() == key) {
            Some(n) if n.params != o.params || n.required != o.required || n.variadic != o.variadic => {
                out.push(Change::Params { old: o.clone(), new: n.clone() })
            }
            Some(_) => {}
            None if !new.funcs.iter().any(|n| n.name == o.name) => out.push(Change::Gone { old: o.clone() }),
            None => {}
        }
    }
    out
}

type Site<'a> = (&'a Parsed, usize);

impl Change {
    /// The identifier every site contains.
    fn search_name(&self) -> &str {
        match self {
            Change::Fields { new, .. } => &new.name,
            Change::Params { new: f, .. } | Change::Gone { old: f, .. } => call_name(f),
        }
    }

    fn what(&self, n: usize) -> String {
        let s = if n == 1 { "" } else { "s" };
        match self {
            Change::Fields { new, lang: Lang::Rust, .. } => format!("struct literal{s} of {}", new.name),
            Change::Fields { new, .. } => format!("construction{s} of {}", new.name),
            Change::Params { new: f, .. } | Change::Gone { old: f, .. } => format!("call{s} of {}", f.key()),
        }
    }

    fn detail(&self) -> String {
        match self {
            Change::Fields { old, new, .. } => {
                let added: Vec<String> = new.fields.iter().filter(|f| !old.fields.contains(f)).map(|f| format!("+{f}")).collect();
                let removed: Vec<String> = old.fields.iter().filter(|f| !new.fields.contains(f)).map(|f| format!("-{f}")).collect();
                let d = [added, removed].concat().join(" ");
                if d.is_empty() { "fields reordered".into() } else { format!("fields {d}") }
            }
            Change::Params { old, new, .. } => format!("({}) -> ({})", old.params.join(", "), new.params.join(", ")),
            Change::Gone { .. } => "removed or renamed".into(),
        }
    }

    fn sites<'a>(&self, file: &'a Parsed, out: &mut Vec<Site<'a>>) {
        if !file.source.contains(self.search_name()) {
            return;
        }
        let mut lines = BTreeSet::new();
        walk(file.root(), |n| {
            if self.needs_update(file, n) {
                lines.insert(n.start_position().row + 1);
            }
        });
        out.extend(lines.into_iter().map(|l| (file, l)));
    }

    fn needs_update(&self, file: &Parsed, n: Node) -> bool {
        match self {
            Change::Fields { new, lang: Lang::Rust, .. } => rust_literal_outdated(file, n, new),
            Change::Fields { new, .. } => {
                let ctor = Func {
                    name: new.name.clone(),
                    owner: None,
                    params: new.fields.clone(),
                    required: new.required,
                    variadic: false,
                    receiver: false,
                };
                call_args(file, n, &ctor).is_some_and(|a| !a.fits(&ctor))
            }
            // A rename alone breaks only Python keyword arguments.
            Change::Params { new, .. } => call_args(file, n, new).is_some_and(|a| a.unknown || !a.fits(new)),
            Change::Gone { old, .. } => call_args(file, n, old).is_some(),
        }
    }
}

/// Name at call sites: the class for constructors.
fn call_name(f: &Func) -> &str {
    match (&f.owner, f.name.as_str()) {
        (Some(o), "__init__" | "constructor") => o,
        _ => &f.name,
    }
}

/// A Rust struct literal or pattern of `s` whose field set differs from the
/// new one and has no `..rest` (which keeps it compiling).
fn rust_literal_outdated(file: &Parsed, n: Node, s: &Fields) -> bool {
    let (body_field, item_kinds) = match n.kind() {
        "struct_expression" => ("body", ["field_initializer", "shorthand_field_initializer"]),
        "struct_pattern" => ("", ["field_pattern", "field_pattern"]),
        "identifier" if n.parent().is_some_and(|p| p.kind() == "token_tree") => return macro_literal_outdated(file, n, s),
        _ => return false,
    };
    let Some(ty) = n.child_by_field_name(if n.kind() == "struct_expression" { "name" } else { "type" }) else { return false };
    let mut ty_name = base_name(file.text(ty));
    if ty_name == "Self" {
        ty_name = impl_type(file, n).unwrap_or_default();
    }
    if ty_name != s.name {
        return false;
    }
    let body = if body_field.is_empty() { Some(n) } else { n.child_by_field_name(body_field) };
    let Some(body) = body else { return false };
    let mut have = BTreeSet::new();
    for c in named(body) {
        match c.kind() {
            "base_field_initializer" | "remaining_field_pattern" => return false,
            k if item_kinds.contains(&k) => {
                let name = c.child_by_field_name("field").or_else(|| c.child_by_field_name("name")).or_else(|| c.named_child(0));
                if let Some(name) = name {
                    have.insert(file.text(name).to_string());
                }
            }
            _ => {}
        }
    }
    have != s.fields.iter().cloned().collect()
}

/// `Name { a: 1, b }` inside a macro (`vec![...]`, `json!`...), where it is
/// only a token tree: fields are the identifiers starting each
/// comma-separated part.
fn macro_literal_outdated(file: &Parsed, n: Node, s: &Fields) -> bool {
    if file.text(n) != s.name || n.prev_sibling().is_some_and(|p| matches!(p.kind(), "struct" | "enum" | "::" | "impl" | "for")) {
        return false;
    }
    let Some(body) = n.next_sibling().filter(|b| b.kind() == "token_tree" && file.text(*b).starts_with('{')) else { return false };
    let mut have = BTreeSet::new();
    let mut at_start = true;
    for i in 0..body.child_count() {
        let Some(c) = body.child(i) else { continue };
        match c.kind() {
            ".." => return false,
            "," => at_start = true,
            "{" | "}" => {}
            "identifier" if at_start => {
                have.insert(file.text(c).to_string());
                at_start = false;
            }
            _ => at_start = false,
        }
    }
    have != s.fields.iter().cloned().collect()
}

struct Args {
    count: usize,
    keywords: Vec<String>,
    /// `*args` / `...xs` spread: the count is not known.
    unknown: bool,
}

impl Args {
    fn fits(&self, f: &Func) -> bool {
        f.accepts(self.count) && self.keywords.iter().all(|k| f.params.contains(k) || f.variadic)
    }
}

/// The arguments of `n` if it is a call of `f`.
fn call_args(file: &Parsed, n: Node, f: &Func) -> Option<Args> {
    let want = call_name(f);
    let ctor = want != f.name;
    let (callee, args) = match n.kind() {
        "call_expression" | "call" => (n.child_by_field_name("function")?, n.child_by_field_name("arguments")?),
        "new_expression" => (n.child_by_field_name("constructor")?, n.child_by_field_name("arguments")?),
        _ => return None,
    };
    let callee = if callee.kind() == "generic_function" { callee.child_by_field_name("function")? } else { callee };
    let mut ufcs = false;
    let ok = match callee.kind() {
        "identifier" => file.text(callee) == want && (f.owner.is_none() || ctor),
        "scoped_identifier" => {
            let path = callee.child_by_field_name("path").map(|p| base_name(file.text(p))).map(|p| {
                if p == "Self" { impl_type(file, n).unwrap_or(p) } else { p }
            });
            ufcs = f.receiver;
            field_text(file, callee, "name") == want
                && match &f.owner {
                    Some(o) => path.as_deref() == Some(o.as_str()),
                    None => true,
                }
        }
        "field_expression" => field_text(file, callee, "field") == want && f.receiver,
        // `obj.m()`, `module.f()`, `Cls.static_m()`, `module.Cls()`: all fine
        "attribute" => field_text(file, callee, "attribute") == want,
        "member_expression" => field_text(file, callee, "property") == want,
        _ => false,
    };
    if !ok {
        return None;
    }
    let mut a = Args { count: 0, keywords: Vec::new(), unknown: false };
    for c in named(args) {
        match c.kind() {
            "line_comment" | "block_comment" | "comment" => continue,
            "list_splat" | "dictionary_splat" | "spread_element" => a.unknown = true,
            "keyword_argument" => a.keywords.push(field_text(file, c, "name")),
            _ => {}
        }
        a.count += 1;
    }
    if ufcs {
        a.count = a.count.saturating_sub(1);
    }
    Some(a)
}

/* ------------------------------------------------------------ */
/* FILES                                                        */
/* ------------------------------------------------------------ */

/// Parsed files of the same language family under `root` that mention one
/// of `names`, with `after` standing in for `path`.
fn scan(root: &Path, path: &Path, after: &str, lang: Lang, names: &BTreeSet<&str>) -> Vec<Parsed> {
    let family = |l: Lang| if l == Lang::Tsx { Lang::Ts } else { l };
    let me = path.canonicalize().ok();
    let mut files = source_files(root);
    let edited_inside = files.iter().any(|f| f.canonicalize().ok() == me);
    if !edited_inside {
        files.push(path.to_path_buf());
    }
    let mut out: Vec<Parsed> = files
        .par_iter()
        .filter_map(|f| {
            let l = Lang::from_path(f)?;
            if family(l) != family(lang) {
                return None;
            }
            let source = if f.canonicalize().ok() == me { after.to_string() } else { std::fs::read_to_string(f).ok()? };
            if !names.iter().any(|n| source.contains(n)) {
                return None;
            }
            Parsed::from_source(f, l, source)
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ccp-impact-{}-{}", std::process::id(), files[0].0.replace(['/', '.'], "_")));
        let _ = std::fs::remove_dir_all(&dir);
        for (name, src) in files {
            let p = dir.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        }
        dir
    }

    /// Edit `files[0]` from its text to `after`, as `ccp replace` would.
    fn run(files: &[(&str, &str)], after: &str) -> Option<String> {
        let dir = project(files);
        let path = dir.join(files[0].0);
        let r = report(&dir, &path, files[0].1, after);
        std::fs::remove_dir_all(&dir).unwrap();
        r
    }

    #[test]
    fn rust_struct_field_added_lists_literals_but_not_rest_syntax() {
        let def = "pub struct SourceStatus {\n    pub ok: bool,\n}\n";
        let user = "fn a() -> SourceStatus {\n    SourceStatus { ok: true }\n}\n\
                    fn b() -> SourceStatus {\n    SourceStatus { ok: true, ..Default::default() }\n}\n\
                    fn c(s: &SourceStatus) -> bool { s.ok }\n\
                    impl SourceStatus { fn new() -> Self { Self { ok: false } } }\n\
                    fn d() { let _ = vec![SourceStatus { ok: true }];\n    let _ = vec![SourceStatus { ok: true, ..x }]; }\n";
        let after = "pub struct SourceStatus {\n    pub ok: bool,\n    pub err: Option<String>,\n}\n";
        let out = run(&[("src/status.rs", def), ("src/user.rs", user)], after).expect("hint");
        assert!(out.starts_with("may need updating: 3 struct literals of SourceStatus (fields +err)\n"), "{out}");
        assert!(out.contains("user.rs:9  fn d()") && !out.contains("user.rs:10"), "{out}");
        assert!(out.contains("user.rs:2  SourceStatus { ok: true }"), "{out}");
        assert!(out.contains("user.rs:8  impl SourceStatus"), "{out}");
        assert!(!out.contains("user.rs:5") && !out.contains("user.rs:6"), "{out}");
    }

    #[test]
    fn rust_fn_param_added_lists_calls_not_yet_updated() {
        let def = "pub fn load(path: &str) -> u8 { 0 }\nstruct S;\nimpl S {\n    fn get(&self, a: u8) -> u8 { a }\n}\n";
        let user = "struct T;\nimpl T { fn get() { Self::get(); } }\nfn main() {\n    load(\"a\");\n    crate::lib::load(\"b\");\n    load(\"c\", true);\n    S.get(1);\n}\n";
        let after = "pub fn load(path: &str, strict: bool) -> u8 { 0 }\nstruct S;\nimpl S {\n    fn get(&self, a: u8, b: u8) -> u8 { a }\n}\n";
        let out = run(&[("src/lib.rs", def), ("src/main.rs", user)], after).expect("hint");
        assert!(out.contains("may need updating: 2 calls of load ((path) -> (path, strict))"), "{out}");
        assert!(out.contains("main.rs:4  load(\"a\");") && out.contains("main.rs:5"), "{out}");
        assert!(!out.contains("main.rs:6") && !out.contains("main.rs:2"), "{out}");
        assert!(out.contains("1 call of S::get ((a) -> (a, b))") && out.contains("main.rs:7  S.get(1);"), "{out}");
    }

    #[test]
    fn python_def_and_dataclass() {
        let def = "from dataclasses import dataclass\n\n@dataclass\nclass Point:\n    x: int\n\n\ndef area(w, h=1):\n    return w * h\n";
        let user = "from geo import Point, area\nPoint(1)\narea(2)\narea(w=2, h=3)\n";
        let after = "from dataclasses import dataclass\n\n@dataclass\nclass Point:\n    x: int\n    y: int\n\n\ndef area(width, h=1):\n    return width * h\n";
        let out = run(&[("geo.py", def), ("use.py", user)], after).expect("hint");
        assert!(out.contains("1 construction of Point (fields +y)") && out.contains("use.py:2  Point(1)"), "{out}");
        // renamed parameter: only the keyword call breaks
        assert!(out.contains("1 call of area ((w, h) -> (width, h))") && out.contains("use.py:4"), "{out}");
        assert!(!out.contains("use.py:3"), "{out}");
    }

    #[test]
    fn ts_function_param_count() {
        let def = "export function greet(name: string) { return name; }\n";
        let user = "import { greet } from './a';\ngreet('x');\ngreet('x', 1);\n";
        let after = "export function greet(name: string, times: number) { return name; }\n";
        let out = run(&[("a.ts", def), ("b.ts", user)], after).expect("hint");
        assert!(out.contains("1 call of greet") && out.contains("b.ts:2"), "{out}");
    }

    #[test]
    fn no_structural_change_is_none() {
        let def = "pub struct A {\n    x: u8,\n}\nfn f(a: u8) -> u8 { a }\n";
        let user = "fn g() { let _ = A { x: 1 }; f(1); }\n";
        assert_eq!(run(&[("a.rs", def), ("b.rs", user)], "pub struct A {\n    x: u8, // doc\n}\nfn f(a: u8) -> u8 { a + 1 }\n"), None);
        // a field added but every literal already has it
        let after = "pub struct A {\n    x: u8,\n    y: u8,\n}\nfn f(a: u8) -> u8 { a }\n";
        let user2 = "fn g() { let _ = A { x: 1, y: 2 }; }\n";
        assert_eq!(run(&[("a.rs", def), ("b.rs", user2)], after), None);
    }
}
