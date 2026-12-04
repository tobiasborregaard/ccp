//! `ccp edit`: many small edits from one script on stdin. Each edit names a
//! symbol (or a whole file), an operation and, for inserts, only the new
//! lines, so neither the old text nor long unique anchors have to be sent.
//!
//! ```text
//! @ engine.rs:Engine::sync after "let x = 1;"
//! let y = 2;
//! @ Config end
//! pub verbose: bool,
//! ```
//!
//! Bodies are re-indented to the anchor. All edits are applied in memory, in
//! order, every touched file is syntax-checked, and then everything is written
//! or nothing is.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use tree_sitter::Node;

use crate::edit::syntax_errors;
use crate::lang::{Lang, Parsed};
use crate::live;
use crate::symbols::{self, Symbol};
use crate::target::{Target, resolve_one};
use crate::walk::display;

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    End,
    Start,
    After(String),
    Before(String),
    Replace(String),
    Delete(String),
    Sub(String, String),
}

#[derive(Debug, Clone)]
pub struct Edit {
    /// 1-based line of the header in the script.
    pub line: usize,
    pub header: String,
    pub target: String,
    pub op: Op,
    pub body: Vec<String>,
}

/* ------------------------------------------------------------ */
/* PARSING                                                      */
/* ------------------------------------------------------------ */

pub fn parse(script: &str) -> anyhow::Result<Vec<Edit>> {
    let mut edits: Vec<Edit> = Vec::new();
    for (i, raw) in script.lines().enumerate() {
        let n = i + 1;
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(h) = raw.strip_prefix("@ ") {
            let (target, op) = parse_header(h).with_context(|| format!("script line {n} `{raw}`"))?;
            edits.push(Edit { line: n, header: raw.to_string(), target, op, body: Vec::new() });
            continue;
        }
        // `\@ ` is a code line that starts with `@ `.
        let line = raw.strip_prefix('\\').filter(|r| r.starts_with("@ ")).unwrap_or(raw);
        match edits.last_mut() {
            Some(e) => e.body.push(line.to_string()),
            None if raw.trim().is_empty() => {}
            None => bail!("script line {n}: expected a header `@ <target> <op> [args]` first"),
        }
    }
    if edits.is_empty() {
        bail!("empty edit script: give `@ <target> <op> [args]` headers on stdin");
    }
    for e in &mut edits {
        while e.body.last().is_some_and(|l| l.trim().is_empty()) {
            e.body.pop();
        }
        let wants_body = matches!(e.op, Op::End | Op::Start | Op::After(_) | Op::Before(_) | Op::Replace(_));
        if wants_body && e.body.is_empty() {
            bail!("script line {} `{}`: this op needs body lines after the header", e.line, e.header);
        }
        if !wants_body && !e.body.is_empty() {
            bail!("script line {} `{}`: delete/sub take no body (a stray line follows)", e.line, e.header);
        }
    }
    Ok(edits)
}

fn parse_header(h: &str) -> anyhow::Result<(String, Op)> {
    let toks = tokens(h)?;
    let mut it = toks.into_iter();
    let target = it.next().context("missing target")?;
    let op = it.next().context("missing op (end, start, after, before, replace, delete, sub)")?;
    let args: Vec<String> = it.collect();
    let one = |args: &[String]| -> anyhow::Result<String> {
        match args {
            [m] if !m.is_empty() => Ok(m.clone()),
            [_] => bail!("`{op}` needs a non-empty marker"),
            _ => bail!("`{op}` takes one quoted marker, got {}", args.len()),
        }
    };
    let op = match op.as_str() {
        "end" | "start" if !args.is_empty() => bail!("`{op}` takes no arguments"),
        "end" => Op::End,
        "start" => Op::Start,
        "after" => Op::After(one(&args)?),
        "before" => Op::Before(one(&args)?),
        "replace" => Op::Replace(one(&args)?),
        "delete" => Op::Delete(one(&args)?),
        "sub" => match args.as_slice() {
            [a, b] if !a.is_empty() => Op::Sub(a.clone(), b.clone()),
            _ => bail!("`sub` takes \"old\" \"new\""),
        },
        other => bail!("unknown op `{other}` (end, start, after, before, replace, delete, sub)"),
    };
    Ok((target, op))
}

/// Words and `"quoted strings"`; `\"` inside quotes is a quote, every other
/// character (backslashes included) is literal.
fn tokens(s: &str) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let Some(&c) = chars.peek() else { break };
        let mut tok = String::new();
        if c == '"' {
            chars.next();
            let mut closed = false;
            while let Some(c) = chars.next() {
                match c {
                    '\\' if chars.peek() == Some(&'"') => {
                        chars.next();
                        tok.push('"');
                    }
                    '"' => {
                        closed = true;
                        break;
                    }
                    _ => tok.push(c),
                }
            }
            if !closed {
                bail!("unterminated quote");
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                tok.push(c);
                chars.next();
            }
        }
        out.push(tok);
    }
    Ok(out)
}

