//! The CLI against a real server: what it writes comes back with the value and type
//! the schemas give it.

use cardplan_core::module::{CardModule, ModuleField, ModuleSchema, ModuleType};
use cardplan_core::schema::{FieldType, ScalarType};
use cardplan_server::api;
use cardplan_server::app::secret::Secret;
use cardplan_server::app::write::App;
use cardplan_server::app::{plugins, token};
use cardplan_server::store::{AdminStore, Outcome, Reads, Route, SqliteStore, WriteRequest};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

/// A directory removed when dropped, so a failed run leaves nothing behind.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A migrated store served on a loopback port, with the owner's token. The runtime is
/// declared first, so the server stops before its directory goes.
struct Served {
    runtime: tokio::runtime::Runtime,
    store: SqliteStore,
    url: String,
    token: String,
    dir: TempDir,
}

fn serve() -> Served {
    serve_with(plugins::enabled())
}

fn serve_with(plugins: Vec<Box<dyn CardModule>>) -> Served {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = TempDir(
        std::env::temp_dir().join(format!("cardplan-cli-roundtrip-{}-{n}", std::process::id())),
    );
    let _ = std::fs::remove_dir_all(&dir.0);
    std::fs::create_dir_all(&dir.0).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let db = dir.0.join("plan.db");
    let (url, token, store) = runtime.block_on(async {
        // Every test opens its own store while the others run CLI processes, so on a
        // loaded CI runner opening the pool can take longer than a server's usual wait.
        let store = SqliteStore::open(&db, Duration::from_secs(60))
            .await
            .unwrap();
        store.migrate().await.unwrap();
        let token = token::bootstrap(&store, "owner").await.unwrap().token;
        let registry = plugins::registry(&store.read().await.unwrap(), plugins)
            .await
            .unwrap();
        let secret = Secret::new("s".repeat(32)).unwrap();
        let app = Arc::new(App::with_registry(store.clone(), secret, registry));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, api::router(app)).await });
        (url, token, store)
    });
    Served {
        runtime,
        store,
        url,
        token,
        dir,
    }
}

impl Served {
    /// Issues a session token bound to `plans`, as the owner; answers its secret.
    fn session_token(&self, plans: &[&str]) -> String {
        self.runtime.block_on(async {
            let owner = token::authenticate(&self.store.read().await.unwrap(), &self.token)
                .await
                .unwrap()
                .unwrap();
            let app = App::new(self.store.clone(), Secret::new("s".repeat(32)).unwrap());
            let body = json!({"actor": "agent", "scope": "session", "plans": plans});
            let request = WriteRequest {
                write_id: uuid::Uuid::now_v7().to_string(),
                identity: owner.identity("cli"),
                route: Route::default(),
                request_hash: b"issue".to_vec(),
                body: body.to_string().into_bytes(),
            };
            match token::issue(&app, &request).await.unwrap() {
                Outcome::Applied { response, .. } => response["token"].as_str().unwrap().into(),
                other => panic!("{other:?}"),
            }
        })
    }

    /// Runs the CLI with this server, its token and the `demo` project as defaults, and
    /// a config directory of its own.
    fn cli(&self, args: &[&str]) -> Output {
        self.cli_with(args, &[])
    }

