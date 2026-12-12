//! The CLI against a real server: what it writes comes back with the value and type
//! the schemas give it.

use cardplan_server::api;
use cardplan_server::app::secret::Secret;
use cardplan_server::app::write::App;
use cardplan_server::app::{plugins, token};
use cardplan_server::store::{AdminStore, Reads, SqliteStore};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

/// A migrated store served on a loopback port, with the owner's token.
struct Served {
    url: String,
    token: String,
    dir: PathBuf,
    runtime: Option<tokio::runtime::Runtime>,
}

fn serve() -> Served {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("cardplan-cli-roundtrip-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let db = dir.join("plan.db");
    let (url, token) = runtime.block_on(async {
        let store = SqliteStore::open(&db, Duration::from_secs(5))
            .await
            .unwrap();
        store.migrate().await.unwrap();
        let token = token::bootstrap(&store, "owner").await.unwrap().token;
        let registry = plugins::registry(&store.read().await.unwrap(), plugins::enabled())
            .await
            .unwrap();
        let secret = Secret::new("s".repeat(32)).unwrap();
        let app = Arc::new(App::with_registry(store, secret, registry));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, api::router(app)).await });
        (url, token)
    });
    Served {
        url,
        token,
        dir,
        runtime: Some(runtime),
    }
}

impl Drop for Served {
    /// Stops the server before its directory goes, on failure as on success.
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(Duration::from_secs(5));
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Served {
    /// Runs the CLI with this server, its token and the `demo` project as defaults, and
    /// a config directory of its own.
    fn cli(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_cardplan"))
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.dir)
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env("XDG_CACHE_HOME", self.dir.join("cache"))
            .env("CARDPLAN_SERVER", &self.url)
            .env("CARDPLAN_TOKEN", &self.token)
            .env("CARDPLAN_PROJECT", "demo")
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
        let path = self.dir.join(name);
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
    assert!(listed.to_string().contains("level"), "{listed}");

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
