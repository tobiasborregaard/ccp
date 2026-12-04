//! Reading and editing dotenv files without ever printing a value.
//!
//! Every command here reports key names, states (set / empty / missing) and
//! lengths, never the values themselves, so Claude can manage secrets it
//! never sees.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};

/// One `KEY=value` entry in a file.
#[derive(Debug, Clone)]
pub struct Entry {
    pub key: String,
    /// The value, unquoted and unescaped.
    pub value: String,
    /// Line indices (into `EnvFile::lines`) the entry spans.
    first: usize,
    last: usize,
    export: bool,
}

pub struct EnvFile {
    pub path: PathBuf,
    lines: Vec<String>,
    pub entries: Vec<Entry>,
}

fn valid_key(k: &str) -> bool {
    let mut chars = k.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

impl EnvFile {
    pub fn read(path: &Path) -> anyhow::Result<EnvFile> {
        let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        Ok(Self::parse(path, &text))
    }

    /// A missing file reads as empty, so `set` can create it.
    fn read_or_new(path: &Path) -> anyhow::Result<EnvFile> {
        if path.exists() { Self::read(path) } else { Ok(Self::parse(path, "")) }
    }

    pub fn parse(path: &Path, text: &str) -> EnvFile {
        let lines: Vec<String> = text.lines().map(str::to_string).collect();
        let mut entries = Vec::new();
        let mut i = 0;
        while i < lines.len() {
            let line = lines[i].trim_start();
            let (export, rest) = match line.strip_prefix("export ") {
                Some(r) => (true, r.trim_start()),
                None => (false, line),
            };
            let Some((key, raw)) = rest.split_once('=').filter(|(k, _)| valid_key(k.trim()))
            else {
                i += 1;
                continue;
            };
            let key = key.trim().to_string();
            let raw = raw.trim_start();
            let first = i;
            let value = match raw.chars().next() {
                Some(q @ ('"' | '\'' | '`')) => {
                    // Quoted, possibly over several lines.
                    let mut buf = raw[1..].to_string();
                    while closing_quote(&buf, q).is_none() && i + 1 < lines.len() {
                        i += 1;
                        buf.push('\n');
                        buf.push_str(&lines[i]);
                    }
                    let end = closing_quote(&buf, q).unwrap_or(buf.len());
                    let inner = &buf[..end];
                    if q == '"' { unescape(inner) } else { inner.to_string() }
                }
                _ => {
                    // Unquoted: an inline comment starts at ` #`.
                    let v = if raw.starts_with('#') { "" } else { raw.split(" #").next().unwrap_or(raw) };
                    v.trim().to_string()
                }
            };
            entries.push(Entry { key, value, first, last: i, export });
            i += 1;
        }
        EnvFile { path: path.to_path_buf(), lines, entries }
    }

    pub fn get(&self, key: &str) -> Option<&Entry> {
        self.entries.iter().rev().find(|e| e.key == key)
    }

    fn write(&self) -> anyhow::Result<()> {
        let mut text = self.lines.join("\n");
        if !text.is_empty() {
            text.push('\n');
        }
        let tmp = self.path.with_extension("ccp-tmp");
        std::fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Keep the original permissions; new secret files are owner-only.
            let perms = match std::fs::metadata(&self.path) {
                Ok(m) => m.permissions(),
                Err(_) => std::fs::Permissions::from_mode(0o600),
            };
            std::fs::set_permissions(&tmp, perms)?;
        }
        std::fs::rename(&tmp, &self.path).with_context(|| format!("cannot replace {}", self.path.display()))?;
        Ok(())
    }

    /// Replaces every line of `e` with `new` (none to delete).
    fn splice(&mut self, e: &Entry, new: Option<String>) {
        self.lines.splice(e.first..=e.last, new);
        *self = Self::parse(&self.path.clone(), &self.lines.join("\n"));
    }
}

fn closing_quote(s: &str, q: char) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' && q == '"' {
            escaped = true;
        } else if c == q {
            return Some(i);
        }
    }
    None
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

/// How a value is written: bare when safe, else double-quoted.
fn format_value(v: &str) -> String {
    let safe = v
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_-./+=:@,%~".contains(c));
    if safe {
        return v.to_string();
    }
    let mut out = String::from('"');
    for c in v.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '$' => out.push_str("\\$"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/* ------------------------------------------------------------ */
/* RANDOM VALUES                                                */
/* ------------------------------------------------------------ */

fn random_bytes(n: usize) -> anyhow::Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).map_err(|e| anyhow::anyhow!("no OS randomness: {e}"))?;
    Ok(buf)
}

const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(bytes: &[u8], url: bool) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                let mut c = B64[((n >> (18 - 6 * i)) & 63) as usize] as char;
                if url {
                    c = match c { '+' => '-', '/' => '_', c => c };
                }
                out.push(c);
            } else if !url {
                out.push('=');
            }
        }
    }
    out
}

