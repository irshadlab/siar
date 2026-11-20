//! "Restart now": the window asks its background service to shut down, waits
//! until it has really gone, starts it again and returns. The sync loop
//! (`client::run_remote`) reconnects on its own and takes a fresh snapshot, so
//! this only has to get a new daemon running.
//!
//! The daemon decides whether this window may do that: it needs an `Admin`
//! session, which a same-user local peer gets by default but a locked-down
//! `max_role` withholds. In that case the person gets a plain message rather
//! than a half-done restart.

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use siar_runtime::ipc::IpcClient;
use siar_runtime::protocol::{Command, Role};
use siar_runtime::CommandId;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RestartError {
    #[error("Siar’s background service doesn’t let this window restart it. Close Siar completely and open it again.")]
    NotPermitted,
    #[error("The background service didn’t stop. Close Siar completely and open it again.")]
    DidNotStop,
    #[error("{0}")]
    CouldNotStart(String),
}

const STOP_DEADLINE: Duration = Duration::from_secs(15);
const PROBE_EVERY: Duration = Duration::from_millis(100);

/// Polls until `still_up` reports the daemon gone, or `deadline` passes.
/// Returns whether it went away.
pub(crate) async fn wait_until_gone<P, Fut>(
    mut still_up: P,
    deadline: Duration,
    every: Duration,
) -> bool
where
    P: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let end = tokio::time::Instant::now() + deadline;
    loop {
        if !still_up().await {
            return true;
        }
        if tokio::time::Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(every).await;
    }
}

/// Shut the daemon at `socket` down gracefully, wait for it to exit, then run
/// `start` (the caller's "reach or spawn the daemon", e.g. `ensure_daemon`).
pub async fn restart_daemon<S, Fut>(socket: &Path, start: S) -> Result<(), RestartError>
where
    S: FnOnce() -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let mut admin = IpcClient::connect_local(socket, Role::Admin, "window-restart")
        .await
        .map_err(|_| RestartError::NotPermitted)?;
    if admin.role < Role::Admin {
        return Err(RestartError::NotPermitted);
    }
    // The connection may close before a reply arrives because the daemon is
    // already stopping; what matters is whether it actually stops, checked below.
    let _ = admin.command(CommandId(rand_id()), Command::Shutdown).await;
    drop(admin);

    let gone = wait_until_gone(
        || async {
            tokio::time::timeout(
                Duration::from_millis(500),
                IpcClient::connect_local(socket, Role::Observer, "window-restart-probe"),
            )
            .await
            .is_ok_and(|r| r.is_ok())
        },
        STOP_DEADLINE,
        PROBE_EVERY,
    )
    .await;
    if !gone {
        return Err(RestartError::DidNotStop);
    }
    start().await.map_err(RestartError::CouldNotStart)
}

fn rand_id() -> u128 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(1);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    (t << 20)
        ^ u128::from(N.fetch_add(1, Ordering::Relaxed))
        ^ (u128::from(std::process::id()) << 100)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[tokio::test]
    async fn waits_while_up_and_returns_true_as_soon_as_it_is_gone() {
        let probes = Arc::new(AtomicUsize::new(0));
        let p = probes.clone();
        let gone = wait_until_gone(
            move || {
                let n = p.fetch_add(1, Ordering::SeqCst);
                async move { n < 3 } // up for three probes, then gone
            },
            Duration::from_secs(5),
            Duration::from_millis(1),
        )
        .await;
        assert!(gone);
        assert_eq!(probes.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn gives_up_after_the_deadline_if_it_never_stops() {
        let gone = wait_until_gone(
            || async { true },
            Duration::from_millis(30),
            Duration::from_millis(5),
        )
        .await;
        assert!(!gone);
    }

    #[tokio::test]
    async fn no_daemon_listening_means_not_permitted_and_start_is_never_called() {
        let socket =
            std::env::temp_dir().join(format!("siar-restart-none-{}.sock", std::process::id()));
        let started = Arc::new(AtomicUsize::new(0));
        let s = started.clone();
        let err = restart_daemon(&socket, move || async move {
            s.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap_err();
        assert_eq!(err, RestartError::NotPermitted);
        assert_eq!(started.load(Ordering::SeqCst), 0);
    }
}
