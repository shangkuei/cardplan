//! The measurements: each runs its request many times on the loaded data set and keeps
//! every time, so the report can give its percentiles.

use crate::client::{Answer, Client};
use crate::fixture::{self, BACKFILL_FIELD, Dataset, PROJECTS, PlanSpec, Progress, SCHEMA};
use crate::stats::percentile;
use cardplan_server::store::{AdminStore, CardHead, SqliteStore};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// How many times each measurement runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Runs {
    /// Runs of each request measurement.
    pub iterations: usize,
    /// Runs of the backfill and the rebuild, which each touch every card.
    pub heavy: usize,
    /// Untimed runs of each read before it is measured, to warm the caches.
    pub warmup: usize,
}

/// One measured item: its samples against its limit at one percentile.
#[derive(Debug)]
pub struct Item {
    pub name: String,
    pub percentile: f64,
    pub limit: Duration,
    pub samples: Vec<Duration>,
    /// Answers that were not a success, by status.
    pub failures: Vec<u16>,
}

impl Item {
    fn new(name: impl Into<String>, percentile: f64, limit_ms: u64) -> Self {
        Self {
            name: name.into(),
            percentile,
            limit: Duration::from_millis(limit_ms),
            samples: Vec::new(),
            failures: Vec::new(),
        }
    }

    fn record(&mut self, answer: &Answer) {
        self.samples.push(answer.took);
        self.warm(answer);
    }

    /// Keeps a warm-up answer's failure, but not its time.
    fn warm(&mut self, answer: &Answer) {
        if !(200..300).contains(&answer.status) {
            self.failures.push(answer.status);
        }
    }

    /// The measured value at the item's percentile.
    pub fn value(&self) -> Option<Duration> {
        percentile(&self.samples, self.percentile)
    }

    /// Met: every answer succeeded and the percentile is within the limit.
    pub fn met(&self) -> bool {
        self.failures.is_empty() && self.value().is_some_and(|v| v <= self.limit)
    }
}

/// Runs every measurement on `data`, loaded in the store behind `client`.
pub async fn all(
    client: &Client,
    store: &SqliteStore,
    data: &Dataset,
    runs: Runs,
) -> Result<Vec<Item>, String> {
    let (big, small) = (data.big(), data.small());
    let project = PROJECTS[big.project];
    let plan_uri = |p: &PlanSpec| format!("/api/v1/plans/{}/{}", PROJECTS[p.project], p.slug);
    let (big_uri, small_uri) = (plan_uri(big), plan_uri(small));
    // A read that answers fast with the wrong content would pass, so check once what
    // each measured read returns before timing it.
    check(client, &big_uri, Some(big.cards.len())).await?;
    check(client, &small_uri, Some(small.cards.len())).await?;
    check(client, "/api/v1/next", None).await?;
    let board = |plan: &PlanSpec| format!("plan board, {} cards", plan.cards.len());
    let mut items = Vec::new();
    let reads = [
        (board(big), 150, big_uri.clone()),
        (board(small), 30, small_uri),
        ("next".to_owned(), 150, "/api/v1/next".to_owned()),
    ];
    for (name, limit, uri) in reads {
        items.push(read(client, runs, Item::new(name, 95.0, limit), |_| uri.clone()).await);
    }

    let ready = check(
        client,
        &format!("{big_uri}/cards?readiness=ready&state=todo"),
        None,
    )
    .await?;
    let primed = ready.body["cards"][0]["code"].clone();
    let prime = format!(
        "/api/v1/cards/{project}/{}/prime",
        primed.as_str().unwrap_or_default()
    );
    let answer = client.get(&prime).await;
    if answer.status != 200 || answer.body["card"]["code"] != primed {
        return Err(format!("GET {prime}: {} without the card", answer.status));
    }
    items.push(
        read(client, runs, Item::new("prime", 95.0, 50), |_| {
            prime.clone()
        })
        .await,
    );

    // Checked on the first card's area, which matches at least that card.
    let area = &big.cards[0].data["area"];
    let hits = big.cards.iter().filter(|c| c.data["area"] == *area).count();
    let uri = format!(
        "{big_uri}/cards?f.{SCHEMA}.area={}",
        area.as_str().unwrap_or_default()
    );
    check(client, &uri, Some(hits)).await?;
    let filter = |i: usize| format!("{big_uri}/cards?f.{SCHEMA}.area=a{:02}", i % fixture::AREAS);
    items.push(
        read(
            client,
            runs,
            Item::new("x-indexed filter", 95.0, 30),
            filter,
        )
        .await,
    );

    // Status writes toggle in-progress cards between doing and review, so each write
    // is a real change with a fresh write id.
    let doing: Vec<&str> = big
        .cards
        .iter()
        .filter(|c| c.progress == Progress::Doing && !c.archived)
        .map(|c| c.code.as_str())
        .collect();
    if doing.len() < 4 {
        return Err("the largest plan needs at least 4 cards in progress".to_owned());
    }
    let mut toggles = Vec::new();
    for code in doing.iter().take(4) {
        toggles.push(Toggle::new(client, project, code).await?);
    }
    let mut single = Item::new("SetStatus", 95.0, 20);
    let mut key = 0;
    for i in 0..runs.warmup + runs.iterations {
        key += 1;
        let answer = toggles[0]
            .step(client, &format!("bench-status-{key}"))
            .await;
        if i >= runs.warmup {
            single.record(&answer);
        } else {
            single.warm(&answer);
        }
    }
    items.push(single);

    let mut concurrent = Item::new("SetStatus, 4 at once", 99.0, 100);
    // The writers share the iterations; the first ones take one more when they don't
    // divide evenly.
    let iterations = runs.iterations;
    let per_writer = move |w: usize| iterations / 4 + usize::from(w < iterations % 4);
    let warmup = runs.warmup.div_ceil(4);
    // The writers wait for each other after their warm-up, so the timed writes run 4 at once.
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(4));
    // A writer that fails ends the item: the set aborts the others, which would wait at
    // the barrier for it.
    let mut writers = tokio::task::JoinSet::new();
    for (w, mut toggle) in toggles.into_iter().enumerate() {
        let (client, barrier) = (client.clone(), barrier.clone());
        writers.spawn(async move {
            let mut answers = Vec::new();
            for i in 0..warmup {
                let key = format!("bench-concurrent-{w}-{i}");
                answers.push((false, toggle.step(&client, &key).await));
            }
            // Every writer waits here, even one with no timed writes.
            barrier.wait().await;
            for i in warmup..warmup + per_writer(w) {
                let key = format!("bench-concurrent-{w}-{i}");
                answers.push((true, toggle.step(&client, &key).await));
            }
            answers
        });
    }
    while let Some(writer) = writers.join_next().await {
        let answers = writer.map_err(|e| format!("a writer failed: {e}"))?;
        for (timed, answer) in &answers {
            if *timed {
                concurrent.record(answer);
            } else {
                concurrent.warm(answer);
            }
        }
    }
    items.push(concurrent);

    items.push(backfill(client, store.pool(), data, runs).await?);
    items.push(rebuild(store, runs).await?);
    Ok(items)
}

