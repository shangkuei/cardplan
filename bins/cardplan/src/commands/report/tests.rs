use super::*;
use crate::state::Local;
use std::cell::RefCell;
use std::collections::VecDeque;

/// A request as sent: method, path, body and write id.
type Sent = (Method, String, Value, Option<String>);

/// A server that answers each request with the next scripted answer and records what
/// was sent: method, path, body and write id.
struct Scripted {
    server: crate::settings::Server,
    answers: RefCell<VecDeque<Answer>>,
    sent: RefCell<Vec<Sent>>,
}

impl Api for Scripted {
    fn send_as(
        &self,
        method: Method,
        path: &str,
        body: Option<&[u8]>,
        write_id: Option<&str>,
        _: &str,
    ) -> Answer {
        let body = body.map_or(Value::Null, |b| serde_json::from_slice(b).unwrap());
        self.sent
            .borrow_mut()
            .push((method, path.to_owned(), body, write_id.map(str::to_owned)));
        self.answers
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| panic!("no answer left for {path}"))
    }

    fn server(&self) -> &crate::settings::Server {
        &self.server
    }
}

fn scripted(answers: Vec<Answer>) -> Scripted {
    Scripted {
        server: crate::settings::Server::parse("https://plan.example").unwrap(),
        answers: RefCell::new(answers.into()),
        sent: RefCell::default(),
    }
}

fn ok(value: Value) -> Answer {
    Answer::Definite {
        status: 200,
        body: value.to_string().into_bytes(),
    }
}

fn refused(status: u16, code: &str) -> Answer {
    Answer::Definite {
        status,
        body: json!({"code": code, "message": "refused"})
            .to_string()
            .into_bytes(),
    }
}

fn unknown() -> Answer {
    Answer::Unknown {
        reason: "timed out".into(),
    }
}

/// A card's state file in a fresh cache, removed when dropped.
struct Kept(std::path::PathBuf, CardFile);