/* ------------------------------------------------------------ */
/* FILES IN MEMORY                                              */
/* ------------------------------------------------------------ */

struct FileState {
    path: PathBuf,
    lang: Option<Lang>,
    orig_text: String,
    orig_lines: Vec<String>,
    lines: Vec<String>,
    /// Index into `orig_lines` of each current line, `None` for new or changed lines.
    orig: Vec<Option<usize>>,
    trailing_nl: bool,
    edits: usize,
    /// Roughly what Read + Edit would have cost instead.
    alternative: u64,
}

fn split_lines(text: &str) -> Vec<String> {
    let t = text.strip_suffix('\n').unwrap_or(text);
    if t.is_empty() && text.len() <= 1 {
        return Vec::new();
    }
    t.split('\n').map(str::to_string).collect()
}

impl FileState {
    fn load(path: &Path) -> anyhow::Result<FileState> {
        let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        let lines = split_lines(&text);
        Ok(FileState {
            path: path.to_path_buf(),
            lang: Lang::from_path(path),
            trailing_nl: text.is_empty() || text.ends_with('\n'),
            orig: (0..lines.len()).map(Some).collect(),
            orig_lines: lines.clone(),
            alternative: text.len() as u64,
            orig_text: text,
            lines,
            edits: 0,
        })
    }

    /// The working text: always newline-terminated.
    fn text(&self) -> String {
        let mut t = self.lines.join("\n");
        if !self.lines.is_empty() {
            t.push('\n');
        }
        t
    }

    fn final_text(&self) -> String {
        let mut t = self.lines.join("\n");
        if self.trailing_nl && !self.lines.is_empty() {
            t.push('\n');
        }
        t
    }

    /// Takes the new text, keeping the origin of the unchanged lines around the change.
    fn update(&mut self, new_text: &str) {
        let new = split_lines(new_text);
        let pre = self.lines.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let max_suf = self.lines.len().min(new.len()) - pre;
        let suf = self.lines.iter().rev().zip(new.iter().rev()).take(max_suf).take_while(|(a, b)| a == b).count();
        let mid_new = new.len() - pre - suf;
        let removed = self.lines.len() - pre - suf;
        self.orig.splice(pre..pre + removed, std::iter::repeat_n(None, mid_new));
        self.lines = new;
    }

    fn starts(&self) -> Vec<usize> {
        let mut v = Vec::with_capacity(self.lines.len() + 1);
        let mut at = 0;
        v.push(0);
        for l in &self.lines {
            at += l.len() + 1;
            v.push(at);
        }
        v
    }
}

/* ------------------------------------------------------------ */
/* RESOLVING TARGETS                                            */
/* ------------------------------------------------------------ */

#[derive(Debug, Clone)]
enum Scope {
    File,
    /// `label` (as `Type::method`), the `ordinal`-th definition with that label in the file.
    Symbol { label: String, ordinal: usize },
    /// Original 0-based lines `a..=b` (`file:A-B`).
    Lines { a: usize, b: usize },
}

fn bare_file(target: &str, within: &Path) -> Option<PathBuf> {
    for p in [PathBuf::from(target), within.join(target)] {
        if p.is_file() {
            return Some(p);
        }
    }
    if target.contains(':') || Lang::from_path(Path::new(target)).is_none() {
        return None;
    }
    let tail = format!("/{}", target.trim_start_matches("./"));
    let hits: Vec<PathBuf> =
        crate::walk::source_files(within).into_iter().filter(|p| p.to_string_lossy().ends_with(&tail)).collect();
    match hits.as_slice() {
        [one] => Some(one.clone()),
        _ => None,
    }
}

fn resolve(target: &str, within: &Path, op: &Op, states: &BTreeMap<PathBuf, FileState>) -> anyhow::Result<(PathBuf, Scope)> {
    if let Some(p) = bare_file(target, within) {
        return Ok((p, Scope::File));
    }
    let t = match resolve_one(target, within) {
        Ok(t) => t,
        Err(err) => pick(target, within, op).ok_or(err)?,
    };
    if t.kind == "lines" {
        return Ok((t.path, Scope::Lines { a: t.start_line - 1, b: t.end_line - 1 }));
    }
    // Which of the same-label definitions (two `impl` blocks, ...) it is, so it can be found again after edits.
    let key = key_of(&t.path);
    let src = match states.get(&key) {
        Some(st) => st.orig_text.clone(),
        None => std::fs::read_to_string(&t.path).unwrap_or_default(),
    };
    let mut ordinal = 0;
    if let Some(lang) = Lang::from_path(&t.path)
        && let Some(parsed) = Parsed::from_source(&t.path, lang, src)
    {
        let syms = symbols::extract(&parsed);
        let mut found = Vec::new();
        by_label(&syms, &mut Vec::new(), &t.label, &mut found);
        ordinal = found.iter().position(|s| line_start(&parsed.source, s.full_start) == t.start).unwrap_or(0);
    }
    Ok((t.path, Scope::Symbol { label: t.label, ordinal }))
}

