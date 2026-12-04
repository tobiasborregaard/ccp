//! Definitions (functions, types, methods, ...) found in a parsed file.

use tree_sitter::Node;

use crate::lang::{Lang, Parsed};

const MAX_SIG: usize = 160;

#[derive(Debug, Clone)]
pub struct Symbol {
    pub name: String,
    /// fn, method, struct, class, field, ...
    pub kind: &'static str,
    /// Declaration head without the body, whitespace collapsed.
    pub sig: String,
    /// First line of the doc comment / docstring.
    pub doc: Option<String>,
    pub public: bool,
    /// 1-based, inclusive, of the definition itself.
    pub start_line: usize,
    pub end_line: usize,
    /// Line of the definition keyword (after decorators).
    pub name_line: usize,
    /// Byte range including attached docs, attributes and decorators.
    pub full_start: usize,
    pub full_end: usize,
    pub children: Vec<Symbol>,
}

pub fn extract(file: &Parsed) -> Vec<Symbol> {
    let mut out = Vec::new();
    let root = file.root();
    match file.lang {
        Lang::Rust => rust_items(file, root, &mut out),
        Lang::Ts | Lang::Tsx => ts_items(file, root, 0, &mut out),
        Lang::Python => py_items(file, root, 0, &mut out),
    }
    out
}

/* ------------------------------------------------------------ */
/* SHARED HELPERS                                               */
/* ------------------------------------------------------------ */

/// Text from the start of `node` to the start of its body (or the whole
/// node), on one line, trimmed of `{` / `:` and capped.
fn signature(file: &Parsed, start: usize, node: Node, body: Option<Node>) -> String {
    let end = match body {
        Some(b) if is_block(file, b) => b.start_byte(),
        _ => node.end_byte(),
    };
    let raw = &file.source[start..end.max(start)];
    let mut sig = collapse(raw);
    // Python: `def f(): # comment` before the block.
    if let Some(i) = sig.find(": #").filter(|_| file.lang == Lang::Python) {
        sig.truncate(i);
    }
    while let Some(s) = sig.strip_suffix(['{', ':', ';', ' ']) {
        sig = s.to_string();
    }
    truncate(sig, MAX_SIG)
}

/// Bodies we cut off: braces, Python blocks, class bodies.
fn is_block(file: &Parsed, body: Node) -> bool {
    body.kind() == "block" || file.text(body).starts_with('{')
}

pub fn collapse(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("( ", "(")
        .replace(", )", ")")
        .replace(",)", ")")
        .replace(" )", ")")
        .replace("< ", "<")
        .replace(",>", ">")
}

/// Names whose string values should not be printed in a map.
fn looks_secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "secret", "token", "password", "passwd", "pwd", "apikey", "api_key", "private",
        "credential", "access_key", "dsn", "conn_str", "connection_string",
    ]
    .iter()
    .any(|w| n.contains(w))
        || n.ends_with("key")
}

/// `const API_KEY = "..."` -> `const API_KEY = …` for secret-looking names
/// with string values: a map must not leak hard-coded credentials.
pub fn hide_secret(name: &str, sig: String) -> String {
    if !looks_secret(name) {
        return sig;
    }
    match sig.find(" = ") {
        Some(i) if sig[i..].contains(['"', '\'', '`']) => format!("{} = …", &sig[..i]),
        _ => sig,
    }
}