impl Drop for Kept {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// C1's state: workflow `merge` at `version` (none kept when `None`) and `claim`.
fn kept(version: Option<u64>, claim: Option<&str>) -> Kept {
    let root = std::env::temp_dir().join(format!("cardplan-report-{}", uuid::Uuid::now_v7()));
    let env = crate::settings::Env::from_vars(std::collections::BTreeMap::from([(
        "XDG_CACHE_HOME".to_owned(),
        root.to_str().unwrap().to_owned(),
    )]));
    let server = crate::settings::Server::parse("https://plan.example").unwrap();
    let file = Local::new(&env, &server, "t").unwrap().card(&c1());
    file.update(|st| {
        st.workflow = Some("merge".into());
        if let Some(v) = version {
            st.versions.insert("workflow".into(), v);
        }
        st.claim_id = claim.map(str::to_owned);
    })
    .unwrap();
    Kept(root, file)
}

fn c1() -> CardRef {
    CardRef {
        project: "demo".into(),
        code: "C1".into(),
    }
}

fn resolved(args: &[&str], claim_env: Option<&str>) -> Report {
    let mut all = vec!["cardplan"];
    all.extend(args);
    let cli = crate::cli::Cli::parse_args(all).unwrap();
    resolve(&cli.command, Some("demo"), claim_env)
        .unwrap()
        .unwrap()
}

#[test]
fn a_claim_sends_the_kept_version_and_keeps_the_claim_id_it_answers() {
    let k = kept(Some(1), None);
    let api = scripted(vec![ok(
        json!({"versions": {"workflow": 2}, "claimId": "c1"}),
    )]);
    let r = resolved(
        &[
            "status",
            "C1",
            "doing",
            "--note",
            "start",
            "--write-id",
            "w1",
        ],
        None,
    );
    let sent = send(&api, &k.1, &r).unwrap();
    assert_eq!(
        sent,
        Reported::Sent(json!({"versions": {"workflow": 2}, "claimId": "c1"}))
    );
    let (method, path, body, id) = api.sent.borrow()[0].clone();
    assert_eq!(
        (method, path.as_str()),
        (Method::Post, "/api/v1/cards/demo/C1/status")
    );
    assert_eq!(
        body,
        json!({"to": "doing", "note": "start", "ifVersion": {"workflow": 1}})
    );
    assert_eq!(id.as_deref(), Some("w1"));
    let st = k.1.read().unwrap();
    assert_eq!(st.claim_id.as_deref(), Some("c1"));
    assert_eq!(st.versions["workflow"], 2);
    assert_eq!(st.pending, None);
}

#[test]
fn reports_send_the_kept_claim_id_and_leaving_the_active_states_drops_it() {
    let k = kept(Some(2), Some("c1"));
    let api = scripted(vec![
        ok(json!({"versions": {"workflow": 3}})),
        ok(json!({"versions": {"workflow": 4}})),
        ok(json!({"versions": {"workflow": 5}})),
    ]);
    send(
        &api,
        &k.1,
        &resolved(&["status", "C1", "review", "--pr", "7"], None),
    )
    .unwrap();
    assert_eq!(api.sent.borrow()[0].2["claimId"], "c1");
    assert_eq!(api.sent.borrow()[0].2["pr"], 7);
    assert_eq!(k.1.read().unwrap().claim_id.as_deref(), Some("c1"));
    send(&api, &k.1, &resolved(&["note", "C1", "-waiting"], None)).unwrap();
    assert_eq!(
        api.sent.borrow()[1].2,
        json!({"note": "-waiting", "ifVersion": {"workflow": 3}, "claimId": "c1"})
    );
    assert_eq!(k.1.read().unwrap().claim_id.as_deref(), Some("c1"));
    send(&api, &k.1, &resolved(&["status", "C1", "merged"], None)).unwrap();
    let st = k.1.read().unwrap();
    assert_eq!(st.claim_id, None);
    assert_eq!(st.versions["workflow"], 5);
}

#[test]
fn a_claim_id_given_wins_and_is_kept_once_the_write_succeeds() {
    let k = kept(Some(2), Some("c-old"));
    let api = scripted(vec![ok(json!({"versions": {"workflow": 3}}))]);
    send(&api, &k.1, &resolved(&["note", "C1", "x"], Some("c-env"))).unwrap();
    assert_eq!(api.sent.borrow()[0].2["claimId"], "c-env");
    assert_eq!(k.1.read().unwrap().claim_id.as_deref(), Some("c-env"));
    let api = scripted(vec![ok(json!({"versions": {"workflow": 4}}))]);
    let r = resolved(&["note", "C1", "y", "--claim", "c-flag"], Some("c-env"));
    send(&api, &k.1, &r).unwrap();
    assert_eq!(api.sent.borrow()[0].2["claimId"], "c-flag");
    assert_eq!(k.1.read().unwrap().claim_id.as_deref(), Some("c-flag"));
}

#[test]
fn an_unknown_outcome_keeps_the_write_and_the_next_report_sends_only_it() {
    let k = kept(Some(2), Some("c1"));
    let api = scripted(vec![unknown()]);
    let first = resolved(
        &["status", "C1", "review", "--pr", "118", "--note", "PR #118"],
        None,
    );
    assert!(matches!(send(&api, &k.1, &first), Err(Failure::Unknown)));
    let kept_write = k.1.read().unwrap().pending.unwrap();
    assert_eq!(kept_write.write_id, first.write_id);

    let api = scripted(vec![ok(
        json!({"versions": {"workflow": 3}, "claimId": "c1"}),
    )]);
    let other = resolved(&["note", "C1", "something else"], None);
    let replayed = send(&api, &k.1, &other).unwrap();
    assert_eq!(
        replayed,
        Reported::Replayed(json!({
            "replayed": {"op": "status", "to": "review", "pr": 118, "note": "PR #118",
                "writeId": first.write_id, "status": 200,
                "result": {"versions": {"workflow": 3}}},
            "executed": false,
        }))
    );
    // Only the kept write went, with its own write id and bytes.
    let sent = api.sent.borrow();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].3.as_deref(), Some(first.write_id.as_str()));
    assert_eq!(
        sent[0].2,
        serde_json::from_str::<Value>(&kept_write.body).unwrap()
    );
    let st = k.1.read().unwrap();
    assert_eq!(st.pending, None);
    assert_eq!(st.versions["workflow"], 3);
    let text = text(&replayed, "note", &c1());
    assert!(
        text.contains("status to review, PR 118, note \"PR #118\""),
        "{text}"
    );
    assert!(text.contains("answer: 200 ok"), "{text}");
}

