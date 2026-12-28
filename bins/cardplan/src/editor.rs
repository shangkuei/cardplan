//! Editing a JSON value in the user's `$EDITOR`.

use crate::client::Failure;
use crate::output;
use crate::settings::Env;
use serde_json::Value;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// What the editor saved, and the file it is in: the caller removes the file once it
/// takes the edit, or names it when it refuses the edit, so the edit is not lost.
#[derive(Debug)]
pub struct Saved {
    pub value: Value,
    pub file: PathBuf,
}

/// The editor command EDITOR names; an error when it names none.
pub fn program(env: &Env) -> Result<&str, Failure> {
    env.var("EDITOR")
        .filter(|e| !e.trim().is_empty())
        .ok_or_else(|| {
            Failure::Local(
                "EDITOR is not set (cardplan reads EDITOR only): set it, or name the changes with --title, --set, --unset, --merged-into or --unmerge".into(),
            )
        })
}

/// Writes `value` to a private temporary file, opens `$EDITOR` on it and returns the
/// JSON saved. An empty file aborts the edit. The file is removed when nothing is in it
/// worth keeping; otherwise an error names it.
pub fn edit(env: &Env, value: &Value) -> Result<Saved, Failure> {
    let editor = program(env)?;
    let path = temp_path(env);
    let written = write_new(&path, value)?;
    // As git does: an editor that returns at once leaves the file unchanged.
    errln!("Waiting for your editor to close the file...");
    let outcome = match command(editor, &path).status() {
        Err(e) => Err(format!("cannot run the editor `{editor}`: {e}")),
        Ok(s) if !s.success() => Err(format!("the editor `{editor}` exited with {s}")),
        Ok(_) => Ok(()),
    };
    // An editor that saves by renaming a new file over this one drops its mode; the
    // file may be kept, so it is made private again.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    if let Err(m) = outcome {
        // Some editors exit non-zero after a save: keep what changed.
        if std::fs::read(&path).is_ok_and(|now| now != written.as_bytes()) {
            return Err(Failure::Local(format!(
                "{m}; nothing was sent, and your edit is kept in {}",
                path.display()
            )));
        }
        remove(&path);
        return Err(Failure::Local(format!("{m}; nothing was sent")));
    }
    let text = std::fs::read(&path).map_err(|e| {
        Failure::Local(format!(
            "cannot read {} ({e}); nothing was sent, and your edit may still be in that file",
            path.display()
        ))
    })?;
    // Some Windows editors save UTF-8 with a byte order mark.
    let text = text.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&text);
    if text.iter().all(u8::is_ascii_whitespace) {
        remove(&path);
        return Err(Failure::Local(
            "the edited file is empty, so the edit is cancelled; nothing was sent".into(),
        ));
    }
    match serde_json::from_slice(text) {
        Ok(value) => Ok(Saved { value, file: path }),
        Err(e) => Err(Failure::Local(format!(
            "{} is not JSON ({e}); nothing was sent, and your edit is kept in that file",
            path.display()
        ))),
    }
}

/// The editor run on `path`: through `sh` as git does, so EDITOR may quote a path with
/// spaces or carry arguments.
#[cfg(unix)]
fn command(editor: &str, path: &Path) -> std::process::Command {
    let mut c = std::process::Command::new("sh");
    c.arg("-c")
        .arg(format!("{editor} \"$@\""))
        .arg("sh")
        .arg(path);
    c
}

/// The editor run on `path`: through `cmd /C`, so EDITOR may quote a path with spaces,
/// carry arguments or name a `.cmd` shim.
#[cfg(windows)]
fn command(editor: &str, path: &Path) -> std::process::Command {
    use std::os::windows::process::CommandExt as _;
    let mut c = std::process::Command::new("cmd");
    // The line goes to cmd as written: `/S /C "<EDITOR> "<path>""`.
    c.raw_arg(format!("/S /C \"{editor} \"{}\"\"", path.display()));
    c
}

/// A new file name in the temporary directory (`TMPDIR` when the environment sets it).
fn temp_path(env: &Env) -> PathBuf {
    // Only an absolute directory: a relative one would put the card in the working
    // tree. The standard library's answer comes from the same TMPDIR on Unix.
    let dir = env
        .var("TMPDIR")
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
        .unwrap_or_else(std::env::temp_dir);
    // Still relative only on Unix with a relative TMPDIR.
    let dir = if dir.is_absolute() {
        dir
    } else {
        PathBuf::from("/tmp")
    };
    dir.join(format!("cardplan-edit-{}.json", uuid::Uuid::now_v7()))
}

/// Creates `path` (readable by its owner only) holding `value` as indented JSON, its
/// hidden characters escaped so that the editor shows them, and returns that text.
fn write_new(path: &Path, value: &Value) -> Result<String, Failure> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let text = output::json_text(value) + "\n";
    let mut file = options
        .open(path)
        .map_err(|e| Failure::Local(format!("cannot create {}: {e}", path.display())))?;
    file.write_all(text.as_bytes()).map_err(|e| {
        remove(path);
        Failure::Local(format!("cannot write {}: {e}", path.display()))
    })?;
    Ok(text)
}

