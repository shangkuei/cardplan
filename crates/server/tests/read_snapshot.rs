//! A read request sees one state of the store, even when a write commits between its
//! queries.

mod common;

use cardplan_core::module::Registry;
use cardplan_server::app::{card, prime, token};
use cardplan_server::store::{
    CardEvent, CardGroup, CardHead, Edge, InboxRow, IndexRow, PlanDecision, PlanDetail,
    PlanFinding, PlanMilestone, PlanRow, PlanWorkflowRows, ProjectRow, ProjectSchemas, ReadStore,
    Reads, RecentEvent, ReservationRow, SqliteRead, SqliteStore, StoreError, TokenRow,
    WorkflowRows,
};
use common::server;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};

/// Runs `sql` on its own pooled connection, each statement committed alone.
async fn exec(store: &SqliteStore, sql: &[&'static str]) {
    for sql in sql {
        sqlx::query(*sql).execute(store.pool()).await.unwrap();
    }
}

/// A1 gets a new title and B1 a start link to A1.
const RETITLE_AND_LINK: &[&str] = &[
    "UPDATE card SET title = 'A1 new' WHERE id = 1",
    r#"UPDATE card SET fields = json_set(fields, '$.links.items',
         json('[{"to": 1, "kind": "start"}]')) WHERE id = 2"#,
    "INSERT INTO card_index (card_id, path, value) VALUES (2, 'links.start', '1')",
];

/// A request's reads that commit `write` on another connection once, right after the
/// first query named `after` returns.
struct Interleaving {
    inner: SqliteRead,
    store: SqliteStore,
    after: &'static str,
    write: &'static [&'static str],
    done: AtomicBool,
}

impl Interleaving {
    async fn new(store: &SqliteStore, after: &'static str, write: &'static [&'static str]) -> Self {
        Self {
            inner: store.read().await.unwrap(),
            store: store.clone(),
            after,
            write,
            done: AtomicBool::new(false),
        }
    }

    async fn ran(&self, query: &str) {
        if query == self.after && !self.done.swap(true, Ordering::SeqCst) {
            exec(&self.store, self.write).await;
        }
    }
}

impl ReadStore for Interleaving {
    async fn projects(&self) -> Result<Vec<ProjectRow>, StoreError> {
        self.inner.projects().await
    }
    async fn plans(&self, project: Option<&str>) -> Result<Vec<PlanRow>, StoreError> {
        self.inner.plans(project).await
    }
    async fn schemas(&self, project: &str) -> Result<Option<ProjectSchemas>, StoreError> {
        self.inner.schemas(project).await
    }
    async fn card(&self, project: &str, code: &str) -> Result<Option<CardHead>, StoreError> {
        let head = self.inner.card(project, code).await;
        self.ran("card").await;
        head
    }
    async fn plan_cards(
        &self,
        plan: i64,
        state: Option<&str>,
        type_name: Option<&str>,
        index: &[(String, String)],
    ) -> Result<Vec<CardHead>, StoreError> {
        let cards = self.inner.plan_cards(plan, state, type_name, index).await;
        self.ran("plan_cards").await;
        cards
    }
    async fn cards_by_ids(&self, project: i64, ids: &[i64]) -> Result<Vec<CardHead>, StoreError> {
        self.inner.cards_by_ids(project, ids).await
    }
    async fn valid_decision(&self, card: i64) -> Result<bool, StoreError> {
        self.inner.valid_decision(card).await
    }
    async fn reachable(&self, from: i64) -> Result<Vec<Edge>, StoreError> {
        self.inner.reachable(from).await
    }
    async fn incoming(&self, to: i64) -> Result<Vec<Edge>, StoreError> {
        self.inner.incoming(to).await
    }
    async fn tokens(&self) -> Result<Vec<TokenRow>, StoreError> {
        self.inner.tokens().await
    }
    async fn token_by_hash(&self, hash: &[u8]) -> Result<Option<TokenRow>, StoreError> {
        self.inner.token_by_hash(hash).await
    }
    async fn index_of(&self, card_id: i64) -> Result<Vec<IndexRow>, StoreError> {
        self.inner.index_of(card_id).await
    }
    async fn workflows(&self, plan: i64) -> Result<PlanWorkflowRows, StoreError> {
        self.inner.workflows(plan).await
    }

    async fn project_workflows(&self, project: i64) -> Result<Vec<WorkflowRows>, StoreError> {
        self.inner.project_workflows(project).await
    }
    async fn preambles(&self, plan: i64) -> Result<(Option<String>, Option<String>), StoreError> {
        self.inner.preambles(plan).await
    }
    async fn decisions(&self, plan: i64) -> Result<Vec<(String, String)>, StoreError> {
        self.inner.decisions(plan).await
    }
    async fn reserved(&self, card: i64) -> Result<Vec<(String, String)>, StoreError> {
        self.inner.reserved(card).await
    }
    async fn card_events(&self, card: i64, limit: i64) -> Result<Vec<CardEvent>, StoreError> {
        self.inner.card_events(card, limit).await
    }
    async fn recent_events(&self, limit: i64) -> Result<Vec<RecentEvent>, StoreError> {
        self.inner.recent_events(limit).await
    }