#[test]
fn a_replay_that_is_refused_ends_it_and_a_replay_that_times_out_keeps_it() {
    let k = kept(Some(2), Some("c1"));
    send(
        &scripted(vec![unknown()]),
        &k.1,
        &resolved(&["note", "C1", "a"], None),
    )
    .unwrap_err();
    let api = scripted(vec![unknown()]);
    let again = send(&api, &k.1, &resolved(&["note", "C1", "b"], None));
    assert!(matches!(again, Err(Failure::Unknown)));
    assert!(k.1.read().unwrap().pending.is_some());
    let api = scripted(vec![refused(409, "version_conflict")]);
    let Reported::Replayed(out) = send(&api, &k.1, &resolved(&["note", "C1", "c"], None)).unwrap()
    else {
        panic!("replayed")
    };
    assert_eq!(out["replayed"]["status"], 409);
    assert_eq!(out["replayed"]["result"]["code"], "version_conflict");
    assert_eq!(k.1.read().unwrap().pending, None);
}

#[test]
fn sign_in_and_rate_limit_answers_to_a_first_send_drop_the_write() {
    for (status, code) in [(401, "token_invalid"), (429, "rate_limited")] {
        let k = kept(Some(2), None);
        let api = scripted(vec![refused(status, code)]);
        let out = send(&api, &k.1, &resolved(&["note", "C1", "a"], None));
        assert!(matches!(out, Err(Failure::Api { status: s, .. }) if s == status));
        assert_eq!(k.1.read().unwrap().pending, None, "{status}");
    }
}

#[test]
fn refusals_that_prove_nothing_was_applied_drop_the_write() {
    for (status, code) in [
        (400, "bad_transition"),
        (409, "already_claimed"),
        (422, "field_invalid"),
    ] {
        let k = kept(Some(2), None);
        let api = scripted(vec![refused(status, code)]);
        let out = send(&api, &k.1, &resolved(&["status", "C1", "doing"], None));
        assert!(matches!(out, Err(Failure::Api { status: s, .. }) if s == status));
        assert_eq!(k.1.read().unwrap().pending, None, "{status}");
    }
}

#[test]
fn a_refusal_names_the_servers_code_cleaned() {
    let k = kept(Some(2), Some("c1"));
    let api = scripted(vec![refused(403, "no\x1b[2J\u{202E}")]);
    let Err(Failure::Local(e)) = send(&api, &k.1, &resolved(&["note", "C1", "a"], None)) else {
        panic!("refused")
    };
    assert!(e.contains("(403 no?[2J?)"), "{e}");
}

#[test]
fn a_lost_scope_drops_the_write_and_says_it_cannot_be_checked() {
    let k = kept(Some(2), Some("c1"));
    let api = scripted(vec![refused(403, "out_of_scope")]);
    let Err(Failure::Local(e)) = send(&api, &k.1, &resolved(&["note", "C1", "a"], None)) else {
        panic!("refused")
    };
    assert!(e.contains("the write was not applied"), "{e}");
    send(
        &scripted(vec![unknown()]),
        &k.1,
        &resolved(&["note", "C1", "a"], None),
    )
    .unwrap_err();
    // Sent first, the kept write's refusal ends the command as a replay.
    let api = scripted(vec![refused(403, "out_of_scope")]);
    let Reported::Replayed(out) = send(&api, &k.1, &resolved(&["note", "C1", "b"], None)).unwrap()
    else {
        panic!("replayed")
    };
    assert_eq!(out["replayed"]["status"], 403);
    let st = k.1.read().unwrap();
    assert_eq!(st.pending, None);
    assert_eq!(st.claim_id.as_deref(), Some("c1"));
}