/// An ambiguous name the op makes clear: `end`/`start` of `S` means the type, not
/// its `impl`; a marker means the one definition that contains it.
fn pick(target: &str, within: &Path, op: &Op) -> Option<Target> {
    let all = crate::target::resolve(target, within).ok()?;
    let keep: Vec<Target> = match op {
        Op::End | Op::Start => all.into_iter().filter(|t| t.kind != "impl").collect(),
        Op::After(m) | Op::Before(m) | Op::Replace(m) | Op::Delete(m) | Op::Sub(m, _) => all
            .into_iter()
            .filter(|t| std::fs::read_to_string(&t.path).is_ok_and(|s| s.get(t.start..t.end).is_some_and(|b| b.contains(m.as_str()))))
            .collect(),
    };
    match <[Target; 1]>::try_from(keep) {
        Ok([t]) => Some(t),
        Err(_) => None,
    }
}

fn key_of(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

fn line_start(src: &str, at: usize) -> usize {
    src[..at].rfind('\n').map_or(0, |i| i + 1)
}

fn by_label<'a>(syms: &'a [Symbol], parents: &mut Vec<String>, label: &str, out: &mut Vec<&'a Symbol>) {
    for s in syms {
        parents.push(s.name.clone());
        if parents.join("::") == label {
            out.push(s);
        }
        by_label(&s.children, parents, label, out);
        parents.pop();
    }
}

/* ------------------------------------------------------------ */
/* APPLYING ONE EDIT                                            */
/* ------------------------------------------------------------ */

type Splice = (usize, usize, String);

fn apply_one(st: &mut FileState, scope: &Scope, e: &Edit) -> anyhow::Result<()> {
    let text = st.text();
    let starts = st.starts();
    let parsed = st.lang.and_then(|l| Parsed::from_source(&st.path, l, text.clone()));
    let unit = indent_unit(&st.lines);

    // The lines the edit may touch, and the symbol if there is one.
    let (lo, hi, sym, what) = match scope {
        Scope::File => (0, st.lines.len().saturating_sub(1), None, display(&st.path)),
        Scope::Symbol { label, ordinal } => {
            let parsed = parsed.as_ref().with_context(|| format!("cannot parse {}", st.path.display()))?;
            let syms = symbols::extract(parsed);
            let mut found = Vec::new();
            by_label(&syms, &mut Vec::new(), label, &mut found);
            let s = found
                .get(*ordinal)
                .with_context(|| format!("`{label}` is gone from {} after earlier edits", display(&st.path)))?;
            let lo = text[..s.full_start].matches('\n').count();
            (lo, s.end_line - 1, Some((*s).clone()), label.clone())
        }
        Scope::Lines { a, b } => {
            let lo = st.orig.iter().position(|o| o.is_some_and(|o| o >= *a));
            let hi = st.orig.iter().rposition(|o| o.is_some_and(|o| o <= *b));
            match (lo, hi) {
                (Some(lo), Some(hi)) if lo <= hi => (lo, hi, None, format!("lines {}-{}", a + 1, b + 1)),
                _ => bail!("lines {}-{} were removed by earlier edits", a + 1, b + 1),
            }
        }
    };
    if st.lines.is_empty() && !matches!(e.op, Op::End | Op::Start) {
        bail!("{} is empty", display(&st.path));
    }

    let line_at = |i: usize| -> (usize, usize) { (starts[i], starts[i + 1]) };
    let splices: Vec<Splice> = match &e.op {
        Op::End | Op::Start => {
            let end = e.op == Op::End;
            match (scope, &sym) {
                (Scope::File, _) => file_edge(st, &text, parsed.as_ref(), end, &e.body),
                (_, Some(s)) => {
                    let parsed = parsed.as_ref().context("cannot parse file")?;
                    body_edge(parsed, s, end, &unit, &e.body).with_context(|| format!("`{what}`"))?
                }
                _ => bail!("`end`/`start` need a symbol or a whole file, not a line range"),
            }
        }
        Op::After(m) | Op::Before(m) | Op::Replace(m) | Op::Delete(m) => {
            let i = find_marker(&st.lines, lo, hi, m, &what)?;
            let line = &st.lines[i];
            let mut ind = indent_of(line).to_string();
            let (a, b) = line_at(i);
            match &e.op {
                Op::After(_) => {
                    let t = line.trim_end();
                    if t.ends_with(['{', '(', '[']) || (st.lang == Some(Lang::Python) && t.ends_with(':')) {
                        ind.push_str(&unit);
                    }
                    vec![(b, b, reindent(&e.body, &ind))]
                }
                Op::Before(_) => vec![(a, a, reindent(&e.body, &ind))],
                Op::Replace(_) => vec![(a, b, reindent(&e.body, &ind))],
                _ => vec![(a, b, String::new())],
            }
        }
        Op::Sub(old, new) => {
            let hits: Vec<usize> = (lo..=hi).filter(|&i| st.lines[i].contains(old.as_str())).collect();
            let count: usize = hits.iter().map(|&i| st.lines[i].matches(old.as_str()).count()).sum();
            if count != 1 {
                bail!("{}", marker_error(&st.lines, lo, hi, old, &what, &hits, count));
            }
            let i = hits[0];
            let (a, b) = line_at(i);
            vec![(a, b, format!("{}\n", st.lines[i].replacen(old.as_str(), new, 1)))]
        }
    };

    let mut new_text = text.clone();
    let mut splices = splices;
    splices.sort_by_key(|s| std::cmp::Reverse(s.0));
    let mut removed = 0;
    for (a, b, s) in splices {
        removed += b - a;
        new_text.replace_range(a..b, &s);
    }
    // Read + Edit would need an anchor line plus the old text.
    st.alternative += (removed + st.lines.get(lo).map_or(0, String::len) + 20) as u64;
    st.update(&new_text);
    st.edits += 1;
    Ok(())
}