/// One source line with a secret-looking name assigned a string
/// (`API_KEY = "sk-…"`, `token: 'abc'`) -> its value hidden: `API_KEY = …`.
pub fn hide_secret_line(line: &str) -> String {
    let Some(i) = line.find(['=', ':']) else { return line.to_string() };
    let name = line[..i].trim_end().rsplit(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or("");
    if !name.is_empty() && looks_secret(name) && line[i..].contains(['"', '\'', '`']) {
        format!("{} …", &line[..=i])
    } else {
        line.to_string()
    }
}
pub fn truncate(s: String, max: usize) -> String {
    if s.chars().count() <= max {
        return s;
    }
    let mut t: String = s.chars().take(max - 1).collect();
    t.push('…');
    t
}

fn line(byte_node: Node) -> usize {
    byte_node.start_position().row + 1
}

fn end_line(node: Node) -> usize {
    node.end_position().row + 1
}

#[allow(clippy::too_many_arguments)]
fn make(
    file: &Parsed,
    outer: Node,
    node: Node,
    name: String,
    kind: &'static str,
    body: Option<Node>,
    public: bool,
    doc: Option<String>,
    full_start: usize,
) -> Symbol {
    Symbol {
        name,
        kind,
        sig: signature(file, node.start_byte(), node, body),
        doc,
        public,
        start_line: line(outer),
        end_line: end_line(outer),
        name_line: line(node),
        full_start,
        full_end: outer.end_byte(),
        children: Vec::new(),
    }
}

fn first_doc_line(raw: &str) -> Option<String> {
    raw.lines()
        .map(|l| {
            l.trim()
                .trim_start_matches("/**")
                .trim_start_matches("///")
                .trim_start_matches("//!")
                .trim_start_matches("/*!")
                .trim_end_matches("*/")
                .trim_start_matches('*')
                .trim()
        })
        .find(|l| !l.is_empty() && !l.starts_with('@'))
        .map(|l| truncate(l.to_string(), MAX_SIG))
}

/* ------------------------------------------------------------ */
/* RUST                                                         */
/* ------------------------------------------------------------ */

fn rust_items(file: &Parsed, container: Node, out: &mut Vec<Symbol>) {
    let mut cursor = container.walk();
    for node in container.named_children(&mut cursor) {
        let kind = match node.kind() {
            "function_item" | "function_signature_item" => "fn",
            "struct_item" => "struct",
            "enum_item" => "enum",
            "union_item" => "union",
            "trait_item" => "trait",
            "impl_item" => "impl",
            "mod_item" => "mod",
            "type_item" => "type",
            "const_item" => "const",
            "static_item" => "static",
            "macro_definition" => "macro",
            _ => continue,
        };
        let name = if kind == "impl" {
            node.child_by_field_name("type")
                .map(|t| base_type_name(file.text(t)))
                .unwrap_or_default()
        } else {
            node.child_by_field_name("name")
                .map(|n| file.text(n).to_string())
                .unwrap_or_default()
        };
        let body = node.child_by_field_name("body");
        if kind == "mod" && body.is_none() {
            continue; // `mod x;` is a dependency, see `ccp deps`
        }
        let public = kind == "impl"
            || node
                .named_children(&mut node.walk())
                .any(|c| c.kind() == "visibility_modifier");
        let (doc, full_start) = rust_doc(file, node);
        let mut sym = make(file, node, node, name, kind, body, public, doc, full_start);
        if matches!(kind, "const" | "static") {
            sym.sig = hide_secret(&sym.name, std::mem::take(&mut sym.sig));
        }
        if let (true, Some(v)) = (matches!(kind, "const" | "static"), node.child_by_field_name("value"))
            && sym.sig.len() > 80 {
                sym.sig = collapse(&file.source[node.start_byte()..v.start_byte()]) + " …";
            }
        if matches!(kind, "impl" | "trait" | "mod")
            && let Some(body) = body {
                rust_items(file, body, &mut sym.children);
                for child in &mut sym.children {
                    if child.kind == "fn" && kind != "mod" {
                        child.kind = "method";
                    }
                    // Trait and trait-impl members are as visible as the item.
                    if kind == "trait" || (kind == "impl" && sym.sig.contains(" for ")) {
                        child.public = true;
                    }
                }
            }
        out.push(sym);
    }
}

/// `Foo<T>` -> `Foo`, `&mut a::Bar` -> `Bar`.
fn base_type_name(ty: &str) -> String {
    let ty = ty.split('<').next().unwrap_or(ty);
    let ty = ty.rsplit("::").next().unwrap_or(ty);
    ty.trim_start_matches(['&', '*', ' '])
        .trim_start_matches("mut ")
        .trim_start_matches("dyn ")
        .trim()
        .to_string()
}

/// Doc comment above an item, and where the item's attributes/docs start.
fn rust_doc(file: &Parsed, node: Node) -> (Option<String>, usize) {
    let mut start = node.start_byte();
    let mut doc_lines: Vec<&str> = Vec::new();
    let mut prev = node.prev_named_sibling();
    while let Some(p) = prev {
        let text = file.text(p);
        let is_doc = matches!(p.kind(), "line_comment" | "block_comment")
            && (text.starts_with("///") || text.starts_with("/**"));
        if !(is_doc || p.kind() == "attribute_item") {
            break;
        }
        // Must be directly attached (no blank line in between).
        if p.end_position().row + 1 < line_of_byte(file, start) - 1 {
            break;
        }
        if is_doc {
            doc_lines.push(text);
        }
        start = p.start_byte();
        prev = p.prev_named_sibling();
    }
    doc_lines.reverse();
    (first_doc_line(&doc_lines.join("\n")), start)
}

fn line_of_byte(file: &Parsed, byte: usize) -> usize {
    file.source[..byte].matches('\n').count() + 1
}

/* ------------------------------------------------------------ */
/* TYPESCRIPT / JAVASCRIPT                                      */
/* ------------------------------------------------------------ */

fn ts_items(file: &Parsed, container: Node, depth: usize, out: &mut Vec<Symbol>) {
    let mut cursor = container.walk();
    for node in container.named_children(&mut cursor) {
        if node.kind() == "export_statement" {
            let (doc, full_start) = ts_doc(file, node);
            if let Some(decl) = node.child_by_field_name("declaration") {
                ts_decl(file, node, decl, depth, true, doc, full_start, out);
            } else if let Some(value) = node.child_by_field_name("value") {
                // export default <expr>
                let kind = match value.kind() {
                    "class" => "class",
                    "function_expression" | "arrow_function" | "function" => "fn",
                    _ => continue,
                };
                let body = value.child_by_field_name("body");
                let mut sym = make(
                    file,
                    node,
                    node,
                    "default".to_string(),
                    kind,
                    body,
                    true,
                    doc,
                    full_start,
                );
                if kind == "class"
                    && let Some(body) = body {
                        ts_members(file, body, &mut sym.children);
                    }
                out.push(sym);
            } else {
                // `export default Foo;` style: mark Foo public if already seen.
                for d in node.named_children(&mut node.walk()) {
                    if d.kind() == "identifier" {
                        let name = file.text(d);
                        out.iter_mut()
                            .filter(|s| s.name == name)
                            .for_each(|s| s.public = true);
                    }
                }
            }
        } else {
            let (doc, full_start) = ts_doc(file, node);
            ts_decl(file, node, node, depth, false, doc, full_start, out);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn ts_decl(
    file: &Parsed,
    outer: Node,
    node: Node,
    depth: usize,
    exported: bool,
    doc: Option<String>,
    full_start: usize,
    out: &mut Vec<Symbol>,
) {
    let kind = match node.kind() {
        "function_declaration" | "generator_function_declaration" | "function_signature" => "fn",
        "class_declaration" | "abstract_class_declaration" => "class",
        "interface_declaration" => "interface",
        "type_alias_declaration" => "type",
        "enum_declaration" => "enum",
        "internal_module" | "module" => "namespace",
        "lexical_declaration" | "variable_declaration" => {
            ts_variables(file, outer, node, depth, exported, doc, full_start, out);
            return;
        }
        "ambient_declaration" => {
            for inner in node.named_children(&mut node.walk()) {
                ts_decl(file, outer, inner, depth, exported, doc.clone(), full_start, out);
            }
            return;
        }
        _ => return,
    };
    let Some(name) = node.child_by_field_name("name") else { return };
    let name_text = file.text(name).trim_matches(['"', '\'']).to_string();
    let body = node.child_by_field_name("body");
    // `type X = {...}` keeps its shape in the signature only when short.
    let sig_body = if kind == "type" { None } else { body };
    let mut sym = make(
        file,
        outer,
        node,
        name_text,
        kind,
        sig_body,
        exported,
        doc,
        full_start,
    );
    // Long object types: list member names only (`ccp outline` has them all).
    if kind == "type" && sym.sig.len() > 80
        && let Some(v) = node.child_by_field_name("value").filter(|v| v.kind() == "object_type") {
            let names: Vec<&str> = v
                .named_children(&mut v.walk())
                .filter_map(|m| m.child_by_field_name("name"))
                .map(|n| file.text(n))
                .collect();
            let head = collapse(&file.source[node.start_byte()..v.start_byte()]);
            sym.sig = truncate(format!("{head} {{ {} }}", names.join(", ")), MAX_SIG);
        }
    if let Some(body) = body {
        match kind {
            "class" | "interface" => ts_members(file, body, &mut sym.children),
            "namespace" => ts_items(file, body, depth + 1, &mut sym.children),
            "fn" => ts_inner(file, body, &mut sym.children),
            _ => {}
        }
    }
    out.push(sym);
}

#[allow(clippy::too_many_arguments)]
fn ts_variables(
    file: &Parsed,
    outer: Node,
    decl: Node,
    depth: usize,
    exported: bool,
    doc: Option<String>,
    full_start: usize,
    out: &mut Vec<Symbol>,
) {
    for d in decl.named_children(&mut decl.walk()) {
        if d.kind() != "variable_declarator" {
            continue;
        }
        let Some(name) = d.child_by_field_name("name") else { continue };
        if name.kind() != "identifier" {
            continue; // destructuring: `const { a, b } = ...`
        }
        let value = d.child_by_field_name("value");
        let is_fn = value.is_some_and(|v| {
            matches!(
                v.kind(),
                "arrow_function" | "function_expression" | "function" | "generator_function"
            )
        });
        // Only module-level plain values are worth listing.
        if !is_fn && depth > 0 {
            continue;
        }
        let keyword = file.text(decl).split_whitespace().next().unwrap_or("const");
        let head = &file.source[d.start_byte()..value.map_or(d.end_byte(), |v| v.start_byte())];
        let tail = match value {
            Some(v) if is_fn => {
                let body = v.child_by_field_name("body");
                let end = body.map_or(v.end_byte(), |b| b.start_byte());
                file.source[v.start_byte()..end].to_string()
            }
            Some(v) => {
                let t = collapse(file.text(v));
                if t.len() <= 40 { t } else { "…".to_string() }
            }
            None => String::new(),
        };
        let sig = truncate(collapse(&format!("{keyword} {head}{tail}")), MAX_SIG);
        let sig = if is_fn { sig } else { hide_secret(file.text(name), sig) };
        let mut children = Vec::new();
        if let Some(body) = value.filter(|_| is_fn).and_then(|v| v.child_by_field_name("body")) {
            ts_inner(file, body, &mut children);
        }
        out.push(Symbol {
            name: file.text(name).to_string(),
            kind: if is_fn { "fn" } else { "const" },
            sig: sig.trim_end_matches(['{', ' ']).to_string(),
            doc: doc.clone(),
            public: exported,
            start_line: line(outer),
            end_line: end_line(outer),
            name_line: line(d),
            full_start,
            full_end: outer.end_byte(),
            children,
        });
    }
}

fn ts_members(file: &Parsed, body: Node, out: &mut Vec<Symbol>) {
    for m in body.named_children(&mut body.walk()) {
        let kind = match m.kind() {
            "method_definition" | "method_signature" | "abstract_method_signature" => "method",
            "public_field_definition" | "property_signature" | "field_definition" => "field",
            _ => continue,
        };
        let Some(name) = m
            .child_by_field_name("name")
            .or_else(|| m.child_by_field_name("property"))
        else {
            continue;
        };
        let private = file.text(name).starts_with('#')
            || m.named_children(&mut m.walk()).any(|c| {
                c.kind() == "accessibility_modifier" && file.text(c) != "public"
            });
        let (doc, full_start) = ts_doc(file, m);
        let body = m.child_by_field_name("body");
        let mut sym = make(
            file,
            m,
            m,
            file.text(name).to_string(),
            kind,
            body,
            !private,
            doc,
            full_start,
        );
        if let Some(body) = body {
            ts_inner(file, body, &mut sym.children);
        }
        sym.sig = sym.sig.trim_end_matches(';').to_string();
        out.push(sym);
    }
}

/// Functions declared inside a function body (React handlers, helpers):
/// `function f() {}` and `const f = () => {}`, as kind `inner`.
fn ts_inner(file: &Parsed, body: Node, out: &mut Vec<Symbol>) {
    if body.kind() != "statement_block" {
        return;
    }
    let start = out.len();
    for c in body.named_children(&mut body.walk()) {
        let (doc, full_start) = ts_doc(file, c);
        match c.kind() {
            "function_declaration" | "generator_function_declaration" => {
                ts_decl(file, c, c, 1, false, doc, full_start, out)
            }
            "lexical_declaration" | "variable_declaration" => {
                ts_variables(file, c, c, 1, false, doc, full_start, out)
            }
            _ => {}
        }
    }
    for s in &mut out[start..] {
        s.kind = "inner";
    }
}

/// A `/** ... */` comment directly above `node`.
fn ts_doc(file: &Parsed, node: Node) -> (Option<String>, usize) {
    let mut start = node.start_byte();
    let mut doc = None;
    let mut prev = node.prev_sibling();
    while let Some(p) = prev {
        if p.kind() == "decorator" {
            start = p.start_byte();
        } else if p.kind() == "comment" && file.text(p).starts_with("/**") {
            if p.end_position().row + 1 >= node.start_position().row {
                doc = first_doc_line(file.text(p));
                start = p.start_byte();
            }
            break;
        } else {
            break;
        }
        prev = p.prev_sibling();
    }
    (doc, start)
}

/* ------------------------------------------------------------ */
/* PYTHON                                                       */
/* ------------------------------------------------------------ */

fn py_items(file: &Parsed, container: Node, depth: usize, out: &mut Vec<Symbol>) {
    for node in container.named_children(&mut container.walk()) {
        let (outer, def) = if node.kind() == "decorated_definition" {
            match node.child_by_field_name("definition") {
                Some(d) => (node, d),
                None => continue,
            }
        } else {
            (node, node)
        };
        match def.kind() {
            "function_definition" | "class_definition" => {
                let Some(name) = def.child_by_field_name("name") else { continue };
                let name = file.text(name).to_string();
                let body = def.child_by_field_name("body");
                let is_class = def.kind() == "class_definition";
                let kind = match (is_class, depth > 0) {
                    (true, _) => "class",
                    (false, true) => "method",
                    (false, false) => "fn",
                };
                let doc = body.and_then(|b| py_docstring(file, b));
                let public = !name.starts_with('_') || (name.starts_with("__") && name.ends_with("__"));
                let mut sym = make(
                    file,
                    outer,
                    def,
                    name,
                    kind,
                    body,
                    public,
                    doc,
                    outer.start_byte(),
                );
                if is_class
                    && let Some(body) = body {
                        py_items(file, body, depth + 1, &mut sym.children);
                    }
                out.push(sym);
            }
            "expression_statement" if depth == 0 => {
                let Some(assign) = def.named_child(0).filter(|a| a.kind() == "assignment") else {
                    continue;
                };
                let Some(left) = assign.child_by_field_name("left") else { continue };
                if left.kind() != "identifier" {
                    continue;
                }
                let name = file.text(left).to_string();
                let mut sig = collapse(file.text(assign));
                if sig.len() > 60 {
                    sig = match assign.child_by_field_name("right") {
                        Some(r) => collapse(&file.source[assign.start_byte()..r.start_byte()]) + " …",
                        None => truncate(sig, 60),
                    };
                }
                let sig = hide_secret(&name, sig);
                out.push(Symbol {
                    public: !name.starts_with('_'),
                    name,
                    kind: "var",
                    sig,
                    doc: None,
                    start_line: line(def),
                    end_line: end_line(def),
                    name_line: line(def),
                    full_start: def.start_byte(),
                    full_end: def.end_byte(),
                    children: Vec::new(),
                });
            }
            _ => {}
        }
    }
}

fn py_docstring(file: &Parsed, body: Node) -> Option<String> {
    let first = body.named_child(0)?;
    if first.kind() != "expression_statement" {
        return None;
    }
    let s = first.named_child(0).filter(|s| s.kind() == "string")?;
    let text = file.text(s).trim_start_matches(['r', 'u', 'b', 'R', 'U', 'B']);
    let text = text.trim_matches(['"', '\'']);
    first_doc_line(text)
}
