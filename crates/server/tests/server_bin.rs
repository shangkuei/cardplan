use cardplan_server::app::token;
use cardplan_server::store::{Reads, Scope, SqliteStore};
use std::process::Command;
use std::time::Duration;

fn server(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_cardplan-server"))
        .args(args)
        .output()
        .unwrap()
}

#[tokio::test]
async fn migrate_then_bootstrap_prints_a_working_owner_token_once() {
    let dir = std::env::temp_dir().join(format!("cardplan-bin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("db.sqlite");
    let db = db.to_str().unwrap();

    let out = server(&["migrate", "--db", db]);
    assert!(out.status.success(), "{out:?}");
    let out = server(&["token", "bootstrap", "--db", db, "--actor", "me"]);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let secret = stdout.trim();
    assert_eq!(stdout.lines().count(), 1);
    assert!(secret.starts_with(token::PREFIX));
    assert!(!String::from_utf8(out.stderr).unwrap().contains(secret));

    let store = SqliteStore::open(db.as_ref(), Duration::from_secs(5))
        .await
        .unwrap();
    let caller = token::authenticate(&store.read().await.unwrap(), secret)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((caller.scope, caller.actor.as_str()), (Scope::Owner, "me"));
    store.pool().close().await;
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn bootstrap_needs_an_existing_database() {
    let db = std::env::temp_dir().join(format!("cardplan-bin-missing-{}.db", std::process::id()));
    let out = server(&["token", "bootstrap", "--db", db.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(!db.exists());
}

#[test]
fn bad_arguments_exit_with_usage() {
    let out = server(&["token", "bootstrap"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8(out.stderr).unwrap().contains("usage:"));
}

#[test]
fn serve_refuses_to_start_without_a_secret() {
    let db = std::env::temp_dir().join(format!("cardplan-bin-serve-{}.db", std::process::id()));
    for secret in [None, Some(""), Some("too short")] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cardplan-server"));
        command.args([
            "serve",
            "--db",
            db.to_str().unwrap(),
            "--listen",
            "127.0.0.1:0",
        ]);
        match secret {
            None => command.env_remove("CARDPLAN_SECRET"),
            Some(value) => command.env("CARDPLAN_SECRET", value),
        };
        let out = command.output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(
            String::from_utf8(out.stderr)
                .unwrap()
                .contains("CARDPLAN_SECRET")
        );
        assert!(!db.exists());
    }
}

#[test]
fn serve_starts_with_a_secret() {
    use std::io::{BufRead, BufReader};
    let dir = std::env::temp_dir().join(format!("cardplan-bin-serve-ok-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("db.sqlite");
    let db = db.to_str().unwrap();
    assert!(server(&["migrate", "--db", db]).status.success());

    /// Kills the server even when an assertion fails first.
    struct Running(std::process::Child);
    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let secret = "test-secret-".repeat(3);
    let mut child = Running(
        Command::new(env!("CARGO_BIN_EXE_cardplan-server"))
            .args(["serve", "--db", db, "--listen", "127.0.0.1:0"])
            .env("CARDPLAN_SECRET", &secret)
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stderr = child.0.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stderr).read_line(&mut line);
        let _ = tx.send(line);
    });
    let line = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(child.0.try_wait().unwrap().is_none(), "exited: {line}");
    assert!(line.contains("ready"), "{line}");
    assert!(!line.contains(&secret), "{line}");
    // The listener answers: an unauthenticated read is refused with the error shape.
    {
        use std::io::{Read, Write};
        let addr = line
            .split_whitespace()
            .find(|w| w.starts_with("127.0.0.1:"))
            .unwrap_or_else(|| panic!("no address in {line}"));
        let mut conn = std::net::TcpStream::connect(addr).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        conn.write_all(b"GET /api/v1/projects HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut answer = String::new();
        conn.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
        assert!(answer.contains(r#""code":"token_invalid""#), "{answer}");
    }
    #[cfg(unix)]
    {
        let term = Command::new("kill")
            .args(["-TERM", &child.0.id().to_string()])
            .status()
            .unwrap();
        assert!(term.success());
        let started = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "no exit on SIGTERM"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "{status:?}");
    }
    drop(child);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn serve_reads_its_settings_from_a_config_file() {
    use std::io::{BufRead, BufReader};
    let dir = std::env::temp_dir().join(format!("cardplan-bin-config-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("plan.db");
    assert!(
        server(&["migrate", "--db", db.to_str().unwrap()])
            .status
            .success()
    );
    let config = dir.join("cardplan.toml");
    std::fs::write(
        &config,
        "db = \"plan.db\"\nlisten = \"127.0.0.1:0\"\npublic_url = \"https://plan.example.com\"\n",
    )
    .unwrap();

    struct Running(std::process::Child);
    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    // Started elsewhere: the relative db is found next to the config file.
    let mut child = Running(
        Command::new(env!("CARGO_BIN_EXE_cardplan-server"))
            .args(["serve", "--config", config.to_str().unwrap()])
            .current_dir(std::env::temp_dir())
            .env("CARDPLAN_SECRET", "test-secret-".repeat(3))
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stderr = child.0.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut lines = BufReader::new(stderr).lines();
        let first = lines.next().and_then(Result::ok).unwrap_or_default();
        let _ = tx.send(first);
    });
    let line = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(child.0.try_wait().unwrap().is_none(), "exited: {line}");
    assert!(line.contains("ready"), "{line}");
    assert!(line.contains(db.to_str().unwrap()), "{line}");

    drop(child);

    // A secret in the file stops the start, even with the secret set where it belongs,
    // and so does a missing setting: both are usage errors.
    std::fs::write(&config, "secret = \"x\"\nlisten = \"127.0.0.1:0\"\n").unwrap();
    for (args, says) in [
        (
            &["serve", "--config", config.to_str().unwrap()][..],
            "never from a file",
        ),
        (
            &["serve", "--db", db.to_str().unwrap()],
            "--listen (or listen in the config file) is required",
        ),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_cardplan-server"))
            .args(args)
            .env("CARDPLAN_SECRET", "test-secret-".repeat(3))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains("usage:"), "{stderr}");
        assert!(stderr.contains(says), "{stderr}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
