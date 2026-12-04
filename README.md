# ccp

**Code understanding for Claude Code, in a fraction of the tokens.**

`ccp` is a small Rust CLI that parses your code with tree-sitter and answers
the questions an AI coding agent keeps asking, *what is in this repo, where
is this defined, who uses it, did my change break anything*, in compact,
line-numbered text instead of whole files. It also edits code by symbol
name, runs your type checkers and linters as one-line findings, and manages
`.env` files without a single secret value ever entering the conversation.

Languages: **Rust, TypeScript/JavaScript, Python.** Honours `.gitignore`.

```
$ ccp show engine.rs:Engine::sync_workspace
== src/engine.rs:3064-3107 Engine::sync_workspace (method)
    /// Pull the workspace repo now (single-repo mode only). Pipelines are re-read from disk on
    /// every request, so new commits take effect immediately; cached analysis is dropped.
    pub async fn sync_workspace(&self) -> Result<WorkspaceInfo> {
        let mode = self.st().repo.clone();
        …
```

## Why

An agent that reads whole files to find one function pays for every line of
them, and pays again when it re-reads after an edit. On a real 2.4 MB
Rust/JS project ([measured](#numbers)):

| To learn… | Reading files | With ccp |
|---|---|---|
| what the whole project contains | 2.4 MB | **17 KB** `ccp map` |
| what is in a 217 KB file | 217 KB | **22 KB** `ccp outline` |
| one method | 217 KB | **2 KB** `ccp show Type::method` |
| every use of a type, across 10 files | grep + reads | **3 KB** `ccp refs Type` |
| whether the workspace builds and lints clean | pages of `cargo clippy` | **one line**: `cargo clippy: ok` |

Less context also means fewer turns: an exact symbol and its line range
answer the question directly, so the agent doesn't have to look around.

## Quick start

```bash
git clone git@github.com:tobiasborregaard/ccp.git
cd ccp
./install.sh        # binary -> ~/.cargo/bin/ccp, skill -> ~/.claude/skills/ccp, hooks
```

Needs a Rust toolchain (edition 2024, Rust 1.85+) and git. Start a new
Claude Code session: the skill tells Claude when to reach for `ccp`, and the
hooks keep it honest (see [Claude Code integration](#claude-code-integration)).

```bash
./install.sh --pull       # update from git, then install
./install.sh --check      # installed vs source version
./install.sh --no-hooks   # binary and skill only
./install.sh --uninstall
```

Tab completion, symbols included: `source <(COMPLETE=zsh ccp)` in `~/.zshrc`
(bash: `COMPLETE=bash`).

## A tour

### Understand

```bash
ccp overview                 # git state, languages, layout, manifests, scripts, every config file (key names only)
ccp map [PATH]               # every file with its definitions as one-line signatures
ccp outline FILE...          # symbols with line ranges, fields and first doc line
ccp show NAME...             # the source of definitions, docs and attributes included
ccp refs NAME...             # where identifiers are used, from the syntax tree
ccp deps [FILE]              # imports and importers, or the whole graph with its hub files
```

`ccp show` accepts whatever is quickest to type:

| Form | Example |
|---|---|
| name | `ccp show parse_config` |
| method | `ccp show Engine::run`, `ccp show Store.save` |
| in one file | `ccp show src/engine.rs:Engine::run` |
| file by its tail, if unique | `ccp show engine.rs:Engine::run` |
| innermost symbol at a line | `ccp show src/engine.rs:120` |
| a line range | `ccp show src/engine.rs:120-160` |
| a file or directory | `ccp show src/tui` (its outline) |

Ambiguous names list their candidates with `file:line`, which is often the
fastest map of every layer a feature passes through.

`ccp map` always fits in `--limit` lines (400): it degrades from full
signatures to top-level names to `Type{methods}` to one line per directory.
Generated code (a `do not edit` header, OpenAPI clients) shows as a
names-only API surface. Secret-looking constants (`API_KEY = "…"`) are masked.

`ccp refs` skips comments and strings, so its hits are real uses, and marks
definitions with `def`. Both take several targets per call. Output is capped
with a `… N more (use …)` footer (outline 400 lines, refs 80 hits), but a
definition you asked for by name is always printed whole.

### Change

For an agent, output tokens are the expensive ones, and a classic edit
repeats old code just to find its place. `ccp edit` sends only the new
lines: each edit is anchored by a symbol and a short marker, and a whole
step's edits, across files, go in one call.

```bash
ccp edit <<'EOF'
@ model.rs:Status end
pub path: String,
@ engine.rs:Engine::sync after "let cfg ="
let retries = cfg.retries;
@ Engine::sync sub "timeout: 5" "timeout: 30"
@ Engine::sync delete "dbg!("
EOF
```
```
src/model.rs: 1 edit, +1 -0 (line 3)
src/engine.rs: 3 edits, +2 -2 (lines 6-7)
syntax ok
may need updating: 1 struct literal of Status (fields +path)
  src/main.rs:5  let s = Status { name: "a".into() };
```

- **Ops:** `end`/`start` (a new field, method or statement), `after`,
  `before` and `replace "marker"`, `delete "marker"`, `sub "old" "new"`.
  A marker is a short piece of one line that must be unique inside the
  symbol; otherwise ccp lists the candidates.
- **Indentation:** bodies are written at column 0 and re-indented to fit
  where they land.
- **All or nothing:** every edit is resolved and applied in memory, each
  touched file is syntax-checked, and only then is everything written.
  `--dry-run` shows a compact diff.
- **Impact hints:** when a struct's fields or a function's parameters
  change, the output lists the struct literals and call sites that no
  longer fit (Rust, Python, TS/JS), so the follow-up fix needs no extra
  lookup.

Whole definitions can be swapped or added directly; these give the same
hints:

```bash
ccp replace Engine::run < new_run.rs          # swap a definition (docs and attributes included)
ccp replace src/lib.rs:10-14 < lines.rs       # or any line range
ccp insert --after Engine::run < method.rs    # add next to a symbol
```

Edits that would add syntax errors are refused and nothing is written
(`--force` writes anyway, `--dry-run` previews).

### Check

```bash
ccp check                    # every checker the project has, in parallel
ccp check --changed          # warnings only for files you changed; errors from anywhere
ccp check --tool tsc         # one tool
ccp check src/pages          # findings under a path
```

Runs whatever the project has: `tsc` and `eslint` from `node_modules/.bin`,
`cargo clippy --workspace --all-targets` (or `cargo check`), and `ruff` and
`mypy` from the virtualenv. Each finding is one line plus the offending
source line, errors first:

```
cargo clippy: 1 error (1 in unchanged files, shown: the change likely caused it)  [changed files only: 1]
src/tui/tests.rs:74:29 E0063 missing field `path` in initializer of `sources::SourceStatus`
    | app.data.sources = vec![SourceStatus {
```

`--changed` filters warnings but never hides errors: adding a struct field
breaks the test fixture you didn't touch, and that is exactly the error you
need to see.

### Secrets

The agent never needs to see a secret, so ccp never prints one:

```bash
ccp env                                      # key names per .env* file, empty ones marked
ccp env check                                # key x file matrix: set:A / empty / missing (same letter = same value)
ccp env set API_TOKEN --gen sha256           # also hex:N, sha512, base64:N, base64url:N, alnum:N, uuid
ccp env set DB_URL --from .env.prod:DB_URL --file .env.staging
ccp env set STRIPE_KEY --stdin --file .env   # for you to run: the value goes straight to the file
ccp env rename OLD NEW
ccp env unset KEY
```

File permissions are kept, and new files are created `0600`. With the hooks
installed, `Read` and `Grep` refuse `.env` files outright.

## Claude Code integration

`install.sh` installs a skill (`~/.claude/skills/ccp/SKILL.md`) and hooks in
`~/.claude/settings.json` (a backup is kept):

- **Session start:** launches the live view and reminds Claude to use ccp.
- **Before `Read`/`Grep`:** refuses `.env` files. A whole-file `Read` of a
  source file over 300 lines is sent back once with a pointer to
  `ccp outline` / `ccp show`; a second attempt, or a read with
  offset/limit, goes through.
- **After `Read`/`Edit`/`Write`:** records the file in the live view.

### Several agents

When work is split across subagents, each names itself so you can see who
is working where:

```bash
ccp agent lead --task "fix the login flow"
CCP_AGENT=tester ccp agent tester --task "regression tests"   # subagents prefix every call
CCP_AGENT=tester ccp agent --done                              # and sign off at the end
```

### Live view

Every ccp call, plus every `Read`/`Edit`/`Write` once the hooks are in, feeds
a live graph of the project at **http://localhost:6001**. It shows files
read, edited, changed and added, who touched them, tokens saved, and repo
events such as commits. When code is inserted, by `ccp edit`,
`replace`/`insert` or Claude's own `Edit`/`Write`, a short popup with the new
lines and their line numbers hangs below the file for a few seconds
(secret-looking values hidden, never for `.env` files; the `code` checkbox
turns it off). It is served by the binary itself (WebGPU with a
Canvas 2D fallback, no framework). `ccp ui --ensure` starts it,
`ccp watch` also captures changes made between calls, `ccp clear` resets
the history, and `CCP_LIVE=0` turns it off.

## Numbers

Measured on a 2.4 MB, 68-file Rust + JavaScript project:

| Command | Output | vs. source |
|---|---|---|
| `ccp map` | 17 KB | 0.7% of the repo |
| `ccp map src/tui` | 14 KB | 2.9% of 493 KB |
| `ccp outline src/engine.rs` | 22 KB | 10% of 217 KB |
| `ccp show Engine::sync_workspace` | 2 KB | 0.9% of the file |
| `ccp refs SourceStatus` (40 refs, 10 files) | 3 KB | — |
| `ccp check` on a clean workspace | 17 bytes | — |

Earlier measurements: a 2 MB Rust repo maps to 18 KB, and a 2.1 MB React
frontend (600 files, 220 of them a generated API client) maps to 25 KB with
every directory covered.

## How it works

- **Parsing:** tree-sitter grammars for Rust, TypeScript/TSX/JavaScript and
  Python. Files are walked with `ignore` (gitignore-aware) and parsed in
  parallel with `rayon`.
- **Symbols:** one extractor turns every syntax tree into nested
  definitions with byte and line ranges, doc comments, attributes and
  decorators. `map`, `outline`, `show`, `replace` and `insert` all work from
  that.
- **References:** identifier nodes, never comments or strings. They match by
  name, not by resolved binding.
- **Dependencies:** Rust `mod` / `use crate::|self::|super::|<workspace
  crate>::`; TS relative, `@/`, `~/` and `src/` imports; Python imports.
- **Edits:** the new file is re-parsed before it is written. An edit that
  adds syntax errors is refused unless you pass `--force`.

## Limits

- Three language families. Anything else: fall back to grep and line ranges.
- `refs` is by name, so two unrelated `run` methods share hits. Narrow with
  `--in DIR` or qualified `show` targets.
- JS written as anonymous callbacks (`route(/^\/x$/, async () => …)`) and
  big template literals outlines thinly. Grep for the route string instead.

## Development

```bash
cargo test           # unit tests + CLI tests against fixtures in tests/fixtures
ccp check            # ccp checks itself
```

Code map: `src/main.rs` (CLI), `symbols.rs` (extraction), `target.rs`
(resolving `show`/`replace` targets), `edit.rs` (replace/insert),
`script.rs` (`ccp edit`), `impact.rs` (may-need-updating hints),
`check.rs`, `env.rs`, `imports.rs` (deps), `overview.rs`, `live.rs` +
`ui.rs` (live view), `hook.rs` (Claude Code hooks).

## License

GPL-3.0-or-later, see [LICENSE](LICENSE). You can use, study, change and
share ccp freely. If you distribute it or a modified version, you must
share the source under the same license.
