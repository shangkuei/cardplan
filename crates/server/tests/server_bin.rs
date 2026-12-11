use cardplan_server::app::token;
use cardplan_server::store::{Scope, SqliteStore};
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
    let caller = token::authenticate(&store, secret).await.unwrap().unwrap();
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
