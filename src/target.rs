//! Resolving what a command points at: `Name`, `Type::method`,
//! `Class.method`, `file:line` (innermost symbol) or `file:START-END`.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use rayon::prelude::*;

use crate::lang::Parsed;
use crate::symbols::{self, Symbol};
use crate::walk::source_files;

#[derive(Debug, Clone)]
pub struct Target {
    pub path: PathBuf,
    /// Byte range: from the start of the first line (docs, attributes and
    /// decorators included) to the end of the definition.
    pub start: usize,
    pub end: usize,
    pub start_line: usize,
    pub end_line: usize,
    /// `Type::method`, or `lines` for a plain range.
    pub label: String,
    pub kind: &'static str,
    pub sig: String,
}

/// Split `file:spec` at a single colon (not one of `::`) whose left side is a file: relative
/// to the cwd, else to `within`, else the one source file under `within` whose path ends with
/// it (`engine.rs:Name`). `src/a.rs:Type::name` splits after `a.rs`.
fn split_file(query: &str, within: &Path) -> anyhow::Result<Option<(PathBuf, String)>> {
    let b = query.as_bytes();
    for (i, _) in query.match_indices(':') {
        let double = b.get(i + 1) == Some(&b':') || (i > 0 && b[i - 1] == b':');
        let (f, spec) = (&query[..i], &query[i + 1..]);
        if double || f.is_empty() || spec.is_empty() {
            continue;
        }
        if Path::new(f).is_file() {
            return Ok(Some((PathBuf::from(f), spec.to_string())));
        }
        if within.join(f).is_file() {
            return Ok(Some((within.join(f), spec.to_string())));
        }
        if !f.contains("::") && crate::lang::Lang::from_path(Path::new(f)).is_some() {
            let tail = format!("/{}", f.trim_start_matches("./"));
            let hits: Vec<PathBuf> = source_files(within).into_iter().filter(|p| p.to_string_lossy().ends_with(&tail)).collect();
            match hits.as_slice() {
                [] => {}
                [one] => return Ok(Some((one.clone(), spec.to_string()))),
                many => {
                    let list: Vec<String> = many.iter().map(|p| format!("  {}", p.strip_prefix(within).unwrap_or(p).display())).collect();
                    bail!("`{f}` matches {} files; give more of the path:\n{}", many.len(), list.join("\n"));
                }
            }
        }
    }
    Ok(None)
}

pub fn resolve(query: &str, within: &Path) -> anyhow::Result<Vec<Target>> {
    if let Some((path, spec)) = split_file(query, within)? {
        let (path, spec) = (path.as_path(), spec.as_str());
        {
            // `file:Name` / `file:Type::name`: look only in that file
            if !spec.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                return resolve(spec, path);
            }
            if let Ok(line) = spec.parse::<usize>() {
                return Ok(vec![at_line(path, line)?]);
            }
            if let Some((a, b)) = spec.split_once('-')
                && let (Ok(a), Ok(b)) = (a.parse(), b.parse()) {
                    return Ok(vec![line_range(path, a, b)?]);
                }
        }
    }

    let segs: Vec<&str> = query
        .split("::")
        .flat_map(|s| s.split('.'))
        .filter(|s| !s.is_empty())
        .collect();
    let Some(&last) = segs.last() else { bail!("empty symbol") };
    let files = source_files(within);
    let parsed: Vec<Parsed> = files
        .par_iter()
        .filter_map(|f| {
            let lang = crate::lang::Lang::from_path(f)?;
            let src = std::fs::read_to_string(f).ok()?;
            src.contains(last).then(|| Parsed::from_source(f, lang, src))?
        })
        .collect();
    let mut out = Vec::new();
    for file in &parsed {
        let syms = symbols::extract(file);
        find(file, &syms, &mut Vec::new(), &segs, &mut out);
    }
    out.sort_by(|a, b| a.path.cmp(&b.path).then(a.start.cmp(&b.start)));
    Ok(out)
}

/// Exactly one target, or an error listing the candidates.
pub fn resolve_one(query: &str, within: &Path) -> anyhow::Result<Target> {
    let mut found = resolve(query, within)?;
    match found.len() {
        0 => bail!("no definition of `{query}` under {}", within.display()),
        1 => Ok(found.remove(0)),
        n => {
            let list: Vec<String> = found
                .iter()
                .map(|t| format!("  {}:{} {}", crate::walk::display(&t.path), t.start_line, t.label))
                .collect();
            bail!("`{query}` is ambiguous ({n} matches); qualify it, use --in, or file:line:\n{}", list.join("\n"))
        }
    }
}

