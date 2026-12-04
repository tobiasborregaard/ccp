---
name: ccp
description: Token-efficient code understanding, editing and checking with the `ccp` CLI (Rust, TypeScript/JavaScript, Python), plus habits that save tokens. Use it BEFORE reading whole files: orienting in a repo, "how does X work", "where is Y", "what uses Z", reviewing unfamiliar code, changing a whole function or class, type checking / linting after changes (`ccp check`), work split across several agents (`ccp agent`), and any work that touches .env / secrets (names only, never values).
---

# ccp: structure first, bodies second

`ccp` parses code with tree-sitter and prints compact text with line
numbers: a 2 MB repo maps into ~25 KB. Reach for it before `Read` of whole
files and before `grep` for identifiers. Run `ccp <cmd> --help` for flags.

## Understand

| Question | Command |
|---|---|
| What is this project? (git, languages, layout, scripts, deps, every dotfile/config with key names, never values) | `ccp overview` |
| What is in this repo / directory? | `ccp map [path]` (`--pub` API only, `--docs` doc lines) |
| What is in this file? | `ccp outline <file>` (line ranges, fields, first doc line) |
| Show this function / type | `ccp show Name`, `Type::method`, `Class.method`, `file:line`, `file:A-B`; several at once: `ccp show A B::m file.rs:120` |
| Where is it used? | `ccp refs name [more names] [--in dir]` (no hits in comments/strings; `def` marks definitions) |
| Who imports this file, what does it import? | `ccp deps <file>` |
| How is the project wired, which files are hubs? | `ccp deps` |

`map` fits any repo in `--limit` lines (400) by degrading: signatures, then
top-level only, then names (`Type{methods}`), then one line per directory.
On a big repo (say 20k+ lines) the root map is down to one line per
directory and says little: map the subdirectory you care about, or skip
`map` and start from an entry point (recipes below). Generated code ("do not edit" headers, e.g. OpenAPI clients) is shown as a
names-only API surface; `--generated` gives full signatures.

Forgiving forms: `ccp show path/file.ts` (or a directory) prints its outline;
`ccp show file.ts:Name` or `file.rs:Type::method` looks only in that file;
`ccp show file.ts:20-60` prints those lines. The file part may be just its
end (`engine.rs:Name`, `views/sources.rs:draw`) when only one file matches;
otherwise ccp lists the matches. Up to 3 definitions print in full, more
are listed with `file:line` so you can pick one. `ccp refs` takes
identifiers, and anything with dots or spaces (`import.meta.env`) is
matched as text; a miss suggests similar names.

## Recipes

**Where does feature X live?** Features start at a string: a route
(`"/api/setup"`), a CLI subcommand, a config key, a UI label, an error
message. `refs` skips strings, so `Grep` for the string
(`files_with_matches` first), then `ccp show` the handler it names and
follow the calls with `ccp show`. The candidate list of an ambiguous
`ccp show name` is a quick map of every layer (trait, impls, handler).

**Changing a type's fields or a function's signature?** Make the change
with `ccp edit` (or `replace`/`insert`): its output ends with
`may need updating:` and the struct literals or call sites that no longer
fit, test fixtures included. Fix those in the same next `ccp edit`, then
`ccp check`, then the tests. No such lines: nothing else needs the change.

**Two definitions with the same name?** (a trait method and the inherent
one, `Engine::run` in two files) Use `ccp show engine.rs:Engine::run` or
`ccp show src/engine.rs:120` (the innermost symbol at that line).

**Working in another repo?** ccp works from the current directory and the
shell's cwd can reset between calls: start each command with
`cd <repo> && ccp ...`.

## Change

Output tokens are the expensive ones, so send only the new lines. **`ccp edit`
is the default way to change code**: many edits in one call, each anchored
by a symbol plus a short marker, all or nothing.

```bash
ccp edit <<'EOF'
@ engine.rs:Engine::sync after "let cfg ="
let retries = cfg.retries;
@ SourceStatus end
pub path: String,
@ src/lib.rs start
use std::io;
@ Engine::sync replace "old_call("
new_call(x)?;
@ Engine::sync delete "dbg!("
@ Engine::sync sub "timeout: 5" "timeout: 30"
EOF
```

