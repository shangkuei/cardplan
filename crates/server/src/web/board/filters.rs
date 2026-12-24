//! What the board shows: the choices in the page's address, which the browser keeps for
//! each plan in a cookie.

use super::closed;
use crate::app::board::{BoardCard, PlanBoard, Who};
use crate::web::access::cookies;
use axum::extract::Query;
use axum::http::{HeaderMap, Uri};
use cardplan_core::readiness::Readiness;
use cardplan_core::workflow::StateClass;
use std::collections::HashMap;
use std::fmt::Write;

/// The cookie that keeps the last choices; its path is the plan's page.
const COOKIE: &str = "board";

/// How long a browser keeps them, in seconds: 400 days, the most browsers allow.
const KEEP_SECONDS: u32 = 400 * 24 * 60 * 60;

/// The names of the choices in the page's address.
const NAMES: [&str; 6] = ["by", "show", "who", "phase", "cycle", "hide"];

/// The choices; `None` keeps every card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filters {
    /// Columns are state classes instead of lanes.
    pub by_state: bool,
    /// `ready`, `doing` or `decide`.
    pub show: Option<String>,
    /// `you` or `agent`.
    pub who: Option<String>,
    /// A phase key.
    pub phase: Option<String>,
    /// A cycle key.
    pub cycle: Option<String>,
    /// Hides the deferred cards.
    pub hide: bool,
}

impl Filters {
    /// The choices in the address `uri`; `None` when it makes none, not even an empty one.
    pub fn chosen(uri: &Uri) -> Option<Self> {
        let Query(mut given) = Query::<HashMap<String, String>>::try_from_uri(uri).ok()?;
        if !NAMES.iter().any(|n| given.contains_key(*n)) {
            return None;
        }
        let mut take = |name| given.remove(name).filter(|v| !v.is_empty());
        Some(Self {
            by_state: take("by").as_deref() == Some("state"),
            show: take("show"),
            who: take("who"),
            phase: take("phase"),
            cycle: take("cycle"),
            hide: take("hide").is_some(),
        })
    }

    /// The choices the browser kept, if any.
    pub fn remembered(headers: &HeaderMap) -> Option<Self> {
        cookies(headers, COOKIE).find_map(|value| Self::chosen(&format!("/?{value}").parse().ok()?))
    }

    /// The `Set-Cookie` value that keeps these choices for the page of `plan`.
    pub fn cookie(&self, project: &str, plan: &str) -> String {
        format!(
            "{COOKIE}={}; Path=/plans/{project}/{plan}; Max-Age={KEEP_SECONDS}; \
             HttpOnly; Secure; SameSite=Lax",
            self.query()
        )
    }

    /// The choices as a query string of only unreserved characters, `%`, `=` and `&`.
    pub fn query(&self) -> String {
        let text = |v: &Option<String>| escaped(v.as_deref().unwrap_or_default());
        format!(
            "by={}&show={}&who={}&phase={}&cycle={}&hide={}",
            if self.by_state { "state" } else { "lane" },
            text(&self.show),
            text(&self.who),
            text(&self.phase),
            text(&self.cycle),
            if self.hide { "1" } else { "" },
        )
    }

    /// These choices without those `board` does not offer (such as a phase that is gone),
    /// which would hide every card with no choice shown as the reason.
    pub fn of_plan(&self, board: &PlanBoard) -> Self {
        let mut out = self.clone();
        out.show
            .take_if(|v| !["ready", "doing", "decide"].contains(&v.as_str()));
        out.who.take_if(|v| Who::parse(v).is_none());
        out.phase
            .take_if(|v| !board.detail.phases.iter().any(|p| p.key == *v));
        out.cycle
            .take_if(|v| !board.cycles.iter().any(|c| c.key == *v));
        out
    }

    /// Whether the board shows `card`.
    pub fn keep(&self, card: &BoardCard) -> bool {
        // By class, as the columns by state are: a card's readiness can be unknown.
        let is = |class| !closed(card) && card.class == Some(class);
        let show = match self.show.as_deref() {
            Some("ready") => card.ready == Some(Readiness::Ready) && !card.decides,
            Some("decide") => card.ready == Some(Readiness::Ready) && card.decides,
            Some(_) => is(StateClass::Active),
            None => true,
        };
        // A card whose type is unknown is listed with the owner's.
        let who = card.who.unwrap_or(Who::You);
        show && self
            .who
            .as_deref()
            .is_none_or(|w| Who::parse(w) == Some(who))
            && (self.phase.is_none() || self.phase == card.phase)
            && (self.cycle.is_none() || self.cycle == card.cycle)
            && !(self.hide && is(StateClass::Parked))
    }
}

/// `text` with every byte but the unreserved characters percent-encoded.
fn escaped(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderValue, header};

    #[test]
    fn choices_survive_the_address_and_the_cookie() {
        let filters = Filters {
            by_state: true,
            show: Some("ready".into()),
            who: None,
            phase: Some("第; 1&=%+\"".into()),
            cycle: Some("w52".into()),
            hide: true,
        };
        let uri = format!("/plans/a/b?{}", filters.query()).parse().unwrap();
        assert_eq!(Filters::chosen(&uri), Some(filters.clone()));
        let cookie = filters.cookie("a", "b");
        let pair = cookie.split(';').next().unwrap();
        let mut headers = HeaderMap::new();
        let others = [b"name=\xe8\x8c\xb6; ", pair.as_bytes()].concat();
        headers.insert(header::COOKIE, HeaderValue::from_bytes(&others).unwrap());
        assert_eq!(Filters::remembered(&headers), Some(filters));
    }

    #[test]
    fn an_address_without_choices_makes_none() {
        for uri in ["/plans/a/b", "/plans/a/b?", "/plans/a/b?x=1"] {
            assert_eq!(Filters::chosen(&uri.parse().unwrap()), None, "{uri}");
        }
        let empty = "/plans/a/b?show=".parse().unwrap();
        assert_eq!(Filters::chosen(&empty), Some(Filters::default()));
    }
}
