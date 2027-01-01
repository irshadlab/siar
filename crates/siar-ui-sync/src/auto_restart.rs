//! Finish joining an account without making the person find a button.
//!
//! A device that joins an account is handed the account's id on disk, but the *running* core keeps
//! the id it started with until it restarts (swapping it live would also have to rewrite group
//! credentials, and contacts already know this device under the old id). So the window does for
//! the person what "Restart now" would: once, shortly after the join completes.
//!
//! Deliberately conservative: it waits a [`grace`](auto_restart_once) period and checks again (a
//! brief flicker must not restart anything, and the person gets to read the confirmation), it
//! runs **at most once per window**, and a failure is reported, not retried — a restart that keeps
//! failing must never become a restart loop. The manual button stays as the fallback.

use std::future::Future;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::restart::RestartError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoRestart {
    /// The restart ran and the daemon is back.
    Restarted,
    /// The restart was attempted and failed; not retried (the manual button remains).
    Failed(RestartError),
    /// The window closed first.
    Cancelled,
}

/// Wait until `needed()` is true, hold for `grace`, and if it is still true run `restart` once.
pub async fn auto_restart_once<N, R, Fut>(
    mut needed: N,
    grace: Duration,
    poll_every: Duration,
    stop: &CancellationToken,
    restart: R,
) -> AutoRestart
where
    N: FnMut() -> bool,
    R: FnOnce() -> Fut,
    Fut: Future<Output = Result<(), RestartError>>,
{
    loop {
        if !needed() {
            tokio::select! {
                () = stop.cancelled() => return AutoRestart::Cancelled,
                () = tokio::time::sleep(poll_every) => continue,
            }
        }
        tokio::select! {
            () = stop.cancelled() => return AutoRestart::Cancelled,
            () = tokio::time::sleep(grace) => {}
        }
        if !needed() {
            continue; // it went away again: not a join to finish after all
        }
        return match restart().await {
            Ok(()) => AutoRestart::Restarted,
            Err(e) => AutoRestart::Failed(e),
        };
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[tokio::test]
    async fn restarts_exactly_once_after_the_need_appears_and_holds() {
        let need = Arc::new(AtomicBool::new(false));
        let runs = Arc::new(AtomicUsize::new(0));
        let (n, r) = (need.clone(), runs.clone());
        let task = tokio::spawn(async move {
            auto_restart_once(
                move || n.load(Ordering::SeqCst),
                MS(30),
                MS(5),
                &CancellationToken::new(),
                || async move {
                    r.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
        });
        tokio::time::sleep(MS(40)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 0, "nothing to finish yet");
        need.store(true, Ordering::SeqCst);
        assert_eq!(task.await.unwrap(), AutoRestart::Restarted);
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_flicker_shorter_than_the_grace_period_restarts_nothing() {
        let need = Arc::new(AtomicBool::new(true));
        let runs = Arc::new(AtomicUsize::new(0));
        let (n, r, stop) = (need.clone(), runs.clone(), CancellationToken::new());
        let stop2 = stop.clone();
        let task = tokio::spawn(async move {
            auto_restart_once(
                move || n.load(Ordering::SeqCst),
                MS(60),
                MS(5),
                &stop2,
                || async move {
                    r.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
        });
        tokio::time::sleep(MS(15)).await;
        need.store(false, Ordering::SeqCst); // gone again inside the grace period
        tokio::time::sleep(MS(120)).await;
        stop.cancel();
        assert_eq!(task.await.unwrap(), AutoRestart::Cancelled);
        assert_eq!(runs.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_failed_restart_is_reported_once_and_never_retried() {
        let runs = Arc::new(AtomicUsize::new(0));
        let r = runs.clone();
        let out = auto_restart_once(
            || true,
            MS(5),
            MS(5),
            &CancellationToken::new(),
            || async move {
                r.fetch_add(1, Ordering::SeqCst);
                Err(RestartError::DidNotStop)
            },
        )
        .await;
        assert_eq!(out, AutoRestart::Failed(RestartError::DidNotStop));
        tokio::time::sleep(MS(40)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1, "no restart loop");
    }

    #[tokio::test]
    async fn closing_the_window_cancels_the_wait() {
        let stop = CancellationToken::new();
        stop.cancel();
        let out = auto_restart_once(|| true, MS(1000), MS(5), &stop, || async { Ok(()) }).await;
        assert_eq!(out, AutoRestart::Cancelled);
    }
}
