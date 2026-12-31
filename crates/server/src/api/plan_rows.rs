//! A plan's rows: `/api/v1/plans/{project}/{plan}/decisions`, `/milestones` and
//! `/findings`, each with `GET` and `POST`, and `PATCH` on `/{id}`.

use super::{
    ApiError, Segments, Shared, Store, body, json_response, owner_writer, query, reader, segments,
    write_request, written,
};
use crate::app::{decision, finding, milestone};
use crate::store::Route;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};

/// The rows a route serves, as its handlers' `ROWS` parameter: `/decisions` (`PATCH`
/// supersedes).
pub const DECISIONS: u8 = 0;
/// `/milestones`.
pub const MILESTONES: u8 = 1;
/// `/findings`.
pub const FINDINGS: u8 = 2;

/// `GET …/{rows}`: every row of the plan.
pub async fn list<S: Store, const ROWS: u8>(
    State(app): State<Shared<S>>,
    path: Segments<(String, String)>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        query(raw, &[])?;
        let (project, slug) = segments(path, &caller)?;
        let found = match ROWS {
            DECISIONS => decision::list(&read, &caller, &project, &slug).await?,
            MILESTONES => milestone::list(&read, &caller, &project, &slug).await?,
            FINDINGS => finding::list(&read, &caller, &project, &slug).await?,
            _ => unreachable!("no rows {ROWS}"),
        }
        .map_err(ApiError::from)?;
        Ok::<_, ApiError>(json_response(200, &found))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

fn plan_route(project: String, plan: String) -> Route {
    Route {
        project: Some(project),
        plan: Some(plan),
        ..Route::default()
    }
}

/// `POST …/{rows}`: adds a row (owner).
pub async fn add<S: Store, const ROWS: u8>(
    State(app): State<Shared<S>>,
    path: Segments<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let run = async {
        let caller = owner_writer(&app, &headers).await?;
        query(params, &[])?;
        let raw = body(raw)?;
        let (project, slug) = segments(path, &caller)?;
        let route = plan_route(project, slug);
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        let outcome = match ROWS {
            DECISIONS => decision::add(&app, &request).await,
            MILESTONES => milestone::add(&app, &request).await,
            FINDINGS => finding::add(&app, &request).await,
            _ => unreachable!("no rows {ROWS}"),
        };
        Ok::<_, ApiError>(written(outcome))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// A row id as the path writes it: a positive number without leading zeros.
pub(super) fn id_of(segment: &str) -> Option<i64> {
    let digits = segment.bytes().all(|b| b.is_ascii_digit());
    match segment.parse::<i64>() {
        Ok(id) if digits && id > 0 && !segment.starts_with('0') => Some(id),
        _ => None,
    }
}

/// `PATCH …/{rows}/{id}`: edits a milestone or a finding, or supersedes a decision
/// with an edited copy or with another decision of the plan (owner).
pub async fn edit<S: Store, const ROWS: u8>(
    State(app): State<Shared<S>>,
    path: Segments<(String, String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let run = async {
        let caller = owner_writer(&app, &headers).await?;
        query(params, &[])?;
        let raw = body(raw)?;
        let (project, slug, id) = segments(path, &caller)?;
        let route = plan_route(project, slug);
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        let id = id_of(&id);
        let outcome = match ROWS {
            DECISIONS => decision::supersede(&app, &request, id).await,
            MILESTONES => milestone::edit(&app, &request, id).await,
            FINDINGS => finding::edit(&app, &request, id).await,
            _ => unreachable!("no rows {ROWS}"),
        };
        Ok::<_, ApiError>(written(outcome))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}