fn find_marker(lines: &[String], lo: usize, hi: usize, m: &str, what: &str) -> anyhow::Result<usize> {
    let hits: Vec<usize> = (lo..=hi.min(lines.len().saturating_sub(1))).filter(|&i| lines[i].contains(m)).collect();
    if hits.len() == 1 {
        return Ok(hits[0]);
    }
    bail!("{}", marker_error(lines, lo, hi, m, what, &hits, hits.len()))
}

fn marker_error(lines: &[String], lo: usize, hi: usize, m: &str, what: &str, hits: &[usize], count: usize) -> String {
    let hi = hi.min(lines.len().saturating_sub(1));
    let show = |idx: &[usize]| -> String {
        idx.iter().take(10).map(|&i| format!("\n  {}: {}", i + 1, lines[i].trim())).collect()
    };
    if count == 0 {
        // Near misses: same text ignoring case and whitespace.
        let norm = |s: &str| s.split_whitespace().collect::<String>().to_lowercase();
        let want = norm(m);
        let near: Vec<usize> = (lo..=hi).filter(|&i| !want.is_empty() && norm(&lines[i]).contains(&want)).collect();
        if near.is_empty() {
            format!("\"{m}\" not found in {what} (lines {}-{})", lo + 1, hi + 1)
        } else {
            format!("\"{m}\" not found in {what}; near misses:{}", show(&near))
        }
    } else {
        format!("\"{m}\" matches {count} times in {what}; use a longer marker:{}", show(hits))
    }
}

/// `end` / `start` of a symbol's body: braces or a Python block.
fn body_edge(file: &Parsed, s: &Symbol, end: bool, unit: &str, body: &[String]) -> anyhow::Result<Vec<Splice>> {
    let src = &file.source;
    let def = def_node(file.root(), s).context("cannot find the definition in the syntax tree")?;
    let b = find_body(def, 3).context("has no body; use after/before \"marker\" instead")?;
    let def_indent = indent_of(&src[line_start(src, def.start_byte())..]).to_string();
    let mut cur = b.walk();
    let members: Vec<Node> = b.named_children(&mut cur).collect();
    let row_start = |row: usize| -> usize {
        let mut at = 0;
        for _ in 0..row {
            at = src[at..].find('\n').map_or(src.len(), |i| at + i + 1);
        }
        at
    };
    let line_indent = |n: Node| indent_of(&src[row_start(n.start_position().row)..]).to_string();

    if file.lang == Lang::Python || !src[b.byte_range()].starts_with('{') {
        if file.lang != Lang::Python || b.kind() != "block" {
            bail!("body is not a block; use after/before \"marker\" instead");
        }
        let first = members.first().context("empty block")?;
        let ind = line_indent(*first);
        let at = if end {
            row_start(b.end_position().row + 1)
        } else if first.kind() == "expression_statement" && first.named_child(0).is_some_and(|c| c.kind() == "string") {
            row_start(first.end_position().row + 1) // after the docstring
        } else {
            row_start(first.start_position().row)
        };
        return Ok(vec![(at, at, reindent(body, &ind))]);
    }

    let open = b.start_byte();
    let close = b.end_byte() - 1;
    let open_row = b.start_position().row;
    let close_row = b.end_position().row;
    let inner: Vec<Node> = members.iter().copied().filter(|n| n.start_position().row != open_row).collect();
    let ind = match (end, inner.last(), inner.first()) {
        (true, Some(n), _) | (false, _, Some(n)) => line_indent(*n),
        _ => format!("{def_indent}{unit}"),
    };
    let text = reindent(body, &ind);
    let mut out = Vec::new();
    if end {
        let cl_start = row_start(close_row);
        if src[cl_start..close].trim().is_empty() && close_row != open_row {
            out.push((cl_start, cl_start, text));
        } else {
            // `{}` or `{ x }` on one line: break it open.
            let trim = src[..close].trim_end().len();
            let closing_indent = indent_of(&src[cl_start..]).to_string();
            out.push((trim, close, format!("\n{text}{closing_indent}")));
        }
        // Rust struct fields / enum variants: the old last one needs a comma.
        if matches!(b.kind(), "field_declaration_list" | "enum_variant_list" | "enum_body")
            && let Some(last) = members.iter().rev().find(|n| !n.kind().contains("comment"))
            && !src[last.end_byte()..].trim_start().starts_with(',')
        {
            out.push((last.end_byte(), last.end_byte(), ",".into()));
        }
    } else {
        let rest = &src[open + 1..row_start(open_row + 1).max(open + 1)];
        if (rest.trim().is_empty() || rest.trim_start().starts_with("//")) && close_row != open_row {
            let at = row_start(open_row + 1);
            out.push((at, at, text));
        } else if members.is_empty() {
            let trim = src[..close].trim_end().len();
            out.push((trim, close, format!("\n{text}{def_indent}")));
        } else {
            out.push((open + 1, open + 1, format!("\n{text}{ind}")));
        }
    }
    Ok(out)
}

