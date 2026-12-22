//! Printing to a pipe whose reader has gone, as `cardplan … | head -1` leaves it, does
//! not fail a command or change its exit code.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

/// A directory removed when dropped, so a failed run leaves nothing behind.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("cardplan-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The write end of a pipe nothing reads.
fn closed() -> Stdio {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    writer.into()
}

fn cli(home: &TempDir, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cardplan"));
    command
        .args(args)
        .env_clear()
        .env("HOME", &home.0)
        .env("XDG_CONFIG_HOME", home.0.join("config"))
        .env("XDG_CACHE_HOME", home.0.join("cache"))
        .stdin(Stdio::null());
    command
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn a_closed_stdout_ends_a_command_as_if_it_had_printed() {
    let home = TempDir::new("closed-stdout");
    let Output { status, stderr, .. } = cli(&home, &["use", "demo"])
        .stdout(closed())
        .output()
        .unwrap();
    assert_eq!(status.code(), Some(0), "{}", text(&stderr));
    assert_eq!(text(&stderr), "");
}

#[test]
fn a_closed_stderr_keeps_a_failures_exit_code() {
    let home = TempDir::new("closed-stderr");
    // No server is set, so the command fails before it sends anything.
    let status = cli(&home, &["next"]).stderr(closed()).status().unwrap();
    assert_eq!(status.code(), Some(1));
}
