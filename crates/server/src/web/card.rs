//! The card page `/cards/{project}/{code}`: what the card says, where it stands in its
//! workflow and what its next move needs, the cards around it, its events and its opening
//! prompt.

use super::board::{kind, mark, standing, waited};
use super::overview::shown_time;
use crate::api::Store;
use crate::app::card::RECENT_EVENTS;
use crate::app::card::page::{CardPage, Near, card_page};
use crate::app::inbox;
use crate::app::token::Caller;
use crate::app::write::App;
use crate::store::{CardEvent, StoreError};
use askama::Template;
use cardplan_core::import::time::unix_seconds;
use cardplan_core::module::{Caller as By, LinkKind};
use cardplan_core::readiness::Readiness;
use cardplan_core::workflow::StateClass;
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Template)]
#[template(path = "card.html")]
pub struct CardView {
    project: String,
    plan: String,
    plan_title: String,
    inbox: usize,
    code: String,
    title: String,
    title_en: Option<String>,
    class: &'static str,
    type_name: String,
    lane: Option<String>,
    archived: bool,
    steps: Vec<Step>,
    next: String,
    /// The opening prompt; `None` for a card that is not started again.
    prompt: Option<String>,
    /// Why a new session cannot take the card now; `None` when it can.
    untaken: Option<&'static str>,
    kind: &'static str,
    condition: String,
    facts: Vec<Fact>,
    decision: Option<Decided>,
    summary: Option<String>,
    source: Option<String>,
    done_when: Option<String>,
    /// The lists the card holds, as `(box, heading, lines)`.
    lists: Vec<(&'static str, &'static str, Vec<Line>)>,
    other: Vec<(String, String)>,
    /// The cards around it, as `(box, heading, cards)`.
    around: Vec<(&'static str, String, Vec<Around>)>,
    events: Vec<EventLine>,
}

/// A state of the workflow; `stand` is `past`, `now`, `end` (the card is closed there) or
/// `ahead`.
struct Step {
    label: String,
    stand: &'static str,
}

/// A line of the box on where the card stands.
struct Fact {
    name: &'static str,
    value: String,
    href: Option<String>,
}

struct Decided {
    ord: i64,
    body: String,
    when: Option<String>,
    reopened: bool,
}

/// A line of text, a link when all of it is a web address.
struct Line {
    text: String,
    link: bool,
}

struct Around {
    code: String,
    title: String,
    class: &'static str,
    kind: &'static str,
    stand: String,
}

struct EventLine {
    id: i64,
    what: String,
    note: Option<String>,
    pr: Option<i64>,
    at: String,
    when: String,
    actor: String,
    via: String,
}

/// The card `code` of `project` as the owner sees it, from one read of the store; `None`
/// when there is no such card.
pub async fn card<S: Store>(
    app: &App<S>,
    project: &str,
    code: &str,
) -> Result<Option<CardView>, StoreError> {
    let read = app.store().read().await?;
    let owner = Caller::web_owner();
    let url = app.public_url();
    let Some(card) = card_page(&read, app.registry(), &owner, project, code, url).await? else {
        return Ok(None);
    };
    let inbox = inbox::list(&read, &owner).await?["items"]
        .as_array()
        .map_or(0, Vec::len);
    Ok(Some(view(project, card, inbox)))
}

fn view(project: &str, card: CardPage, inbox: usize) -> CardView {
    let role = |name: &str| texts(&card.prime["roles"][name]);
    let one = |name: &str| (!role(name).is_empty()).then(|| role(name).join("、"));
    let open = fixed(&card).is_none()
        && card.sound
        && card.this.class != Some(StateClass::Done)
        && !card.prompt.trim().is_empty();
    let list = |name: &'static str, heading| (name, heading, lines(role(name)));
    let field = |at: &str| card.head.fields.pointer(at).and_then(Value::as_str);
    let lane = field("/plan/lane").map(|key| {
        let lane = card.plan.lanes.iter().find(|l| l.key == key);
        lane.map_or(key, |l| &l.title).to_owned()
    });
    CardView {
        plan: card.plan.row.slug.clone(),
        plan_title: card.plan.row.title.clone(),
        inbox,
        code: card.head.code.clone(),
        title: card.head.title.clone(),
        title_en: one("title_en"),
        class: mark(card.this.class, card.this.merged),
        type_name: card.head.type_name.clone(),
        lane,
        archived: card.head.archived,
        steps: steps(&card),
        next: next(&card),
        prompt: open.then(|| card.prompt.clone()),
        untaken: untaken(&card),
        kind: match fixed(&card) {
            Some(_) => "closed",
            None => kind(startable(&card), card.this.decides),
        },
        condition: condition(&card),
        facts: facts(&card),
        decision: card.decision.as_ref().map(|d| Decided {
            ord: d.ord,
            body: d.body.clone(),
            when: d.decided_at.as_deref().map(shown_time),
            reopened: d.reopened,
        }),
        summary: one("summary"),
        source: one("source"),
        done_when: one("done_when"),
        lists: [
            list("asks", "開工前會先問你"),
            list("settled", "已定"),
            list("refs", "依據"),
        ]
        .into_iter()
        .filter(|(_, _, lines)| !lines.is_empty())
        .collect(),
        other: other(&card),
        around: around(&card),
        events: (card.events.iter().enumerate())
            .take(RECENT_EVENTS as usize)
            .map(|(i, e)| event(&card, e, &card.events[i + 1..]))
            .collect(),
        project: project.to_owned(),
    }
}

/// A stored value as lines of text: a list's items, or the value; none when it is empty.
fn texts(value: &Value) -> Vec<String> {
    match value {
        Value::Null => vec![],
        Value::Array(items) => items.iter().flat_map(texts).collect(),
        Value::String(s) if s.is_empty() => vec![],
        Value::String(s) => vec![s.clone()],
        Value::Bool(yes) => vec![if *yes { "是" } else { "否" }.to_owned()],
        other => vec![other.to_string()],
    }
}

fn lines(texts: Vec<String>) -> Vec<Line> {
    let address = |t: &str| {
        let web = t.starts_with("https://") || t.starts_with("http://");
        web && !t.contains(char::is_whitespace)
    };
    let texts = texts.into_iter();
    texts
        .map(|text| Line {
            link: address(&text),
            text,
        })
        .collect()
}

/// The states of the card's workflow in order. A parked state shows only while the card
/// is in it, first; so does a state the workflow lacks. Of the ways to be done, a done card
/// shows only its own.
fn steps(card: &CardPage) -> Vec<Step> {
    if card.this.merged {
        return vec![Step {
            label: merged_into(card),
            stand: "end",
        }];
    }
    let states = card.workflow.states().iter();
    let done = card.this.class == Some(StateClass::Done);
    let line: Vec<_> = states
        .filter(|s| s.class != StateClass::Parked)
        .filter(|s| !done || s.class != StateClass::Done || s.key == card.head.state)
        .collect();
    let here = line.iter().position(|s| s.key == card.head.state);
    let mut steps = Vec::new();
    if here.is_none() {
        steps.push(Step {
            label: card.this.state.clone(),
            stand: "now",
        });
    }
    steps.extend(line.iter().enumerate().map(|(i, state)| Step {
        label: state.label.clone(),
        stand: match here {
            Some(at) if i < at => "past",
            Some(at) if i == at && state.class == StateClass::Done => "end",
            Some(at) if i == at => "now",
            _ => "ahead",
        },
    }));
    steps
}

fn merged_into(card: &CardPage) -> String {
    let into = card.merged_into.as_deref().unwrap_or("別張卡");
    format!("已併入 {into}")
}

/// Why the card no longer changes; `None` when it can.
fn fixed(card: &CardPage) -> Option<String> {
    if card.this.merged {
        return Some(merged_into(card));
    }
    if card.head.archived {
        return Some("已封存".to_owned());
    }
    (card.plan.row.status == "archived").then(|| "計畫已封存".to_owned())
}

/// What the card's next move is, and what it still needs.
fn next(card: &CardPage) -> String {
    if let Some(why) = fixed(card) {
        return format!("{why}，不再更動。");
    }
    let (Some(ready), true) = (&card.this.ready, card.sound) else {
        return "無法判斷，因為這張卡、它連到的卡或計畫的設定有資料出錯。".to_owned();
    };
    // A state and what a move to it still needs filled in.
    let label = |key: &str| {
        let state = card.workflow.state(key);
        let label = format!("「{}」", state.map_or(key, |s| &s.label));
        let missing = card.missing.get(key).into_iter().flatten();
        let missing: Vec<String> = missing.map(|p| field_name(card, p)).collect();
        match missing.is_empty() {
            true => label,
            false => format!("{label}（要附{}）", spaced(&missing.join("、"))),
        }
    };
    let mut out = String::new();
    if *ready == Readiness::Closed {
        out += "已經完成。";
    }
    let moves = card.prime["allowed_next"].as_array().into_iter().flatten();
    let moves: Vec<String> = moves
        .map(|m| label(m["to"].as_str().unwrap_or_default()))
        .collect();
    if !moves.is_empty() {
        out += &format!("可以移到{}。", either(&moves));
    }
    if !card.session_next.is_empty() {
        let moves: Vec<String> = card.session_next.iter().map(|to| label(to)).collect();
        out += &format!("session 可以移到{}。", either(&moves));
    }
    // The moves the workflow has that other cards still hold back.
    let held = |class: StateClass| -> Vec<String> {
        let states = card.workflow.states().iter();
        states
            .filter(|s| s.class == class)
            .filter(|s| card.ahead.contains(&s.key))
            .map(|s| label(&s.key))
            .collect()
    };
    let starts = held(StateClass::Active);
    if let Readiness::Wait(codes) = ready
        && !starts.is_empty()
    {
        out += &format!("等 {} 完成，才能移到{}。", waited(codes), either(&starts));
    }
    let gates = card.finishes.iter().filter(|(_, met)| *met == Some(false));
    let gates: Vec<String> = gates
        .map(|(n, _)| match n.decides {
            true => format!("{} 的決定", n.code),
            false => format!("{} 完成", n.code),
        })
        .collect();
    let ends = held(StateClass::Done);
    if *ready != Readiness::Closed && !gates.is_empty() && !ends.is_empty() {
        out += &format!("移到{}還差 {}。", either(&ends), gates.join("、"));
    }
    match out.is_empty() {
        true => "目前沒有可以移到的狀態。".to_owned(),
        false => out,
    }
}

/// `items` with 「或」 before the last.
fn either(items: &[String]) -> String {
    match items.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{}或{last}", rest.join("、")),
        _ => items.concat(),
    }
}