- Header: `@ <target> <op> [args]`. Target: anything `ccp show` takes
  (`Name`, `Type::method`, `file:Name`, `engine.rs:Name`) or a file path
  (the whole file). The body is every line up to the next `@ ` header.
- Ops: `end`/`start` (after the last / before the first member or
  statement: a new field, method or statement; for a file, end of file /
  after the imports), `after`/`before`/`replace "marker"`,
  `delete "marker"` (no body), `sub "old" "new"` (no body; old must occur
  once in the symbol).
- A marker is a short substring of ONE line, unique in the symbol. If it
  matches nothing or several lines, ccp lists the candidates and writes
  nothing. Use `\"` for a quote inside a marker.
- Write bodies at column 0: they are re-indented to the anchor. A leading
  empty body line gives a blank line before it. A body line that really
  starts with `@ ` is written `\@ `.
- `end` of a function goes before its closing brace, after a tail
  expression: to add a statement before `Ok(x)`, use `before "Ok(x)"`.
- Nothing is written if any edit fails or adds syntax errors (`--force`
  writes anyway); `--dry-run` prints a compact diff. The output is one line
  per file plus any `may need updating:` hints: trust it and don't re-read.

Rewriting a whole definition is simpler with `replace`, and adding one next
to another with `insert`:

```bash
ccp replace Type::method <<'EOF'
    pub fn method(&self) -> u32 {
        42
    }
EOF
ccp insert --after Type::method <<'EOF'
    pub fn other(&self) {}
EOF
ccp replace src/lib.rs:10-14 <<'EOF'   # any line range
...
EOF
```

- `replace` swaps exactly what `ccp show` prints: the definition plus its doc
  comments, attributes and decorators. Write the replacement with the right
  indentation.
- Ambiguous names fail and list the candidates. Qualify them (`Type::name`),
  narrow with `--in dir`, or use `file:line`.
- Avoid Python/sed find-and-replace scripts and the Edit tool with long old
  text: both repeat code you didn't change. Never Read a file just to edit it.

## Secrets and .env

Never `cat`, `Read` or `grep` an env file: values would enter the
conversation. Use:

```bash
ccp env                                  # key names per .env* file, (empty) marked
ccp env check [a b ...]                  # key x file matrix: set:A / empty / missing; same letter = same value
ccp env set API_TOKEN --gen sha256       # random 64 hex chars; also hex:N, sha512, base64:N, base64url:N, alnum:N, uuid
ccp env set DB_URL --from .env.prod:DB_URL --file .env.staging   # copy between files
ccp env set KEY --gen uuid --if-missing  # idempotent setup
ccp env rename OLD NEW [--file f]        # keeps the value
ccp env unset KEY [--file f]
```

When the user must supply a real secret, have them run it themselves so it
never passes through the chat: `! ccp env set STRIPE_KEY --stdin --file .env`
and they paste the value, or pipe from a file or password manager.
Keep `.env` permissions: ccp preserves them and creates new files as 0600.

## Check (type check and lint)

After a change, instead of running tsc / eslint / cargo clippy / ruff / mypy
yourself, run:

```bash
ccp check                 # every checker the project has, in parallel
ccp check --changed       # findings in files changed since HEAD, plus errors anywhere (a change breaks callers)
ccp check --tool tsc      # one tool (tsc, eslint, cargo, ruff, mypy)
ccp check src/pages/ai    # only findings under these paths
```

One line per finding, `file:line:col CODE message`, plus the offending source
line, errors first; warnings are hidden while there are errors
(`--warnings`); past `--limit` (40) the rest is counted by code. Fix from
these lines with `ccp show` / `ccp replace` instead of re-reading files. On a
real project this was 8 KB instead of 100 KB of raw tsc + eslint output.

- `--changed` narrows warnings, not errors: an error in a file you did not
  touch is shown (and counted as such), because a changed struct or
  signature breaks its callers. Path filters do hide errors elsewhere, and
  the summary says how many.
