//! The measurements: each runs its request many times on the loaded data set and keeps
//! every time, so the report can give its percentiles.

use crate::client::{Answer, Client};
use crate::fixture::{self, Dataset, PROJECTS, Progress, SCHEMA};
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
        if !(200..300).contains(&answer.status) {
            self.failures.push(answer.status);
        }
    }

    /// Keeps a warm-up answer's failure, but not its time.
    fn warm(&mut self, answer: &Answer) {
        if !(200..300).contains(&answer.status) {
            self.failures.push(answer.status);
        }
    }

    /// The measured value at the item's percentile.
    pub fn value(&self) -> Option<Duration> {
        crate::stats::percentile(&self.samples, self.percentile)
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
    let big = data.big();
    let project = PROJECTS[big.project];
    let big_uri = format!("/api/v1/plans/{project}/{}", big.slug);
    let small_uri = format!(
        "/api/v1/plans/{}/{}",
        PROJECTS[data.small().project],
        data.small().slug
    );
    let n = |count: usize| format!("{} cards", count);
    // A read that answers fast with the wrong content would pass, so check once what
    // each measured plan read returns before timing it.
    for (uri, plan) in [(&big_uri, big), (&small_uri, data.small())] {
        let answer = client.get(uri).await;
        let cards = answer.body["cards"].as_array().map_or(0, Vec::len);
        if answer.status != 200 || cards != plan.cards.len() {
            return Err(format!(
                "GET {uri}: {} with {cards} cards, expected {}",
                answer.status,
                plan.cards.len()
            ));
        }
    }
    let next = client.get("/api/v1/next").await;
    if next.status != 200 || next.body["cards"].as_array().is_none_or(Vec::is_empty) {
        return Err(format!("GET /api/v1/next: {} with no cards", next.status));
    }
    let mut items = Vec::new();

    let reads = [
        (
            format!("plan board, {}", n(big.cards.len())),
            150,
            big_uri.clone(),
        ),
        (
            format!("plan board, {}", n(data.small().cards.len())),
            30,
            small_uri,
        ),
        ("next".to_owned(), 150, "/api/v1/next".to_owned()),
    ];
    for (name, limit, uri) in reads {
        items.push(read(client, runs, Item::new(name, 95.0, limit), |_| uri.clone()).await);
    }

    let ready = client
        .get(&format!("{big_uri}/cards?readiness=ready&state=todo"))
        .await;
    let primed = ready.body["cards"][0]["code"]
        .as_str()
        .ok_or_else(|| format!("no ready card to prime: {}", ready.body))?
        .to_owned();
    let prime = format!("/api/v1/cards/{project}/{primed}/prime");
    let primed_answer = client.get(&prime).await;
    if primed_answer.status != 200 || !primed_answer.body.to_string().contains(&primed) {
        return Err(format!(
            "GET {prime}: {} without the card",
            primed_answer.status
        ));
    }
    items.push(
        read(client, runs, Item::new("prime", 95.0, 50), |_| {
            prime.clone()
        })
        .await,
    );

    let filter = |i: usize| format!("{big_uri}/cards?f.{SCHEMA}.area=a{:02}", i % fixture::AREAS);
    // Checked on the first card's area, which matches at least that card.
    let area = big.cards[0].data["area"].as_str().unwrap_or_default();
    let uri = format!("{big_uri}/cards?f.{SCHEMA}.area={area}");
    let hits = client.get(&uri).await;
    let got = hits.body["cards"].as_array().map_or(0, Vec::len);
    let expected = big.cards.iter().filter(|c| c.data["area"] == area).count();
    if hits.status != 200 || got != expected {
        return Err(format!(
            "GET {uri}: {} with {got} cards, expected {expected}",
            hits.status
        ));
    }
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
    let writers: Vec<_> = toggles
        .into_iter()
        .enumerate()
        .map(|(w, mut toggle)| {
            let client = client.clone();
            tokio::spawn(async move {
                let mut answers = Vec::new();
                for i in 0..warmup + per_writer(w) {
                    let key = format!("bench-concurrent-{w}-{i}");
                    answers.push((i >= warmup, toggle.step(&client, &key).await));
                }
                answers
            })
        })
        .collect();
    for writer in writers {
        let answers = writer.await.map_err(|e| format!("a writer failed: {e}"))?;
        for (timed, answer) in &answers {
            if *timed {
                concurrent.record(answer);
            } else {
                concurrent.warm(answer);
            }
        }
    }
    items.push(concurrent);

    items.push(backfill(client, data, runs).await?);
    items.push(rebuild(store, runs).await?);
    Ok(items)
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
async fn backfill(client: &Client, data: &Dataset, runs: Runs) -> Result<Item, String> {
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
        if round > 0 {
            item.samples.push(took);
        }
        for project in 0..PROJECTS.len() {
            put(project, false).await?;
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

/// The measured items as a Markdown table.
pub fn table(items: &[Item]) -> String {
    let mut out = String::from(
        "| Item | Runs | p50 ms | p95 ms | p99 ms | Max ms | Limit | Failures | Met |\n\
         | --- | ---: | ---: | ---: | ---: | ---: | --- | --- | --- |\n",
    );
    for item in items {
        let at = |p: f64| {
            crate::stats::percentile(&item.samples, p).map_or("-".to_owned(), crate::stats::ms)
        };
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | p{} ≤ {} ms | {} | {} |\n",
            item.name,
            item.samples.len(),
            at(50.0),
            at(95.0),
            at(99.0),
            at(100.0),
            item.percentile,
            item.limit.as_millis(),
            failures(&item.failures),
            if item.met() { "yes" } else { "no" },
        ));
    }
    out
}

fn failures(statuses: &[u16]) -> String {
    if statuses.is_empty() {
        return "none".to_owned();
    }
    let mut counts = std::collections::BTreeMap::new();
    statuses
        .iter()
        .for_each(|s| *counts.entry(*s).or_insert(0) += 1);
    counts
        .iter()
        .map(|(s, n)| format!("{n}× {s}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The items as JSON, for tools that compare runs.
pub fn json(items: &[Item]) -> Value {
    let ms = |d: Option<Duration>| d.map(|d| d.as_secs_f64() * 1_000.0);
    Value::Array(
        items
            .iter()
            .map(|i| {
                json!({
                    "item": i.name,
                    "runs": i.samples.len(),
                    "percentile": i.percentile,
                    "value_ms": ms(i.value()),
                    "limit_ms": i.limit.as_millis() as u64,
                    "p50_ms": ms(crate::stats::percentile(&i.samples, 50.0)),
                    "max_ms": ms(crate::stats::percentile(&i.samples, 100.0)),
                    "failures": i.failures,
                    "met": i.met(),
                })
            })
            .collect(),
    )
}