/// GETs `uri` and checks that it answers 200 with `cards` cards, or at least one.
async fn check(client: &Client, uri: &str, cards: Option<usize>) -> Result<Answer, String> {
    let answer = client.get(uri).await;
    let got = answer.body["cards"].as_array().map_or(0, Vec::len);
    if answer.status == 200 && cards.map_or(got > 0, |n| got == n) {
        return Ok(answer);
    }
    Err(format!(
        "GET {uri}: {} with {got} cards, expected {cards:?}",
        answer.status
    ))
}

/// Runs the GETs `uri(i)` after a warm-up.
async fn read(client: &Client, runs: Runs, mut item: Item, uri: impl Fn(usize) -> String) -> Item {
    for i in 0..runs.warmup {
        item.warm(&client.get(&uri(i)).await);
    }
    for i in 0..runs.iterations {
        item.record(&client.get(&uri(i)).await);
    }
    item
}

/// One card moved back and forth between doing and review.
struct Toggle {
    uri: String,
    state: String,
    version: u64,
}

impl Toggle {
    async fn new(client: &Client, project: &str, code: &str) -> Result<Self, String> {
        let card = client.get(&format!("/api/v1/cards/{project}/{code}")).await;
        let state = card.body["fields"]["workflow"]["state"].as_str();
        let version = card.body["versions"]["workflow"].as_u64();
        match (card.status, state, version) {
            (200, Some(state), Some(version)) => Ok(Self {
                uri: format!("/api/v1/cards/{project}/{code}/status"),
                state: state.to_owned(),
                version,
            }),
            _ => Err(format!("card {code}: {} {}", card.status, card.body)),
        }
    }

    async fn step(&mut self, client: &Client, key: &str) -> Answer {
        let to = if self.state == "doing" {
            "review"
        } else {
            "doing"
        };
        let body = json!({"to": to, "ifVersion": {"workflow": self.version}});
        let answer = client.send("POST", &self.uri, Some(key), Some(body)).await;
        if let (200..300, Some(version)) =
            (answer.status, answer.body["versions"]["workflow"].as_u64())
        {
            self.state = to.to_owned();
            self.version = version;
        }
        answer
    }
}

