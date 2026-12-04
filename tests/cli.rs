use std::path::Path;
use std::process::Command;

fn ccp(args: &[&str]) -> String {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let out = Command::new(env!("CARGO_BIN_EXE_ccp"))
        .args(args)
        .current_dir(fixtures)
        .env("CCP_LIVE", "0")
        .output()
        .unwrap();
    assert!(out.status.success(), "ccp {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn has(out: &str, line: &str) {
    assert!(out.lines().any(|l| l.trim_end() == line), "missing line {line:?} in:\n{out}");
}

#[test]
fn map_rust_lists_signatures_without_bodies() {
    let out = ccp(&["map", "rs"]);
    has(&out, "rs/src/lib.rs (22L)");
    has(&out, "  9 pub fn start(cfg: Cfg) -> Client");
    has(&out, "  11 impl Client");
    has(&out, "    13 pub fn new(cfg: Config) -> Self");
    has(&out, "  26 impl Send for Client");
    // test module collapsed, `mod x;` declarations left to `deps`
    has(&out, "  19 mod tests");
    assert!(!out.contains("it_starts"));
    assert!(!out.contains("mod net"));
    assert!(!out.contains("Client { cfg }"));
}

#[test]
fn map_pub_hides_private_but_keeps_trait_impls() {
    let out = ccp(&["map", "rs", "--pub"]);
    assert!(!out.contains("fn secret"));
    assert!(!out.contains("mod tests"));
    has(&out, "    27 fn send(&self, _body: &[u8]) -> bool");
}

#[test]
fn map_degrades_to_names_when_over_limit() {
    let out = ccp(&["map", "rs", "--limit", "6"]);
    assert!(out.starts_with("(large: names only"), "{out}");
    has(&out, "  Config, Client{new, secret, send}, Send{send}");
    has(&out, "  start, tests");
}

#[test]
fn map_typescript_and_python() {
    let ts = ccp(&["map", "ts"]);
    has(&ts, "  10 const run = async (n: number): Promise<void> =>");
    has(&ts, "  15 type Big = { alpha, beta, gamma, delta, epsilon, zeta }");
    has(&ts, "    8 render(v: number): string");
    let py = ccp(&["map", "py"]);
    has(&py, "  7 def handle(user: U) -> str");
    has(&py, "    4 def __init__(self, name)");
}

#[test]
fn outline_has_ranges_docs_and_fields() {
    let out = ccp(&["outline", "rs/src/net/client.rs"]);
    has(&out, "    13-15 pub fn new(cfg: Config) -> Self");
    has(&out, "      // Makes a client.");
    let ts = ccp(&["outline", "ts/src/util/format.ts"]);
    has(&ts, "    6 private count = 0");
    has(&ts, "      // Renders a value.");
    let py = ccp(&["outline", "py/app.py"]);
    has(&py, "    // Handle a user.");
}

#[test]
fn show_qualified_symbol_with_docs_and_decorators() {
    let out = ccp(&["show", "Client::new", "--in", "rs"]);
    assert!(out.starts_with("== rs/src/net/client.rs:12-15 Client::new (method)\n    /// Makes a client.\n"), "{out}");
    let ts = ccp(&["show", "Formatter.render", "--in", "ts"]);
    assert!(ts.contains("/** Renders a value. */"));
    let py = ccp(&["show", "handle", "--in", "py"]);
    assert!(py.contains("@decorator\ndef handle"));
}

#[test]
fn show_file_line_gives_innermost_symbol() {
    let out = ccp(&["show", "rs/src/net/client.rs:18"]);
    assert!(out.starts_with("== rs/src/net/client.rs:17-19 Client::secret (method)"), "{out}");
}

#[test]
fn refs_skip_comments_and_strings() {
    let out = ccp(&["refs", "start", "--in", "rs"]);
    assert!(out.starts_with("1 refs in 1 file\n"), "{out}");
    has(&out, "  9 def: pub fn start(cfg: Cfg) -> Client {");
    let helper = ccp(&["refs", "helper", "--in", "rs"]);
    assert!(helper.starts_with("3 refs in 3 files"), "{helper}");
}

#[test]
fn deps_rust_modules_and_use_paths() {
    let out = ccp(&["deps", "--root", "rs"]);
    has(&out, "  src/lib.rs -> src/net/client.rs, src/net/mod.rs, src/util.rs");
    has(&out, "  src/net/client.rs -> src/util.rs");
    let util = ccp(&["deps", "--root", "rs", "rs/src/util.rs"]);
    has(&util, "imported by (2):");
    has(&util, "  src/lib.rs {mod}");
    let client = ccp(&["deps", "--root", "rs", "rs/src/net/client.rs"]);
    has(&client, "  src/lib.rs {Client, Config}");
}

#[test]
fn deps_typescript_index_reexport_and_dynamic_import() {
    let out = ccp(&["deps", "--root", "ts"]);
    has(&out, "  src/index.ts -> src/util/format.ts, src/util/index.ts");
    has(&out, "  src/lazy.tsx -> src/util/format.ts");
    let fmt = ccp(&["deps", "--root", "ts", "ts/src/util/format.ts"]);
    has(&fmt, "  src/index.ts {format, Formatter, *}");
}

#[test]
fn deps_python_packages_relative_and_submodules() {
    let out = ccp(&["deps", "--root", "py"]);
    has(&out, "  app.py -> pkg/models.py, pkg/service.py");
    has(&out, "  pkg/service.py -> pkg/models.py");
}

#[test]
fn map_shows_generated_code_compactly() {
    let out = ccp(&["map", "ts"]);
    assert!(!out.contains("type Api ="), "{out}");
    has(&out, "generated code (do-not-edit headers; names only, --generated for signatures):");
    has(&out, "ts/src/gen/ (1 file, 2L)");
    has(&out, "  Api");
    assert!(ccp(&["map", "ts", "--generated"]).contains("type Api = { id: string }"));
    // Mapping only generated files shows them in full.
    assert!(ccp(&["map", "ts/src/gen"]).contains("type Api = { id: string }"));
}

#[test]
fn map_falls_back_to_one_line_per_directory() {
    let out = ccp(&["map", "ts", "--limit", "5"]);
    assert!(out.starts_with("(very large: one line per directory"), "{out}");
    has(&out, "ts/src/util/ (2 files, 17L)");
    has(&out, "  format{format, Formatter{render, #hidden}}, index{Options}");
}

#[test]
fn piping_into_a_closed_reader_does_not_panic() {
    use std::process::Stdio;
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut child = Command::new(env!("CARGO_BIN_EXE_ccp"))
        .args(["refs", "format"])
        .current_dir(fixtures)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    assert!(!String::from_utf8_lossy(&out.stderr).contains("panicked"));
}

/* ------------------------- writes, in a scratch copy ------------------------- */

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ccp-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_in(dir: &Path, args: &[&str], stdin: &str, env: &[(&str, &str)]) -> (bool, String, String) {
    use std::io::Write;
    use std::process::Stdio;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ccp"));
    cmd.args(args).current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.env("CCP_LIVE", "0");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
}

#[test]
fn replace_and_insert_by_symbol() {
    let dir = scratch("edit");
    std::fs::write(dir.join("a.rs"), "/// Adds.\nfn add(a: i32) -> i32 {\n    a + 1\n}\n\nfn other() {}\n").unwrap();

    let (ok, out, err) = run_in(&dir, &["replace", "add"], "/// Adds two.\nfn add(a: i32) -> i32 {\n    a + 2\n}\n", &[]);
    assert!(ok, "{err}");
    assert!(out.starts_with("replaced add (fn) in a.rs:1-4 with 4 lines"), "{out}");
    let (ok, _, err) = run_in(&dir, &["insert", "--after", "add"], "fn mid() {}", &[]);
    assert!(ok, "{err}");
    let (ok, _, err) = run_in(&dir, &["insert", "--before", "add"], "use std::fmt;", &[]);
    assert!(ok, "{err}");
    assert_eq!(
        std::fs::read_to_string(dir.join("a.rs")).unwrap(),
        "use std::fmt;\n\n/// Adds two.\nfn add(a: i32) -> i32 {\n    a + 2\n}\n\nfn mid() {}\n\nfn other() {}\n"
    );

    // Syntax-breaking replacement is refused and nothing is written.
    let before = std::fs::read_to_string(dir.join("a.rs")).unwrap();
    let (ok, _, err) = run_in(&dir, &["replace", "other"], "fn other( {", &[]);
    assert!(!ok && err.contains("refused"), "{err}");
    assert_eq!(std::fs::read_to_string(dir.join("a.rs")).unwrap(), before);

    // Line ranges.
    let (ok, _, err) = run_in(&dir, &["replace", "a.rs:1-1"], "use std::io;", &[]);
    assert!(ok, "{err}");
    assert!(std::fs::read_to_string(dir.join("a.rs")).unwrap().starts_with("use std::io;\n\n/// Adds two."));
}

#[test]
fn edit_script_applies_all_or_nothing() {
    let dir = scratch("script");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let src = "struct S {\n    a: u32,\n}\n\nimpl S {\n    fn f(&self) -> u32 {\n        let x = 1;\n        x\n    }\n}\n";
    std::fs::write(dir.join("src/a.rs"), src).unwrap();

    let script = "@ a.rs:S end\nb: u32,\n@ S::f after \"let x\"\nlet y = 2;\n@ S::f replace \"        x\"\nx + y\n";
    // A marker that matches nothing: nothing written, the failing header named.
    let (ok, _, err) = run_in(&dir, &["edit"], &script.replace("let x", "let q"), &[]);
    assert!(!ok && err.contains("script line 3") && err.contains("nothing written"), "{err}");
    assert_eq!(std::fs::read_to_string(dir.join("src/a.rs")).unwrap(), src);

    let (ok, out, err) = run_in(&dir, &["edit", "--dry-run"], script, &[]);
    assert!(ok, "{err}");
    assert!(out.contains("+        x + y") && out.ends_with("dry run, nothing written\n"), "{out}");
    let (ok, out, err) = run_in(&dir, &["edit"], script, &[]);
    assert!(ok, "{err}");
    assert_eq!(out, "src/a.rs: 3 edits, +3 -1 (lines 3, 9-10)\nsyntax ok\n");
    assert_eq!(
        std::fs::read_to_string(dir.join("src/a.rs")).unwrap(),
        "struct S {\n    a: u32,\n    b: u32,\n}\n\nimpl S {\n    fn f(&self) -> u32 {\n        let x = 1;\n        let y = 2;\n        x + y\n    }\n}\n"
    );
}

#[test]
fn env_commands_never_print_values() {
    let dir = scratch("env");
    std::fs::write(dir.join(".env"), "# db\nDB_PASS=hunter2secret\nexport EMPTY=\nURL=\"http://x y\"\n").unwrap();
    std::fs::write(dir.join(".env.example"), "DB_PASS=hunter2secret\nNEW_ONLY=\n").unwrap();

    let (_, list, _) = run_in(&dir, &["env"], "", &[]);
    has(&list, ".env (3 keys)");
    has(&list, "  EMPTY (empty)");

    let (ok, out, err) = run_in(&dir, &["env", "set", "API_TOKEN", "--gen", "sha256"], "", &[]);
    assert!(ok, "{err}");
    has(&out, "API_TOKEN added in .env (random sha256, 64 chars; value not shown)");
    let (_, out, _) = run_in(&dir, &["env", "set", "API_TOKEN", "--gen", "uuid", "--if-missing"], "", &[]);
    assert!(out.contains("left unchanged"));
    let (ok, _, _) = run_in(&dir, &["env", "set", "EMPTY", "--stdin"], "from pipe\n", &[]);
    assert!(ok);
    let (ok, _, _) = run_in(&dir, &["env", "set", "COPIED", "--from", ".env:DB_PASS"], "", &[]);
    assert!(ok);
    let (ok, _, _) = run_in(&dir, &["env", "rename", "URL", "BASE_URL"], "", &[]);
    assert!(ok);
    let (ok, _, _) = run_in(&dir, &["env", "unset", "COPIED"], "", &[]);
    assert!(ok);

    let (_, check, _) = run_in(&dir, &["env", "check"], "", &[]);
    for out in [&list, &check] {
        assert!(!out.contains("hunter2") && !out.contains("http://") && !out.contains("from pipe"), "{out}");
    }
    has(&check, "DB_PASS    set:A  set:A");
    has(&check, "NEW_ONLY   missing  empty");

    let text = std::fs::read_to_string(dir.join(".env")).unwrap();
    assert!(text.contains("# db\nDB_PASS=hunter2secret\nexport EMPTY=\"from pipe\"\nBASE_URL=\"http://x y\"\nAPI_TOKEN="), "{text}");
    assert!(!text.contains("COPIED"));
    let token = text.lines().find_map(|l| l.strip_prefix("API_TOKEN=")).unwrap();
    assert!(token.len() == 64 && token.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn overview_lists_config_keys_without_values() {
    let dir = scratch("overview");
    std::fs::create_dir_all(dir.join(".github/workflows")).unwrap();
    std::fs::write(dir.join(".env"), "SECRET_KEY=topsecretvalue\nPORT=\n").unwrap();
    std::fs::write(dir.join(".github/workflows/ci.yml"), "name: CI\non:\n  push:\njobs:\n  build:\n    runs-on: ubuntu-latest\n  test:\n    steps: []\n").unwrap();
    std::fs::write(dir.join("tsconfig.json"), "{ // c\n \"compilerOptions\": {\"strict\": true, \"paths\": {\"@/*\": [\"src/*\"]}},\n}").unwrap();
    std::fs::write(dir.join("package.json"), r#"{"name":"demo","version":"1.0.0","scripts":{"dev":"vite"},"dependencies":{"react":"^19.0.0"}}"#).unwrap();
    std::fs::write(dir.join("app.ts"), "export const API_KEY = \"sk-live-123\";\nexport const MAX_TOKENS = 100;\n").unwrap();

    let (ok, out, err) = run_in(&dir, &["overview"], "", &[]);
    assert!(ok, "{err}");
    has(&out, "  .env: SECRET_KEY, PORT(empty)");
    has(&out, "  .github/workflows/ci.yml: name, on{push}, jobs{build, test}");
    has(&out, "  tsconfig.json: compilerOptions{strict, paths}");
    has(&out, "  package.json: demo 1.0.0");
    has(&out, "      dev: vite");
    has(&out, "    dependencies (1): react@19.0.0");
    assert!(!out.contains("topsecret") && !out.contains("ubuntu") && !out.contains("true"), "{out}");

    let (_, map, _) = run_in(&dir, &["map"], "", &[]);
    has(&map, "  1 const API_KEY = …");
    has(&map, "  2 const MAX_TOKENS = 100");
}

#[test]
fn live_feed_records_graph_commands_and_edits() {
    let dir = scratch("live");
    let cache = dir.join("cache");
    let proj = dir.join("proj");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(proj.join("Cargo.toml"), "[package]\nname = \"p\"\n").unwrap();
    std::fs::write(proj.join("src/lib.rs"), "mod a;\npub fn top() {}\n").unwrap();
    std::fs::write(proj.join("src/a.rs"), "pub fn f() {}\n").unwrap();
    let env = [("CCP_LIVE", "1"), ("XDG_CACHE_HOME", cache.to_str().unwrap()), ("CCP_AGENT", "tester")];

    assert!(run_in(&proj, &["show", "f"], "", &env).0);
    assert!(run_in(&proj, &["replace", "f"], "pub fn f() { top() }", &env).0);
    std::fs::write(proj.join("src/b.rs"), "pub fn g() {}\n").unwrap();
    assert!(run_in(&proj, &["outline", "src/lib.rs"], "", &env).0);

    let live: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(cache.join("ccp/live.json")).unwrap()).unwrap();
    assert!(std::fs::symlink_metadata(cache.join("ccp/live.json")).unwrap().file_type().is_symlink());
    let ids: Vec<&str> = live["nodes"].as_array().unwrap().iter().map(|n| n["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["src/a.rs", "src/b.rs", "src/lib.rs"]);
    assert_eq!(live["edges"][0]["source"], "src/lib.rs");
    assert_eq!(live["edges"][0]["target"], "src/a.rs");
    let acts: Vec<(&str, &serde_json::Value)> = live["activity"].as_array().unwrap().iter().map(|a| (a["cmd"].as_str().unwrap(), a)).collect();
    let cmds: Vec<&str> = acts.iter().map(|a| a.0).collect();
    assert_eq!(cmds, ["show", "replace", "fs", "outline"], "{live:#}");
    assert_eq!(acts[0].1["files"][0], "src/a.rs");
    assert_eq!(acts[0].1["agent"], "tester");
    assert_eq!(acts[1].1["edited"][0], "src/a.rs");
    assert_eq!(acts[2].1["added"][0], "src/b.rs");
    // tokens-saved inputs: show read a 14-byte file and printed more than that
    assert_eq!(acts[0].1["alternative"], 14);
    assert!(acts[0].1["printed"].as_u64().unwrap() > 0);
    assert!(acts[1].1["alternative"].as_u64().unwrap() >= 14);
}

#[test]
fn nested_ts_functions_are_found_but_kept_out_of_the_map() {
    let dir = scratch("inner");
    std::fs::write(
        dir.join("App.tsx"),
        "export function App() {\n  const onClick = (e: Event) => {\n    go(e);\n  };\n  function helper() {}\n  return <b onClick={onClick} />;\n}\n",
    )
    .unwrap();
    let (_, map, _) = run_in(&dir, &["map"], "", &[]);
    assert!(!map.contains("onClick"), "{map}");
    let (_, outline, _) = run_in(&dir, &["outline", "App.tsx"], "", &[]);
    has(&outline, "    2-4 const onClick = (e: Event) =>");
    has(&outline, "    5 function helper()");
    let (ok, show, err) = run_in(&dir, &["show", "App::onClick"], "", &[]);
    assert!(ok, "{err}");
    assert!(show.starts_with("== App.tsx:2-4 App::onClick (inner)"), "{show}");
}

#[test]
fn parallel_agents_do_not_lose_activity() {
    let dir = scratch("agents");
    let cache = dir.join("cache");
    let proj = dir.join("proj");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(proj.join("Cargo.toml"), "[package]\nname = \"p\"\n").unwrap();
    std::fs::write(proj.join("src/lib.rs"), "pub fn top() {}\n").unwrap();
    let cache_s = cache.to_str().unwrap().to_string();
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let (proj, cache_s) = (proj.clone(), cache_s.clone());
            std::thread::spawn(move || {
                let agent = format!("agent-{i}");
                run_in(&proj, &["show", "top"], "", &[("CCP_LIVE", "1"), ("XDG_CACHE_HOME", &cache_s), ("CCP_AGENT", &agent)])
            })
        })
        .collect();
    for h in handles {
        assert!(h.join().unwrap().0);
    }
    let live: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(cache.join("ccp/live.json")).unwrap()).unwrap();
    let mut agents: Vec<&str> = live["activity"].as_array().unwrap().iter().map(|a| a["agent"].as_str().unwrap()).collect();
    agents.sort();
    assert_eq!(agents, (0..8).map(|i| format!("agent-{i}")).collect::<Vec<_>>());
}

#[test]
fn hooks_guard_env_and_nudge_big_reads_once() {
    let dir = scratch("hooks");
    let cache = dir.join("cache");
    std::fs::write(dir.join(".env"), "SECRET=hunter2\n").unwrap();
    std::fs::write(dir.join(".env.example"), "SECRET=\n").unwrap();
    let big: String = (0..400).map(|i| format!("fn f{i}() {{}}\n")).collect();
    std::fs::write(dir.join("big.rs"), big).unwrap();
    std::fs::write(dir.join("small.rs"), "fn a() {}\n").unwrap();
    let env = [("XDG_CACHE_HOME", cache.to_str().unwrap()), ("CLAUDE_CODE_SESSION_ID", "s1")];
    let call = |tool: &str, file: &str, extra: &str| {
        let input = format!(
            r#"{{"tool_name":"{tool}","session_id":"s1","cwd":"{}","tool_input":{{"file_path":"{file}"{extra}}}}}"#,
            dir.display()
        );
        let (ok, out, _) = run_in(&dir, &["hook", "pre-tool"], &input, &env);
        assert!(ok);
        out
    };
    let denied = |out: &str| out.contains("\"permissionDecision\":\"deny\"");
    let env_out = call("Read", ".env", "");
    assert!(denied(&env_out) && !env_out.contains("hunter2"));
    assert!(denied(&call("Grep", ".env", "")));
    assert!(!denied(&call("Read", ".env.example", "")));
    assert!(!denied(&call("Read", "small.rs", "")));
    assert!(!denied(&call("Read", "big.rs", r#","offset":1,"limit":50"#)));
    assert!(denied(&call("Read", "big.rs", "")), "first whole read of a big file is redirected");
    assert!(!denied(&call("Read", "big.rs", "")), "second one goes through");
    // garbage input never fails the hook
    let (ok, out, _) = run_in(&dir, &["hook", "pre-tool"], "not json", &env);
    assert!(ok && out.is_empty());
}

#[test]
fn agent_names_show_in_the_feed() {
    let dir = scratch("agentname");
    let cache = dir.join("cache");
    let proj = dir.join("proj");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(proj.join("Cargo.toml"), "[package]\nname = \"p\"\n").unwrap();
    std::fs::write(proj.join("src/lib.rs"), "pub fn top() {}\n").unwrap();
    let c = cache.to_str().unwrap();
    let env = [("CCP_LIVE", "1"), ("XDG_CACHE_HOME", c), ("CLAUDE_CODE_SESSION_ID", "abcdef123")];
    let (ok, out, _) = run_in(&proj, &["agent", "auth-review", "--task", "check refresh"], "", &env);
    assert!(ok && out.contains("registered as auth-review"));
    assert!(run_in(&proj, &["show", "top"], "", &env).0);
    // another session without a name falls back to claude-<id>
    let other = [("CCP_LIVE", "1"), ("XDG_CACHE_HOME", c), ("CLAUDE_CODE_SESSION_ID", "zzz999")];
    assert!(run_in(&proj, &["show", "top"], "", &other).0);
    // a hook-reported Read shows up too
    let input = format!(r#"{{"tool_name":"Read","cwd":"{}","tool_input":{{"file_path":"{}/src/lib.rs"}}}}"#, proj.display(), proj.display());
    assert!(run_in(&proj, &["hook", "post-tool"], &input, &env).0);
    let live: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(cache.join("ccp/live.json")).unwrap()).unwrap();
    let acts: Vec<(String, String)> = live["activity"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| (a["cmd"].as_str().unwrap().into(), a["agent"].as_str().unwrap().into()))
        .collect();
    assert_eq!(
        acts,
        [("agent", "auth-review"), ("show", "auth-review"), ("show", "claude-zzz999"), ("read", "auth-review")]
            .map(|(a, b)| (a.to_string(), b.to_string()))
    );
}

#[test]
fn hook_install_is_idempotent_and_keeps_other_settings() {
    let dir = scratch("install");
    std::fs::write(
        dir.join("settings.json"),
        r#"{"model":"x","hooks":{"Stop":[{"hooks":[{"type":"command","command":"echo done"}]}]}}"#,
    )
    .unwrap();
    let env = [("CLAUDE_CONFIG_DIR", dir.to_str().unwrap())];
    assert!(run_in(&dir, &["hook", "install"], "", &env).0);
    assert!(run_in(&dir, &["hook", "install"], "", &env).0);
    let s: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).unwrap()).unwrap();
    assert_eq!(s["model"], "x");
    assert_eq!(s["hooks"]["Stop"][0]["hooks"][0]["command"], "echo done");
    assert_eq!(s["hooks"]["SessionStart"].as_array().unwrap().len(), 1);
    assert_eq!(s["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
    assert!(run_in(&dir, &["hook", "uninstall"], "", &env).0);
    let s: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).unwrap()).unwrap();
    assert!(s["hooks"].get("SessionStart").is_none());
    assert_eq!(s["hooks"]["Stop"][0]["hooks"][0]["command"], "echo done");
}

#[test]
fn ui_serves_page_feed_and_clear() {
    let dir = scratch("ui");
    let cache = dir.join("cache");
    let proj = dir.join("proj");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(proj.join("Cargo.toml"), "[package]\nname = \"p\"\n").unwrap();
    std::fs::write(proj.join("src/lib.rs"), "pub fn top() {}\n").unwrap();
    let c = cache.to_str().unwrap();
    assert!(run_in(&proj, &["show", "top"], "", &[("CCP_LIVE", "1"), ("XDG_CACHE_HOME", c)]).0);
    let port = 46000 + (std::process::id() % 1000) as u16;
    let mut child = Command::new(env!("CARGO_BIN_EXE_ccp"))
        .args(["ui", "--port", &port.to_string()])
        .env("XDG_CACHE_HOME", &cache)
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let req = |raw: String| -> Option<String> {
        use std::io::{Read, Write};
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
        s.write_all(raw.as_bytes()).ok()?;
        let mut out = String::new();
        s.read_to_string(&mut out).ok()?;
        Some(out)
    };
    let get = |path: &str| req(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n"));
    let mut page = None;
    for _ in 0..50 {
        page = get("/");
        if page.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let page = page.expect("server up");
    assert!(page.contains("text/html") && page.contains("webgpu"));
    let activity = |r: String| -> usize {
        let body = r.split("\r\n\r\n").nth(1).unwrap().to_string();
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["activity"].as_array().unwrap().len()
    };
    assert_eq!(activity(get("/ccp-live.json?t=1").unwrap()), 1);
    // another site may not clear history
    let evil = req("POST /ccp-clear HTTP/1.1\r\nOrigin: https://evil.example\r\n\r\n".into()).unwrap();
    assert!(!evil.starts_with("HTTP/1.1 200"));
    assert_eq!(activity(get("/ccp-live.json").unwrap()), 1);
    let ok = req(format!("POST /ccp-clear HTTP/1.1\r\nOrigin: http://localhost:{port}\r\n\r\n")).unwrap();
    assert!(ok.starts_with("HTTP/1.1 200"));
    assert_eq!(activity(get("/ccp-live.json").unwrap()), 0);
    // and from the command line
    assert!(run_in(&proj, &["show", "top"], "", &[("CCP_LIVE", "1"), ("XDG_CACHE_HOME", c)]).0);
    let (ok, out, _) = run_in(&proj, &["clear"], "", &[("XDG_CACHE_HOME", c)]);
    assert!(ok && out.contains("cleared"));
    assert_eq!(activity(get("/ccp-live.json").unwrap()), 0);
    child.kill().unwrap();
    let _ = child.wait();
}

#[test]
fn show_and_refs_forgive_agent_style_queries() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ts");
    // file:Name, a file path, a directory
    let (ok, out, _) = run_in(&dir, &["show", "src/gen/Api.ts:Api"], "", &[]);
    assert!(ok, "{out}");
    let (ok, out, _) = run_in(&dir, &["show", "src/gen/Api.ts"], "", &[]);
    assert!(ok && out.contains("src/gen/Api.ts ("), "{out}");
    let (ok, out, _) = run_in(&dir, &["show", "src"], "", &[]);
    assert!(ok && out.starts_with("src is a directory"), "{out}");
    // a near miss suggests the real name
    let (ok, _, err) = run_in(&dir, &["refs", "mian"], "", &[]);
    assert!(!ok && err.contains("did you mean: main"), "{err}");
    // dotted text
    let (ok, out, _) = run_in(&dir, &["refs", "console.log"], "", &[]);
    assert!(ok || out.is_empty());
}

#[test]
fn subagent_registration_keeps_the_session_name() {
    let dir = scratch("subreg");
    let c = dir.join("cache");
    let c = c.to_str().unwrap();
    let main = [("XDG_CACHE_HOME", c), ("CLAUDE_CODE_SESSION_ID", "same")];
    assert!(run_in(&dir, &["agent", "lead"], "", &main).0);
    let sub = [("XDG_CACHE_HOME", c), ("CLAUDE_CODE_SESSION_ID", "same"), ("CCP_AGENT", "helper")];
    let (ok, out, _) = run_in(&dir, &["agent", "helper", "--task", "x"], "", &sub);
    assert!(ok && out.contains("task for helper"));
    let (_, out, _) = run_in(&dir, &["agent"], "", &main);
    assert_eq!(out.trim(), "lead");
}

#[test]
fn agents_finish_and_idle_ones_can_be_cleared() {
    let dir = scratch("agentdone");
    let cache = dir.join("cache");
    let proj = dir.join("proj");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(proj.join("Cargo.toml"), "[package]\nname = \"p\"\n").unwrap();
    std::fs::write(proj.join("src/lib.rs"), "pub fn top() {}\n").unwrap();
    let c = cache.to_str().unwrap();
    let a = [("CCP_LIVE", "1"), ("XDG_CACHE_HOME", c), ("CCP_AGENT", "worker")];
    let b = [("CCP_LIVE", "1"), ("XDG_CACHE_HOME", c), ("CCP_AGENT", "other")];
    assert!(run_in(&proj, &["show", "top"], "", &a).0);
    assert!(run_in(&proj, &["show", "top"], "", &b).0);
    let (ok, out, _) = run_in(&proj, &["agent", "--done"], "", &a);
    assert!(ok && out.contains("worker is done"), "{out}");
    let feed = || -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(cache.join("ccp/live.json")).unwrap()).unwrap()
    };
    let doc = feed();
    assert!(doc["done"]["worker"].is_u64());
    assert!(doc["done"].get("other").is_none());
    assert_eq!(doc["activity"].as_array().unwrap().last().unwrap()["agent"], "worker");
    // prune everything idle for 0 minutes: "other" goes, "worker" already went
    let (ok, out, _) = run_in(&proj, &["agent", "--prune", "--idle", "0"], "", &[("XDG_CACHE_HOME", c)]);
    assert!(ok && out.contains("other") && !out.contains("worker"), "{out}");
    assert!(feed()["done"]["other"].is_u64());
}

#[test]
fn show_and_refs_take_several_targets() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rs");
    let (ok, out, err) = run_in(&dir, &["show", "Client::new", "start"], "", &[]);
    assert!(ok, "{err}");
    let new = out.find("== src/net/client.rs:12-15 Client::new (method)").expect(&out);
    let start = out.find(" start (fn)").expect(&out);
    assert!(new < start, "{out}");
    // a failing target prints its error in place; the others still print
    let (ok, out, _) = run_in(&dir, &["show", "nosuch", "Client::new"], "", &[]);
    assert!(ok && out.starts_with("ccp: no definition of `nosuch`") && out.contains("== src/net/client.rs:12-15"), "{out}");
    let (ok, _, err) = run_in(&dir, &["show", "nosuch", "nothere"], "", &[]);
    assert!(!ok && err.contains("`nosuch`") && err.contains("`nothere`"), "{err}");

    let (ok, out, err) = run_in(&dir, &["refs", "start", "helper"], "", &[]);
    assert!(ok, "{err}");
    assert!(out.starts_with("`start`: 1 refs in 1 file\n"), "{out}");
    has(&out, "`helper`: 3 refs in 3 files");
    // one target: the header is unchanged
    let (_, out, _) = run_in(&dir, &["refs", "start"], "", &[]);
    assert!(out.starts_with("1 refs in 1 file\n"), "{out}");
}

#[test]
fn replace_lists_sites_a_struct_change_breaks() {
    let dir = scratch("impact");
    std::fs::write(dir.join("a.rs"), "pub struct P {\n    pub x: u8,\n}\n").unwrap();
    std::fs::write(dir.join("b.rs"), "fn f() -> P {\n    P { x: 1 }\n}\nfn g() -> P {\n    P { x: 1, ..Default::default() }\n}\n").unwrap();
    let (ok, out, err) = run_in(&dir, &["replace", "P"], "pub struct P {\n    pub x: u8,\n    pub y: u8,\n}\n", &[]);
    assert!(ok, "{err}");
    has(&out, "may need updating: 1 struct literal of P (fields +y)");
    has(&out, "  b.rs:2  P { x: 1 }");
    assert!(!out.contains("b.rs:5"), "{out}");
}

#[test]
fn outline_is_capped_with_a_footer() {
    let out = ccp(&["outline", "rs", "--limit", "3"]);
    assert_eq!(out.lines().count(), 4, "{out}");
    assert!(out.lines().last().unwrap().starts_with("… ") && out.ends_with("more lines (use --limit 0)\n"), "{out}");
}
