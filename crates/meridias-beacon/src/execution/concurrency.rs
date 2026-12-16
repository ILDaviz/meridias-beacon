//! Zero-dependency same-task bounded concurrency combinators.
//!
//! Unlike `tokio::spawn` / `JoinSet`, these helpers poll multiple futures concurrently
//! **inside the current Tokio task**, preserving `tokio::task_local!` scopes such as
//! `laravel::context::Context` and `CURRENT_EVENT_BUS` with zero task-spawn overhead
//! and `#![forbid(unsafe_code)]`.

#[cfg(any(feature = "database", feature = "subscriptions"))]
use std::future::{Future, poll_fn};
#[cfg(any(feature = "database", feature = "subscriptions"))]
use std::pin::Pin;
#[cfg(any(feature = "database", feature = "subscriptions"))]
use std::task::Poll;

/// Returns `true` when the active database connection is a multi-connection networked pool
/// (PostgreSQL / MySQL with `max_connections > 1`) where issuing concurrent read queries
/// within a single request reduces round-trip latency without risking single-connection
/// SQLite `:memory:` / pinned-pool exhaustion.
#[cfg(all(feature = "database", feature = "subscriptions"))]
pub(crate) async fn can_parallelize_db_queries(conn_name: Option<&str>) -> bool {
    if laravel::context::Context::current().is_none() {
        return false;
    }
    let Ok(db) = laravel::resolve::<laravel::db::DatabaseManager>().await else {
        return false;
    };
    let conn = match conn_name {
        Some(name) => db.connection(name),
        None => db.default_connection(),
    };
    let Ok(conn) = conn else {
        return false;
    };
    let driver = conn.driver_name();
    let is_network_db = driver.eq_ignore_ascii_case("postgres")
        || driver.eq_ignore_ascii_case("postgresql")
        || driver.eq_ignore_ascii_case("mysql")
        || driver.eq_ignore_ascii_case("mariadb");
    is_network_db && conn.configuration().max_connections > 1
}

/// Polls `futures` concurrently on the current task (up to `max_concurrency` in flight),
/// returning their outputs in the exact original input order.
#[cfg(feature = "subscriptions")]
pub(crate) async fn join_all_bounded<'a, T, F>(
    futures: Vec<F>,
    max_concurrency: usize,
) -> Vec<T>
where
    F: Future<Output = T> + 'a,
{
    let total = futures.len();
    if total == 0 {
        return Vec::new();
    }
    if total == 1 {
        let mut iter = futures.into_iter();
        return vec![iter.next().expect("non-empty futures").await];
    }

    let limit = max_concurrency.max(1).min(total);
    let mut pending = futures.into_iter().enumerate();
    let mut active: Vec<(usize, Pin<Box<F>>)> = Vec::with_capacity(limit);
    for _ in 0..limit {
        if let Some((idx, fut)) = pending.next() {
            active.push((idx, Box::pin(fut)));
        }
    }

    let mut results: Vec<Option<T>> = (0..total).map(|_| None).collect();

    poll_fn(|cx| {
        let mut i = 0;
        while i < active.len() {
            match active[i].1.as_mut().poll(cx) {
                Poll::Ready(val) => {
                    let (idx, _) = active.swap_remove(i);
                    results[idx] = Some(val);
                    if let Some((next_idx, next_fut)) = pending.next() {
                        active.push((next_idx, Box::pin(next_fut)));
                    }
                }
                Poll::Pending => {
                    i += 1;
                }
            }
        }
        if active.is_empty() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;

    results
        .into_iter()
        .map(|opt| opt.expect("every future completed"))
        .collect()
}

/// Polls fallible `futures` concurrently on the current task (up to `max_concurrency` in flight),
/// returning all `Ok` outputs in input order or the first error encountered.
#[cfg(feature = "database")]
pub(crate) async fn try_join_all_bounded<'a, T, E, F>(
    futures: Vec<F>,
    max_concurrency: usize,
) -> Result<Vec<T>, E>
where
    F: Future<Output = Result<T, E>> + 'a,
{
    let total = futures.len();
    if total == 0 {
        return Ok(Vec::new());
    }
    if total == 1 {
        let mut iter = futures.into_iter();
        return Ok(vec![iter.next().expect("non-empty futures").await?]);
    }

    let limit = max_concurrency.max(1).min(total);
    let mut pending = futures.into_iter().enumerate();
    let mut active: Vec<(usize, Pin<Box<F>>)> = Vec::with_capacity(limit);
    for _ in 0..limit {
        if let Some((idx, fut)) = pending.next() {
            active.push((idx, Box::pin(fut)));
        }
    }

    let mut results: Vec<Option<T>> = (0..total).map(|_| None).collect();
    let mut first_err: Option<E> = None;

    poll_fn(|cx| {
        let mut i = 0;
        while i < active.len() {
            match active[i].1.as_mut().poll(cx) {
                Poll::Ready(Ok(val)) => {
                    let (idx, _) = active.swap_remove(i);
                    results[idx] = Some(val);
                    if let Some((next_idx, next_fut)) = pending.next() {
                        active.push((next_idx, Box::pin(next_fut)));
                    }
                }
                Poll::Ready(Err(err)) => {
                    first_err = Some(err);
                    active.clear();
                    return Poll::Ready(());
                }
                Poll::Pending => {
                    i += 1;
                }
            }
        }
        if active.is_empty() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;

    if let Some(err) = first_err {
        return Err(err);
    }

    Ok(results
        .into_iter()
        .map(|opt| opt.expect("every future completed"))
        .collect())
}
