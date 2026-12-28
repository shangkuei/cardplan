//! What a server answers does not reach the terminal as control characters, whatever
//! server answers it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

/// A server's socket. The CLI keeps its state per address, so runs that share state
/// share one.
fn server() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").unwrap()
}

/// `cardplan ARGS` for the server at `address`, its files kept under `home`.
fn cardplan(home: &TempDir, address: &str, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cardplan"));
    command
        .args(args)
        .env_clear()
        .env("HOME", &home.0)
        .env("XDG_CONFIG_HOME", home.0.join("config"))
        .env("XDG_CACHE_HOME", home.0.join("cache"))
        .env("CARDPLAN_SERVER", address)
        .env("CARDPLAN_TOKEN", "t")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// Runs `cardplan ARGS` against `server`, which answers its one request with `status`
/// and `body`: the exit code, stdout, stderr and the request's body.
fn run(
    home: &TempDir,
    server: &TcpListener,
    args: &[&str],
    status: u16,
    body: &str,
) -> (i32, String, String, String) {
    let address = format!("http://{}", server.local_addr().unwrap());
    let child = cardplan(home, &address, args).spawn().unwrap();
    // Without a request the test would wait here: the runs below always send one.
    let (stream, _) = server.accept().unwrap();
    let mut reader = BufReader::new(stream);
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
            length = n.trim().parse().unwrap();
        }
        if line.trim().is_empty() {
            break;
        }
    }
    let mut sent = vec![0; length];
    reader.read_exact(&mut sent).unwrap();
    write!(
        reader.get_mut(),
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let out = child.wait_with_output().unwrap();
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
    (
        out.status.code().unwrap(),
        text(out.stdout),
        text(out.stderr),
        text(sent),
    )
}

/// The files under `dir`.
fn files(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
    entries
        .flat_map(|p| if p.is_dir() { files(&p) } else { vec![p] })
        .collect()
}

#[test]
fn an_answered_claim_id_that_cannot_be_sent_is_warned_of() {
    let home = TempDir::new("hidden-claim");
    let (code, out, err, _) = run(
        &home,
        &server(),
        &["status", "demo/C1", "doing", "--if-version=1", "--json"],
        200,
        r#"{"versions": {"workflow": 2}, "claimId": "c\u001b[2J\u009b"}"#,
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(r"c\u001b[2J\u009b"), "{out:?}");
    assert!(err.starts_with("warning: "), "{err:?}");
    assert!(err.contains("not kept"), "{err:?}");
    assert!(!err.contains('\x1b') && !err.contains('\u{9b}'), "{err:?}");
}

#[test]
fn no_rerun_line_names_a_claim_id_that_is_not_one() {
    let home = TempDir::new("hidden-rerun");
    let server = server();
    let id = "0197f000-0000-7000-8000-000000000001";
    let write_id = format!("--write-id={id}");
    let args = [
        "note",
        "demo/C1",
        "x",
        "--if-version=1",
        "--claim=c-one",
        &write_id,
    ];
    let (code, _, err, _) = run(&home, &server, &args, 500, "{}");
    assert_ne!(code, 0);
    assert!(err.contains("--claim=c-one"), "{err:?}");
    // The kept write as a CLI that did not check claim ids could have kept it.
    let mut changed = 0;
    for file in files(&home.0.join("cache")) {
        let text = std::fs::read_to_string(&file).unwrap();
        if text.contains("c-one") {
            std::fs::write(&file, text.replace("c-one", r"c\\u001b[2J")).unwrap();
            changed += 1;
        }
    }
    assert_eq!(changed, 1);
    let (code, _, err, sent) = run(&home, &server, &args, 500, "{}");
    assert_ne!(code, 0);
    assert!(sent.contains(r"c\u001b[2J"), "{sent}");
    assert!(err.contains("The CLI keeps this write"), "{err:?}");
    assert!(
        !err.contains("--claim=") && !err.contains('\x1b'),
        "{err:?}"
    );
}

#[test]
fn a_refusal_of_a_file_prints_its_text_cleaned() {
    let home = TempDir::new("hidden-file");
    let file = home.0.join("workflow.json");
    // As saved from `workflow show --json` and edited: parsing decodes the escapes.
    for (text, said) in [
        (r#"{"st\u001b[2J\u202eate": []}"#, "`st?[2J?ate`"),
        (
            r#"{"version": "4\u009b\u202e"}"#,
            r#"version is "4??", not"#,
        ),
    ] {
        std::fs::write(&file, text).unwrap();
        let args = ["workflow", "edit", "small", "--project=demo", "-f"];
        let args = [&args[..], &[file.to_str().unwrap()]].concat();
        // Refused before any request, so no server is needed.
        let out = cardplan(&home, "http://127.0.0.1:9", &args)
            .output()
            .unwrap();
        let err = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(1), "{err:?}");
        assert!(err.contains(said), "{err:?}");
    }
}
