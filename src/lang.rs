use std::path::{Path, PathBuf};

use tree_sitter::{Node, Parser, Tree};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Rust,
    /// `.ts`: `<T>x` casts are only valid without JSX.
    Ts,
    /// `.tsx` and all JavaScript flavours.
    Tsx,
    Python,
}

impl Lang {
    pub fn from_path(path: &Path) -> Option<Lang> {
        Some(match path.extension()?.to_str()? {
            "rs" => Lang::Rust,
            "ts" | "mts" | "cts" => Lang::Ts,
            "tsx" | "js" | "jsx" | "mjs" | "cjs" => Lang::Tsx,
            "py" | "pyi" => Lang::Python,
            _ => return None,
        })
    }

    fn language(self) -> tree_sitter::Language {
        match self {
            Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
            Lang::Ts => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Lang::Python => tree_sitter_python::LANGUAGE.into(),
        }
    }

    pub fn parse(self, source: &str) -> Option<Tree> {
        let mut parser = Parser::new();
        parser.set_language(&self.language()).ok()?;
        parser.parse(source, None)
    }
}

/// A source file read and parsed.
pub struct Parsed {
    pub path: PathBuf,
    pub lang: Lang,
    pub source: String,
    pub tree: Tree,
}

impl Parsed {
    pub fn load(path: &Path) -> Option<Parsed> {
        let lang = Lang::from_path(path)?;
        let source = std::fs::read_to_string(path).ok()?;
        Self::from_source(path, lang, source)
    }

    pub fn from_source(path: &Path, lang: Lang, source: String) -> Option<Parsed> {
        let tree = lang.parse(&source)?;
        Some(Parsed {
            path: path.to_path_buf(),
            lang,
            source,
            tree,
        })
    }

    pub fn root(&self) -> Node<'_> {
        self.tree.root_node()
    }

    pub fn text(&self, node: Node) -> &str {
        &self.source[node.byte_range()]
    }

    pub fn line_count(&self) -> usize {
        self.source.lines().count()
    }
}

/// Depth-first pre-order walk over every node.
pub fn walk<'t>(root: Node<'t>, mut f: impl FnMut(Node<'t>)) {
    let mut cursor = root.walk();
    loop {
        f(cursor.node());
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}