#[test]
fn a_lost_claim_drops_the_write_and_the_claim_id() {
    let k = kept(Some(2), Some("c1"));
    let api = scripted(vec![refused(409, "claim_lost")]);
    let Err(Failure::Local(e)) = send(&api, &k.1, &resolved(&["note", "C1", "a"], None)) else {
        panic!("refused")
    };
    assert!(e.contains("ask the owner to take the card over"), "{e}");
    let st = k.1.read().unwrap();
    assert_eq!((st.pending.as_ref(), st.claim_id.as_deref()), (None, None));
    // Sent first, the kept write's lost claim ends the command as a replay.
    k.1.update(|st| st.claim_id = Some("c1".into())).unwrap();
    send(
        &scripted(vec![unknown()]),
        &k.1,
        &resolved(&["note", "C1", "a"], None),
    )
    .unwrap_err();
    let api = scripted(vec![refused(409, "claim_lost")]);
    let Reported::Replayed(out) = send(&api, &k.1, &resolved(&["note", "C1", "b"], None)).unwrap()
    else {
        panic!("replayed")
    };
    assert_eq!(out["replayed"]["result"]["code"], "claim_lost");
    let st = k.1.read().unwrap();
    assert_eq!((st.pending.as_ref(), st.claim_id.as_deref()), (None, None));
}

#[test]
fn a_write_that_could_not_be_sent_is_not_kept() {
    let k = kept(Some(2), None);
    let api = scripted(vec![Answer::NotSent {
        reason: "no header".into(),
    }]);
    assert!(send(&api, &k.1, &resolved(&["note", "C1", "a"], None)).is_err());
    assert_eq!(k.1.read().unwrap().pending, None);
}

#[test]
fn a_kept_write_that_could_not_be_sent_again_stays_kept() {
    let not_sent = || Answer::NotSent {
        reason: "connection refused".into(),
    };
    for answer in [not_sent(), refused(400, "body_invalid")] {
        let k = kept(Some(2), None);
        send(
            &scripted(vec![unknown()]),
            &k.1,
            &resolved(&["note", "C1", "a"], None),
        )
        .unwrap_err();
        let first = k.1.read().unwrap().pending.unwrap();
        let out = send(
            &scripted(vec![answer]),
            &k.1,
            &resolved(&["note", "C1", "b"], None),
        );
        assert!(
            matches!(
                out,
                Err(Failure::Local(_) | Failure::Api { status: 400, .. })
            ),
            "{out:?}"
        );
        assert_eq!(k.1.read().unwrap().pending, Some(first));
    }
}

#[test]
fn a_replay_answered_by_sign_in_or_rate_limit_keeps_the_write_and_fails() {
    for (status, code) in [(401, "token_invalid"), (429, "rate_limited")] {
        let k = kept(Some(2), None);
        send(
            &scripted(vec![unknown()]),
            &k.1,
            &resolved(&["note", "C1", "a"], None),
        )
        .unwrap_err();
        let out = send(
            &scripted(vec![refused(status, code)]),
            &k.1,
            &resolved(&["note", "C1", "b"], None),
        );
        assert!(
            matches!(out, Err(Failure::Api { status: s, .. }) if s == status),
            "{out:?}"
        );
        assert!(k.1.read().unwrap().pending.is_some(), "{status}");
    }
}

#[test]
fn a_replay_shows_the_kept_lists() {
    let k = kept(Some(2), Some("c1"));
    send(
        &scripted(vec![unknown()]),
        &k.1,
        &resolved(
            &["status", "C1", "review", "--todo=x", "--todo=y", "--ask=z"],
            None,
        ),
    )
    .unwrap_err();
    let replayed = send(
        &scripted(vec![ok(json!({"versions": {"workflow": 3}}))]),
        &k.1,
        &resolved(&["note", "C1", "b"], None),
    )
    .unwrap();
    let Reported::Replayed(out) = &replayed else {
        panic!("replayed")
    };
    assert_eq!(out["replayed"]["todo"], json!(["x", "y"]));
    assert_eq!(out["replayed"]["ask"], json!(["z"]));
    let text = text(&replayed, "note", &c1());
    assert!(
        text.contains("  status to review, 2 todo, 1 ask\n"),
        "{text}"
    );
}

#[test]
fn with_no_kept_version_a_note_asks_for_prime_and_a_status_reads_it() {
    let k = kept(None, None);
    let api = scripted(vec![]);
    let Err(Failure::Local(e)) = send(&api, &k.1, &resolved(&["note", "C1", "a"], None)) else {
        panic!("refused")
    };
    assert!(e.contains("run `cardplan prime demo/C1` first"), "{e}");
    assert!(api.sent.borrow().is_empty());

    let api = scripted(vec![
        ok(
            json!({"plan": {"workflow": "merge"}, "card": {"fields": {"workflow": {"claimed": false}}},
            "versions": {"workflow": 4}}),
        ),
        ok(json!({"versions": {"workflow": 5}, "claimId": "c9"})),
    ]);
    send(&api, &k.1, &resolved(&["status", "C1", "doing"], None)).unwrap();
    let sent = api.sent.borrow();
    assert_eq!(sent[0].1, "/api/v1/cards/demo/C1/prime");
    assert_eq!(sent[1].2["ifVersion"], json!({"workflow": 4}));
    assert_eq!(k.1.read().unwrap().claim_id.as_deref(), Some("c9"));
}

