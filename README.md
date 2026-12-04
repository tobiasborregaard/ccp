# ccp: code understanding for Claude Code, in few tokens

A tree-sitter based CLI that answers "what is here and where" without
reading whole files, edits code by symbol name, manages `.env` files without
revealing values, and feeds a live graph of Claude's work to the codegraph
app (`../codegraph`). Languages: Rust, TypeScript/JavaScript, Python.

```
ccp overview [ROOT]                           git, languages, layout, manifests, dotfiles (key names only)
ccp map [PATH...] [--pub] [--docs] [--limit N] [--generated]
ccp outline FILE... [--pub]                   symbols with line ranges and docs
ccp show SYMBOL [--in DIR] [--all]            Name, Type::method, Class.method, file:line, file:A-B
ccp refs NAME [--in DIR] [--limit N]          syntax-aware references
ccp deps [FILE] [--root DIR] [--symbols]      imports / importers, or whole graph + hubs
ccp replace TARGET [--in DIR] [--dry-run] [--force]   < new code on stdin
ccp insert --after|--before TARGET ...                < new code on stdin
ccp env [list|check|set|rename|unset]         .env management, values never printed
ccp watch [--interval S]                      stream file/git changes to the live feed
```

Measured: a 2 MB Rust repo maps to 18 KB; a 2.1 MB React frontend (600
files, 220 of them a generated OpenAPI client) maps to 25 KB covering every
directory. `outline` is ~10% of a file; `show` of a method is a few hundred
bytes.

`map` keeps output under `--limit` lines (default 400) by degrading: full
signatures, then top-level only, then names (`Type{methods}`), then one line
per directory. Generated files ("do not edit" headers) appear as a
names-only API surface unless `--generated` is given.

`replace`/`insert` refuse edits that would add syntax errors. Secret-looking
constants (`API_KEY = "..."`) are masked in maps.

`ccp env set KEY --gen sha256|hex:N|sha512|base64:N|base64url:N|alnum:N|uuid`
generates from the OS RNG; `--stdin` and `--from FILE:KEY` also keep values
out of the terminal. `ccp env check` compares files with letters
(`set:A` = same value) instead of values.

## Live view in codegraph

Every call updates `~/.cache/ccp/live.json` (codegraph's graph format plus
an activity log). The graph is rebuilt only when files change. In
`../codegraph/ui`: `npm run dev` and open `http://localhost:5173/?live=1`, or
click "Follow Claude (live)" in the Tauri app. Files Claude read, edited,
changed and added are coloured, fresh events pulse, and the side panel lists
every command and repo event. `ccp watch` captures changes made between
calls (by any tool or editor). `CCP_LIVE=0` disables the feed.

## Install / update

```
./install.sh            # build + install binary to ~/.cargo/bin, skill to ~/.claude/skills/ccp
./install.sh --pull     # git pull first, then install (update)
./install.sh --check    # installed vs source versions
./install.sh --uninstall
```

## Test

```
cargo test
```

## 0.3: check, agents, hooks, live view

- `ccp check [--changed] [--tool tsc]`: the project's tsc / eslint / cargo
  clippy / ruff / mypy, one line per finding with its source line, errors first.
  `--changed` narrows warnings to the changed files but keeps errors anywhere
  (a changed type breaks its callers); cargo runs with `--workspace --all-targets`.
- `ccp show file.rs:Type::method` and `ccp show engine.rs:Name` (the end of a
  path, when one file matches) pick one of several same-named definitions.
- `ccp agent <name> --task "..."`: names this session's work in the live view
  (`CCP_AGENT=<name>` for subagents sharing a session).
- `ccp ui [--ensure]`: the live view at http://localhost:6001 (built into the
  binary: WebGPU, Canvas 2D fallback, no framework). Port 6000 is refused by
  browsers. `ccp clear [--all]` empties the history.
- `install.sh` also installs Claude Code hooks (`--no-hooks` to skip): the
  session start launches the view and points Claude at ccp; `.env` files are
  kept out of Read/Grep; a big whole-file Read is turned back to ccp once;
  Read/Edit/Write show in the live view.

Tab completion (commands, flags, project symbols for `show`/`refs`, paths):
add `source <(COMPLETE=zsh ccp)` to `~/.zshrc` (bash: `COMPLETE=bash`).