/// `text` after a space when it starts with a Latin letter, as Chinese text sets it.
fn spaced(text: &str) -> String {
    let latin = text.starts_with(|c: char| c.is_ascii_alphanumeric());
    format!("{}{text}", if latin { " " } else { "" })
}

/// What people call the field at `path`.
fn field_name(card: &CardPage, path: &str) -> String {
    let (schema, field) = path.split_once('.').unwrap_or((path, ""));
    let schema = card.schemas.iter().find(|s| s.name == schema);
    let title = schema.and_then(|s| s.fields.get(field)?.title.clone());
    match path {
        "workflow.pr" => "PR 編號".to_owned(),
        "workflow.note" => "備註".to_owned(),
        _ => title.unwrap_or_else(|| path.to_owned()),
    }
}

/// Where the card stands; `None` too when bad stored data keeps a ready card from starting.
fn startable(card: &CardPage) -> Option<&Readiness> {
    let ready = card.this.ready.as_ref();
    ready.filter(|r| card.sound || **r != Readiness::Ready)
}

/// Why a new session cannot take the card now, as the write path would answer it.
fn untaken(card: &CardPage) -> Option<&'static str> {
    match &card.this.ready {
        Some(Readiness::Ready) => {}
        Some(Readiness::Doing) if card.claimed => {
            return Some("已有 session 認領，新的 session 不能接手。");
        }
        Some(Readiness::Doing) => return Some("已經開始但沒有人認領，session 不能接手。"),
        _ => return Some("現在還不能開工。"),
    }
    let states = card.workflow.states().iter();
    let mut starts = states
        .filter(|s| s.class == StateClass::Active)
        .filter(|s| (card.workflow).allows(&card.head.state, &s.key, By::Session))
        .peekable();
    if starts.peek().is_none() {
        return Some("照流程，session 不能開始這張卡。");
    }
    // Of the fields a move needs, a status write sends only these itself.
    let sent = |field: &String| field == "workflow.pr" || field == "workflow.note";
    let mut ready = starts.map(|s| card.missing.get(&s.key).into_iter().flatten().all(sent));
    (!ready.any(|ready| ready)).then_some("要先補上「下一步」列出的欄位，session 才能開始。")
}

