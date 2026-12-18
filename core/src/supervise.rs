//! Task supervision + liveness beacons (Milestone 0, exits-first plan; closes
//! STATUS.md "Next steps #4" and makes the DEPLOYMENT.md uptime monitor honest).
//!
//! Phase 1's long-lived background tasks were detached `tokio::spawn`s: if one
//! panicked or exited, the process kept serving `/health` as a bare `"ok"` with
//! nothing running behind it ("green but dead"). For an execution system an
//! unsupervised position manager is how money gets stranded, so this is a hard
//! prerequisite, not a nice-to-have.
//!
//! Two mechanisms:
//!
//! * **[`spawn_supervised`]** runs a task and *restarts* it (with exponential
//!   backoff, reset once it has run healthily) if it exits or panics.
//! * A **[`Heartbeat`]** the task pulses to prove it's making progress, read
//!   back through a [`HealthProbe`]. `/health` turns the set of probes into a
//!   per-task staleness report instead of a fixed string.
//!
//! Restart handles *death*; the heartbeat handles *hang* (a task that is still
//! "running" but wedged on a dead socket stops beating, and `/health` goes
//! degraded even though the supervisor sees nothing to restart).

use std::future::Future;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

const INITIAL_BACKOFF: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// A run lasting at least this long is considered "healthy" — its next restart
/// resets the backoff to the floor rather than continuing to escalate.
const HEALTHY_RUN: Duration = Duration::from_secs(60);

/// A liveness beacon a supervised task pulses to prove it is making progress.
/// Cheap to clone; a pulse is a single atomic write to a watch channel.
#[derive(Clone)]
pub struct Heartbeat {
    tx: watch::Sender<Instant>,
}

impl Heartbeat {
    /// Record "alive, now". Call this each time the task completes a unit of
    /// work (a loop iteration, a processed message, a scheduler tick).
    pub fn beat(&self) {
        // `send_replace` never fails even if all receivers dropped — we still
        // want to keep the latest instant for a probe that reconnects later.
        let _ = self.tx.send_replace(Instant::now());
    }
}

/// Read side of a task's heartbeat, plus the threshold beyond which it counts as
/// unhealthy. Held by the server and inspected on every `/health` request.
#[derive(Clone)]
pub struct HealthProbe {
    name: &'static str,
    rx: watch::Receiver<Instant>,
    staleness_threshold: Duration,
}

impl HealthProbe {
    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn threshold(&self) -> Duration {
        self.staleness_threshold
    }

    /// How long since the task last beat.
    pub fn last_beat_age(&self) -> Duration {
        self.rx.borrow().elapsed()
    }

    /// Healthy iff it has beat within its threshold.
    pub fn is_healthy(&self) -> bool {
        self.last_beat_age() <= self.staleness_threshold
    }
}

/// Spawn `task` under supervision and return a [`HealthProbe`] for it.
///
/// `task` is a factory (`Fn`, so it can be called again on restart) that takes a
/// [`Heartbeat`] and returns the future to run. If that future returns or
/// panics, the supervisor logs it and restarts after a backoff that doubles up
/// to [`MAX_BACKOFF`] and resets once a run has lasted [`HEALTHY_RUN`].
///
/// `staleness_threshold` should comfortably exceed the task's natural beat
/// interval (e.g. a 60s scheduler tick → ~180s threshold), so normal operation
/// never reads as degraded.
pub fn spawn_supervised<F, Fut>(
    name: &'static str,
    staleness_threshold: Duration,
    task: F,
) -> HealthProbe
where
    F: Fn(Heartbeat) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = watch::channel(Instant::now());
    let hb = Heartbeat { tx };
    let probe = HealthProbe {
        name,
        rx,
        staleness_threshold,
    };

    tokio::spawn(async move {
        let mut backoff = INITIAL_BACKOFF;
        loop {
            hb.beat(); // starting/restarting counts as alive
            let started = Instant::now();
            // Run the task on its own JoinHandle so a panic surfaces as a
            // JoinError here (a restart) rather than tearing down the supervisor.
            let handle = tokio::spawn(task(hb.clone()));
            match handle.await {
                Ok(()) => tracing::error!(task = name, "supervised task exited; restarting"),
                Err(e) if e.is_panic() => {
                    tracing::error!(task = name, "supervised task panicked; restarting")
                }
                Err(_) => tracing::error!(task = name, "supervised task cancelled; restarting"),
            }
            // A task that ran a healthy while before dying earns a fast restart;
            // a crash-loop backs off.
            if started.elapsed() >= HEALTHY_RUN {
                backoff = INITIAL_BACKOFF;
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    });

    probe
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    #[tokio::test]
    async fn restarts_a_task_that_keeps_exiting() {
        let starts = Arc::new(AtomicU64::new(0));
        let s = starts.clone();
        let _probe = spawn_supervised("test_exit", Duration::from_secs(10), move |_hb| {
            let s = s.clone();
            async move {
                s.fetch_add(1, Ordering::SeqCst);
                // exit immediately → supervisor should restart
            }
        });
        // INITIAL_BACKOFF is 500ms; ~1.2s should see at least the initial start
        // plus one restart.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(
            starts.load(Ordering::SeqCst) >= 2,
            "expected >=2 starts, got {}",
            starts.load(Ordering::SeqCst)
        );
    }

    #[tokio::test]
    async fn restarts_a_task_that_panics() {
        let starts = Arc::new(AtomicU64::new(0));
        let s = starts.clone();
        let _probe = spawn_supervised("test_panic", Duration::from_secs(10), move |_hb| {
            let s = s.clone();
            async move {
                s.fetch_add(1, Ordering::SeqCst);
                panic!("boom");
            }
        });
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(
            starts.load(Ordering::SeqCst) >= 2,
            "a panicking task must be restarted, got {} starts",
            starts.load(Ordering::SeqCst)
        );
    }

    #[tokio::test]
    async fn probe_reports_healthy_while_beating_and_stale_when_quiet() {
        // Task beats once, then sleeps well past the tiny threshold.
        let probe = spawn_supervised("test_beat", Duration::from_millis(50), |hb| async move {
            hb.beat();
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        // Immediately after the beat it should be healthy.
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(probe.is_healthy(), "should be healthy right after a beat");
        // After the threshold elapses with no further beat, it goes stale.
        tokio::time::sleep(Duration::from_millis(90)).await;
        assert!(
            !probe.is_healthy(),
            "should be stale after threshold with no beat"
        );
    }
}