- Rust runs `cargo clippy --workspace --all-targets`, so tests, examples and
  every workspace crate are compiled. A compile check is not a test run: run
  the tests too (`cargo test -q 2>&1 | grep -E "test result|FAILED|panicked"`).

## Several agents

When work is split over agents, every agent names itself first, so the live
view shows who works where:

```bash
ccp agent lead --task "fix the login flow"            # main session, once
```

Subagents share their parent's session id, so a subagent puts
`CCP_AGENT=<name>` in front of EVERY ccp command (register its task with
`CCP_AGENT=<name> ccp agent <name> --task "..."`). Shell cwd may reset between
calls: start each command with `cd <repo> &&`. An agent's LAST command is
`CCP_AGENT=<name> ccp agent --done` (main session: `ccp agent --done`), so it
leaves the live view instead of hanging there. When you spawn subagents, put
these three rules and their name in their prompt.

`ccp agent --prune` clears agents idle for 2+ minutes (`--idle MIN`); the view
has a "clear idle" button, and drops agents idle for 10 minutes by itself.

Pick a short role-like name (explorer, reviewer, tester, fixer, planner,
docs...): the name picks the agent's icon. `ccp agent` without a name prints
the current one.

## Saving tokens in general

- Orient with `ccp overview`, then `ccp map` (of a subdirectory on a big
  repo), then `ccp outline` and `ccp show`. Read a file only at the line ranges you need (`Read` with
  `offset`/`limit`).
- Don't re-read files already in context; after your own edits, trust the
  tool result.
- Search narrowly: `Grep` with `output_mode: files_with_matches` or a
  `glob`/`type` filter first, content after. Use `ccp refs` for identifiers.
- Check with `ccp check`, not raw tsc/eslint/clippy output.
- Quiet commands: `cargo build -q`, `cargo test -q 2>&1 | tail -20`,
  `npm run build --silent`, `git status --short`, `git diff --stat` before a
  full diff, `git log --oneline -10`.
- ccp caps its own output (outline 400 lines, refs 80 hits, ambiguous
  `show` lists 30) with a `… N more (use …)` footer: don't pipe it into
  `head`. Definitions from `show` are never cut. For other commands:
  `| tail -30`, or write big outputs to a scratch file and read the part
  you need.
- Batch independent tool calls in one message; don't spawn subagents for
  lookups that `ccp` answers in one call.
- One `ccp edit` script for all the small changes of a step; one `ccp show A B C`
  for all the definitions you need.

## Live view

Every ccp call (and, with the hooks installed, every Read/Edit/Write) updates
the live feed in `~/.cache/ccp/`: the project graph, who did what, the files
read or edited, tokens saved, and repo events (files changed, commits).
`ccp ui --ensure` serves the view at http://localhost:6001 (`CCP_UI_PORT`;
browsers refuse port 6000); the SessionStart hook starts it automatically.
`ccp clear` empties this project's history (`--all`: every project).
`ccp watch` streams file changes even between calls. `CCP_LIVE=0` turns the
feed off.

## Hooks (installed by install.sh)

- SessionStart: starts the live view and reminds you to use ccp.
- Before Read/Grep: `.env` files are refused (use `ccp env`). A whole-file
  Read of a source file over 300 lines is turned back once per file with a
  pointer to `ccp outline` / `ccp show`; reading again, or with
  offset/limit, goes through.
- After Read/Edit/Write: recorded in the live view.

## Limits

- Languages: Rust, TS/JS, Python. Other files: fall back to Read/Grep.
- `refs` matches identifier text (or plain text for dotted names), not
  resolved bindings, and never strings or comments: use Grep for routes,
  keys and messages.
- JS/TS written as callbacks (`route(/^\/repos$/, async () => …)`, big
  template literals) outlines poorly: anonymous handlers have no name to
  show. `Grep -n` the route or string and `Read` that line range.
- Rust `deps` follows `mod` and `use crate::/self::/super::/<workspace crate>::`,
  not inline paths. TS follows relative, `@/` and `~/` imports, and `src/`.