/// Whether the card can start, in words.
fn condition(card: &CardPage) -> String {
    if let Some(why) = fixed(card) {
        return why;
    }
    match startable(card) {
        Some(Readiness::Closed) => "已關".to_owned(),
        Some(Readiness::Doing) => "已經開始".to_owned(),
        Some(Readiness::Later) => "延後中".to_owned(),
        Some(Readiness::Ready) if card.this.decides => "可以開，等你決定".to_owned(),
        ready => standing(ready, false, &card.this.state),
    }
}

/// Who does the card, its claim, PR, note, model, effort, phase, cycle and numbers.
fn facts(card: &CardPage) -> Vec<Fact> {
    let mut out = Vec::new();
    let mut add = |name, value: Option<String>, href| {
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            out.push(Fact { name, value, href });
        }
    };
    let work = &card.head.fields["workflow"];
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let role = |name: &str| text(&card.prime["roles"][name]);
    let who = match card.prime["handled_by"].as_str() {
        Some("owner") => "你",
        Some(who) => who,
        None if !card.sound => "無法判斷，資料出錯",
        None => "這種卡沒有設定，算你的",
    };
    add("誰做", Some(who.to_owned()), None);
    if !work["claim_hash"].is_null() {
        add(
            "認領",
            work["claimed_at"].as_str().map(|at| claim(card, at)),
            None,
        );
    }
    if let Some(pr) = work["pr"].as_i64() {
        let repo = card.repo.as_ref();
        let href = repo.map(|r| format!("https://github.com/{r}/pull/{pr}"));
        add("PR", Some(format!("#{pr}")), href);
    }
    add("備註", text(&work["note"]), None);
    add("模型", role("model"), None);
    add("工時", role("effort"), None);
    let phase = card
        .head
        .fields
        .pointer("/plan/phase")
        .and_then(Value::as_str);
    let phase = phase.map(|key| {
        let phase = card.plan.phases.iter().find(|p| p.key == key);
        phase.map_or(key, |p| &p.title).to_owned()
    });
    add("階段", phase, None);
    let cycle = card.cycle.as_ref();
    let cycle = cycle.map(|(key, group)| group.as_ref().map_or(key, |g| &g.title).clone());
    add("衝刺", cycle, None);
    let numbers = card.prime["reserved"].as_object().into_iter().flatten();
    let numbers: Vec<String> = numbers
        .flat_map(|(space, values)| {
            let values = texts(values).into_iter();
            values.map(move |v| format!("{space} {v}"))
        })
        .collect();
    add("預留編號", Some(numbers.join("、")), None);
    out
}

