//! `GET /web/events`: tells open pages that something was written, so that they fetch
//! themselves again. A message names no plan or card: a write in one plan can change what
//! another plan's pages show, and every page is one cheap read.

use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::stream;
use std::convert::Infallible;
use std::time::Duration;
use tokio::sync::broadcast::{Receiver, error::RecvError};
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};

/// How often an idle stream sends a `beat`, so that no proxy takes it for dead and a page
/// can tell that its connection is; the page fetches itself again on it too.
const HEARTBEAT: Duration = Duration::from_secs(30);

/// The longest a stream stays open; the page then opens another.
const LONGEST: Duration = Duration::from_secs(24 * 60 * 60);

/// A stream with one message for each committed write, or for several at once. It ends
/// after `open_for`, when the token that opened it expires, and once `closing` turns true,
/// when the server stops.
pub fn stream<T: Clone + Send + 'static>(
    writes: Receiver<T>,
    closing: watch::Receiver<bool>,
    open_for: Duration,
) -> Response {
    let until = Instant::now() + open_for.min(LONGEST);
    let messages = stream::unfold(
        (writes, closing),
        move |(mut writes, mut closing)| async move {
            tokio::select! {
                _ = closing.wait_for(|closing| *closing) => return None,
                () = sleep_until(until) => return None,
                // Missed writes are told by the one message too.
                got = writes.recv() => if let Err(RecvError::Closed) = got {
                    return None;
                },
            }
            // The page fetched after this message shows all that is committed by now.
            writes = writes.resubscribe();
            Some((
                Ok::<_, Infallible>(Event::default().data("change")),
                (writes, closing),
            ))
        },
    );
    // Browsers pass on no event without data.
    let beat = Event::default().event("beat").data("on");
    let beat = KeepAlive::new().interval(HEARTBEAT).event(beat);
    Sse::new(messages).keep_alive(beat).into_response()
}

#[cfg(test)]
mod tests {
    use super::{HEARTBEAT, stream};
    use axum::body::Body;
    use http_body_util::BodyExt;
    use std::time::Duration;
    use tokio::sync::{broadcast, watch};
    use tokio::time::Instant;

    const BEAT: &str = "event: beat\ndata: on\n\n";

    async fn next(body: &mut Body) -> Option<String> {
        let frame = body.frame().await?.unwrap();
        Some(String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap())
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_stream_beats_until_its_token_expires() {
        let (_writes, listener) = broadcast::channel::<()>(4);
        let start = Instant::now();
        let (_stop, closing) = watch::channel(false);
        let mut body = stream(listener, closing, Duration::from_secs(70)).into_body();
        for beats in 1..=2 {
            assert_eq!(next(&mut body).await.unwrap(), BEAT);
            assert_eq!(start.elapsed().as_secs(), beats * HEARTBEAT.as_secs());
        }
        assert_eq!(next(&mut body).await, None);
        assert_eq!(start.elapsed().as_secs(), 70);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_reader_still_learns_of_the_writes_it_missed() {
        let (writes, listener) = broadcast::channel(2);
        let (_stop, closing) = watch::channel(false);
        let mut body = stream(listener, closing, Duration::from_secs(70)).into_body();
        for i in 0..9 {
            writes.send(i).unwrap();
        }
        assert_eq!(next(&mut body).await.unwrap(), "data: change\n\n");
        // One message told them all.
        assert_eq!(next(&mut body).await.unwrap(), BEAT);
        writes.send(9).unwrap();
        assert_eq!(next(&mut body).await.unwrap(), "data: change\n\n");
        drop(writes);
        assert_eq!(next(&mut body).await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_ends_when_the_server_stops() {
        let (writes, listener) = broadcast::channel::<()>(2);
        let (stop, closing) = watch::channel(false);
        let start = Instant::now();
        let mut body = stream(listener, closing.clone(), Duration::MAX).into_body();
        stop.send_replace(true);
        assert_eq!(next(&mut body).await, None);
        // So does one opened while it stops.
        let mut late = stream(writes.subscribe(), closing, Duration::MAX).into_body();
        assert_eq!(next(&mut late).await, None);
        assert_eq!(start.elapsed().as_secs(), 0);
    }
}