/// `kind[:n]`: hex / sha256 / sha512 / base64 / base64url (n bytes),
/// alnum (n chars), uuid. Returns the value and a description of it.
pub fn generate(spec: &str) -> anyhow::Result<(String, String)> {
    let (kind, n) = match spec.split_once(':') {
        Some((k, n)) => (k, Some(n.parse::<usize>().with_context(|| format!("bad length in {spec:?}"))?)),
        None => (spec, None),
    };
    ensure!(n.is_none_or(|n| (1..=1024).contains(&n)), "length must be 1..=1024");
    let value = match kind {
        "hex" | "sha256" | "sha512" => {
            let bytes = n.unwrap_or(if kind == "sha512" { 64 } else { 32 });
            random_bytes(bytes)?.iter().fold(String::new(), |mut s, b| {
                let _ = write!(s, "{b:02x}");
                s
            })
        }
        "base64" => base64(&random_bytes(n.unwrap_or(32))?, false),
        "base64url" => base64(&random_bytes(n.unwrap_or(32))?, true),
        "alnum" => {
            const SET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
            let want = n.unwrap_or(32);
            let mut s = String::new();
            while s.len() < want {
                for b in random_bytes(want * 2)? {
                    // 62 * 4 = 248: reject the rest to stay unbiased.
                    if b < 248 && s.len() < want {
                        s.push(SET[(b % 62) as usize] as char);
                    }
                }
            }
            s
        }
        "uuid" => {
            ensure!(n.is_none(), "uuid takes no length");
            let mut b = random_bytes(16)?;
            b[6] = (b[6] & 0x0f) | 0x40;
            b[8] = (b[8] & 0x3f) | 0x80;
            let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
            format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
        }
        _ => bail!("unknown generator {kind:?}; use hex[:bytes], sha256, sha512, base64[:bytes], base64url[:bytes], alnum[:chars] or uuid"),
    };
    let desc = format!("random {kind}, {} chars", value.chars().count());
    Ok((value, desc))
}

/* ------------------------------------------------------------ */
/* COMMANDS                                                     */
/* ------------------------------------------------------------ */

/// `.env`, `.env.local`, `.env.production`, `prod.env`, ... in `dir`.
pub fn env_files_in(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.file_name().and_then(|n| n.to_str()).is_some_and(is_env_name))
        .collect();
    files.sort();
    files
}

pub fn is_env_name(name: &str) -> bool {
    (name == ".env" || name.starts_with(".env.") || name.ends_with(".env") || name == ".envrc")
        && !name.ends_with(".ccp-tmp")
}

fn default_files(files: Vec<PathBuf>) -> anyhow::Result<Vec<PathBuf>> {
    if !files.is_empty() {
        return Ok(files);
    }
    let found = env_files_in(Path::new("."));
    ensure!(!found.is_empty(), "no .env files here; name one");
    Ok(found)
}

fn name(p: &Path) -> String {
    p.display().to_string().trim_start_matches("./").to_string()
}

/// Keys per file, `(empty)` marked. Values never shown.
pub fn list(files: Vec<PathBuf>) -> anyhow::Result<String> {
    let mut out = String::new();
    for f in default_files(files)? {
        let env = EnvFile::read(&f)?;
        let _ = writeln!(out, "{} ({} keys)", name(&f), env.entries.len());
        for e in &env.entries {
            let state = if e.value.is_empty() { " (empty)".to_string() } else { String::new() };
            let _ = writeln!(out, "  {}{state}", e.key);
        }
    }
    Ok(out)
}

/// Key x file matrix. Equal values share a letter (A, B, ...), so files can
/// be compared without seeing what is in them.
pub fn check(files: Vec<PathBuf>) -> anyhow::Result<String> {
    let files = default_files(files)?;
    let envs: Vec<EnvFile> = files.iter().map(|f| EnvFile::read(f)).collect::<anyhow::Result<_>>()?;
    let mut keys: Vec<String> = Vec::new();
    for env in &envs {
        for e in &env.entries {
            if !keys.contains(&e.key) {
                keys.push(e.key.clone());
            }
        }
    }
    let names: Vec<String> = files.iter().map(|f| name(f)).collect();
    let kw = keys.iter().map(String::len).max().unwrap_or(3).max(3);
    let mut out = String::new();
    let _ = write!(out, "{:kw$}", "key");
    for n in &names {
        let _ = write!(out, "  {n}");
    }
    out.push('\n');
    for key in &keys {
        let _ = write!(out, "{key:kw$}");
        let mut letters: BTreeMap<&str, char> = BTreeMap::new();
        for (env, n) in envs.iter().zip(&names) {
            let cell = match env.get(key) {
                None => "missing".to_string(),
                Some(e) if e.value.is_empty() => "empty".to_string(),
                Some(e) => {
                    let next = (b'A' + letters.len() as u8) as char;
                    let l = *letters.entry(e.value.as_str()).or_insert(next);
                    format!("set:{l}")
                }
            };
            let _ = write!(out, "  {cell:w$}", w = n.len());
        }
        out.push('\n');
    }
    out.push_str("(set:X = has a value; the same letter in a row means the same value)\n");
    Ok(out)
}

pub enum Source {
    Generate(String),
    Stdin,
    /// `FILE:KEY`
    From(String),
}

