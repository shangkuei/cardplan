//! The plan board `/plans/{project}/{plan}`: the plan's head, the cards that can start,
//! and its cards in lanes or by state class, with the filters each browser keeps.

mod filters;

pub use filters::Filters;

use super::overview::{Counts, NextCard, shown_time};
use crate::api::Store;
use crate::app::board::{self, Awaited, BoardCard, PlanBoard, Who};
use crate::app::inbox;
use crate::app::token::Caller;
use crate::app::write::App;
use crate::store::{CardGroup, MilestoneRow, PlanDetail, PlanFinding, Section, StoreError};
use askama::Template;
use cardplan_core::readiness::Readiness;
use cardplan_core::workflow::StateClass;
use std::collections::{BTreeSet, HashMap};

#[derive(Template)]
#[template(path = "board.html")]
pub struct Board {
    project: String,
    detail: PlanDetail,
    archived: bool,
    stats: Counts,
    inbox: usize,
    you: Vec<NextCard>,
    agent: Vec<NextCard>,
    by_state: bool,
    hide: bool,
    /// This page by lanes and by state, with the other filters as they are.
    lanes_href: String,
    states_href: String,
    selects: Vec<Select>,
    columns: Vec<Column>,
    decisions: Vec<DecisionLine>,
    findings: Vec<FindingLine>,
    closed: Vec<ClosedCard>,
}

/// A filter with its choices.
struct Select {
    name: &'static str,
    label: &'static str,
    choices: Vec<Choice>,
}

struct Choice {
    value: String,
    label: String,
    selected: bool,
}

/// A lane, or the cards of one state class.
struct Column {
    /// The lane's key (empty for the cards in no lane), or the class.
    key: String,
    title: String,
    note: Option<String>,
    /// How far a lane is; a lane without cards and a state class have none.
    progress: Option<Progress>,
    chips: Vec<Chip>,
    /// The lane's cards shown under a parent in another lane.
    away: Vec<String>,
    milestones: Vec<Milestone>,
}

struct Progress {
    closed: usize,
    doing: usize,
    total: usize,
    closed_pct: usize,
    doing_pct: usize,
}

/// A small card.
struct Chip {
    code: String,
    title: String,
    /// `open`, `active`, `parked` or `done`, or `unknown`.
    class: &'static str,
    /// The kind of `why`: `closed`, `doing`, `later`, `wait`, `ready`, `decide` or
    /// `unknown`.
    kind: &'static str,
    why: String,
    /// The codes of the cards that only wait on it, joined.
    unlocks: Option<String>,
    children: Option<(usize, usize)>,
    /// The card it belongs under, when it does not show right under that one.
    parent: Option<String>,
    meta: String,
    /// The card at the top of its group, when it shows under one.
    under: Option<String>,
    /// Every card below it, each followed by its own.
    below: Vec<Chip>,
}

struct Milestone {
    title: String,
    /// What it still waits on, or that it is reached.
    stand: String,
}

struct DecisionLine {
    ord: i64,
    title: String,
    body: String,
    /// When it was decided, as the overview writes times.
    when: Option<String>,
    reference: Option<String>,
    card: Option<String>,
    reopened: bool,
}

struct FindingLine {
    finding: PlanFinding,
    result: &'static str,
    card: Option<String>,
}

struct ClosedCard {
    code: String,
    title: String,
    about: String,
}

/// The board of `plan` in `project` as the owner sees it with `filters`, from one read of
/// the store; `None` when there is no such plan.
pub async fn board<S: Store>(
    app: &App<S>,
    project: &str,
    plan: &str,
    filters: &Filters,
) -> Result<Option<Board>, StoreError> {
    let read = app.store().read().await?;
    let owner = Caller::web_owner();
    let Some(board) = board::plan_board(&read, app.registry(), &owner, project, plan).await? else {
        return Ok(None);
    };
    let inbox = inbox::list(&read, &owner).await?["items"]
        .as_array()
        .map_or(0, Vec::len);
    Ok(Some(view(project, board, filters, inbox)))
}

