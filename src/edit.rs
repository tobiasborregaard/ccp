//! `ccp replace` / `ccp insert`: change code by symbol name with the new
//! text on stdin, so neither the old text nor the whole file has to be sent.
//! A change that makes the file fail to parse (more syntax errors than
//! before) is refused unless forced.

use std::io::Read;
use std::path::Path;

use anyhow::{Context, bail};

use crate::lang::{Lang, walk};
use crate::live;
use crate::target::{Target, resolve_one};
use crate::walk::display;

#[derive(Clone, Copy)]
pub enum Place {
    Replace,
    Before,
    After,
}

pub fn read_stdin() -> anyhow::Result<String> {
    let mut code = String::new();
    std::io::stdin().read_to_string(&mut code).context("cannot read stdin")?;
    Ok(code)
}

pub fn apply(place: Place, query: &str, within: &Path, code: &str, force: bool, dry_run: bool) -> anyhow::Result<String> {
    let t: Target = resolve_one(query, within)?;
    let src = std::fs::read_to_string(&t.path).with_context(|| format!("cannot read {}", t.path.display()))?;
    let code = code.strip_suffix('\n').unwrap_or(code);
    if code.trim().is_empty() && !matches!(place, Place::Replace) {
        bail!("nothing to insert (stdin was empty)");
    }

    let (at, new_src) = match place {
        Place::Replace => (t.start, format!("{}{code}{}", &src[..t.start], &src[t.end..])),
        Place::Before => (t.start, format!("{}{code}\n\n{}", &src[..t.start], &src[t.start..])),
        Place::After => {
            // After the end of the symbol's last line.
            let eol = src[t.end..].find('\n').map_or(src.len(), |i| t.end + i);
            (eol + 2, format!("{}\n\n{code}{}", &src[..eol], &src[eol..]))
        }
    };

    if let Some(lang) = Lang::from_path(&t.path) {
        let before = syntax_errors(lang, &src);
        let after = syntax_errors(lang, &new_src);
        if after.len() > before.len() && !force {
            let lines: Vec<String> = after.iter().take(5).map(|l| l.to_string()).collect();
            bail!(
                "refused: the result would not parse ({} new syntax error(s), near line {}); nothing written. Fix the code or pass --force",
                after.len() - before.len(),
                lines.join(", ")
            );
        }
    }

    let first_line = new_src[..at.min(new_src.len())].matches('\n').count() + 1;
    let added = code.lines().count().max(1);
    let old_lines = t.end_line - t.start_line + 1;
    let summary = match place {
        Place::Replace => format!(
            "replaced {} ({}) in {}:{}-{} with {added} lines (now {}-{}, {:+} lines)",
            t.label, t.kind, display(&t.path), t.start_line, t.end_line,
            t.start_line, t.start_line + added - 1, added as i64 - old_lines as i64
        ),
        Place::Before => format!("inserted {added} lines before {} at {}:{first_line}", t.label, display(&t.path)),
        Place::After => format!("inserted {added} lines after {} at {}:{}", t.label, display(&t.path), t.end_line + 2),
    };
    let hints = crate::impact::report(&crate::impact::project_root(&t.path), &t.path, &src, &new_src).unwrap_or_default();
    if dry_run {
        return Ok(format!("dry run, not written: {summary}\n{hints}"));
    }
    write_preserving(&t.path, &new_src)?;
    live::edited(&t.path, Some(&t.label));
    let at_line = match place {
        Place::Replace => t.start_line,
        Place::Before => first_line,
        Place::After => t.end_line + 2,
    };
    live::inserted(&t.path, at_line, code);
    // The alternative: Read the file, then Edit with the old text as old_string.
    let old_text = if matches!(place, Place::Replace) { t.end - t.start } else { 0 };
    live::alternative((src.len() + old_text) as u64);
    Ok(format!("{summary}\n{hints}"))
}

/// Lines of ERROR / MISSING nodes.
pub fn syntax_errors(lang: Lang, src: &str) -> Vec<usize> {
    let Some(tree) = lang.parse(src) else { return vec![0] };
    let mut lines = Vec::new();
    walk(tree.root_node(), |n| {
        if n.is_error() || n.is_missing() {
            lines.push(n.start_position().row + 1);
        }
    });
    lines
}

fn write_preserving(path: &Path, text: &str) -> anyhow::Result<()> {
    let tmp = path.with_extension("ccp-tmp");
    std::fs::write(&tmp, text)?;
    if let Ok(meta) = std::fs::metadata(path) {
        std::fs::set_permissions(&tmp, meta.permissions())?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}