/// The syntax node of `s`: the outermost node ending where it ends and starting inside its range.
fn def_node<'t>(root: Node<'t>, s: &Symbol) -> Option<Node<'t>> {
    let mut n = root.descendant_for_byte_range(s.full_end.saturating_sub(1), s.full_end)?;
    let mut best = None;
    loop {
        if n.start_byte() < s.full_start || n.end_byte() > s.full_end || n.parent().is_none() {
            break;
        }
        if n.end_byte() == s.full_end || n.end_byte() + 1 == s.full_end {
            best = Some(n);
        }
        n = n.parent()?;
    }
    best
}

fn find_body(n: Node, depth: u8) -> Option<Node> {
    if let Some(b) = n.child_by_field_name("body") {
        return Some(b);
    }
    if depth == 0 {
        return None;
    }
    for f in ["definition", "declaration", "value"] {
        if let Some(b) = n.child_by_field_name(f).and_then(|c| find_body(c, depth - 1)) {
            return Some(b);
        }
    }
    let mut cur = n.walk();
    n.named_children(&mut cur)
        .filter(|c| matches!(c.kind(), "variable_declarator" | "lexical_declaration" | "variable_declaration"))
        .find_map(|c| find_body(c, depth - 1))
}

/// Whole file: `end` appends, `start` goes after the leading imports.
fn file_edge(st: &FileState, text: &str, parsed: Option<&Parsed>, end: bool, body: &[String]) -> Vec<Splice> {
    let ins = reindent(body, "");
    if end {
        return vec![(text.len(), text.len(), ins)];
    }
    let starts = st.starts();
    let Some(p) = parsed else { return vec![(0, 0, ins)] };
    let root = p.root();
    let mut cur = root.walk();
    let mut last_import: Option<Node> = None;
    let mut first_code: Option<Node> = None;
    for (i, c) in root.named_children(&mut cur).enumerate() {
        let k = c.kind();
        let docstring = i == 0 && k == "expression_statement" && c.named_child(0).is_some_and(|s| s.kind() == "string");
        let header = docstring
            || matches!(
                k,
                "use_declaration" | "extern_crate_declaration" | "inner_attribute_item" | "import_statement"
                    | "import_from_statement" | "future_import_statement"
            )
            || (k == "mod_item" && c.child_by_field_name("body").is_none());
        if header {
            last_import = Some(c);
        } else if !k.contains("comment") {
            first_code = Some(c);
            break;
        }
    }
    let row = match (last_import, first_code) {
        (Some(n), _) => n.end_position().row + 1,
        (None, Some(n)) => n.start_position().row,
        (None, None) => st.lines.len(),
    };
    let at = starts[row.min(st.lines.len())];
    vec![(at, at, ins)]
}

/* ------------------------------------------------------------ */
/* INDENTATION                                                  */
/* ------------------------------------------------------------ */

fn indent_of(line: &str) -> &str {
    let n = line.len() - line.trim_start_matches([' ', '\t']).len();
    &line[..n]
}

/// The file's indent step: a tab, or the smallest space indent (default 4).
fn indent_unit(lines: &[String]) -> String {
    let tabs = lines.iter().filter(|l| l.starts_with('\t')).count();
    let spaced: Vec<usize> = lines
        .iter()
        .filter(|l| l.starts_with(' ') && !l.trim().is_empty())
        .map(|l| indent_of(l).len())
        .filter(|&n| n >= 2)
        .collect();
    if tabs > spaced.len() {
        return "\t".into();
    }
    " ".repeat(spaced.iter().min().copied().unwrap_or(4).min(8))
}

/// Dedents `body` to its own minimum indent and indents it by `ind`; newline-terminated.
fn reindent(body: &[String], ind: &str) -> String {
    let min = body.iter().filter(|l| !l.trim().is_empty()).map(|l| indent_of(l).len()).min().unwrap_or(0);
    let mut out = String::new();
    for l in body {
        if !l.trim().is_empty() {
            out.push_str(ind);
            out.push_str(&l[min..]);
        }
        out.push('\n');
    }
    out
}

/* ------------------------------------------------------------ */
/* RUN                                                          */
/* ------------------------------------------------------------ */