    async fn reservations(
        &self,
        namespace: Option<&str>,
        card: Option<(&str, &str)>,
    ) -> Result<Vec<ReservationRow>, StoreError> {
        self.inner.reservations(namespace, card).await
    }
    async fn plan_detail(&self, plan: i64) -> Result<Option<PlanDetail>, StoreError> {
        self.inner.plan_detail(plan).await
    }
    async fn plan_decisions(&self, plan: i64) -> Result<Vec<PlanDecision>, StoreError> {
        self.inner.plan_decisions(plan).await
    }
    async fn plan_milestones(&self, plan: i64) -> Result<Vec<PlanMilestone>, StoreError> {
        self.inner.plan_milestones(plan).await
    }
    async fn groups(&self) -> Result<Vec<CardGroup>, StoreError> {
        self.inner.groups().await
    }
    async fn plan_findings(&self, plan: i64) -> Result<Vec<PlanFinding>, StoreError> {
        self.inner.plan_findings(plan).await
    }
    async fn lanes(&self, plan: i64) -> Result<Vec<String>, StoreError> {
        self.inner.lanes(plan).await
    }
    async fn inbox(&self) -> Result<Vec<InboxRow>, StoreError> {
        self.inner.inbox().await
    }
}

#[tokio::test]
async fn a_single_card_read_is_one_state_when_a_write_lands_between_its_queries() {
    let s = server().await;
    let read = Interleaving::new(&s.store, "card", RETITLE_AND_LINK).await;
    let owner = token::authenticate(&read, &s.owner).await.unwrap().unwrap();
    let registry = Registry::new(vec![], &[]).unwrap();
    let got = card::card(&read, &registry, &owner, "demo", "A1")
        .await
        .unwrap()
        .unwrap();
    assert!(read.done.load(Ordering::SeqCst), "the write ran");
    // The state before the write: nothing blocked. (The title was read before the write
    // either way; `blocks` comes from a later query.)
    assert_eq!(got["title"], "A1");
    assert_eq!(got["blocks"], json!([]));
    // The write committed: a later request sees all of it.
    let (_, after) = s.get("/api/v1/cards/demo/A1", &s.owner).await;
    assert_eq!(after["title"], "A1 new");
    assert_eq!(
        after["blocks"],
        json!([{"ref": "demo/B1", "kind": "start"}])
    );
}

#[tokio::test]
async fn prime_is_one_state_when_a_write_lands_between_its_queries() {
    let s = server().await;
    let read = Interleaving::new(&s.store, "card", RETITLE_AND_LINK).await;
    let owner = token::authenticate(&read, &s.owner).await.unwrap().unwrap();
    let registry = Registry::new(vec![], &[]).unwrap();
    let got = prime::prime(&read, &registry, &owner, "demo", "A1", None)
        .await
        .unwrap()
        .unwrap();
    assert!(read.done.load(Ordering::SeqCst), "the write ran");
    assert_eq!(got["card"]["title"], "A1");
    assert_eq!(got["blocks"], json!([]));
    assert_eq!(got["unlocks"], json!([]));
}

#[tokio::test]
async fn a_listing_is_one_state_when_a_write_lands_between_its_queries() {
    let s = server().await;
    // A1 waits on B1 through a start link.
    exec(
        &s.store,
        &[
            r#"UPDATE card SET fields = json_set(fields, '$.links.items',
                 json('[{"to": 2, "kind": "start"}]')) WHERE id = 1"#,
            "INSERT INTO card_index (card_id, path, value) VALUES (1, 'links.start', '2')",
        ],
    )
    .await;
    let (_, before) = s.get("/api/v1/plans/demo/p1/cards", &s.owner).await;
    assert_eq!(before["cards"][0]["readiness"], "wait");
    // B1 finishes after the listing read A1, before it reads A1's link targets.
    let read = Interleaving::new(
        &s.store,
        "plan_cards",
        &[
            r#"UPDATE card SET fields = json_set(fields, '$.workflow.state', 'done')
               WHERE id = 2"#,
        ],
    )
    .await;
    let owner = token::authenticate(&read, &s.owner).await.unwrap().unwrap();
    let registry = Registry::new(vec![], &[]).unwrap();
    let got = card::plan_cards(
        &read,
        &registry,
        &owner,
        "demo",
        "p1",
        &card::Filters::default(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(read.done.load(Ordering::SeqCst), "the write ran");
    assert_eq!(got, before);
    let (_, after) = s.get("/api/v1/plans/demo/p1/cards", &s.owner).await;
    assert_eq!(after["cards"][0]["readiness"], "ready");
}

#[tokio::test]
async fn reads_on_one_transaction_do_not_see_later_commits() {
    let s = server().await;
    let read = s.store.read().await.unwrap();
    let first = read.card("demo", "A1").await.unwrap().unwrap();
    exec(&s.store, RETITLE_AND_LINK).await;
    assert_eq!(read.card("demo", "A1").await.unwrap().unwrap(), first);
    assert_eq!(read.incoming(1).await.unwrap(), vec![]);
    drop(read);
    let fresh = s.store.read().await.unwrap();
    assert_eq!(
        fresh.card("demo", "A1").await.unwrap().unwrap().title,
        "A1 new"
    );
    assert_eq!(fresh.incoming(1).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_request_without_a_token_is_refused_before_it_takes_a_connection() {
    let s = server().await;
    // Every pooled connection is held by an open read.
    let mut held = vec![];
    for _ in 0..s.store.pool().options().get_max_connections() {
        held.push(s.store.read().await.unwrap());
    }
    for (method, uri) in [
        ("GET", "/api/v1/plans/demo/p1/cards"),
        ("GET", "/api/v1/projects"),
        ("POST", "/api/v1/projects"),
    ] {
        // Taking a connection would wait out the pool's acquire timeout (at least 5 s).
        let (status, body) = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            s.send(method, uri, None, Some("k1"), None),
        )
        .await
        .expect("answered without waiting for a connection");
        assert_eq!(
            (status.as_u16(), &body["code"]),
            (401, &json!("token_invalid"))
        );
    }
    drop(held);
}