    /// Runs the CLI as [`Served::cli`] does, with `vars` set too.
    fn cli_with(&self, args: &[&str], vars: &[(&str, &str)]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_cardplan"))
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.dir.0)
            .env("XDG_CONFIG_HOME", self.dir.0.join("config"))
            .env("XDG_CACHE_HOME", self.dir.0.join("cache"))
            .env("CARDPLAN_SERVER", &self.url)
            .env("CARDPLAN_TOKEN", &self.token)
            .env("CARDPLAN_PROJECT", "demo")
            .envs(vars.iter().copied())
            .output()
            .unwrap()
    }

    /// Runs the CLI and expects it to succeed.
    fn ok(&self, args: &[&str]) -> String {
        let out = self.cli(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn file(&self, name: &str, body: &Value) -> PathBuf {
        let path = self.dir.0.join(name);
        std::fs::write(&path, body.to_string()).unwrap();
        path
    }
}

fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn card_add_writes_typed_custom_fields_that_read_back_with_their_types() {
    let s = serve();
    s.ok(&["project", "add", "demo", "--repo", "demo/demo"]);
    s.ok(&[
        "plan",
        "add",
        "r",
        "--title",
        "Round",
        "--workflow",
        "merge",
    ]);
    let extra = s.file(
        "extra.json",
        &json!({"type": "object", "properties": {
            "model": {"type": "string"},
            "count": {"type": "integer"},
            "ratio": {"type": "number"},
            "done": {"type": "boolean"},
            "tags": {"type": "array", "items": {"type": "string"}}
        }}),
    );
    s.ok(&["schema", "put", "extra", "--file", path(&extra)]);
    let types = s.file(
        "type.json",
        &json!({"types": {"code": {"schemas": ["extra"]}}}),
    );
    s.ok(&["schema", "put", "type", "--file", path(&types)]);
    // The plan's own layer adds a field, so its write and the merged read both go
    // through the plan path.
    let plan_extra = s.file(
        "plan-extra.json",
        &json!({"type": "object", "properties": {"level": {"type": "integer"}}}),
    );
    s.ok(&[
        "schema",
        "put",
        "extra",
        "--plan=r",
        "--file",
        path(&plan_extra),
    ]);
    let listed: Value =
        serde_json::from_str(&s.ok(&["--json", "schema", "ls", "--plan=r"])).unwrap();
    let merged = listed["schemas"]
        .as_array()
        .and_then(|all| all.iter().find(|s| s["name"] == "extra"))
        .unwrap_or_else(|| panic!("no extra in {listed}"));
    let properties = &merged["definition"]["properties"];
    assert_eq!(properties["level"]["type"], "integer", "{listed}");
    assert_eq!(properties["count"]["type"], "integer", "{listed}");

    s.ok(&[
        "card",
        "add",
        "C1",
        "--plan=r",
        "--title=Typed",
        "--type=code",
        "--set=extra.model=42",
        "--set=extra.count=3",
        "--set=extra.ratio=2.5",
        "--set=extra.done=true",
        "--set=extra.tags=a",
        "--set=extra.tags=b",
        "--set=extra.level=7",
    ]);

    let shown: Value = serde_json::from_str(&s.ok(&["--json", "card", "show", "C1"])).unwrap();
    let extra = &shown["fields"]["extra"];
    // A string that looks like a number stays a string; the rest take their schema type.
    assert_eq!(extra["model"], json!("42"), "{shown}");
    assert_eq!(extra["count"], json!(3), "{shown}");
    assert!(extra["count"].is_i64(), "{shown}");
    assert_eq!(extra["ratio"], json!(2.5), "{shown}");
    assert_eq!(extra["done"], json!(true), "{shown}");
    assert_eq!(extra["tags"], json!(["a", "b"]), "{shown}");
    assert!(
        extra["level"].is_i64() && extra["level"] == json!(7),
        "{shown}"
    );
}

#[test]
fn card_edit_writes_from_flags_and_from_the_editor() {
    let s = serve();
    s.ok(&["project", "add", "demo"]);
    s.ok(&["plan", "add", "r", "--title=Round", "--workflow=merge"]);
    let extra = s.file(
        "extra.json",
        &json!({"type": "object", "properties": {
            "model": {"type": "string"},
            "level": {"type": "integer"},
            "ratio": {"type": "number"}
        }}),
    );
    s.ok(&["schema", "put", "extra", "--file", path(&extra)]);
    let types = s.file(
        "type.json",
        &json!({"types": {"code": {"schemas": ["extra"]}}}),
    );
    s.ok(&["schema", "put", "type", "--file", path(&types)]);
    s.ok(&[
        "card",
        "add",
        "C1",
        "--plan=r",
        "--title=Typed",
        "--type=code",
        "--set=extra.model=Opus",
        "--set=extra.ratio=985.6906946328695",
    ]);

    // Flags: the data schema goes whole, with the field set and the one unset.
    s.ok(&[
        "card",
        "edit",
        "C1",
        "--title=Retyped",
        "--set=extra.level=8",
        "--unset=extra.model",
    ]);
    let shown: Value = serde_json::from_str(&s.ok(&["--json", "card", "show", "C1"])).unwrap();
    assert_eq!(shown["title"], "Retyped", "{shown}");
    assert_eq!(shown["fields"]["extra"]["level"], json!(8), "{shown}");
    assert!(shown["fields"]["extra"].get("model").is_none(), "{shown}");
    let before = shown["versions"].clone();

    // The editor: only the title changes, so only the title's version moves and the
    // number comes back exactly as written.
    let script = s.dir.0.join("editor.sh");
    std::fs::write(
        &script,
        "sed 's/\"Retyped\"/\"Edited\"/' \"$1\" > \"$1.new\" && mv \"$1.new\" \"$1\"\n",
    )
    .unwrap();
    let editor = format!("sh {}", path(&script));
    let tmp = s.dir.0.join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let out = s.cli_with(
        &["card", "edit", "C1"],
        &[("EDITOR", &editor), ("TMPDIR", path(&tmp))],
    );
    assert!(out.status.success(), "{out:?}");
    let shown: Value = serde_json::from_str(&s.ok(&["--json", "card", "show", "C1"])).unwrap();
    assert_eq!(shown["title"], "Edited", "{shown}");
    assert_eq!(
        shown["fields"]["extra"]["ratio"].as_f64(),
        Some(985.6906946328695),
        "{shown}"
    );
    assert_eq!(shown["versions"]["extra"], before["extra"], "{shown}");
    assert_eq!(
        shown["versions"]["title"].as_u64(),
        before["title"].as_u64().map(|v| v + 1),
        "{shown}"
    );
    assert_eq!(
        std::fs::read_dir(&tmp).unwrap().count(),
        0,
        "the edit file is left"
    );

    // A write the server refuses keeps the edit, and says where.
    std::fs::write(
        &script,
        "sed 's/\"order\": null/\"order\": \"soon\"/' \"$1\" > \"$1.new\" && mv \"$1.new\" \"$1\"\n",
    )
    .unwrap();
    let out = s.cli_with(
        &["card", "edit", "C1"],
        &[("EDITOR", &editor), ("TMPDIR", path(&tmp))],
    );
    assert!(!out.status.success(), "{out:?}");
    let err = String::from_utf8(out.stderr).unwrap();
    let kept: Vec<_> = std::fs::read_dir(&tmp).unwrap().collect();
    assert_eq!(kept.len(), 1, "{err}");
    let kept = kept[0].as_ref().unwrap().path();
    assert!(
        err.contains(&format!("Your edit is kept in {}", path(&kept))),
        "{err}"
    );
    assert!(std::fs::read_to_string(&kept).unwrap().contains("\"soon\""));
}

#[test]
fn plan_edit_writes_from_flags_and_from_the_editor_and_plan_show_reads_it() {
    let s = serve();
    s.ok(&["project", "add", "demo"]);
    s.ok(&["plan", "add", "r", "--title=Round", "--workflow=merge"]);
    let out = s.ok(&[
        "plan",
        "edit",
        "r",
        "--kicker=Build",
        "--lane=core=Core",
        "--lane=edge=Edge",
        "--link=Repo=https://example.com/r",
    ]);
    assert_eq!(out, "Plan demo/r is at version 2\n");
    let shown: Value = serde_json::from_str(&s.ok(&["--json", "plan", "show", "r"])).unwrap();
    assert_eq!(shown["plan"]["kicker"], "Build", "{shown}");
    assert_eq!(
        shown["lanes"],
        json!([{"key": "core", "title": "Core", "note": null},
               {"key": "edge", "title": "Edge", "note": null}])
    );

    // The editor: only the lane title changes; the rest goes back as it was read.
    let script = s.dir.0.join("editor.sh");
    std::fs::write(
        &script,
        "sed 's/\"Edge\"/\"Outer\"/' \"$1\" > \"$1.new\" && mv \"$1.new\" \"$1\"\n",
    )
    .unwrap();
    let editor = format!("sh {}", path(&script));
    let tmp = s.dir.0.join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let out = s.cli_with(
        &["plan", "edit", "r"],
        &[("EDITOR", &editor), ("TMPDIR", path(&tmp))],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        std::fs::read_dir(&tmp).unwrap().count(),
        0,
        "the edit file is left"
    );
    let text = s.ok(&["plan", "show", "r"]);
    assert!(text.contains("demo/r  Round\n"), "{text}");
    assert!(text.contains("version: 3"), "{text}");
    assert!(text.contains("Outer"), "{text}");
    assert!(text.contains("Repo  https://example.com/r"), "{text}");

    // An editor that changes nothing sends nothing.
    std::fs::write(&script, "true\n").unwrap();
    let out = s.cli_with(
        &["plan", "edit", "r"],
        &[("EDITOR", &editor), ("TMPDIR", path(&tmp))],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "No changes to plan demo/r; nothing was sent\n"
    );

    // A write the server refuses keeps the edit and names the command to run again.
    std::fs::write(
        &script,
        "sed 's/\"merge\"/\"nope\"/' \"$1\" > \"$1.new\" && mv \"$1.new\" \"$1\"\n",
    )
    .unwrap();
    let out = s.cli_with(
        &["plan", "edit", "r"],
        &[("EDITOR", &editor), ("TMPDIR", path(&tmp))],
    );
    assert!(!out.status.success(), "{out:?}");
    let err = String::from_utf8(out.stderr).unwrap();
    let kept: Vec<_> = std::fs::read_dir(&tmp).unwrap().collect();
    assert_eq!(kept.len(), 1, "{err}");
    let kept = kept[0].as_ref().unwrap().path();
    assert!(
        err.contains(&format!(
            "Your edit is kept in {}: run plan edit again",
            path(&kept)
        )),
        "{err}"
    );

    // A stale version is the server's 409.
    let out = s.cli(&["plan", "edit", "r", "--title=T", "--if-version=1"]);
    assert!(!out.status.success(), "{out:?}");
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("version_conflict"), "{err}");
}