pub fn run(script: &str, within: &Path, force: bool, dry_run: bool) -> anyhow::Result<String> {
    let mut hints = String::new();
    let edits = parse(script)?;
    let mut states: BTreeMap<PathBuf, FileState> = BTreeMap::new();
    let mut order: Vec<PathBuf> = Vec::new();
    let mut labels: Vec<(PathBuf, Option<String>)> = Vec::new();
    for e in &edits {
        let at = || format!("edit at script line {} `{}`", e.line, e.header);
        let (path, scope) = resolve(&e.target, within, &e.op, &states).with_context(at)?;
        let key = key_of(&path);
        if !states.contains_key(&key) {
            states.insert(key.clone(), FileState::load(&path).with_context(at)?);
            order.push(key.clone());
        }
        let st = states.get_mut(&key).unwrap();
        apply_one(st, &scope, e).with_context(|| format!("{}; nothing written", at()))?;
        let label = match &scope {
            Scope::Symbol { label, .. } => Some(label.clone()),
            _ => None,
        };
        labels.push((key, label));
    }

    let mut out = String::new();
    let mut syntax = Vec::new();
    for key in &order {
        let st = &states[key];
        if let Some(lang) = st.lang {
            let before = syntax_errors(lang, &st.orig_text).len();
            let after = syntax_errors(lang, &st.final_text());
            if after.len() > before {
                let near: Vec<String> = after.iter().take(5).map(|l| l.to_string()).collect();
                syntax.push(format!(
                    "{}: {} new syntax error(s) near line {}",
                    display(&st.path),
                    after.len() - before,
                    near.join(", ")
                ));
            }
        }
    }
    if !syntax.is_empty() && !force {
        let mut msg = format!("refused, nothing written: {}", syntax.join("; "));
        if dry_run {
            for key in &order {
                msg.push_str(&diff(&states[key]));
            }
        }
        bail!("{msg}\nfix the script or pass --force");
    }

    for key in &order {
        let st = &states[key];
        if dry_run {
            out.push_str(&diff(st));
        }
        out.push_str(&summary(st));
        hints.push_str(&crate::impact::report(&crate::impact::project_root(&st.path), &st.path, &st.orig_text, &st.final_text()).unwrap_or_default());
    }
    if dry_run {
        out.push_str("dry run, nothing written\n");
        out.push_str(&hints);
        return Ok(out);
    }

    // Stage every file, then move them all into place.
    let mut staged = Vec::new();
    for key in &order {
        let st = &states[key];
        if st.final_text() == st.orig_text {
            continue;
        }
        let tmp = st.path.with_extension("ccp-edit-tmp");
        let res = std::fs::write(&tmp, st.final_text()).and_then(|_| match std::fs::metadata(&st.path) {
            Ok(meta) => std::fs::set_permissions(&tmp, meta.permissions()),
            Err(_) => Ok(()),
        });
        if let Err(err) = res {
            for (t, _) in &staged {
                let _ = std::fs::remove_file(t);
            }
            let _ = std::fs::remove_file(&tmp);
            return Err(anyhow::Error::from(err).context(format!("cannot write {}; nothing written", st.path.display())));
        }
        staged.push((tmp, st.path.clone()));
    }
    for (tmp, path) in &staged {
        std::fs::rename(tmp, path).with_context(|| format!("cannot write {}", path.display()))?;
    }
    for (key, label) in &labels {
        live::edited(&states[key].path, label.as_deref());
    }
    // the new lines of each file, one popup per run of them
    for key in &order {
        let st = &states[key];
        let mut j = 0;
        while j < st.orig.len() {
            if st.orig[j].is_none() {
                let k = (j..st.orig.len()).find(|&k| st.orig[k].is_some()).unwrap_or(st.orig.len());
                live::inserted(&st.path, j + 1, &st.lines[j..k].join("\n"));
                j = k;
            } else {
                j += 1;
            }
        }
    }
    live::alternative(states.values().map(|s| s.alternative).sum());

    if syntax.is_empty() {
        out.push_str("syntax ok\n");
    } else {
        out.push_str(&format!("written despite: {} (--force)\n", syntax.join("; ")));
    }
    out.push_str(&hints);
    Ok(out)
}