fn view(project: &str, board: PlanBoard, asked: &Filters, inbox: usize) -> Board {
    let filters = asked.of_plan(&board);
    let (mut you, mut agent) = (Vec::new(), Vec::new());
    for card in board.next.iter().filter_map(|i| board.cards.get(*i)) {
        let list = match card.who {
            Some(Who::Agent) => &mut agent,
            _ => &mut you,
        };
        let about = [Some(card.type_name.clone()), card.effort.clone()];
        list.push(NextCard {
            project: project.to_owned(),
            code: card.code.clone(),
            title: card.title.clone(),
            about: about.into_iter().flatten().collect::<Vec<_>>().join(" · "),
            decide: card.decides,
        });
    }
    let columns = match filters.by_state {
        true => states(&board, &filters),
        false => lanes(&board, &filters),
    };
    let closed = board.cards.iter().filter(|c| closed(c));
    let here = |by_state| {
        let filters = Filters {
            by_state,
            ..filters.clone()
        };
        format!("?{}#board", filters.query())
    };
    Board {
        project: project.to_owned(),
        archived: board.detail.row.status != "active",
        inbox,
        you,
        agent,
        by_state: filters.by_state,
        hide: filters.hide,
        lanes_href: here(false),
        states_href: here(true),
        selects: selects(&board, &filters),
        columns,
        closed: closed
            .map(|c| ClosedCard {
                code: c.code.clone(),
                title: c.title.clone(),
                about: match (&c.note, c.decides) {
                    _ if c.merged => why(c),
                    (Some(note), false) => note.clone(),
                    _ => c.state.clone(),
                },
            })
            .collect(),
        decisions: board
            .decisions
            .into_iter()
            .map(|d| DecisionLine {
                ord: d.ord,
                title: d.title,
                body: d.body,
                when: d.decided_at.as_deref().map(shown_time),
                reference: d.reference,
                card: d.card_head.map(|(code, _)| code),
                reopened: d.reopened,
            })
            .collect(),
        findings: board
            .findings
            .into_iter()
            .map(|finding| FindingLine {
                result: match finding.result.as_str() {
                    "pass" => "通過",
                    "fail" => "沒過",
                    _ => "新想法",
                },
                card: finding
                    .card
                    .as_ref()
                    .and_then(|(_, head)| Some(head.as_ref()?.0.clone())),
                finding,
            })
            .collect(),
        stats: Counts::from(board.stats),
        detail: board.detail,
    }
}