/// Removes the file an edit was in.
pub fn remove(path: &Path) {
    // A failed removal leaves a private file the user can delete.
    let _ = std::fs::remove_file(path);
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    /// An environment whose editor is a shell script with `body`, run on the file.
    fn env_with(dir: &Path, body: &str) -> Env {
        let script = dir.join("editor.sh");
        std::fs::write(&script, format!("{body}\n")).unwrap();
        // `sh SCRIPT`: running a file just written can fail while another test thread
        // forks with it open (ETXTBSY); `sh` only reads it.
        let vars = BTreeMap::from([
            ("EDITOR".to_owned(), format!("sh {}", script.display())),
            ("TMPDIR".to_owned(), dir.display().to_string()),
        ]);
        Env {
            vars,
            config_dir: None,
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("cardplan-editor-{name}-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    fn left_files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("cardplan-edit-"))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn returns_what_the_editor_saved_and_its_file() {
        let dir = scratch("saved");
        // The script checks the file is private, then rewrites it.
        let env = env_with(
            &dir,
            r#"[ "$(stat -c %a "$1" 2>/dev/null || stat -f %Lp "$1")" = 600 ] || exit 3
grep -q '"title": "Wire it"' "$1" || exit 4
printf '{"title": "Rewire it"}' > "$1""#,
        );
        let saved = edit(&env, &json!({"title": "Wire it"})).unwrap();
        assert_eq!(saved.value, json!({"title": "Rewire it"}));
        // The caller removes the file once it takes the edit.
        assert_eq!(left_files(&dir).len(), 1);
        remove(&saved.file);
        assert!(left_files(&dir).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hidden_characters_are_escaped_in_the_file_and_kept_in_the_value() {
        let dir = scratch("hidden");
        let value = json!({"title": "a\u{1b}\u{9b}\u{202E}\u{E0041}b 計畫"});
        // The editor keeps what it was given and changes nothing.
        let env = env_with(&dir, r#"cp "$1" "$(dirname "$1")/seen""#);
        let saved = edit(&env, &value).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("seen")).unwrap(),
            "{\n  \"title\": \"a\\u001b\\u009b\\u202e\\udb40\\udc41b 計畫\"\n}\n"
        );
        assert_eq!(saved.value, value);
        remove(&saved.file);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_byte_order_mark_is_skipped() {
        let dir = scratch("bom");
        let env = env_with(&dir, r#"printf '\357\273\277{"ok": true}' > "$1""#);
        let saved = edit(&env, &json!({})).unwrap();
        assert_eq!(saved.value, json!({"ok": true}));
        remove(&saved.file);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_editor_that_fails_sends_nothing() {
        let dir = scratch("fails");
        let env = env_with(&dir, "exit 1");
        let Err(Failure::Local(m)) = edit(&env, &json!({})) else {
            panic!("a failing editor is an error")
        };
        assert!(
            m.contains("exited with") && m.contains("nothing was sent"),
            "{m}"
        );
        assert!(left_files(&dir).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_editor_that_fails_after_a_change_keeps_it() {
        let dir = scratch("fails-changed");
        let env = env_with(&dir, r#"printf '{"title": "x"}' > "$1"; exit 1"#);
        let Err(Failure::Local(m)) = edit(&env, &json!({})) else {
            panic!("a failing editor is an error")
        };
        let left = left_files(&dir);
        assert_eq!(left.len(), 1);
        assert!(m.contains("kept") && m.contains(&left[0]), "{m}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_empty_file_cancels_the_edit() {
        let dir = scratch("empty");
        let env = env_with(&dir, r#"printf '  \n' > "$1""#);
        let Err(Failure::Local(m)) = edit(&env, &json!({})) else {
            panic!("an empty file cancels")
        };
        assert!(m.contains("cancelled"), "{m}");
        assert!(left_files(&dir).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_edit_that_is_not_json_is_kept() {
        let dir = scratch("broken");
        let env = env_with(&dir, r#"printf '{"title": ' > "$1""#);
        let Err(Failure::Local(m)) = edit(&env, &json!({})) else {
            panic!("JSON that does not parse is an error")
        };
        let left = left_files(&dir);
        assert_eq!(left.len(), 1);
        assert!(m.contains(&left[0]) && m.contains("kept"), "{m}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn no_editor_names_the_flags() {
        let env = Env {
            vars: BTreeMap::new(),
            config_dir: None,
        };
        let Err(Failure::Local(m)) = edit(&env, &json!({})) else {
            panic!("no EDITOR is an error")
        };
        assert!(
            m.contains("EDITOR is not set") && m.contains("--set"),
            "{m}"
        );
    }
}