/// `src/a.rs: 2 edits, +3 -1 (lines 412-420, 3010)`
fn summary(st: &FileState) -> String {
    let added = st.orig.iter().filter(|o| o.is_none()).count();
    let kept = st.orig.len() - added;
    let removed = st.orig_lines.len() - kept;
    // Changed lines (new ones, and the line after each removal), as ranges.
    let mut marks = Vec::new();
    let mut next = 0;
    for (j, o) in st.orig.iter().enumerate() {
        match o {
            None => marks.push(j + 1),
            Some(o) => {
                // A pure removal: mark the line after it.
                if *o > next && (j == 0 || st.orig[j - 1].is_some()) {
                    marks.push(j + 1);
                }
                next = o + 1;
            }
        }
    }
    if next < st.orig_lines.len() {
        marks.push(st.orig.len().max(1));
    }
    marks.dedup();
    let mut ranges: Vec<String> = Vec::new();
    let mut i = 0;
    while i < marks.len() {
        let mut j = i;
        while j + 1 < marks.len() && marks[j + 1] == marks[j] + 1 {
            j += 1;
        }
        ranges.push(if i == j { marks[i].to_string() } else { format!("{}-{}", marks[i], marks[j]) });
        i = j + 1;
    }
    let n = st.edits;
    format!(
        "{}: {n} edit{}, +{added} -{removed} (line{} {})\n",
        display(&st.path),
        if n == 1 { "" } else { "s" },
        if marks.len() == 1 { "" } else { "s" },
        ranges.join(", ")
    )
}

/// Compact unified diff, one line of context.
fn diff(st: &FileState) -> String {
    #[derive(Clone, Copy, PartialEq)]
    enum D {
        Eq,
        Del,
        Add,
    }
    // (kind, old index, new index, text)
    let mut ops: Vec<(D, usize, usize, &str)> = Vec::new();
    let mut adds: Vec<usize> = Vec::new();
    let mut next = 0;
    fn flush<'a>(ops: &mut Vec<(D, usize, usize, &'a str)>, adds: &mut Vec<usize>, old: usize, lines: &'a [String]) {
        for j in adds.drain(..) {
            ops.push((D::Add, old, j, lines[j].as_str()));
        }
    }
    for (j, o) in st.orig.iter().enumerate() {
        match o {
            None => adds.push(j),
            Some(o) => {
                for k in next..*o {
                    ops.push((D::Del, k, j, st.orig_lines[k].as_str()));
                }
                flush(&mut ops, &mut adds, *o, &st.lines);
                ops.push((D::Eq, *o, j, st.lines[j].as_str()));
                next = o + 1;
            }
        }
    }
    for k in next..st.orig_lines.len() {
        ops.push((D::Del, k, st.lines.len(), st.orig_lines[k].as_str()));
    }
    flush(&mut ops, &mut adds, st.orig_lines.len(), &st.lines);

    let changed: Vec<usize> = (0..ops.len()).filter(|&i| ops[i].0 != D::Eq).collect();
    let mut out = format!("--- {}\n", display(&st.path));
    let mut i = 0;
    while i < changed.len() {
        let mut j = i;
        while j + 1 < changed.len() && changed[j + 1] - changed[j] <= 3 {
            j += 1;
        }
        let a = changed[i].saturating_sub(1);
        let b = (changed[j] + 1).min(ops.len() - 1);
        let hunk = &ops[a..=b];
        let old_n = hunk.iter().filter(|o| o.0 != D::Add).count();
        let new_n = hunk.iter().filter(|o| o.0 != D::Del).count();
        out.push_str(&format!("@@ -{},{old_n} +{},{new_n} @@\n", hunk[0].1 + 1, hunk[0].2 + 1));
        for (d, _, _, t) in hunk {
            let c = match d {
                D::Eq => ' ',
                D::Del => '-',
                D::Add => '+',
            };
            out.push_str(&format!("{c}{t}\n"));
        }
        i = j + 1;
    }
    out
}