/// Who claimed the card at `at` and how long ago.
fn claim(card: &CardPage, at: &str) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.ok().and_then(|d| i64::try_from(d.as_secs()).ok());
    let ago = now
        .zip(unix_seconds(at))
        .map(|(now, at)| ago(now.saturating_sub(at)));
    let by = card.claimed_by.as_deref().unwrap_or("找不到是誰認領");
    let parts = [Some(by.to_owned()), ago, Some(shown_time(at))];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

/// How long `seconds` are, by its largest unit.
fn ago(seconds: i64) -> String {
    match seconds / 60 {
        ..=0 => "剛剛".to_owned(),
        m @ 1..=59 => format!("{m} 分鐘前"),
        m @ 60..=1439 => format!("{} 小時前", m / 60),
        m => format!("{} 天前", m / 1440),
    }
}

/// The values of the card's data fields that have no role, by title or name.
fn other(card: &CardPage) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for schema in &card.schemas {
        for (name, field) in schema.fields.iter().filter(|(_, f)| f.role.is_none()) {
            let value = texts(&card.head.fields[&schema.name][name]);
            if !value.is_empty() {
                let title = field.title.clone().unwrap_or_else(|| name.clone());
                out.push((title, value.join("、")));
            }
        }
    }
    out
}

/// The boxes of the cards around it that have any.
fn around(card: &CardPage) -> Vec<(&'static str, String, Vec<Around>)> {
    let stands = |n: &Near| {
        let mut words = match n.merged {
            true => "已併入別張卡".to_owned(),
            false => standing(n.ready.as_ref(), n.decides, &n.state),
        };
        if n.archived {
            words += "（已封存）";
        }
        (kind(n.ready.as_ref(), n.decides), words)
    };
    let line = |n: &Near, (kind, stand): (&'static str, String)| Around {
        code: n.code.clone(),
        title: n.title.clone(),
        class: mark(n.class, n.merged),
        kind,
        stand,
    };
    let plain = |near: &[Near]| near.iter().map(|n| line(n, stands(n))).collect::<Vec<_>>();
    let done = |n: &&Near| n.merged || n.class == Some(StateClass::Done);
    let children = &card.children;
    let finishes = card.finishes.iter().map(|(n, met)| {
        let words = match (n.decides, met) {
            (_, None) => ("unknown", "無法判斷，資料出錯".to_owned()),
            (true, Some(true)) => ("closed", "已有決定".to_owned()),
            (true, Some(false)) => ("wait", "還沒決定".to_owned()),
            (false, Some(true)) => stands(n),
            (false, Some(false)) => ("wait", stands(n).1),
        };
        line(n, words)
    });
    let blocks = card.blocks.iter().map(|(n, by)| {
        let words = match by {
            // It started all the same.
            LinkKind::Start if n.class == Some(StateClass::Active) => return line(n, stands(n)),
            LinkKind::Start => "等這張完成才能開",
            LinkKind::Finish if card.this.decides => "等這張決定才能完成",
            LinkKind::Finish => "等這張完成才能完成",
        };
        line(n, ("closed", words.to_owned()))
    });
    let title = format!(
        "子卡（{}/{} 完成）",
        children.iter().filter(done).count(),
        children.len()
    );
    [
        ("parent", "父卡".to_owned(), plain(card.parent.as_slice())),
        ("children", title, plain(children)),
        ("starts", "開工前要先完成".to_owned(), plain(&card.starts)),
        ("finishes", "完成前要先有".to_owned(), finishes.collect()),
        ("blocks", "擋住哪些卡".to_owned(), blocks.collect()),
    ]
    .into_iter()
    .filter(|(_, _, cards)| !cards.is_empty())
    .collect()
}