/// Sends one status write to `card` of the `demo` project as the owner, with the card's
/// current workflow version.
fn owner_status(s: &Served, card: &str, body: Value) {
    status_as(s, &s.token, card, body);
}

#[test]
fn next_blocked_inbox_and_prompt_read_what_sessions_need() {
    let s = serve();
    s.ok(&["project", "add", "demo"]);
    s.ok(&["plan", "add", "r", "--title=Round", "--workflow=merge"]);
    let preamble = s.dir.0.join("preamble.txt");
    std::fs::write(&preamble, "Work on {REF}.\tThen report.\n").unwrap();
    s.ok(&[
        "plan",
        "edit",
        "r",
        "--preamble-file",
        path(&preamble),
        "--phase=mvp=MVP",
    ]);
    let types = s.file(
        "type.json",
        &json!({"types": {
            "code": {"handled_by": "session", "preamble": "preamble"},
            "op": {}
        }}),
    );
    s.ok(&["schema", "put", "type", "--file", path(&types)]);
    for args in [
        &["C1", "--title=Build", "--type=code"][..],
        &["C2", "--title=After", "--type=code", "--link=C1"][..],
        &["D1", "--title=Deploy", "--type=op", "--set=plan.phase=mvp"][..],
    ] {
        s.ok(&[&["card", "add", "--plan=r"][..], args].concat());
    }

    let next: Value = serde_json::from_str(&s.ok(&["--json", "next"])).unwrap();
    let refs: Vec<&str> = next["cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["ref"].as_str().unwrap())
        .collect();
    assert_eq!(refs, ["demo/C1", "demo/D1"], "{next}");
    let agent = s.ok(&["next", "--who", "agent"]);
    assert!(agent.starts_with("CARD"), "{agent}");
    assert!(
        agent.contains("demo/C1") && !agent.contains("demo/D1"),
        "{agent}"
    );
    let you = s.ok(&["next", "--who=you"]);
    assert!(you.contains("demo/D1") && !you.contains("demo/C1"), "{you}");
    let phase = s.ok(&["next", "--phase=mvp"]);
    assert!(
        phase.contains("demo/D1") && !phase.contains("demo/C1"),
        "{phase}"
    );
    assert!(s.cli(&["next", "--who", "them"]).status.code() == Some(2));

    let blocked = s.ok(&["blocked"]);
    assert!(
        blocked.contains("demo/C2  todo   demo/C1 (todo)"),
        "{blocked}"
    );
    assert!(blocked.contains("No card is in progress"), "{blocked}");

    owner_status(&s, "C1", json!({"to": "doing", "todo": ["Check the wall"]}));
    let blocked = s.ok(&["blocked"]);
    assert!(blocked.contains("demo/C1      doing"), "{blocked}");
    let inbox: Value = serde_json::from_str(&s.ok(&["--json", "inbox"])).unwrap();
    let item = &inbox["items"][0];
    assert_eq!(item["text"], "Check the wall", "{inbox}");
    assert!(s.ok(&["inbox"]).contains("Check the wall"));
    let id = item["id"].to_string();
    let done = s.ok(&["inbox", "done", &id]);
    assert!(
        done.starts_with(&format!("Inbox item {id} handled at ")),
        "{done}"
    );
    assert_eq!(s.ok(&["inbox"]), "The inbox is empty\n");

    assert_eq!(
        s.ok(&["prompt", "demo/C1"]),
        "Work on demo/C1.\tThen report."
    );
    let prompt: Value = serde_json::from_str(&s.ok(&["--json", "prompt", "C1"])).unwrap();
    assert_eq!(
        prompt,
        json!({"ref": "demo/C1", "prompt": "Work on demo/C1.\tThen report."})
    );
    // No clipboard program on PATH: the copy fails and says so. (Windows finds clip
    // whatever PATH says.)
    #[cfg(not(windows))]
    {
        let out = s.cli_with(&["prompt", "C1", "--copy"], &[("PATH", "")]);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("no clipboard program took the text"),
            "{out:?}"
        );
    }
    assert_eq!(s.cli(&["next", "--phase="]).status.code(), Some(2));
    // A clipboard program that fails gives way to the next one.
    #[cfg(target_os = "linux")]
    {
        let bin = s.dir.0.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let copied = s.dir.0.join("copied.txt");
        for (name, script) in [
            ("wl-copy", "#!/bin/sh\nexit 1\n".to_owned()),
            (
                "xclip",
                format!("#!/bin/sh\nexec /bin/cat > '{}'\n", path(&copied)),
            ),
        ] {
            let file = bin.join(name);
            std::fs::write(&file, script).unwrap();
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // The stubs come first; the system's own programs (cat) after them.
        let search = format!(
            "{}:{}",
            path(&bin),
            std::env::var("PATH").unwrap_or_default()
        );
        let vars = [
            ("PATH", search.as_str()),
            ("WAYLAND_DISPLAY", "wayland-0"),
            ("DISPLAY", ":0"),
        ];
        let out = s.cli_with(&["--json", "prompt", "C1", "--copy"], &vars);
        assert!(out.status.success(), "{out:?}");
        let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(answer, json!({"ref": "demo/C1", "copied": true}));
        assert_eq!(
            std::fs::read_to_string(&copied).unwrap(),
            "Work on demo/C1.\tThen report."
        );
    }
}

/// Sends a status write to `card` of `demo` with `token` and the card's current workflow
/// version; answers the server's JSON.
fn status_as(s: &Served, token: &str, card: &str, mut body: Value) -> Value {
    let shown: Value = serde_json::from_str(&s.ok(&["--json", "card", "show", card])).unwrap();
    body["ifVersion"] = json!({"workflow": shown["versions"]["workflow"]});
    let answer = reqwest::blocking::Client::new()
        .post(format!("{}/api/v1/cards/demo/{card}/status", s.url))
        .bearer_auth(token)
        .header("Idempotency-Key", uuid::Uuid::now_v7().to_string())
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .unwrap();
    assert!(answer.status().is_success(), "{:?}", answer.text());
    serde_json::from_slice(&answer.bytes().unwrap()).unwrap()
}

/// Lists the state files under the CLI's cache, relative to it.
fn state_files(s: &Served) -> Vec<String> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, root, out);
            } else if path.extension().is_some_and(|e| e == "json") {
                out.push(path.strip_prefix(root).unwrap().display().to_string());
            }
        }
    }
    let root = s.dir.0.join("cache").join("cardplan").join("state");
    let mut out = Vec::new();
    walk(&root, &root, &mut out);
    out.sort();
    out
}