/// The filters above the board: phases only when the plan has any, cycles only when some
/// card is in one.
fn selects(board: &PlanBoard, filters: &Filters) -> Vec<Select> {
    let select = |name, label, all: &str, chosen: Option<&str>, choices: Vec<(&str, String)>| {
        let every = Choice {
            value: String::new(),
            label: all.to_owned(),
            selected: chosen.is_none(),
        };
        let choices = choices.into_iter().map(|(value, label)| Choice {
            value: value.to_owned(),
            label,
            selected: chosen == Some(value),
        });
        Select {
            name,
            label,
            choices: std::iter::once(every).chain(choices).collect(),
        }
    };
    let fixed = |choices: &[(&'static str, &str)]| {
        let choices = choices.iter();
        choices.map(|(v, l)| (*v, (*l).to_owned())).collect()
    };
    let mut out = vec![
        select(
            "show",
            "顯示",
            "全部",
            filters.show.as_deref(),
            fixed(&[
                ("ready", "只看可以開"),
                ("doing", "只看進行中"),
                ("decide", "只看待決定"),
            ]),
        ),
        select(
            "who",
            "誰做",
            "不限",
            filters.who.as_deref(),
            fixed(&[("you", "你動手或決定"), ("agent", "交給 session")]),
        ),
    ];
    if !board.detail.phases.is_empty() {
        let phases = board.detail.phases.iter();
        out.push(select(
            "phase",
            "階段",
            "不限",
            filters.phase.as_deref(),
            phases.map(|p| (p.key.as_str(), p.title.clone())).collect(),
        ));
    }
    if !board.cycles.is_empty() {
        let cycles = board.cycles.iter();
        out.push(select(
            "cycle",
            "衝刺",
            "不限",
            filters.cycle.as_deref(),
            cycles.map(|c| (c.key.as_str(), dated(c))).collect(),
        ));
    }
    out
}

/// A cycle's title with its days, such as `Week 52（12/21–12/27）`.
fn dated(cycle: &CardGroup) -> String {
    let day = |at: &Option<String>| {
        let mut parts = at.as_deref()?.split('-').skip(1);
        let mut number = || parts.next()?.parse::<u8>().ok();
        Some(format!("{}/{}", number()?, number()?))
    };
    match (day(&cycle.starts_on), day(&cycle.ends_on)) {
        (Some(from), Some(to)) => format!("{}（{from}–{to}）", cycle.title),
        _ => cycle.title.clone(),
    }
}

/// In the done class, or merged.
fn closed(card: &BoardCard) -> bool {
    card.merged || card.class == Some(StateClass::Done)
}

/// Where a card stands among the others: in progress, can start, waits, deferred, unknown,
/// closed.
fn rank(card: &BoardCard) -> u8 {
    match card.ready {
        Some(Readiness::Doing) => 0,
        Some(Readiness::Ready) => 1,
        Some(Readiness::Wait(_)) => 2,
        Some(Readiness::Later) => 3,
        None => 4,
        Some(Readiness::Closed) => 5,
    }
}

/// The positions of the cards `filters` keep, by [`rank`] and id.
fn kept(board: &PlanBoard, filters: &Filters) -> Vec<usize> {
    let cards = board.cards.iter().enumerate();
    let mut kept: Vec<usize> = cards
        .filter(|(_, c)| filters.keep(c))
        .map(|(i, _)| i)
        .collect();
    kept.sort_by_key(|i| (rank(&board.cards[*i]), board.cards[*i].id));
    kept
}

/// A column for each state class, each card on its own.
fn states(board: &PlanBoard, filters: &Filters) -> Vec<Column> {
    let kept = kept(board, filters);
    let columns = [
        (Some(StateClass::Open), "還沒開", "可以開、待決定與等待中"),
        (
            Some(StateClass::Active),
            "進行中",
            "每張寫出自己流程的狀態名",
        ),
        (Some(StateClass::Parked), "延後", "先擱著，不算在待辦裡"),
        (Some(StateClass::Done), "已關", "完成或已併入"),
        (None, "無法判斷", "狀態不在這種卡的流程裡"),
    ];
    let of = |class: Option<StateClass>| {
        let cards = kept.iter().map(|i| &board.cards[*i]);
        cards
            .filter(move |c| match closed(c) {
                true => class == Some(StateClass::Done),
                false => c.class == class,
            })
            .map(|c| chip(board, c, None))
            .collect::<Vec<Chip>>()
    };
    columns
        .into_iter()
        .filter(|(class, ..)| !(filters.hide && *class == Some(StateClass::Parked)))
        .map(|(class, title, note)| (class, title, note, of(class)))
        .filter(|(class, _, _, chips)| class.is_some() || !chips.is_empty())
        .map(|(class, title, note, chips)| Column {
            key: class.map_or("unknown", StateClass::as_str).to_owned(),
            title: format!("{title}（{}）", chips.len()),
            note: Some(note.to_owned()),
            progress: None,
            chips,
            away: vec![],
            milestones: vec![],
        })
        .collect()
}

/// A column for each lane, then one for what is in no lane. A card shows under its parent
/// while the parent shows on the board, else in its own lane; closed cards show only
/// under their parent.
fn lanes(board: &PlanBoard, filters: &Filters) -> Vec<Column> {
    let kept = kept(board, filters);
    let holders = holders(board, &kept);
    let mut lanes = board.detail.lanes.clone();
    let known: BTreeSet<String> = lanes.iter().map(|l| l.key.clone()).collect();
    let lane_of = |lane: &Option<String>| {
        let lane = lane.as_deref().filter(|l| known.contains(*l));
        lane.unwrap_or_default().to_owned()
    };
    let milestones = &board.detail.milestones;
    if board.cards.iter().any(|c| lane_of(&c.lane).is_empty())
        || milestones.iter().any(|m| lane_of(&m.lane).is_empty())
    {
        lanes.push(Section {
            key: String::new(),
            title: "未分欄".to_owned(),
            note: None,
        });
    }
    lanes
        .into_iter()
        .map(|lane| {
            let here = |c: &BoardCard| lane_of(&c.lane) == lane.key;
            let mine = kept.iter().filter(|i| here(&board.cards[**i]));
            let (mut chips, mut away) = (Vec::new(), Vec::new());
            for &i in mine {
                let card = &board.cards[i];
                if holders[i].is_some() {
                    let top = &board.cards[top(&holders, i)];
                    if !here(top) {
                        away.push(format!(
                            "{} {}，收在 {} 下面",
                            card.code, card.title, top.code
                        ));
                    }
                } else if !closed(card) {
                    let mut group = chip(board, card, None);
                    below(board, &kept, &holders, i, i, &mut group.below);
                    chips.push(group);
                }
            }
            let stones = board.milestones.iter();
            Column {
                progress: progress(board.cards.iter().filter(|c| here(c))),
                chips,
                away,
                milestones: stones
                    .filter(|(m, _)| lane_of(&m.lane) == lane.key)
                    .map(milestone)
                    .collect(),
                key: lane.key,
                title: lane.title,
                note: lane.note,
            }
        })
        .collect()
}

fn milestone((row, waits): &(MilestoneRow, Vec<Awaited>)) -> Milestone {
    let waits = waits.iter().map(|card| match card.archived {
        true => format!("{}（已封存）", card.code),
        false => card.code.clone(),
    });
    let waits: Vec<String> = waits.collect();
    Milestone {
        title: row.title.clone(),
        stand: if row.deps.is_empty() {
            "還沒列出要等的卡片".to_owned()
        } else if waits.is_empty() {
            "已達成".to_owned()
        } else {
            format!("等 {} 完成", waits.join("、"))
        },
    }
}

/// For each card, the position of the parent it shows under: one of `kept` that is not
/// closed, or that shows under such a card itself. Cards whose parents make a loop, which
/// no write allows, show under none.
fn holders(board: &PlanBoard, kept: &[usize]) -> Vec<Option<usize>> {
    let at: HashMap<i64, usize> = kept.iter().map(|i| (board.cards[*i].id, *i)).collect();
    let mut holders: Vec<Option<usize>> = board
        .cards
        .iter()
        .map(|c| at.get(&c.parent.as_ref()?.id).copied())
        .collect();
    for start in 0..holders.len() {
        let mut above = holders[start];
        let mut passed = BTreeSet::new();
        while let Some(i) = above {
            if i == start {
                holders[start] = None;
                break;
            }
            // A loop further up is cut when its own cards are looked at.
            if !passed.insert(i) {
                break;
            }
            above = holders[i];
        }
    }
    // A closed card shows only under an open one, so it holds none without one above.
    let shows = |mut i: usize| loop {
        match holders[i] {
            _ if !closed(&board.cards[i]) => return true,
            Some(up) => i = up,
            None => return false,
        }
    };
    let held = holders.iter().map(|up| up.filter(|i| shows(*i)));
    held.collect()
}

/// The card at the top of the group that the card `i` shows in.
fn top(holders: &[Option<usize>], mut i: usize) -> usize {
    while let Some(up) = holders[i] {
        i = up;
    }
    i
}

/// Adds the cards under `parent` to `out`, each followed by its own; `root` is the card at
/// the top of the group.
fn below(
    board: &PlanBoard,
    kept: &[usize],
    holders: &[Option<usize>],
    root: usize,
    parent: usize,
    out: &mut Vec<Chip>,
) {
    for &i in kept.iter().filter(|i| holders[**i] == Some(parent)) {
        let mut child = chip(board, &board.cards[i], Some(&board.cards[root]));
        if parent == root {
            child.parent = None;
        }
        out.push(child);
        below(board, kept, holders, root, i, out);
    }
}

/// How far `cards` are; `None` without cards.
fn progress<'a>(cards: impl Iterator<Item = &'a BoardCard>) -> Option<Progress> {
    let (mut done, mut doing, mut total) = (0, 0, 0);
    for card in cards {
        total += 1;
        if closed(card) {
            done += 1;
        } else if card.class == Some(StateClass::Active) {
            doing += 1;
        }
    }
    let pct = |n: usize| (n * 100).checked_div(total);
    Some(Progress {
        closed: done,
        doing,
        total,
        closed_pct: pct(done)?,
        doing_pct: pct(doing)?,
    })
}