pub fn set(file: &Path, key: &str, source: Source, if_missing: bool) -> anyhow::Result<String> {
    ensure!(valid_key(key), "invalid key name {key:?}");
    let mut env = EnvFile::read_or_new(file)?;
    if if_missing && env.get(key).is_some_and(|e| !e.value.is_empty()) {
        return Ok(format!("{key} already set in {}; left unchanged\n", name(file)));
    }
    let (value, desc) = match source {
        Source::Generate(spec) => generate(&spec)?,
        Source::Stdin => {
            let mut v = String::new();
            std::io::stdin().read_to_string(&mut v).context("cannot read stdin")?;
            let v = v.strip_suffix('\n').unwrap_or(&v);
            let v = v.strip_suffix('\r').unwrap_or(v).to_string();
            ensure!(!v.is_empty(), "stdin was empty; nothing set");
            let d = format!("from stdin, {} chars", v.chars().count());
            (v, d)
        }
        Source::From(spec) => {
            let (f, k) = spec.rsplit_once(':').context("--from takes FILE:KEY")?;
            let other = EnvFile::read(Path::new(f))?;
            let e = other.get(k).with_context(|| format!("{k} not in {f}"))?;
            ensure!(!e.value.is_empty(), "{k} is empty in {f}");
            let d = format!("copied from {f}:{k}, {} chars", e.value.chars().count());
            (e.value.clone(), d)
        }
    };
    let verb = match env.get(key).cloned() {
        Some(e) => {
            let prefix = if e.export { "export " } else { "" };
            env.splice(&e, Some(format!("{prefix}{key}={}", format_value(&value))));
            "updated"
        }
        None => {
            env.lines.push(format!("{key}={}", format_value(&value)));
            "added"
        }
    };
    env.write()?;
    Ok(format!("{key} {verb} in {} ({desc}; value not shown)\n", name(file)))
}

pub fn rename(file: &Path, old: &str, new: &str) -> anyhow::Result<String> {
    ensure!(valid_key(new), "invalid key name {new:?}");
    let mut env = EnvFile::read(file)?;
    ensure!(env.get(new).is_none(), "{new} already exists in {}", name(file));
    let e = env.get(old).cloned().with_context(|| format!("{old} not in {}", name(file)))?;
    // Swap only the name, keeping the value text exactly as written.
    let line = &env.lines[e.first];
    let at = line.find(old).context("key not found on its line")?;
    let renamed = format!("{}{new}{}", &line[..at], &line[at + old.len()..]);
    env.lines[e.first] = renamed;
    env.entries.clear();
    env.write()?;
    Ok(format!("{old} renamed to {new} in {}\n", name(file)))
}

pub fn unset(file: &Path, key: &str) -> anyhow::Result<String> {
    let mut env = EnvFile::read(file)?;
    let mut n = 0;
    while let Some(e) = env.get(key).cloned() {
        env.splice(&e, None);
        n += 1;
    }
    ensure!(n > 0, "{key} not in {}", name(file));
    env.write()?;
    Ok(format!("{key} removed from {}\n", name(file)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quotes_exports_comments_and_multiline() {
        let env = EnvFile::parse(
            Path::new(".env"),
            "# c\nA=1\nexport B=\"x \\\"y\\\"\"\nC='lit $x'\nD= # nothing\nE=\"line1\nline2\"\nF=v # note\n",
        );
        let get = |k: &str| env.get(k).unwrap().value.clone();
        assert_eq!(get("A"), "1");
        assert_eq!(get("B"), "x \"y\"");
        assert!(env.get("B").unwrap().export);
        assert_eq!(get("C"), "lit $x");
        assert_eq!(get("D"), "");
        assert_eq!(get("E"), "line1\nline2");
        assert_eq!(get("F"), "v");
        assert_eq!(env.entries.len(), 6);
    }

    #[test]
    fn generators_have_the_right_shape() {
        assert_eq!(generate("hex:16").unwrap().0.len(), 32);
        assert_eq!(generate("sha256").unwrap().0.len(), 64);
        assert_eq!(generate("sha512").unwrap().0.len(), 128);
        assert_eq!(generate("base64:32").unwrap().0.len(), 44);
        assert!(!generate("base64url:32").unwrap().0.contains(['+', '/', '=']));
        assert_eq!(generate("alnum:40").unwrap().0.len(), 40);
        let u = generate("uuid").unwrap().0;
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert_ne!(generate("hex").unwrap().0, generate("hex").unwrap().0);
        assert!(generate("md5").is_err());
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64(b"f", false), "Zg==");
        assert_eq!(base64(b"fo", false), "Zm8=");
        assert_eq!(base64(b"foo", false), "Zm9v");
        assert_eq!(base64(b"\xfb\xff", true), "-_8");
    }

    #[test]
    fn format_value_round_trips() {
        for v in ["plain", "with space", "q\"uote", "back\\slash", "multi\nline", "$HOME"] {
            let text = format!("K={}", format_value(v));
            assert_eq!(EnvFile::parse(Path::new(".env"), &text).get("K").unwrap().value, v);
        }
    }
}