#[test]
fn the_rerun_arguments_resolve_to_the_same_write() {
    let r = resolved(
        &[
            "status",
            "C1",
            "review",
            "--note=-n",
            "--pr",
            "3",
            "--todo",
            "a",
            "--todo",
            "b",
            "--ask",
            "q",
            "--force",
            "--ignore-gates",
        ],
        None,
    );
    assert_eq!(
        r.rerun,
        [
            "status",
            "demo/C1",
            "review",
            "--note=-n",
            "--pr=3",
            "--todo=a",
            "--todo=b",
            "--ask=q",
            "--force",
            "--ignore-gates"
        ]
    );
    let mut again: Vec<&str> = r.rerun.iter().map(String::as_str).collect();
    again.extend(["--write-id", &r.write_id]);
    let back = resolved(&again, None);
    assert_eq!((back.fields, back.write_id), (r.fields, r.write_id));
    let cleared = resolved(&["status", "C1", "doing", "--clear-pr"], None);
    assert_eq!(cleared.fields["pr"], Value::Null);
}

/// The body and write id a request went out with.
fn last_sent(api: &Scripted) -> (Value, Option<String>) {
    let sent = api.sent.borrow();
    let (_, _, body, id) = sent.last().unwrap().clone();
    (body, id)
}

#[test]
fn the_rerun_line_sends_the_same_bytes_where_the_state_is_gone() {
    for args in [
        &["note", "C1", "--", "-h"][..],
        &["status", "C1", "review", "--pr=4", "--note=--json"][..],
    ] {
        let k = kept(Some(5), Some("c1"));
        let api = scripted(vec![unknown()]);
        let first = resolved(args, None);
        send(&api, &k.1, &first).unwrap_err();
        let (body, id) = last_sent(&api);
        let pending = k.1.read().unwrap().pending.unwrap();
        let write = Write {
            method: Method::Post,
            path: pending.path.clone(),
            body: Vec::new(),
            rerun: rerun_args(&first, 5, Some("c1")),
            content: false,
            media: Media::Json,
        };
        let line = write::rerun_line("https://plan.example", &write, &first.write_id, None);
        // The line's words, unquoted, without the program name and the server flag.
        let words: Vec<String> = line
            .split(' ')
            .skip(1)
            .map(|w| w.trim_matches('\'').to_owned())
            .filter(|w| !w.starts_with("--server="))
            .collect();
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let fresh = kept(None, None);
        let api = scripted(vec![ok(json!({"versions": {"workflow": 6}}))]);
        send(&api, &fresh.1, &resolved(&words, None)).unwrap();
        assert_eq!(last_sent(&api), (body, id), "{line}");
    }
}

#[test]
fn the_rerun_line_run_where_its_write_is_kept_settles_it_as_itself() {
    let k = kept(Some(5), Some("c1"));
    let first = resolved(&["note", "C1", "x"], None);
    send(&scripted(vec![unknown()]), &k.1, &first).unwrap_err();
    let mut again: Vec<String> = rerun_args(&first, 5, Some("c1"));
    // `--` ends the flags: the write id goes before it.
    let at = again.iter().position(|a| a == "--").unwrap();
    again.insert(at, format!("--write-id={}", first.write_id));
    let words: Vec<&str> = again.iter().map(String::as_str).collect();
    let api = scripted(vec![ok(json!({"versions": {"workflow": 6}}))]);
    let out = send(&api, &k.1, &resolved(&words, None)).unwrap();
    assert!(matches!(out, Reported::Sent(_)), "{out:?}");
    assert_eq!(k.1.read().unwrap().pending, None);
}