/// `card` as a small card, in the group of the card `under` when it shows in one.
fn chip(board: &PlanBoard, card: &BoardCard, under: Option<&BoardCard>) -> Chip {
    let phases = &board.detail.phases;
    let phase = card.phase.as_ref().map(|key| {
        let phase = phases.iter().find(|p| p.key == *key);
        phase.map_or(key, |p| &p.title).clone()
    });
    let cycle = card.cycle.as_ref().map(|key| {
        let cycle = board.cycles.iter().find(|c| c.key == *key);
        cycle.map_or(key, |c| &c.title).clone()
    });
    let meta = [
        phase,
        Some(card.type_name.clone()),
        card.model.clone(),
        card.effort.clone(),
        cycle,
    ];
    Chip {
        code: card.code.clone(),
        title: card.title.clone(),
        class: mark(card.class, card.merged),
        kind: kind(card.ready.as_ref(), card.decides),
        why: why(card),
        unlocks: (!card.unlocks.is_empty()).then(|| card.unlocks.join("、")),
        children: (card.children.1 > 0).then_some(card.children),
        parent: card
            .parent
            .as_ref()
            .map(|p| format!("{} {}", p.code, p.title)),
        meta: meta.into_iter().flatten().collect::<Vec<_>>().join(" · "),
        under: under.map(|c| c.code.clone()),
        below: vec![],
    }
}

