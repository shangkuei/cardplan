//! Editing a JSON value in the user's `$EDITOR`.

use crate::client::Failure;
use crate::settings::Env;
use serde_json::Value;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Writes `value` to a private temporary file, opens `$EDITOR` on it and returns the
/// JSON saved. The file is removed afterwards, except when what was saved is not JSON:
/// then the error names the file, so the edit is not lost.
pub fn edit(env: &Env, value: &Value) -> Result<Value, Failure> {
    let editor = env.var("EDITOR").ok_or_else(|| {
        Failure::Local(
            "EDITOR is not set: set it, or name the changes with --title, --set, --unset, --merged-into or --unmerge".into(),
        )
    })?;
    let mut words = editor.split_whitespace();
    let program = words.next().expect("EDITOR is not empty");
    let path = temp_path(env);
    write_new(&path, value)?;
    let status = std::process::Command::new(program)
        .args(words)
        .arg(&path)
        .status();
    let outcome = match status {
        Err(e) => Err(format!("cannot run the editor `{editor}`: {e}")),
        Ok(s) if !s.success() => Err(format!("the editor `{editor}` exited with {s}")),
        Ok(_) => Ok(()),
    };
    if let Err(m) = outcome {
        remove(&path);
        return Err(Failure::Local(format!("{m}; nothing was sent")));
    }
    let text = std::fs::read(&path)
        .map_err(|e| Failure::Local(format!("cannot read {}: {e}", path.display())));
    let parsed = text.and_then(|t| {
        serde_json::from_slice(&t).map_err(|e| {
            Failure::Local(format!(
                "{} is not JSON ({e}); nothing was sent, and your edit is kept in that file",
                path.display()
            ))
        })
    });
    if parsed.is_ok() {
        remove(&path);
    }
    parsed
}

/// A new file name in the temporary directory (`TMPDIR` when the environment sets it).
fn temp_path(env: &Env) -> PathBuf {
    let dir = env
        .var("TMPDIR")
        .map_or_else(std::env::temp_dir, PathBuf::from);
    dir.join(format!("cardplan-edit-{}.json", uuid::Uuid::now_v7()))
}

/// Creates `path` (readable by its owner only) holding `value` as indented JSON.
fn write_new(path: &Path, value: &Value) -> Result<(), Failure> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let text = serde_json::to_string_pretty(value).expect("a JSON value serializes") + "\n";
    let mut file = options
        .open(path)
        .map_err(|e| Failure::Local(format!("cannot create {}: {e}", path.display())))?;
    file.write_all(text.as_bytes())
        .map_err(|e| Failure::Local(format!("cannot write {}: {e}", path.display())))
}

fn remove(path: &Path) {
    // A file left behind holds only what the server already showed.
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
        // forks with it open (ETXTBSY); `sh` only reads it. It also takes EDITOR apart.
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
    fn returns_what_the_editor_saved_and_removes_the_file() {
        let dir = scratch("saved");
        // The script checks the file is private, then rewrites it.
        let env = env_with(
            &dir,
            r#"[ "$(stat -c %a "$1" 2>/dev/null || stat -f %Lp "$1")" = 600 ] || exit 3
grep -q '"title": "Wire it"' "$1" || exit 4
printf '{"title": "Rewire it"}' > "$1""#,
        );
        let saved = edit(&env, &json!({"title": "Wire it"})).unwrap();
        assert_eq!(saved, json!({"title": "Rewire it"}));
        assert!(left_files(&dir).is_empty());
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