#[test]
fn a_session_refused_force_is_told_only_the_owner_may_use_it() {
    let k = kept(Some(2), Some("c1"));
    let api = scripted(vec![refused(403, "out_of_scope")]);
    let Err(Failure::Local(e)) = send(
        &api,
        &k.1,
        &resolved(&["status", "C1", "done", "--force"], None),
    ) else {
        panic!("refused")
    };
    assert!(e.contains("only the owner may use --force"), "{e}");
    assert_eq!(k.1.read().unwrap().pending, None);
}

#[test]
fn a_claim_id_that_cannot_be_sent_is_refused_before_anything_goes() {
    let cli = crate::cli::Cli::parse_args(["cardplan", "note", "C1", "x", "--claim=a b"]).unwrap();
    let Err(Failure::Local(e)) = resolve(&cli.command, Some("demo"), None) else {
        panic!("refused")
    };
    assert!(e.starts_with("--claim is not a claim id"), "{e}");
    let cli = crate::cli::Cli::parse_args(["cardplan", "note", "C1", "x"]).unwrap();
    let Err(Failure::Local(e)) = resolve(&cli.command, Some("demo"), Some("")) else {
        panic!("refused")
    };
    assert!(e.starts_with("CARDPLAN_CLAIM is not a claim id"), "{e}");
}

#[test]
fn an_answered_claim_id_that_cannot_be_sent_is_not_kept() {
    // A first send, a resend, and a resend behind the kept versions.
    for (claim, args, version, expected) in [
        (Some("c1"), &["note", "C1", "x"][..], 3, Some("c1")),
        // The claim id sent stands in for the one answered.
        (
            Some("c1"),
            &["note", "C1", "x", "--claim=c2"][..],
            3,
            Some("c2"),
        ),
        (None, &["status", "C1", "doing"][..], 3, None),
        (None, &["note", "C1", "x", "--write-id=w1"][..], 1, None),
    ] {
        let k = kept(Some(2), claim);
        let api = scripted(vec![ok(
            json!({"versions": {"workflow": version}, "claimId": "c\u{1b}[2J"}),
        )]);
        send(&api, &k.1, &resolved(args, None)).unwrap();
        let st = k.1.read().unwrap();
        assert_eq!(st.claim_id.as_deref(), expected, "{args:?}");
        assert_eq!(st.pending, None, "{args:?}");
    }
}

#[test]
fn a_kept_claim_id_that_cannot_be_sent_is_refused_before_anything_goes() {
    let k = kept(Some(2), Some("c\u{1b}[2J"));
    let api = scripted(vec![]);
    let Err(Failure::Local(e)) = send(&api, &k.1, &resolved(&["note", "C1", "x"], None)) else {
        panic!("refused")
    };
    assert!(
        e.starts_with("the claim id kept for this card is not a claim id"),
        "{e}"
    );
    assert!(e.contains("cardplan cache clear demo/C1"), "{e}");
    assert_eq!(k.1.read().unwrap().pending, None);
    // A claim id given, or none, goes instead of the kept one.
    let given = [
        (&["note", "C1", "x"][..], Some("c-env")),
        (&["note", "C1", "x", "--no-claim"][..], None),
    ];
    for (args, env) in given {
        let k = kept(Some(2), Some("c\u{1b}[2J"));
        let api = scripted(vec![ok(json!({"versions": {"workflow": 3}}))]);
        send(&api, &k.1, &resolved(args, env)).unwrap();
        assert_eq!(last_sent(&api).0["claimId"].as_str(), env, "{args:?}");
    }
}

#[test]
fn a_kept_write_whose_claim_id_cannot_be_named_still_settles_as_itself() {
    let k = kept(Some(5), Some("c1"));
    let first = resolved(&["note", "C1", "x"], None);
    send(&scripted(vec![unknown()]), &k.1, &first).unwrap_err();
    k.1.update(|st| {
        let pending = st.pending.as_mut().unwrap();
        pending.body = pending.body.replace("c1", "c\\u001b[2J");
    })
    .unwrap();
    let again = resolved(
        &["note", "C1", "x", &format!("--write-id={}", first.write_id)],
        None,
    );
    let api = scripted(vec![ok(json!({"versions": {"workflow": 6}}))]);
    let out = send(&api, &k.1, &again).unwrap();
    assert!(matches!(out, Reported::Sent(_)), "{out:?}");
    let (body, id) = last_sent(&api);
    assert_eq!(body["claimId"], "c\u{1b}[2J");
    assert_eq!(id, Some(first.write_id));
    let st = k.1.read().unwrap();
    assert_eq!((st.pending, st.claim_id.as_deref()), (None, Some("c1")));
}

