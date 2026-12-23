//! The benchmark data set: a pure, seeded description of projects, plans and cards, and
//! loading it into a fresh store through the REST API.

use crate::client::Client;
use serde_json::{Value, json};
use sqlx::SqlitePool;

/// Projects in the data set.
pub const PROJECTS: [&str; 3] = ["bench-a", "bench-b", "bench-c"];
/// Plans in the data set, across all projects.
pub const PLANS: usize = 60;
/// Plans that are active; the rest are archived.
pub const ACTIVE_PLANS: usize = 10;
/// Lanes and phases of every plan.
const LANES: usize = 4;
const PHASES: usize = 3;
/// Distinct values of the x-indexed `spec.area`, so one value matches about 1% of cards.
pub const AREAS: usize = 100;
const OWNERS: usize = 20;
const COMPONENTS: usize = 10;
/// Target length of a card's `spec.body`, which makes its fields about 4 KB.
const BODY_CHARS: usize = 3_600;
/// The data schema every card type applies.
pub const SCHEMA: &str = "spec";
/// The field the backfill measurement marks and unmarks x-indexed.
pub const BACKFILL_FIELD: &str = "component";

/// SplitMix64: small, fast and the same on every platform, so a seed always gives the
/// same data set.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..n`; `n` must not be 0.
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    /// True with probability `percent` / 100.
    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

/// Where a card stands once loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Todo,
    Doing,
    Review,
    Done,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlanSpec {
    /// Index into [`PROJECTS`].
    pub project: usize,
    pub slug: String,
    pub workflow: &'static str,
    pub active: bool,
    pub cards: Vec<CardSpec>,
}

