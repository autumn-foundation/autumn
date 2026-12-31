//! Postgres timeout settings that go on the wire ahead of a statement.
//!
//! A pooled connection keeps the session values of its last borrower, so each
//! checkout sends `SET statement_timeout` before the borrower's first
//! statement ([`set_session_timeout`]). With no timeout configured it sends
//! `DEFAULT`, which brings back the value of the role or the database
//! ([`PgTimeout`]). A framework transaction does the same
//! with `SET LOCAL` after `BEGIN`. [`send_without_reply`] sends these and does
//! not wait for the reply. Postgres runs the messages of a connection in
//! order, so the value is in force for the next statement, and it costs no
//! round trip.
//!
//! The reply was also the proof that the connection is alive. An idle
//! connection can die without a sign (a firewall drops it, a server goes
//! away), so [`idle_check_hook`] waits for a reply in the pool, for a
//! connection that was not checked out for [`IDLE_CHECK_AFTER`]. The pool
//! replaces a connection that fails it.

use std::borrow::Cow;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use deadpool::managed::{Hook, HookError};
use diesel::QueryResult;
use diesel::connection::{InstrumentationEvent, StrQueryHelper};
use diesel_async::pooled_connection::{AsyncDieselConnectionManager, PoolError};
use diesel_async::{AsyncConnection, AsyncPgConnection, SimpleAsyncConnection as _};

use super::PgTimeout;

/// A connection that was not checked out for this long is checked with a
/// round trip before the pool gives it out. Under load, connections come back
/// in milliseconds, so no checkout pays for it.
const IDLE_CHECK_AFTER: Duration = Duration::from_secs(1);

/// The statement of the idle check. Each connection already has this value
/// from its setup, so the check changes nothing. Query counters and capsule
/// replay skip it as housekeeping.
const IDLE_CHECK_SQL: &str = "SET CLIENT_ENCODING TO 'UTF8'";

/// Send `SET statement_timeout` ahead of the borrower's first statement. Does
/// not wait for the reply.
///
/// `None` sends `DEFAULT`, so the timeout of the role or the database applies.
/// `Some(0)` turns the timeout off.
///
/// The `SET` cannot fail on a live connection: the value is `DEFAULT` or an
/// integer in range. On a dead connection the borrower's first statement fails.
///
/// Generated repositories call it through `__private`. It is semver-exempt;
/// do not call it directly.
///
/// # Errors
///
/// Returns the database error when the connection is already closed.
#[doc(hidden)]
pub async fn set_session_timeout(
    conn: &mut AsyncPgConnection,
    timeout_ms: Option<u64>,
) -> QueryResult<()> {
    send_without_reply(conn, &session_timeout_sql(timeout_ms)).await
}

/// Each checkout sends this, so the text of the default is not formatted.
fn session_timeout_sql(timeout_ms: Option<u64>) -> Cow<'static, str> {
    match timeout_ms {
        None => Cow::Borrowed("SET statement_timeout = DEFAULT"),
        Some(_) => Cow::Owned(format!("SET statement_timeout = {}", PgTimeout(timeout_ms))),
    }
}

/// Put `sql` on the wire and return.
///
/// `batch_execute` queues its message on the first poll and only then waits.
/// tokio-postgres reads and drops the reply of a request whose future is
/// gone, so the reply never reaches a later statement.
///
/// Use it only for a statement that cannot fail on a live connection: its
/// error is lost, unless it aborts the transaction that it is in.
///
/// # Errors
///
/// Returns the database error when the connection is already closed.
pub(super) async fn send_without_reply<C>(conn: &mut C, sql: &str) -> QueryResult<()>
where
    C: AsyncConnection + Send,
{
    let answered = {
        let mut sent = std::pin::pin!(conn.batch_execute(sql));
        std::future::poll_fn(|cx| match sent.as_mut().poll(cx) {
            Poll::Ready(result) => Poll::Ready(Some(result)),
            Poll::Pending => Poll::Ready(None),
        })
        .await
    };
    if let Some(result) = answered {
        return result;
    }
    // The dropped future reported the start of the query and will not report
    // its end. An app's own instrumentation pairs the two.
    conn.instrumentation()
        .on_connection_event(InstrumentationEvent::finish_query(
            &StrQueryHelper::new(sql),
            None,
        ));
    Ok(())
}

/// The hook result for a connection that was in use a moment ago.
///
/// Zero-sized, so the box the pool needs does not allocate. Under load almost
/// every checkout takes this path.
struct NoCheckNeeded;

impl Future for NoCheckNeeded {
    type Output = Result<(), HookError<PoolError>>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        Poll::Ready(Ok(()))
    }
}

/// The `post_recycle` hook that checks a connection which was idle for
/// [`IDLE_CHECK_AFTER`].
///
/// The pool runs it after its own check, which drops a closed connection or
/// one with an open transaction. The hook waits up to `limit` for the reply:
/// a peer that vanished never sends one.
pub(super) fn idle_check_hook(
    limit: Duration,
) -> Hook<AsyncDieselConnectionManager<AsyncPgConnection>> {
    Hook::async_fn(move |conn: &mut AsyncPgConnection, metrics| {
        if metrics.last_used() < IDLE_CHECK_AFTER {
            return Box::pin(NoCheckNeeded);
        }
        Box::pin(async move {
            let failure =
                match tokio::time::timeout(limit, conn.batch_execute(IDLE_CHECK_SQL)).await {
                    Ok(Ok(())) => return Ok(()),
                    Ok(Err(error)) => error.to_string(),
                    Err(_) => format!("no reply in {limit:?}"),
                };
            tracing::debug!(%failure, "an idle database connection is dead; the pool replaces it");
            Err(HookError::message(format!(
                "idle connection check failed: {failure}"
            )))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::PG_TIMEOUT_MAX_MS;

    #[test]
    fn the_session_timeout_statement_keeps_its_text() {
        for (timeout_ms, value) in [
            (None, "DEFAULT".to_owned()),
            (Some(0), "0".to_owned()),
            (Some(5_000), "5000".to_owned()),
            (Some(u64::MAX), PG_TIMEOUT_MAX_MS.to_string()),
        ] {
            assert_eq!(
                session_timeout_sql(timeout_ms),
                format!("SET statement_timeout = {value}")
            );
        }
    }
}