/// The class a card's round mark is styled by.
pub(super) fn mark(class: Option<StateClass>, merged: bool) -> &'static str {
    match class {
        _ if merged => StateClass::Done.as_str(),
        Some(class) => class.as_str(),
        None => "unknown",
    }
}

/// What the words on where a card stands are styled by.
pub(super) fn kind(ready: Option<&Readiness>, decides: bool) -> &'static str {
    match ready {
        Some(Readiness::Ready) if decides => "decide",
        Some(ready) => ready.as_str(),
        None => "unknown",
    }
}

/// Where a card stands, in words.
fn why(card: &BoardCard) -> String {
    let noted = || match &card.note {
        Some(note) => format!("{}：{note}", card.state),
        None => card.state.clone(),
    };
    match &card.ready {
        _ if card.merged => match &card.merged_into {
            Some(code) => format!("已併入 {code}"),
            None => "已併入別張卡".to_owned(),
        },
        Some(Readiness::Doing | Readiness::Later) => noted(),
        ready => standing(ready.as_ref(), card.decides, &card.state),
    }
}

/// Where a card that is not merged stands, in words; `state` is the label of its state.
pub(super) fn standing(ready: Option<&Readiness>, decides: bool, state: &str) -> String {
    match ready {
        Some(Readiness::Closed | Readiness::Doing | Readiness::Later) => state.to_owned(),
        Some(Readiness::Wait(codes)) => format!("等 {} 完成", waited(codes)),
        Some(Readiness::Ready) if decides => "待決定".to_owned(),
        Some(Readiness::Ready) => "可以開".to_owned(),
        None => format!("無法判斷：{state}"),
    }
}

/// The codes a card waits on, each once.
pub(super) fn waited(codes: &[String]) -> String {
    let mut once = BTreeSet::new();
    let codes = codes.iter().filter(|c| once.insert(c.as_str()));
    codes.map(String::as_str).collect::<Vec<_>>().join("、")
}