/* ------------------------------------------------------------ */
/* TESTS                                                        */
/* ------------------------------------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn dir(name: &str, files: &[(&str, &str)]) -> Dir {
        let d = std::env::temp_dir().join(format!("ccp-script-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for (f, src) in files {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        }
        Dir(d)
    }

    fn read(d: &Dir, f: &str) -> String {
        std::fs::read_to_string(d.0.join(f)).unwrap()
    }

    fn edit(d: &Dir, script: &str) -> anyhow::Result<String> {
        // Targets are given relative to the dir; resolve them from there.
        let script = script.replace("@ F:", &format!("@ {}/", d.0.display()));
        run(&script, &d.0, false, false)
    }

    const RS: &str = "\
pub struct Status {
    pub name: String,
    pub ok: bool,
}

impl Engine {
    pub fn sync(&self) -> u32 {
        let old_name = 1;
        let error = 2;
        old_name + error
    }

    fn empty() {}
}
";

    #[test]
    fn parses_headers_quotes_and_escaped_at() {
        let e = parse("@ a.rs:X after \"say \\\"hi\\\"\"\n  x\n\\@ y\n@decor\n\n@ X sub \"a\" \"\"\n").unwrap();
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].op, Op::After("say \"hi\"".into()));
        assert_eq!(e[0].body, vec!["  x", "@ y", "@decor"]);
        assert_eq!(e[1].op, Op::Sub("a".into(), "".into()));
        assert_eq!(e[1].line, 6);
        assert!(parse("@ X after\nx").is_err());
        assert!(parse("@ X delete \"a\"\nstray").is_err());
        assert!(parse("@ X end").is_err());
        assert!(parse("@ X frob").is_err());
        assert!(parse("x\n@ X end\ny").is_err());
    }

    #[test]
    fn struct_end_and_method_ops() {
        let d = dir("ops", &[("a.rs", RS)]);
        let out = edit(
            &d,
            "@ Status end\npub path: String,\n\
             @ Engine::sync after \"let error\"\nlet z = 3;\n\
             @ Engine::sync before \"old_name + error\"\ndbg!(z);\n\
             @ Engine::sync sub \"old_name + error\" \"old_name + error + z\"\n\
             @ Engine::sync replace \"let old_name\"\nlet old_name = 10;\n\
             @ Engine::sync delete \"dbg!\"\n",
        )
        .unwrap();
        assert!(out.contains("a.rs: 6 edits, +4 -2 (lines 4, 9, 11-12)"), "{out}");
        assert!(out.ends_with("syntax ok\n"), "{out}");
        let s = read(&d, "a.rs");
        assert!(s.contains("    pub ok: bool,\n    pub path: String,\n}"), "{s}");
        assert!(
            s.contains("        let old_name = 10;\n        let error = 2;\n        let z = 3;\n        old_name + error + z\n"),
            "{s}"
        );
    }

    #[test]
    fn end_and_start_of_bodies_and_files() {
        let src = "use std::fmt;\nuse std::io;\n\nenum E {\n    A,\n    B\n}\n\nfn f() {}\n";
        let d = dir("edges", &[("a.rs", src)]);
        edit(&d, "@ E end\nC\n@ f end\nlet x = 1;\n@ f start\nlet y = 0;\n@ F:a.rs start\nuse std::fs;\n@ F:a.rs end\n\nfn g() {}\n")
            .unwrap();
        assert_eq!(
            read(&d, "a.rs"),
            "use std::fmt;\nuse std::io;\nuse std::fs;\n\nenum E {\n    A,\n    B,\n    C\n}\n\nfn f() {\n    let y = 0;\n    let x = 1;\n}\n\nfn g() {}\n"
        );
    }

    #[test]
    fn python_auto_indent() {
        let src = "import os\n\n\nclass A:\n    \"\"\"Doc.\"\"\"\n\n    def f(self):\n        \"\"\"F.\"\"\"\n        if self.x:\n            return 1\n        return 2\n";
        let d = dir("py", &[("a.py", src)]);
        edit(
            &d,
            "@ A end\n\n@property\ndef g(self):\n    return 3\n\
             @ A.f start\nself.n = 0\n\
             @ A.f after \"if self.x:\"\nprint(1)\n",
        )
        .unwrap();
        let s = read(&d, "a.py");
        assert!(s.contains("        \"\"\"F.\"\"\"\n        self.n = 0\n        if self.x:\n            print(1)\n            return 1\n"), "{s}");
        assert!(s.ends_with("        return 2\n\n    @property\n    def g(self):\n        return 3\n"), "{s}");
    }

    #[test]
    fn ambiguous_marker_fails_with_candidates_and_writes_nothing() {
        let d = dir("ambig", &[("a.rs", RS), ("b.rs", "fn other() {\n    let a = 1;\n}\n")]);
        let err = edit(&d, "@ other end\nlet b = 2;\n@ Engine::sync after \"old_name\"\nx();\n").unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("script line 3") && err.contains("matches 2 times"), "{err}");
        assert!(err.contains("8: let old_name = 1;") && err.contains("10: old_name + error"), "{err}");
        assert_eq!(read(&d, "a.rs"), RS);
        assert_eq!(read(&d, "b.rs"), "fn other() {\n    let a = 1;\n}\n");

        let err = format!("{:#}", edit(&d, "@ Engine::sync delete \"OLD_NAME = 1\"\n").unwrap_err());
        assert!(err.contains("near misses") && err.contains("8: let old_name = 1;"), "{err}");
    }

    #[test]
    fn syntax_errors_refuse_everything() {
        let d = dir("syntax", &[("a.rs", RS), ("b.rs", "fn other() {}\n")]);
        let err = format!("{:#}", edit(&d, "@ other end\nlet a = 1;\n@ Engine::sync after \"let error\"\nlet z = (;\n").unwrap_err());
        assert!(err.contains("refused") && err.contains("a.rs"), "{err}");
        assert_eq!(read(&d, "b.rs"), "fn other() {}\n");
        assert_eq!(read(&d, "a.rs"), RS);
    }

    #[test]
    fn same_symbol_twice_and_empty_body_and_dry_run() {
        let d = dir("twice", &[("a.rs", RS)]);
        let out = run(
            &format!("@ {}/a.rs:Engine::empty end\nlet a = 1;\n@ Engine::empty end\nlet b = 2;\n", d.0.display()),
            &d.0,
            false,
            true,
        )
        .unwrap();
        assert!(out.contains("+    fn empty() {\n+        let a = 1;\n+        let b = 2;\n+    }\n"), "{out}");
        assert!(out.contains("-    fn empty() {}"), "{out}");
        assert!(out.ends_with("dry run, nothing written\n"), "{out}");
        assert_eq!(read(&d, "a.rs"), RS);
    }
}