#[test]
fn the_rerun_line_that_cannot_get_out_where_its_write_is_kept_keeps_it() {
    let not_sent = || Answer::NotSent {
        reason: "connection refused".into(),
    };
    for answer in [not_sent(), refused(400, "body_invalid")] {
        let k = kept(Some(5), Some("c1"));
        let first = resolved(&["status", "C1", "review", "--pr=4"], None);
        send(&scripted(vec![unknown()]), &k.1, &first).unwrap_err();
        let kept_write = k.1.read().unwrap().pending.unwrap();
        let mut again = rerun_args(&first, 5, Some("c1"));
        again.push(format!("--write-id={}", first.write_id));
        let words: Vec<&str> = again.iter().map(String::as_str).collect();
        let out = send(&scripted(vec![answer]), &k.1, &resolved(&words, None));
        assert!(out.is_err(), "{out:?}");
        assert_eq!(k.1.read().unwrap().pending, Some(kept_write));
    }
}

#[test]
fn the_same_write_id_with_other_arguments_sends_the_kept_write_alone() {
    let k = kept(Some(5), Some("c1"));
    let first = resolved(&["note", "C1", "x"], None);
    send(&scripted(vec![unknown()]), &k.1, &first).unwrap_err();
    let other = resolved(
        &["note", "C1", "y", &format!("--write-id={}", first.write_id)],
        None,
    );
    let api = scripted(vec![ok(json!({"versions": {"workflow": 6}}))]);
    let out = send(&api, &k.1, &other).unwrap();
    assert!(matches!(out, Reported::Replayed(_)), "{out:?}");
    assert_eq!(last_sent(&api).0["note"], "x");
}

#[test]
fn status_texts_may_start_with_a_hyphen() {
    let r = resolved(
        &[
            "status", "C1", "review", "--note", "-1 flaky", "--todo", "-check", "--ask", "-why",
        ],
        None,
    );
    assert_eq!(r.fields["note"], "-1 flaky");
    assert_eq!(r.fields["todo"], json!(["-check"]));
    assert_eq!(r.fields["ask"], json!(["-why"]));
}

#[test]
fn an_answer_behind_the_kept_versions_overwrites_no_kept_claim() {
    let k = kept(Some(5), Some("c2"));
    let first = resolved(&["status", "C1", "doing"], None);
    send(&scripted(vec![unknown()]), &k.1, &first).unwrap_err();
    // A prime since keeps a later version; the kept claim id is the session's own.
    k.1.update(|st| {
        st.versions.insert("workflow".into(), 9);
    })
    .unwrap();
    let api = scripted(vec![ok(
        json!({"versions": {"workflow": 6}, "claimId": "old"}),
    )]);
    let mut again = rerun_args(&first, 5, None);
    again.push(format!("--write-id={}", first.write_id));
    let words: Vec<&str> = again.iter().map(String::as_str).collect();
    send(&api, &k.1, &resolved(&words, None)).unwrap();
    let st = k.1.read().unwrap();
    assert_eq!(
        (
            st.pending.as_ref(),
            st.claim_id.as_deref(),
            st.versions["workflow"]
        ),
        (None, Some("c2"), 9)
    );
}

#[test]
fn a_kept_write_that_clears_the_pr_says_so() {
    let r = resolved(&["status", "C1", "doing", "--clear-pr"], None);
    assert_eq!(
        session::summary(&summary(&r)),
        "status to doing, PR removed"
    );
}

#[test]
fn a_first_send_keeps_the_claim_id_it_answers_even_behind_the_kept_versions() {
    let k = kept(Some(10), None);
    let api = scripted(vec![ok(
        json!({"versions": {"workflow": 3}, "claimId": "c9"}),
    )]);
    send(
        &api,
        &k.1,
        &resolved(&["status", "C1", "doing", "--if-version=2"], None),
    )
    .unwrap();
    assert_eq!(k.1.read().unwrap().claim_id.as_deref(), Some("c9"));
}

