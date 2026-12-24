//! `GET /web/events`: tells open pages that something was written, so that they fetch
//! themselves again. A message names no plan or card: a write in one plan can change what
//! another plan's pages show, and every page is one cheap read.

use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::stream;
use std::convert::Infallible;
use std::time::Duration;
use tokio::sync::broadcast::{Receiver, error::RecvError};
use tokio::time::{Instant, sleep_until};

/// How often an idle stream sends a comment, so that no proxy takes it for dead.
const HEARTBEAT: Duration = Duration::from_secs(30);

/// A stream with one message for each committed write, or for several at once. It ends
/// after `open_for`, when the token that opened it expires.
pub fn stream<T: Clone + Send + 'static>(writes: Receiver<T>, open_for: Duration) -> Response {
    let until = Instant::now() + open_for;
    let messages = stream::unfold(writes, move |mut writes| async move {
        tokio::select! {
            () = sleep_until(until) => return None,
            // Missed writes are told by the one message too.
            got = writes.recv() => if let Err(RecvError::Closed) = got {
                return None;
            },
        }
        // The page fetched after this message shows all that is committed by now.
        writes = writes.resubscribe();
        Some((Ok::<_, Infallible>(Event::default().data("change")), writes))
    });
    let beat = KeepAlive::new().interval(HEARTBEAT);
    Sse::new(messages).keep_alive(beat).into_response()
}

#[cfg(test)]
mod tests {
    use super::{HEARTBEAT, stream};
    use axum::body::Body;
    use http_body_util::BodyExt;
    use std::time::Duration;
    use tokio::sync::broadcast;
    use tokio::time::Instant;

    async fn next(body: &mut Body) -> Option<String> {
        let frame = body.frame().await?.unwrap();
        Some(String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap())
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_stream_beats_until_its_token_expires() {
        let (_writes, listener) = broadcast::channel::<()>(4);
        let start = Instant::now();
        let mut body = stream(listener, Duration::from_secs(70)).into_body();
        for beats in 1..=2 {
            assert!(next(&mut body).await.unwrap().starts_with(':'));
            assert_eq!(start.elapsed().as_secs(), beats * HEARTBEAT.as_secs());
        }
        assert_eq!(next(&mut body).await, None);
        assert_eq!(start.elapsed().as_secs(), 70);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_reader_still_learns_of_the_writes_it_missed() {
        let (writes, listener) = broadcast::channel(2);
        let mut body = stream(listener, Duration::from_secs(70)).into_body();
        for i in 0..9 {
            writes.send(i).unwrap();
        }
        assert_eq!(next(&mut body).await.unwrap(), "data: change\n\n");
        // One message told them all.
        assert!(next(&mut body).await.unwrap().starts_with(':'));
        writes.send(9).unwrap();
        assert_eq!(next(&mut body).await.unwrap(), "data: change\n\n");
        drop(writes);
        assert_eq!(next(&mut body).await, None);
    }
}