impl PlanSpec {
    /// The state key of `progress` in this plan's workflow.
    pub fn state(&self, progress: Progress) -> &'static str {
        match progress {
            Progress::Todo => "todo",
            Progress::Doing => "doing",
            Progress::Review => "review",
            Progress::Done if self.workflow == "merge" => "merged",
            Progress::Done => "done",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CardSpec {
    pub code: String,
    pub title: String,
    pub type_name: &'static str,
    pub lane: String,
    pub phase: String,
    /// The `spec` data.
    pub data: Value,
    /// Start and finish link targets, as indexes of earlier cards in the same plan.
    pub start: Vec<usize>,
    pub finish: Vec<usize>,
    pub progress: Progress,
    pub archived: bool,
}

/// The whole data set.
#[derive(Clone, Debug, PartialEq)]
pub struct Dataset {
    pub plans: Vec<PlanSpec>,
}

impl Dataset {
    pub fn cards(&self) -> usize {
        self.plans.iter().map(|p| p.cards.len()).sum()
    }

    /// The largest plan, the one the board, filter, prime and status measurements use.
    pub fn big(&self) -> &PlanSpec {
        &self.plans[0]
    }

    /// The plan of about 100 cards (1% of the cards).
    pub fn small(&self) -> &PlanSpec {
        &self.plans[1]
    }
}

/// How many cards each plan holds: the first a tenth of all cards, the second a
/// hundredth, the rest share what is left with sizes between half and one and a half
/// times their mean. The sizes add up to `cards`.
pub fn plan_sizes(rng: &mut Rng, cards: usize) -> Vec<usize> {
    let big = cards / 10;
    let small = cards / 100;
    let rest = cards - big - small;
    let weights: Vec<usize> = (2..PLANS).map(|_| 50 + rng.below(101)).collect();
    let total: usize = weights.iter().sum();
    let mut sizes = vec![big, small];
    sizes.extend(weights.iter().map(|w| rest * w / total));
    let short = cards - sizes.iter().sum::<usize>();
    // Rounding leaves fewer than one card per plan; spread it from the third plan on.
    for i in 0..short {
        sizes[2 + i % (PLANS - 2)] += 1;
    }
    sizes
}

/// The seeded data set of `cards` cards. The same seed and size always give the same
/// data set.
pub fn dataset(seed: u64, cards: usize) -> Dataset {
    let mut rng = Rng::new(seed);
    let sizes = plan_sizes(&mut rng, cards);
    // The two measured plans are active, and every seventh plan after them up to the
    // active count.
    let active: Vec<bool> = (0..PLANS)
        .map(|i| i < 2 || (i.is_multiple_of(7) && i / 7 < ACTIVE_PLANS - 1))
        .collect();
    let mut next_code = [1usize; PROJECTS.len()];
    let mut per_project = [0usize; PROJECTS.len()];
    let plans = sizes
        .iter()
        .enumerate()
        .map(|(i, &size)| {
            // The two measured plans are in the first project; the rest go round.
            let project = if i < 2 { 0 } else { i % PROJECTS.len() };
            per_project[project] += 1;
            let slug = format!("p{:02}", per_project[project]);
            let workflow = if i.is_multiple_of(2) {
                "deferrable"
            } else {
                "merge"
            };
            let mut plan = PlanSpec {
                project,
                slug,
                workflow,
                active: active[i],
                cards: Vec::with_capacity(size),
            };
            for k in 0..size {
                let code = format!("C{}", next_code[project]);
                next_code[project] += 1;
                plan.cards.push(card(&mut rng, code, k, size, plan.active));
            }
            plan
        })
        .collect();
    Dataset { plans }
}

fn card(rng: &mut Rng, code: String, k: usize, size: usize, active: bool) -> CardSpec {
    // Links point at earlier cards of the plan only, so they never form a loop. Start
    // links average 2 per card, finish links 0.3.
    let pick = |rng: &mut Rng, taken: &[usize]| {
        (k > taken.len())
            .then(|| {
                let mut t = rng.below(k);
                while taken.contains(&t) {
                    t = (t + 1) % k;
                }
                t
            })
            .into_iter()
            .collect::<Vec<_>>()
    };
    let mut start = Vec::new();
    for _ in 0..rng.below(5) {
        let more = pick(rng, &start);
        start.extend(more);
    }
    let mut finish = Vec::new();
    if rng.chance(30) {
        let mut taken = start.clone();
        let more = pick(rng, &taken);
        taken.extend(&more);
        finish.extend(more);
    }
    // In an active plan the first half is done, the next tenth in progress and the rest
    // still to do; an archived plan is all done.
    let progress = match (active, k * 10 / size.max(1)) {
        (false, _) | (true, 0..=4) => Progress::Done,
        (true, 5) if k.is_multiple_of(2) => Progress::Doing,
        (true, 5) => Progress::Review,
        _ => Progress::Todo,
    };
    let archived = progress == Progress::Done && rng.chance(2);
    let data = json!({
        "summary": sentence(rng, 100),
        "body": sentence(rng, BODY_CHARS),
        "area": format!("a{:02}", rng.below(AREAS)),
        "owner": format!("o{:02}", rng.below(OWNERS)),
        "priority": 1 + rng.below(5),
        BACKFILL_FIELD: format!("c{}", rng.below(COMPONENTS)),
    });
    CardSpec {
        title: format!("Bench card {code}"),
        code,
        type_name: if rng.chance(10) { "op" } else { "code" },
        lane: format!("l{}", 1 + rng.below(LANES)),
        phase: format!("f{}", 1 + rng.below(PHASES)),
        data,
        start,
        finish,
        progress,
        archived,
    }
}

/// Words up to about `chars` characters.
fn sentence(rng: &mut Rng, chars: usize) -> String {
    const WORDS: [&str; 16] = [
        "card", "plan", "lane", "phase", "review", "server", "index", "schema", "link", "status",
        "board", "write", "read", "store", "token", "field",
    ];
    let mut out = String::with_capacity(chars + 8);
    while out.len() < chars {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(WORDS[rng.below(WORDS.len())]);
    }
    out
}

/// The `spec` schema definition, with `x-indexed` on the backfill field when `backfill`.
pub fn schema(backfill: bool) -> Value {
    let mut props = json!({
        "summary": {"type": "string"},
        "body": {"type": "string"},
        "area": {"type": "string", "x-indexed": true},
        "owner": {"type": "string", "x-indexed": true},
        "priority": {"type": "integer", "x-indexed": true},
        BACKFILL_FIELD: {"type": "string"},
    });
    if backfill {
        props[BACKFILL_FIELD]["x-indexed"] = Value::Bool(true);
    }
    json!({ "properties": props })
}

/// The x-indexed paths of [`schema`] as `spec.field`, sorted, the way the server lists
/// a card's x-indexed paths.
pub fn indexed_paths(backfill: bool) -> Vec<String> {
    let schema = schema(backfill);
    let mut paths: Vec<String> = schema["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, def)| def["x-indexed"] == true)
        .map(|(name, _)| format!("{SCHEMA}.{name}"))
        .collect();
    paths.sort();
    paths
}

/// Loads `data` into the empty store behind `client` through the REST API, then moves
/// cards to their states and archives cards and plans with SQL, which the API offers
/// no bulk way to do. Card writes go through the same checks as any client's.
pub async fn load(client: &Client, pool: &SqlitePool, data: &Dataset) -> Result<(), String> {
    let mut key = 0u64;
    let mut write = async |method: &str, uri: &str, body: Value| {
        key += 1;
        let answer = client
            .send(method, uri, Some(&format!("load-{key}")), Some(body))
            .await;
        if (200..300).contains(&answer.status) {
            Ok(answer.body)
        } else {
            Err(format!("{method} {uri}: {} {}", answer.status, answer.body))
        }
    };
    for project in PROJECTS {
        write("POST", "/api/v1/projects", json!({"slug": project})).await?;
        write(
            "PUT",
            &format!("/api/v1/schemas/{project}/{SCHEMA}"),
            json!({"definition": schema(false), "ifVersion": 0}),
        )
        .await?;
        write(
            "PUT",
            &format!("/api/v1/schemas/{project}/type"),
            json!({"definition": {"types": {"code": {"schemas": [SCHEMA]}, "op": {"schemas": [SCHEMA]}}},
                   "ifVersion": 0}),
        )
        .await?;
    }
    for plan in &data.plans {
        let project = PROJECTS[plan.project];
        let slug = &plan.slug;
        write(
            "POST",
            "/api/v1/plans",
            json!({"project": project, "slug": slug, "title": format!("Bench plan {slug}"),
                   "workflows": {"default": plan.workflow}}),
        )
        .await?;
        let keyed = |prefix: &str, n: usize| {
            (1..=n)
                .map(|i| json!({"key": format!("{prefix}{i}"), "title": format!("{prefix}{i}")}))
                .collect::<Vec<_>>()
        };
        write(
            "PATCH",
            &format!("/api/v1/plans/{project}/{slug}"),
            json!({"ifVersion": {"plan": 1}, "lanes": keyed("l", LANES),
                   "phases": keyed("f", PHASES)}),
        )
        .await?;
        let uri = format!("/api/v1/plans/{project}/{slug}/cards");
        for card in &plan.cards {
            let links = |targets: &[usize], kind: &str| {
                targets
                    .iter()
                    .map(|&t| json!({"to": plan.cards[t].code, "kind": kind}))
                    .collect::<Vec<_>>()
            };
            let mut items = links(&card.start, "start");
            items.extend(links(&card.finish, "finish"));
            write(
                "POST",
                &uri,
                json!({"code": card.code, "title": card.title, "fields": {
                    "type": {"name": card.type_name},
                    "plan": {"lane": card.lane, "phase": card.phase},
                    "links": {"items": items},
                    SCHEMA: card.data,
                }}),
            )
            .await?;
        }
    }
    settle(pool, data).await
}

/// Moves each card to its state and archives cards and plans, in one transaction.
async fn settle(pool: &SqlitePool, data: &Dataset) -> Result<(), String> {
    let db = |e: sqlx::Error| e.to_string();
    let mut tx = pool.begin().await.map_err(db)?;
    for plan in &data.plans {
        let project = PROJECTS[plan.project];
        for card in &plan.cards {
            if card.progress == Progress::Todo && !card.archived {
                continue;
            }
            // A card that went todo → doing → review → done carries workflow version 4.
            let version = match card.progress {
                Progress::Todo => 1,
                Progress::Doing => 2,
                Progress::Review => 3,
                Progress::Done => 4,
            };
            sqlx::query(
                "UPDATE card SET fields = json_set(fields,
                   '$.workflow.state', ?1, '$.workflow._v', ?2,
                   '$.lifecycle.archived_at', CASE WHEN ?3 THEN '2026-01-01T00:00:00.000Z' END,
                   '$.lifecycle._v', CASE WHEN ?3 THEN 2 ELSE 1 END)
                 WHERE code = ?4
                   AND project_id = (SELECT id FROM project WHERE slug = ?5)",
            )
            .bind(plan.state(card.progress))
            .bind(version)
            .bind(card.archived)
            .bind(&card.code)
            .bind(project)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        }
        if !plan.active {
            sqlx::query(
                "UPDATE plan SET status = 'archived'
                 WHERE slug = ?1 AND project_id = (SELECT id FROM project WHERE slug = ?2)",
            )
            .bind(&plan.slug)
            .bind(project)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        }
    }
    // `json_set` with a NULL value stores JSON null; an unarchived card has no key.
    sqlx::query(
        "UPDATE card SET fields = json_remove(fields, '$.lifecycle.archived_at')
         WHERE json_type(fields, '$.lifecycle.archived_at') = 'null'",
    )
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    tx.commit().await.map_err(db)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_seed_gives_the_same_data_set() {
        assert_eq!(dataset(7, 2_000), dataset(7, 2_000));
        assert_ne!(dataset(7, 2_000), dataset(8, 2_000));
    }

    #[test]
    fn plan_sizes_add_up_with_one_big_and_one_small_plan() {
        for cards in [1_000, 10_000, 12_345] {
            let sizes = plan_sizes(&mut Rng::new(1), cards);
            assert_eq!(sizes.len(), PLANS);
            assert_eq!(sizes.iter().sum::<usize>(), cards);
            assert_eq!(sizes[0], cards / 10);
            assert_eq!(sizes[1], cards / 100);
            assert!(sizes[2..].iter().all(|&s| s < sizes[0]), "{sizes:?}");
        }
    }

    #[test]
    fn the_full_data_set_has_the_measured_shape() {
        let data = dataset(1, 10_000);
        assert_eq!(data.cards(), 10_000);
        assert_eq!(data.plans.len(), PLANS);
        assert_eq!(data.plans.iter().filter(|p| p.active).count(), ACTIVE_PLANS);
        assert_eq!(data.big().cards.len(), 1_000);
        assert_eq!(data.small().cards.len(), 100);
        assert!(data.big().active && data.small().active);
        for (i, name) in PROJECTS.iter().enumerate() {
            assert!(data.plans.iter().any(|p| p.project == i), "{name}");
        }
        let cards: Vec<&CardSpec> = data.plans.iter().flat_map(|p| &p.cards).collect();
        let n = cards.len() as f64;
        let start = cards.iter().map(|c| c.start.len()).sum::<usize>() as f64 / n;
        let finish = cards.iter().map(|c| c.finish.len()).sum::<usize>() as f64 / n;
        assert!((1.9..2.1).contains(&start), "{start}");
        assert!((0.25..0.35).contains(&finish), "{finish}");
        // Fields about 4 KB.
        let size = cards
            .iter()
            .map(|c| c.data.to_string().len())
            .sum::<usize>() as f64
            / n;
        assert!((3_700.0..4_300.0).contains(&size), "{size}");
        // One area value matches about 1% of a plan.
        let hits = data
            .big()
            .cards
            .iter()
            .filter(|c| c.data["area"] == "a07")
            .count();
        assert!((3..=20).contains(&hits), "{hits}");
    }

    #[test]
    fn the_schema_marks_three_fields_and_the_backfill_one_more() {
        assert_eq!(
            indexed_paths(false),
            ["spec.area", "spec.owner", "spec.priority"]
        );
        assert_eq!(indexed_paths(true).len(), 4);
        assert!(indexed_paths(true).contains(&format!("{SCHEMA}.{BACKFILL_FIELD}")));
    }

    #[test]
    fn codes_are_unique_per_project_and_valid() {
        let data = dataset(3, 10_000);
        for project in 0..PROJECTS.len() {
            let mut codes: Vec<&str> = data
                .plans
                .iter()
                .filter(|p| p.project == project)
                .flat_map(|p| p.cards.iter().map(|c| c.code.as_str()))
                .collect();
            let n = codes.len();
            codes.sort_unstable();
            codes.dedup();
            assert_eq!(codes.len(), n);
            assert!(codes.iter().all(|c| c.len() <= 16));
        }
    }

    #[test]
    fn links_point_at_distinct_earlier_cards() {
        let data = dataset(5, 3_000);
        for plan in &data.plans {
            for (k, card) in plan.cards.iter().enumerate() {
                let mut all: Vec<usize> = card.start.iter().chain(&card.finish).copied().collect();
                assert!(all.iter().all(|&t| t < k), "{}", card.code);
                let n = all.len();
                all.sort_unstable();
                all.dedup();
                assert_eq!(all.len(), n, "{}", card.code);
            }
        }
    }

    #[test]
    fn active_plans_have_cards_in_every_state() {
        let data = dataset(1, 10_000);
        let big = data.big();
        for progress in [
            Progress::Todo,
            Progress::Doing,
            Progress::Review,
            Progress::Done,
        ] {
            assert!(
                big.cards.iter().any(|c| c.progress == progress),
                "{progress:?}"
            );
        }
        assert!(
            data.plans
                .iter()
                .filter(|p| !p.active)
                .all(|p| p.cards.iter().all(|c| c.progress == Progress::Done))
        );
        assert!(
            data.plans
                .iter()
                .flat_map(|p| &p.cards)
                .all(|c| !c.archived || c.progress == Progress::Done)
        );
    }
}