#[test]
fn prime_keeps_versions_per_token_and_session_and_cache_clear_drops_them() {
    let s = serve();
    s.ok(&["project", "add", "demo"]);
    s.ok(&["plan", "add", "r", "--title=Round", "--workflow=merge"]);
    let types = s.file(
        "type.json",
        &json!({"types": {"code": {"handled_by": "session"}}}),
    );
    s.ok(&["schema", "put", "type", "--file", path(&types)]);
    s.ok(&[
        "card",
        "add",
        "C1",
        "--plan=r",
        "--title=Build",
        "--type=code",
    ]);
    let agent = s.session_token(&["demo/*"]);
    let as_agent = |session: &str, claim: Option<&str>, args: &[&str]| {
        let mut vars = vec![
            ("CARDPLAN_TOKEN", agent.as_str()),
            ("CARDPLAN_SESSION", session),
        ];
        if let Some(c) = claim {
            vars.push(("CARDPLAN_CLAIM", c));
        }
        s.cli_with(args, &vars)
    };

    let out = as_agent("one", None, &["--json", "prime", "demo/C1"]);
    assert!(out.status.success(), "{out:?}");
    let primed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(primed["pending"], Value::Null, "{primed}");
    assert_eq!(moves(&primed), json!(["doing"]), "{primed}");
    let files = state_files(&s);
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(files[0].ends_with("demo/C1/one.json"), "{files:?}");
    let kept: Value = serde_json::from_str(
        &std::fs::read_to_string(s.dir.0.join("cache/cardplan/state").join(&files[0])).unwrap(),
    )
    .unwrap();
    assert_eq!(kept["versions"], primed["versions"], "{kept}");
    assert_eq!(kept["workflow"], "merge", "{kept}");
    assert!(
        !kept.to_string().contains(&agent),
        "the token is never kept"
    );

    // Claimed by the agent: without the claim id a session is offered no move; with it
    // (CARDPLAN_CLAIM here) the holder sees its moves.
    let claimed = status_as(&s, &agent, "C1", json!({"to": "doing"}));
    let claim = claimed["claimId"].as_str().unwrap().to_owned();
    let out = as_agent("two", None, &["--json", "prime", "C1"]);
    let primed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(moves(&primed), json!([]), "{primed}");
    let out = as_agent("two", Some(&claim), &["--json", "prime", "C1"]);
    let primed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(moves(&primed), json!(["review"]), "{primed}");
    let text = String::from_utf8(as_agent("two", Some(&claim), &["prime", "C1"]).stdout).unwrap();
    assert!(text.starts_with("demo/C1  Build\n"), "{text}");
    assert!(text.contains("allowed next: review\n"), "{text}");
    assert!(
        text.contains("state: doing  readiness: doing  claimed since "),
        "{text}"
    );

    // The owner's own token keeps its own state.
    s.ok(&["prime", "C1"]);
    assert_eq!(state_files(&s).len(), 3, "{:?}", state_files(&s));

    // A kept version above the server's reads as a reset or rolled back server: prime
    // warns on stderr and keeps stdout's JSON whole.
    let root = s.dir.0.join("cache").join("cardplan").join("state");
    let owner_file = state_files(&s)
        .into_iter()
        .map(|f| root.join(f))
        .find(|f| {
            f.ends_with("demo/C1/default.json")
                && std::fs::read_to_string(f)
                    .unwrap()
                    .contains("\"workflow\": \"")
        })
        .unwrap();
    let mut kept: Value =
        serde_json::from_str(&std::fs::read_to_string(&owner_file).unwrap()).unwrap();
    kept["versions"]["workflow"] = json!(999);
    std::fs::write(&owner_file, kept.to_string()).unwrap();
    let out = s.cli(&["--json", "prime", "C1"]);
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice::<Value>(&out.stdout).unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("lower than the 999 kept here"), "{err}");
    assert!(err.contains("`cardplan cache clear demo/C1`"), "{err}");

    let out = s.cli(&["cache", "clear", "other"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(state_files(&s).len(), 3);
    assert_eq!(
        s.ok(&["cache", "clear", "demo/C2"]),
        format!("Removed 0 state file(s) kept for {}\n", s.url)
    );
    assert_eq!(
        s.ok(&["cache", "clear", "demo/C1"]),
        format!("Removed 3 state file(s) kept for {}\n", s.url)
    );
    assert!(state_files(&s).is_empty());
    assert_eq!(s.cli(&["cache", "clear", "Bad"]).status.code(), Some(1));
    let out = s.cli(&["cache", "clear", "C1"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("name one card as PROJECT/CODE"),
        "{out:?}"
    );
}

#[test]
fn a_session_claims_reports_and_resends_a_kept_write_first() {
    let s = serve();
    s.ok(&["project", "add", "demo"]);
    s.ok(&["plan", "add", "r", "--title=Round", "--workflow=merge"]);
    let types = s.file(
        "type.json",
        &json!({"types": {"code": {"handled_by": "session"}}}),
    );
    s.ok(&["schema", "put", "type", "--file", path(&types)]);
    for code in ["C1", "C2"] {
        s.ok(&[
            "card",
            "add",
            code,
            "--plan=r",
            "--title=Build",
            "--type=code",
        ]);
    }
    let agent = s.session_token(&["demo/*"]);
    let as_agent = |args: &[&str]| {
        s.cli_with(
            args,
            &[
                ("CARDPLAN_TOKEN", agent.as_str()),
                ("CARDPLAN_SESSION", "one"),
            ],
        )
    };
    let json_of = |out: &std::process::Output| -> Value {
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };

    // A claim with no state kept reads the version first and keeps the claim id, so
    // the next prime shows the holder's moves without CARDPLAN_CLAIM.
    let claimed = json_of(&as_agent(&[
        "--json",
        "status",
        "demo/C1",
        "doing",
        "--note=start",
    ]));
    assert!(claimed["claimId"].is_string(), "{claimed}");
    let primed = json_of(&as_agent(&["--json", "prime", "demo/C1"]));
    assert_eq!(moves(&primed), json!(["review"]), "{primed}");
    assert_eq!(primed["card"]["fields"]["workflow"]["note"], "start");

    let out = as_agent(&["note", "demo/C1", "halfway"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "Saved the note of demo/C1\n"
    );
    let out = as_agent(&["status", "demo/C1", "review", "--pr=9", "--todo=check it"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "Moved demo/C1\n");
    let inbox = String::from_utf8(s.cli(&["inbox"]).stdout).unwrap();
    assert!(inbox.contains("check it"), "{inbox}");

    // A write kept as unanswered goes first, alone: this command is not run (exit 3).
    let root = s.dir.0.join("cache").join("cardplan").join("state");
    let one = state_files(&s)
        .into_iter()
        .map(|f| root.join(f))
        .find(|f| f.ends_with("demo/C1/one.json"))
        .unwrap();
    let mut kept: Value = serde_json::from_str(&std::fs::read_to_string(&one).unwrap()).unwrap();
    let version = kept["versions"]["workflow"].as_u64().unwrap();
    kept["pending"] = json!({
        "writeId": "kept-1",
        "method": "POST",
        "path": "/api/v1/cards/demo/C1/status",
        "body": json!({"note": "kept note", "ifVersion": {"workflow": version},
            "claimId": kept["claimId"]}).to_string(),
        "summary": {"op": "note", "note": "kept note"},
    });
    std::fs::write(&one, kept.to_string()).unwrap();
    let primed = json_of(&as_agent(&["--json", "prime", "demo/C1"]));
    assert_eq!(primed["pending"]["op"], "note", "{primed}");
    let out = as_agent(&["--json", "status", "demo/C1", "doing"]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let replayed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(replayed["executed"], false, "{replayed}");
    assert_eq!(replayed["replayed"]["writeId"], "kept-1");
    assert_eq!(replayed["replayed"]["status"], 200);
    assert!(replayed["replayed"]["result"].get("claimId").is_none());
    let shown = json_of(&s.cli(&["--json", "card", "show", "demo/C1"]));
    assert_eq!(shown["fields"]["workflow"]["note"], "kept note", "{shown}");
    assert_eq!(shown["fields"]["workflow"]["state"], "review", "{shown}");

    // The owner, with no state kept, finishes it after reading the version; a note
    // with no version kept asks for a prime first.
    let out = s.cli(&["status", "demo/C1", "merged"]);
    assert!(out.status.success(), "{out:?}");
    let out = as_agent(&["note", "demo/C2", "x"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("run `cardplan prime demo/C2` first"),
        "{out:?}"
    );
}

#[test]
fn reserve_gives_numbers_lists_them_and_releases_one() {
    let s = serve();
    s.ok(&["project", "add", "demo"]);
    s.ok(&["plan", "add", "r", "--title=Round", "--workflow=merge"]);
    let types = s.file("type.json", &json!({"types": {"op": {}}}));
    s.ok(&["schema", "put", "type", "--file", path(&types)]);
    s.ok(&[
        "card",
        "add",
        "--plan=r",
        "C1",
        "--title=Build",
        "--type=op",
    ]);
    s.ok(&[
        "card",
        "add",
        "--plan=r",
        "C2",
        "--title=After",
        "--type=op",
    ]);

    assert_eq!(
        s.ok(&["reserve", "test", "Rx9-57", "--card", "C1"]),
        "Reserved test Rx9-57 for demo/C1\n"
    );
    s.ok(&["reserve", "device", "HW-18", "--card", "demo/C2"]);
    // Another spelling of a taken number is refused.
    let out = s.cli(&["reserve", "test", "rx9 - 57", "--card", "C2"]);
    assert!(!out.status.success(), "{out:?}");
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("reservation_taken"), "{err}");

    let listed = s.ok(&["reserve", "ls", "--namespace", "test"]);
    assert!(listed.starts_with("NAMESPACE"), "{listed}");
    assert!(
        listed.contains("Rx9-57") && !listed.contains("HW-18"),
        "{listed}"
    );

    let released = s.ok(&["reserve", "release", "test", "rx9-57"]);
    assert!(
        released.starts_with("Released test Rx9-57 of demo/C1 at "),
        "{released}"
    );
    let listed: Value =
        serde_json::from_str(&s.ok(&["--json", "reserve", "ls", "--card", "C1"])).unwrap();
    assert_eq!(listed["items"].as_array().unwrap().len(), 1, "{listed}");
    assert!(listed["items"][0]["released_at"].is_string(), "{listed}");
    let prime: Value = serde_json::from_str(&s.ok(&["--json", "prime", "C1"])).unwrap();
    assert_eq!(prime["reserved"], json!({}), "{prime}");
    // Still taken after its release.
    let out = s.cli(&["reserve", "test", "Rx9-57", "--card", "C2"]);
    assert!(!out.status.success(), "{out:?}");
}

#[test]
fn a_plans_decisions_milestones_findings_and_links_round_trip() {
    let s = serve();
    s.ok(&["project", "add", "demo", "--repo", "demo/demo"]);
    s.ok(&[
        "plan",
        "add",
        "r",
        "--title",
        "Round",
        "--workflow",
        "merge",
    ]);
    let types = s.file("type.json", &json!({"types": {"code": {}}}));
    s.ok(&["schema", "put", "type", "--file", path(&types)]);
    s.ok(&[
        "card", "add", "A1", "--plan", "r", "--title", "Base", "--type", "code",
    ]);
    // Header links and a lane, through plan edit.
    s.ok(&[
        "plan",
        "edit",
        "r",
        "--lane",
        "core=Core",
        "--link",
        "Repo=https://example.com/r",
        "--link",
        "Board=https://example.com/b",
    ]);
    let shown: Value = serde_json::from_str(&s.ok(&["--json", "plan", "show", "r"])).unwrap();
    assert_eq!(
        shown["links"],
        json!([{"label": "Repo", "url": "https://example.com/r"},
               {"label": "Board", "url": "https://example.com/b"}])
    );

    // Decisions: add two, then supersede the first by the second.
    let out = s.ok(&[
        "decision", "add", "--plan", "r", "--title", "Ship", "--body", "Weekly",
    ]);
    assert!(out.starts_with("Added decision 1 (number 1)"), "{out}");
    s.ok(&[
        "decision", "add", "--plan", "r", "--title", "Ship", "--body", "Daily",
    ]);
    let out = s.ok(&["decision", "supersede", "1", "--plan", "r", "--by", "2"]);
    assert!(
        out.starts_with("Decision 1 is superseded by decision 2"),
        "{out}"
    );
    let listed: Value =
        serde_json::from_str(&s.ok(&["--json", "decision", "ls", "--plan", "r"])).unwrap();
    assert_eq!(listed["decisions"][0]["superseded_by"], 2);
    let refused = s.cli(&["decision", "supersede", "1", "--plan", "r", "--by", "2"]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("decision_locked"),
        "{refused:?}"
    );

    // Milestones: add with a card it waits on, then edit.
    s.ok(&[
        "milestone",
        "add",
        "M1",
        "--plan",
        "r",
        "--title",
        "First",
        "--lane",
        "core",
        "--dep",
        "A1",
    ]);
    s.ok(&[
        "milestone",
        "edit",
        "1",
        "--plan",
        "r",
        "--title",
        "One",
        "--unset",
        "lane",
    ]);
    let listed: Value =
        serde_json::from_str(&s.ok(&["--json", "milestone", "ls", "--plan", "r"])).unwrap();
    assert_eq!(
        listed["milestones"],
        json!([{"id": 1, "code": "M1", "title": "One", "body": null, "lane": null,
                "deps": ["A1"]}])
    );

    // Findings: add, then edit; the number stays.
    s.ok(&[
        "finding", "add", "Pairing", "--plan", "r", "--result", "fail", "--card", "A1",
    ]);
    s.ok(&[
        "finding", "edit", "1", "--plan", "r", "--result", "pass", "--said", "fixed",
    ]);
    let text = s.ok(&["finding", "ls", "--plan", "r"]);
    let row = text.lines().nth(1).unwrap();
    assert!(
        row.contains("Pairing") && row.contains("pass") && row.contains("A1"),
        "{text}"
    );

    // The plan exports as YAML with all of the above, exactly as the server sends it.
    let yaml = s.ok(&["export", "r"]);
    assert!(
        yaml.starts_with("plan:\n  project: demo\n  slug: r\n  title: Round\n"),
        "{yaml}"
    );
    for line in [
        "- key: core",
        "- label: Repo",
        "- code: M1",
        "  item: Pairing",
        "  superseded_by: 2",
        "- code: A1",
    ] {
        assert!(yaml.lines().any(|l| l == line), "{line}: {yaml}");
    }
    let json: Value = serde_json::from_str(&s.ok(&["--json", "export", "demo/r"])).unwrap();
    assert_eq!(json, json!({"plan": "demo/r", "yaml": yaml}));
    let missing = s.cli(&["export", "nope"]);
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("not_found"),
        "{missing:?}"
    );
}

/// The seed snapshot for `project`, read from the fixtures.
fn seed_snapshot(project: &str) -> Value {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/import/db-plan");
    let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap();
    let jsonl = |file: &str| -> Value {
        read(file)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .collect()
    };
    json!({
        "format": "cardplan-artifact-snapshot/1",
        "project": project,
        "schema": "seed",
        "shape": "database",
        "source": serde_json::from_str::<Value>(&read("source.json")).unwrap(),
        "plans": [{
            "slug": "main",
            "title": "Seed plan",
            "revision": "r1",
            "collections": {
                "cards": jsonl("cards.jsonl"),
                "status": jsonl("status.jsonl"),
                "meta": jsonl("meta.jsonl"),
            },
        }],
    })
}

#[test]
fn import_artifact_writes_the_snapshot_and_checks_every_card_against_it() {
    let s = serve();
    s.ok(&["project", "add", "demo"]);
    let file = s.file("snapshot.json", &seed_snapshot("demo"));

    let text = s.ok(&["import", "artifact", path(&file), "--project", "demo"]);
    assert!(text.starts_with("Imported 9 card(s) into demo\n"), "{text}");
    assert!(
        text.contains("All 9 card(s) read match the snapshot"),
        "{text}"
    );
    let s2 = text
        .lines()
        .find(|l| l.starts_with("main") && l.contains(" S2 "))
        .unwrap_or_else(|| panic!("{text}"));
    assert_eq!(
        s2.split_whitespace().collect::<Vec<_>>(),
        ["main", "S2", "ok", "ok", "ok", "ok", "ok"],
        "{text}"
    );
    // What the mapping asks a person to look at comes after the cards.
    let review = text
        .split("To review")
        .nth(1)
        .unwrap_or_else(|| panic!("{text}"));
    assert!(
        review
            .lines()
            .any(|l| l.contains("T1") && l.contains("status_missing")),
        "{text}"
    );

    // A second import finds the project taken and writes nothing.
    let again = s.cli(&["import", "artifact", path(&file), "--project", "demo"]);
    assert!(!again.status.success());
    assert!(
        String::from_utf8_lossy(&again.stderr).contains("not_clean"),
        "{again:?}"
    );
}

#[test]
fn import_artifact_json_carries_the_answer_and_each_cards_parts() {
    let s = serve();
    s.ok(&["project", "add", "demo"]);
    let file = s.file("snapshot.json", &seed_snapshot("demo"));
    let out: Value = serde_json::from_str(&s.ok(&[
        "--json",
        "import",
        "artifact",
        path(&file),
        "--project=demo",
    ]))
    .unwrap();
    assert_eq!(out["import"]["cards"], 9, "{out}");
    assert_eq!(out["unchecked"], Value::Null, "{out}");
    let checks = out["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 9, "{out}");
    assert!(checks.iter().all(|c| c["ok"] == true), "{out}");
    let s2 = checks.iter().find(|c| c["card"] == "S2").unwrap();
    assert_eq!(
        s2["parts"],
        json!({"content": "ok", "state": "ok", "note": "ok", "time": "ok", "links": "ok"})
    );
}

#[test]
fn a_status_only_import_writes_states_and_reports_cards_that_differ() {
    let s = serve();
    s.ok(&["project", "add", "demo"]);
    s.ok(&[
        "plan",
        "add",
        "main",
        "--title",
        "Main",
        "--workflow",
        "deferrable",
    ]);
    let types = s.file("type.json", &json!({"types": {"code": {}}}));
    s.ok(&["schema", "put", "type", "--file", path(&types)]);
    for (code, order) in [("A1", "1"), ("A2", "2")] {
        s.ok(&[
            "card",
            "add",
            code,
            "--plan=main",
            &format!("--title=Card {code}"),
            "--type=code",
            &format!("--set=plan.order={order}"),
        ]);
    }
    let snapshot = json!({
        "format": "cardplan-artifact-snapshot/1",
        "project": "demo",
        "schema": "demo",
        "shape": "database",
        "source": {},
        "plans": [{
            "slug": "main",
            "title": "Main",
            "collections": {
                "cards": [
                    {"id": "A1", "updatedAt": "2026-01-01T00:00:00Z",
                     "data": {"kind": "code", "title": "Card A1"}},
                    {"id": "A2", "updatedAt": "2026-01-01T00:00:00Z",
                     "data": {"kind": "code", "title": "Another title", "deps": ["A1"]}},
                ],
                "status": [
                    {"id": "A1", "data": {"state": "done", "note": "Shipped.",
                                          "updatedAt": "2026-01-02T03:04:05Z"}},
                ],
                "meta": [],
            },
        }],
    });
    let file = s.file("snapshot.json", &snapshot);
    let out = s.cli(&[
        "import",
        "artifact",
        path(&file),
        "--status-only",
        "--plan",
        "demo/main",
    ]);
    let text = String::from_utf8(out.stdout.clone()).unwrap();
    // The states are written; A2's content and links are not the snapshot's, so the
    // check fails and says where.
    assert!(!out.status.success(), "{out:?}");
    assert!(
        text.starts_with("Imported the states of 1 card(s) of demo/main and 0 decision(s)\n"),
        "{out:?}"
    );
    let row = |code: &str| -> Vec<String> {
        text.lines()
            .find(|l| l.starts_with("main") && l.split_whitespace().nth(1) == Some(code))
            .unwrap_or_else(|| panic!("{text}"))
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    };
    assert_eq!(
        row("A1"),
        ["main", "A1", "ok", "ok", "ok", "ok", "ok"],
        "{text}"
    );
    assert_eq!(
        row("A2"),
        ["main", "A2", "differs", "ok", "ok", "kept", "differs"],
        "{text}"
    );
    assert!(
        text.contains("main/A2: title is \"Card A2\", the snapshot has \"Another title\""),
        "{text}"
    );
    assert!(text.contains("1 of 2 card(s) read do not match"), "{text}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("1 card(s) do not match the snapshot"),
        "{out:?}"
    );
    let shown: Value = serde_json::from_str(&s.ok(&["--json", "card", "show", "A1"])).unwrap();
    assert_eq!(shown["fields"]["workflow"]["state"], "done", "{shown}");
    assert_eq!(shown["fields"]["workflow"]["note"], "Shipped.", "{shown}");
}

#[test]
fn a_plan_file_applies_after_a_check_reruns_by_write_id_and_refuses_a_stale_file() {
    let s = serve();
    s.ok(&["project", "add", "demo", "--repo", "demo/demo"]);
    s.ok(&[
        "plan",
        "add",
        "r",
        "--title",
        "Round",
        "--workflow",
        "merge",
    ]);
    let extra = s.file(
        "extra.json",
        &json!({"type": "object", "properties": {"model": {"type": "string"}}}),
    );
    s.ok(&["schema", "put", "extra", "--file", path(&extra)]);
    let types = s.file(
        "type.json",
        &json!({"types": {"code": {"schemas": ["extra"]}}}),
    );
    s.ok(&["schema", "put", "type", "--file", path(&types)]);
    s.ok(&[
        "card",
        "add",
        "A1",
        "--plan=r",
        "--title=Base",
        "--type=code",
        "--set=extra.model=m1",
    ]);
    s.ok(&[
        "card",
        "add",
        "A2",
        "--plan=r",
        "--title=Next",
        "--type=code",
        "--link=A1",
    ]);
    s.ok(&[
        "card",
        "add",
        "A3",
        "--plan=r",
        "--title=Dup",
        "--type=code",
    ]);
    s.ok(&["card", "edit", "A3", "--merged-into", "A1"]);
    // An export with a custom schema, a link and a merge applies back with no change.
    let exported = s.dir.0.join("r.yaml");
    let yaml = s.ok(&["export", "r"]);
    for part in ["model: m1", "merged_into: A1", "to: A1"] {
        assert!(yaml.contains(part), "{part}: {yaml}");
    }
    std::fs::write(&exported, yaml).unwrap();
    let out = s.ok(&["apply", "-f", path(&exported), "--plan", "r", "--check"]);
    assert!(out.starts_with("No changes to demo/r (version "), "{out}");
    // A check lists what an apply would change and writes nothing.
    let file = s.dir.0.join("new.yaml");
    std::fs::write(
        &file,
        "cards:\n  - {code: T21, title: Build, fields: {type: {name: code}}}\n",
    )
    .unwrap();
    let out = s.ok(&["apply", "-f", path(&file), "--plan", "demo/r", "--check"]);
    assert!(
        out.starts_with("Applying the file to demo/r (version 1) would change:"),
        "{out}"
    );
    assert!(out.lines().any(|l| l == "  cards added: T21"), "{out}");
    assert!(!s.cli(&["card", "show", "T21"]).status.success());
    let json: Value = serde_json::from_str(&s.ok(&[
        "--json",
        "apply",
        "-f",
        path(&file),
        "--plan",
        "r",
        "--check",
    ]))
    .unwrap();
    assert_eq!(json["changes"]["cards"]["added"], json!(["T21"]), "{json}");
    // The apply writes it; the same write id answers the same and writes nothing more.
    let first = s.ok(&[
        "apply",
        "-f",
        path(&file),
        "--plan",
        "r",
        "--write-id",
        "apply-1",
    ]);
    assert!(first.starts_with("Applied to demo/r (version "), "{first}");
    assert!(first.lines().any(|l| l == "  cards added: T21"), "{first}");
    let again = s.ok(&[
        "apply",
        "-f",
        path(&file),
        "--plan",
        "r",
        "--write-id",
        "apply-1",
    ]);
    assert_eq!(again, first);
    s.ok(&["card", "show", "T21"]);
    // A file for another plan is refused by the server.
    s.ok(&["plan", "add", "q", "--title", "Q", "--workflow", "merge"]);
    let other = s.cli(&["apply", "-f", path(&exported), "--plan", "q", "--check"]);
    assert!(!other.status.success(), "{other:?}");
    let said = String::from_utf8_lossy(&other.stderr);
    assert!(
        said.contains("field_invalid") && said.contains("/plan/"),
        "{other:?}"
    );
    // A card changed since the export: the old file is refused, nothing is written.
    s.ok(&["card", "edit", "A1", "--title", "Changed"]);
    let edited = std::fs::read_to_string(&exported)
        .unwrap()
        .replace("title: Base", "title: Again");
    std::fs::write(&exported, edited).unwrap();
    let stale = s.cli(&["apply", "-f", path(&exported), "--plan", "r"]);
    assert!(!stale.status.success(), "{stale:?}");
    assert!(
        String::from_utf8_lossy(&stale.stderr).contains("version_conflict"),
        "{stale:?}"
    );
    let shown: Value = serde_json::from_str(&s.ok(&["--json", "card", "show", "A1"])).unwrap();
    assert_eq!(shown["title"], "Changed");
}

#[test]
fn a_group_shared_by_two_projects_round_trips() {
    let s = serve();
    s.ok(&["project", "add", "demo", "--repo", "demo/demo"]);
    s.ok(&["project", "add", "other", "--repo", "demo/other"]);
    let out = s.ok(&[
        "group",
        "add",
        "cycle",
        "2026-w52",
        "--title",
        "Week 52",
        "--project",
        "demo",
        "--from",
        "2026-12-21",
        "--to",
        "2026-12-27",
    ]);
    assert_eq!(out, "Added group 1\n");
    s.ok(&[
        "group",
        "edit",
        "1",
        "--project",
        "demo",
        "--project",
        "other",
        "--unset",
        "to",
        "--close",
    ]);
    let listed: Value =
        serde_json::from_str(&s.ok(&["--json", "group", "ls", "cycle", "--project", "other"]))
            .unwrap();
    let group = &listed["groups"][0];
    assert_eq!(group["projects"], json!(["demo", "other"]));
    assert_eq!(
        (&group["starts_on"], &group["ends_on"], &group["closed"]),
        (&json!("2026-12-21"), &json!(null), &json!(true))
    );
    let out = s.ok(&["group", "edit", "1", "--reopen"]);
    assert_eq!(out, "Group 1 is as given; it is at version 3\n");
    assert!(s.ok(&["group", "ls"]).contains("open"));
}

#[test]
fn a_plugins_fields_are_set_unset_and_edited_one_by_one() {
    const fn field(name: &'static str, nullable: bool) -> ModuleField {
        ModuleField {
            name,
            ty: ModuleType::Plain(FieldType::Scalar(ScalarType::String)),
            nullable,
            server_managed: false,
            max_length: None,
        }
    }
    static SPRINT: ModuleSchema = ModuleSchema {
        name: "sprint",
        versioned: true,
        fields: &[
            field("key", false),
            field("goal", true),
            ModuleField {
                ty: ModuleType::CardRef,
                ..field("after", true)
            },
        ],
    };
    struct Sprint;
    impl CardModule for Sprint {
        fn name(&self) -> &'static str {
            "sprint"
        }
        fn schema(&self) -> Option<&ModuleSchema> {
            Some(&SPRINT)
        }
    }
    let s = serve_with(vec![Box::new(Sprint)]);
    s.ok(&["project", "add", "demo"]);
    s.ok(&["plan", "add", "r", "--title=Round", "--workflow=merge"]);
    let types = s.file(
        "type.json",
        &json!({"types": {"code": {"modules": ["sprint"]}}}),
    );
    s.ok(&["schema", "put", "type", "--file", path(&types)]);
    let sprint = || {
        let shown: Value = serde_json::from_str(&s.ok(&["--json", "card", "show", "C1"])).unwrap();
        shown["fields"]["sprint"].clone()
    };
    let add = [
        "card",
        "add",
        "C1",
        "--plan=r",
        "--title=Planned",
        "--type=code",
        "--set=sprint.key=s1",
        "--set=sprint.goal=ship",
    ];
    s.ok(&add);
    assert_eq!(sprint(), json!({"key": "s1", "goal": "ship"}));
    s.ok(&["card", "edit", "C1", "--set=sprint.key=s2"]);
    assert_eq!(sprint(), json!({"key": "s2", "goal": "ship"}));
    // Another card is given and shown by its code.
    s.ok(&[
        "card",
        "add",
        "C2",
        "--plan=r",
        "--title=Before",
        "--type=code",
        "--set=sprint.key=s1",
    ]);
    s.ok(&["card", "edit", "C1", "--set=sprint.after=C2"]);
    assert_eq!(
        sprint(),
        json!({"key": "s2", "goal": "ship", "after": "C2"})
    );
    s.ok(&[
        "card",
        "edit",
        "C1",
        "--unset=sprint.goal",
        "--unset=sprint.after",
    ]);
    assert_eq!(sprint(), json!({"key": "s2"}));
    // The group deleted in the editor clears the data.
    let script = s.dir.0.join("editor.sh");
    std::fs::write(
        &script,
        "sed '/\"sprint\": {/,/}/d' \"$1\" > \"$1.new\" && mv \"$1.new\" \"$1\"\n",
    )
    .unwrap();
    let editor = format!("sh {}", path(&script));
    let out = s.cli_with(&["card", "edit", "C1"], &[("EDITOR", &editor)]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(sprint(), Value::Null);
}

#[test]
fn a_cards_cycle_is_set_cleared_and_set_again() {
    let s = serve();
    s.ok(&["project", "add", "demo"]);
    s.ok(&["plan", "add", "r", "--title=Round", "--workflow=merge"]);
    let types = json!({"types": {"code": {"modules": ["cycle"]}, "op": {}}});
    let types = s.file("type.json", &types);
    s.ok(&["schema", "put", "type", "--file", path(&types)]);
    for key in ["w51", "w52"] {
        s.ok(&["group", "add", "cycle", key, "--title=Week"]);
    }
    let cycle = || {
        let shown: Value = serde_json::from_str(&s.ok(&["--json", "card", "show", "C1"])).unwrap();
        shown["fields"]["cycle"]["key"].clone()
    };
    let add = [
        "card",
        "add",
        "C1",
        "--plan=r",
        "--title=Planned",
        "--type=code",
        "--set=cycle.key=w51",
    ];
    s.ok(&add);
    assert_eq!(cycle(), "w51");
    s.ok(&["card", "edit", "C1", "--unset=cycle.key"]);
    assert_eq!(cycle(), Value::Null);
    s.ok(&["card", "edit", "C1", "--set=cycle.key=w52"]);
    assert_eq!(cycle(), "w52");
    let out = s.cli(&["card", "edit", "C1", "--set=cycle.key=w99"]);
    assert!(!out.status.success());
    let shown = String::from_utf8(out.stderr).unwrap();
    assert!(shown.contains("cycle.unknown"), "{shown}");
    // A type without cycles takes the card once its cycle goes, and back again.
    let retype = [
        "card",
        "edit",
        "C1",
        "--set=type.name=op",
        "--unset=cycle.key",
    ];
    s.ok(&retype);
    assert_eq!(cycle(), Value::Null);
    s.ok(&[
        "card",
        "edit",
        "C1",
        "--set=type.name=code",
        "--set=cycle.key=w51",
    ]);
    assert_eq!(cycle(), "w51");
}

#[test]
fn a_projects_own_workflow_round_trips() {
    let s = serve();
    s.ok(&["project", "add", "demo", "--repo=owner/demo"]);
    let out = s.ok(&["workflow", "add", "calm", "--copy-of", "merge-pr"]);
    assert_eq!(out, "Added workflow calm\n");
    let shown = s.ok(&["workflow", "show", "calm"]);
    assert!(shown.contains("require_field field=workflow.pr"), "{shown}");

    // What `show --json` prints is what `edit` and `add` read.
    let mut file: Value =
        serde_json::from_str(&s.ok(&["--json", "workflow", "show", "calm"])).unwrap();
    let states = file["states"].as_array_mut().unwrap();
    let doing = states.iter_mut().find(|s| s["key"] == "doing").unwrap();
    doing["key"] = json!("build");
    doing["label"] = json!("施工中");
    for step in file["transitions"].as_array_mut().unwrap() {
        for end in ["from", "to"] {
            if step[end] == "doing" {
                step[end] = json!("build");
            }
        }
    }
    let kept = s.file("calm.json", &file);
    let edit = ["workflow", "edit", "calm", "-f", path(&kept)];
    let out = s.ok(&edit);
    assert_eq!(out, "Workflow calm is as given; it is at version 2\n");
    // The file still holds the version it was read at.
    let stale = s.cli(&edit);
    assert!(!stale.status.success(), "{stale:?}");
    s.ok(&["workflow", "add", "calmer", "-f", path(&kept)]);
    let listed = s.ok(&["workflow", "ls"]);
    assert!(
        listed.contains("calmer") && listed.contains("built-in"),
        "{listed}"
    );

    let types = s.file("type.json", &json!({"types": {"code": {}}}));
    s.ok(&["schema", "put", "type", "--file", path(&types)]);
    // A plan takes it up, its cards move along, and prime names what a move needs.
    s.ok(&["plan", "add", "demo/w", "--title=W", "--workflow=merge-pr"]);
    s.ok(&[
        "card",
        "add",
        "W1",
        "--plan=w",
        "--title=One",
        "--type=code",
    ]);
    owner_status(&s, "W1", json!({"to": "doing", "force": true}));
    let args = ["--workflow=merge-pr", "--workflow=code=calm"];
    let edit = [&["plan", "edit", "demo/w"][..], &args].concat();
    assert!(!s.cli(&edit).status.success());
    s.ok(&[&edit[..], &["--move=doing=build"]].concat());
    let text = s.ok(&["prime", "W1"]);
    assert!(text.contains("state: build"), "{text}");
    assert!(text.contains("review (needs workflow.pr)"), "{text}");
    s.ok(&[
        "plan",
        "edit",
        "demo/w",
        "--workflow=merge-pr",
        "--workflow=code=calm",
    ]);
    let plans = s.ok(&["plan", "ls"]);
    assert!(plans.contains("merge-pr (code: calm)"), "{plans}");
}

/// The states a prime's `allowed_next` offers, in order.
fn moves(prime: &Value) -> Value {
    let next = prime["allowed_next"].as_array().unwrap().iter();
    next.map(|m| m["to"].clone()).collect()
}