fn find(file: &Parsed, syms: &[Symbol], parents: &mut Vec<String>, segs: &[&str], out: &mut Vec<Target>) {
    for s in syms {
        if s.name == *segs.last().unwrap() {
            let quals = &segs[..segs.len() - 1];
            let mut it = parents.iter();
            if quals.iter().all(|q| it.any(|p| p == q)) {
                out.push(from_symbol(file, s, parents));
            }
        }
        parents.push(s.name.clone());
        find(file, &s.children, parents, segs, out);
        parents.pop();
    }
}

fn from_symbol(file: &Parsed, s: &Symbol, parents: &[String]) -> Target {
    let start = file.source[..s.full_start].rfind('\n').map_or(0, |i| i + 1);
    let mut label = parents.join("::");
    if !label.is_empty() {
        label.push_str("::");
    }
    label.push_str(&s.name);
    Target {
        path: file.path.clone(),
        start,
        end: s.full_end,
        start_line: file.source[..start].matches('\n').count() + 1,
        end_line: s.end_line,
        label,
        kind: s.kind,
        sig: s.sig.clone(),
    }
}

fn at_line(path: &Path, line: usize) -> anyhow::Result<Target> {
    let file = Parsed::load(path).with_context(|| format!("cannot parse {}", path.display()))?;
    let syms = symbols::extract(&file);
    let mut level: &[Symbol] = &syms;
    let mut parents: Vec<String> = Vec::new();
    let mut best = None;
    while let Some(s) = level.iter().find(|s| s.start_line <= line && line <= s.end_line) {
        best = Some(from_symbol(&file, s, &parents));
        parents.push(s.name.clone());
        level = &s.children;
    }
    best.with_context(|| format!("no symbol encloses {}:{line}", path.display()))
}

/// Whole lines `a..=b` (1-based), without the final newline.
fn line_range(path: &Path, a: usize, b: usize) -> anyhow::Result<Target> {
    let src = std::fs::read_to_string(path)?;
    let total = src.lines().count();
    if a == 0 || b < a || b > total {
        bail!("lines {a}-{b} out of range (file has {total})");
    }
    let starts: Vec<usize> = std::iter::once(0)
        .chain(src.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let end = src[starts[b - 1]..].find('\n').map_or(src.len(), |i| starts[b - 1] + i);
    Ok(Target {
        path: path.to_path_buf(),
        start: starts[a - 1],
        end,
        start_line: a,
        end_line: b,
        label: format!("lines {a}-{b}"),
        kind: "lines",
        sig: String::new(),
    })
}

#[cfg(test)]
mod split_tests {
    use super::split_file;

    #[test]
    fn file_prefix_forms() {
        let d = std::env::temp_dir().join(format!("ccp-split-{}", std::process::id()));
        std::fs::create_dir_all(d.join("src/views")).unwrap();
        for f in ["src/engine.rs", "src/sources.rs", "src/views/sources.rs"] {
            std::fs::write(d.join(f), "fn x() {}\n").unwrap();
        }
        let get = |q: &str| split_file(q, &d).unwrap().map(|(p, s)| (p.strip_prefix(&d).unwrap().display().to_string(), s));
        let pair = |p: &str, s: &str| Some((p.to_string(), s.to_string()));
        assert_eq!(get("src/engine.rs:Engine::run"), pair("src/engine.rs", "Engine::run"));
        assert_eq!(get("engine.rs:Engine::run"), pair("src/engine.rs", "Engine::run"));
        assert_eq!(get("src/engine.rs:10-20"), pair("src/engine.rs", "10-20"));
        assert_eq!(get("views/sources.rs:x"), pair("src/views/sources.rs", "x"));
        assert_eq!(get("Engine::run"), None);
        assert_eq!(get("nope.rs:x"), None);
        let err = format!("{:#}", split_file("sources.rs:x", &d).unwrap_err());
        assert!(err.contains("matches 2 files") && err.contains("src/views/sources.rs"), "{err}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