#[test]
fn a_rerun_line_for_a_write_sent_without_a_claim_sends_none() {
    let k = kept(Some(5), None);
    let first = resolved(&["status", "C1", "doing"], None);
    let api = scripted(vec![unknown()]);
    send(&api, &k.1, &first).unwrap_err();
    let (body, id) = last_sent(&api);
    let mut again = rerun_args(&first, 5, None);
    assert!(again.contains(&"--no-claim".to_owned()), "{again:?}");
    again.push(format!("--write-id={}", first.write_id));
    let words: Vec<&str> = again.iter().map(String::as_str).collect();
    // Elsewhere, with a claim id kept and one in the environment.
    let fresh = kept(None, Some("c-kept"));
    let api = scripted(vec![ok(json!({"versions": {"workflow": 6}}))]);
    send(&api, &fresh.1, &resolved(&words, Some("c-env"))).unwrap();
    assert_eq!(last_sent(&api), (body, id));
}

#[test]
fn a_rerun_line_run_once_its_write_was_settled_changes_no_claim() {
    let k = kept(Some(9), Some("c2"));
    let first = resolved(&["status", "C1", "doing"], None);
    let mut again = rerun_args(&first, 5, Some("c1"));
    again.push(format!("--write-id={}", first.write_id));
    let words: Vec<&str> = again.iter().map(String::as_str).collect();
    let api = scripted(vec![ok(
        json!({"versions": {"workflow": 6}, "claimId": "c1"}),
    )]);
    send(&api, &k.1, &resolved(&words, None)).unwrap();
    assert_eq!(k.1.read().unwrap().claim_id.as_deref(), Some("c2"));
}

#[test]
fn a_state_starting_with_a_hyphen_is_refused() {
    let cli = crate::cli::Cli::parse_args(["cardplan", "status", "C1", "--", "-x"]).unwrap();
    assert!(matches!(
        resolve(&cli.command, Some("demo"), None),
        Err(Failure::Local(_))
    ));
}

#[test]
fn a_replay_shows_a_removed_pr_and_no_pr_when_untouched() {
    for (args, expected) in [
        (
            &["status", "C1", "doing", "--clear-pr"][..],
            Some(Value::Null),
        ),
        (&["status", "C1", "doing"][..], None),
    ] {
        let k = kept(Some(2), None);
        send(&scripted(vec![unknown()]), &k.1, &resolved(args, None)).unwrap_err();
        let replayed = send(
            &scripted(vec![ok(json!({"versions": {"workflow": 3}}))]),
            &k.1,
            &resolved(&["note", "C1", "b"], None),
        )
        .unwrap();
        let Reported::Replayed(out) = &replayed else {
            panic!("replayed")
        };
        assert_eq!(out["replayed"].get("pr").cloned(), expected);
        let text = text(&replayed, "note", &c1());
        assert_eq!(text.contains("PR removed"), expected.is_some(), "{text}");
    }
}

#[test]
fn a_resend_behind_the_kept_versions_keeps_its_claim_id_when_none_is_kept() {
    let k = kept(Some(5), None);
    send(
        &scripted(vec![unknown()]),
        &k.1,
        &resolved(&["status", "C1", "doing"], None),
    )
    .unwrap_err();
    k.1.update(|st| {
        st.versions.insert("workflow".into(), 9);
    })
    .unwrap();
    let api = scripted(vec![ok(
        json!({"versions": {"workflow": 6}, "claimId": "c1"}),
    )]);
    send(&api, &k.1, &resolved(&["note", "C1", "x"], None)).unwrap();
    assert_eq!(k.1.read().unwrap().claim_id.as_deref(), Some("c1"));
}

#[test]
fn a_given_write_id_answered_by_sign_in_is_kept_and_a_page_in_front_drops_a_first_send() {
    let k = kept(Some(5), None);
    let given = resolved(&["note", "C1", "x", "--write-id=w9"], None);
    send(&scripted(vec![refused(401, "token_invalid")]), &k.1, &given).unwrap_err();
    assert!(k.1.read().unwrap().pending.is_some());

    let k = kept(Some(5), None);
    let html = Answer::Definite {
        status: 403,
        body: b"<html>sign in</html>".to_vec(),
    };
    let out = send(
        &scripted(vec![html]),
        &k.1,
        &resolved(&["note", "C1", "x"], None),
    );
    assert!(matches!(out, Err(Failure::Local(_))), "{out:?}");
    assert_eq!(k.1.read().unwrap().pending, None);
}