/// Marks the backfill field x-indexed in every project's schema, which indexes it on
/// every card, then unmarks it again. A sample is the time to mark it in all projects.
async fn backfill(
    client: &Client,
    pool: &sqlx::SqlitePool,
    data: &Dataset,
    runs: Runs,
) -> Result<Item, String> {
    let mut item = Item::new(format!("backfill, {} cards", data.cards()), 95.0, 2_000);
    let mut versions = vec![1u64; PROJECTS.len()];
    let mut key = 0;
    let mut put = async |project: usize, marked: bool| -> Result<Answer, String> {
        key += 1;
        let uri = format!("/api/v1/schemas/{}/{SCHEMA}", PROJECTS[project]);
        let body = json!({"definition": fixture::schema(marked), "ifVersion": versions[project]});
        let answer = client
            .send(
                "PUT",
                &uri,
                Some(&format!("bench-schema-{key}")),
                Some(body),
            )
            .await;
        match answer.body["version"].as_u64() {
            Some(v) if (200..300).contains(&answer.status) => versions[project] = v,
            _ => return Err(format!("PUT {uri}: {} {}", answer.status, answer.body)),
        }
        Ok(answer)
    };
    // The first round warms up and is not kept.
    for round in 0..=runs.heavy {
        let mut took = Duration::ZERO;
        for project in 0..PROJECTS.len() {
            took += put(project, true).await?.took;
        }
        // The first round also checks that the backfill indexed every card.
        let indexed = || async {
            let path = format!("{SCHEMA}.{BACKFILL_FIELD}");
            let rows =
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM card_index WHERE path = ?1");
            rows.bind(path)
                .fetch_one(pool)
                .await
                .map_err(|e| e.to_string())
        };
        if round > 0 {
            item.samples.push(took);
        } else if indexed().await? != data.cards() as i64 {
            return Err("the backfill did not index every card".to_owned());
        }
        for project in 0..PROJECTS.len() {
            put(project, false).await?;
        }
        if round == 0 && indexed().await? != 0 {
            return Err("unmarking the field left index rows".to_owned());
        }
    }
    Ok(item)
}

/// Rebuilds the derived index of every card from its fields.
async fn rebuild(store: &SqliteStore, runs: Runs) -> Result<Item, String> {
    let mut item = Item::new("index rebuild", 95.0, 10_000);
    let paths = fixture::indexed_paths(false);
    let indexed = |_: &CardHead| paths.clone();
    // The first rebuild warms up and is not kept.
    for round in 0..=runs.heavy {
        let started = Instant::now();
        store
            .rebuild_index(&indexed)
            .await
            .map_err(|e| format!("rebuild: {e}"))?;
        if round > 0 {
            item.samples.push(started.elapsed());
        }
    }
    Ok(item)
}

/// The measured items as JSON, one object each, times in milliseconds.
pub fn json(items: &[Item]) -> Vec<Value> {
    let at = |i: &Item, p: f64| percentile(&i.samples, p).map(|d| d.as_secs_f64() * 1_000.0);
    let mut counts = std::collections::BTreeMap::new();
    items
        .iter()
        .map(|i| {
            counts.clear();
            i.failures
                .iter()
                .for_each(|s| *counts.entry(s.to_string()).or_insert(0) += 1);
            json!({
                "item": i.name, "runs": i.samples.len(), "percentile": i.percentile,
                "limit_ms": i.limit.as_millis() as u64, "p50_ms": at(i, 50.0),
                "p95_ms": at(i, 95.0), "p99_ms": at(i, 99.0), "max_ms": at(i, 100.0),
                "failures": counts, "met": i.met(),
            })
        })
        .collect()
}

/// The JSON items as a Markdown table.
pub fn table(items: &[Value]) -> String {
    let mut out = String::from(
        "| Item | Runs | p50 ms | p95 ms | p99 ms | Max ms | Limit | Failures | Met |\n\
         | --- | ---: | ---: | ---: | ---: | ---: | --- | --- | --- |\n",
    );
    for i in items {
        let ms = |key: &str| {
            i[key]
                .as_f64()
                .map_or("-".to_owned(), |v| format!("{v:.2}"))
        };
        let failures = i["failures"].as_object().into_iter().flatten();
        let failures: Vec<String> = failures.map(|(s, n)| format!("{n}× {s}")).collect();
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | p{} ≤ {} ms | {} | {} |\n",
            i["item"].as_str().unwrap_or_default(),
            i["runs"],
            ms("p50_ms"),
            ms("p95_ms"),
            ms("p99_ms"),
            ms("max_ms"),
            i["percentile"].as_f64().unwrap_or_default(),
            i["limit_ms"],
            if failures.is_empty() {
                "none".to_owned()
            } else {
                failures.join(", ")
            },
            if i["met"] == true { "yes" } else { "no" },
        ));
    }
    out
}
