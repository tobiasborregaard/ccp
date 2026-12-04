use std::path::{Path, PathBuf};

use ignore::WalkBuilder;

use crate::lang::Lang;

/// Directories skipped even without a .gitignore saying so.
const ALWAYS_SKIP: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "__pycache__",
    ".venv",
    "venv",
];

/// Supported source files under `root` (or `root` itself if it is a file),
/// honouring .gitignore and skipping hidden and vendor directories. Sorted.
pub fn source_files(root: &Path) -> Vec<PathBuf> {
    if root.is_file() {
        return vec![root.to_path_buf()];
    }
    let mut files: Vec<PathBuf> = WalkBuilder::new(root)
        .require_git(false)
        .filter_entry(|e| {
            e.depth() == 0 || !ALWAYS_SKIP.contains(&e.file_name().to_string_lossy().as_ref())
        })
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .map(|e| e.into_path())
        .filter(|p| Lang::from_path(p).is_some())
        .collect();
    files.sort();
    files
}

/// `path` relative to the current directory when it is below it, so it can
/// be handed straight to other tools.
pub fn display(path: &Path) -> String {
    let cwd = std::env::current_dir().ok();
    let abs = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let rel = cwd
        .as_deref()
        .and_then(|cwd| cwd.canonicalize().ok())
        .and_then(|cwd| abs.strip_prefix(&cwd).ok().map(Path::to_path_buf));
    match rel {
        Some(r) if !r.as_os_str().is_empty() => r.display().to_string(),
        _ => {
            let p = path.display().to_string();
            p.strip_prefix("./").unwrap_or(&p).to_string()
        }
    }
}