/// `older` are the events before it, newest first. A status write records the note and PR
/// the card has after it, so only what differs from the write before is told.
fn event(card: &CardPage, e: &CardEvent, older: &[CardEvent]) -> EventLine {
    // A workflow edit that moves cards records neither.
    let records = |e: &&CardEvent| e.kind == "status" && e.op.as_deref() != Some("state_map");
    let had = older.iter().find(records).filter(|_| records(&e));
    let noted = |e: &CardEvent| e.note.clone().filter(|n| !n.is_empty());
    let had_note = had.and_then(noted);
    let note = noted(e).filter(|n| Some(n) != had_note.as_ref());
    let had_pr = had.and_then(|o| o.pr);
    let pr = e.pr.filter(|pr| Some(*pr) != had_pr);
    let label = |key: &String| {
        let state = card.workflow.state(key);
        state.map_or(key, |s| &s.label).clone()
    };
    let mut what = match (&e.from_state, &e.to_state, e.kind.as_str()) {
        _ if e.op.as_deref() == Some("archive") => "封存".to_owned(),
        (Some(from), Some(to), _) if e.op.as_deref() == Some("unarchive") && from != to => {
            format!("取消封存，{} → {}", label(from), label(to))
        }
        _ if e.op.as_deref() == Some("unarchive") => "取消封存".to_owned(),
        // A write that stays in the state.
        (Some(from), Some(to), _) if from == to => match note {
            Some(_) => "加上備註".to_owned(),
            None if had_note.is_some() && noted(e).is_none() => "清掉備註".to_owned(),
            None => "更新狀態資料".to_owned(),
        },
        (Some(from), Some(to), _) => format!("{} → {}", label(from), label(to)),
        (None, Some(_), _) => "建立卡片".to_owned(),
        (_, _, "content") => "更新內容".to_owned(),
        (_, _, "reservation") => "更動預留編號".to_owned(),
        (_, _, "inbox") => "處理收件匣的一項".to_owned(),
        (_, _, "link") => "更動連結".to_owned(),
        _ => "其他更動".to_owned(),
    };
    if had_pr.is_some() && e.pr.is_none() {
        what += "，拿掉 PR";
    }
    EventLine {
        id: e.id,
        what,
        note,
        pr,
        at: e.created_at.clone(),
        when: shown_time(&e.created_at),
        actor: e.actor.clone(),
        via: e.via.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::ago;

    #[test]
    fn a_time_ago_shows_its_largest_unit() {
        for (seconds, words) in [
            (-5, "剛剛"),
            (59, "剛剛"),
            (60, "1 分鐘前"),
            (3_599, "59 分鐘前"),
            (3_600, "1 小時前"),
            (86_399, "23 小時前"),
            (86_400, "1 天前"),
        ] {
            assert_eq!(ago(seconds), words, "{seconds}");
        }
    }
}
