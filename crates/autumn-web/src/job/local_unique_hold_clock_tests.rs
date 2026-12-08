use super::{JobUniquenessWindow, LocalJobCoordination};
use crate::time::{TickingClock, Timestamp};
use std::sync::Arc;
use std::time::Duration;

/// The `unique_for` window must expire on the clock the runtime was built
/// with, so a `#[sim_test]` can cross it with `Sim::advance` instead of
/// waiting out real time (issue #1797).
///
/// This is the assertion that pins the TTL to the seam: before the
/// migration the hold's `expires_at` came from `std::time::Instant::now()`,
/// which no injected clock — and no paused tokio runtime — can move.
#[test]
fn unique_hold_ttl_expires_on_the_injected_clock() {
    let epoch = "2020-01-01T00:00:00Z".parse::<Timestamp>().unwrap();
    let clock = TickingClock::starting_at(epoch);
    let coordination = LocalJobCoordination::with_clock(Arc::new(clock.clone()));
    let window = JobUniquenessWindow::TtlMs(300_000); // five minutes

    assert!(
        coordination.try_acquire_unique("probe", "k", "job-1", window),
        "the first acquire takes the hold"
    );
    assert!(
        !coordination.try_acquire_unique("probe", "k", "job-2", window),
        "a second acquire inside the window must coalesce"
    );

    // Four virtual minutes: inside the window, and the machine clock has not moved.
    clock.advance(Duration::from_secs(240));
    assert!(
        !coordination.try_acquire_unique("probe", "k", "job-3", window),
        "the window must not expire early"
    );

    // Past five minutes of VIRTUAL time. Nothing here sleeps.
    clock.advance(Duration::from_secs(120));
    assert!(
        coordination.try_acquire_unique("probe", "k", "job-4", window),
        "the hold must expire once the injected clock crosses the TTL"
    );
}

/// Two coordinations on identically-driven clocks must agree exactly — the
/// reproducibility half of the same property.
#[test]
fn unique_hold_expiry_is_reproducible_across_identical_clocks() {
    let epoch = "2020-01-01T00:00:00Z".parse::<Timestamp>().unwrap();
    let window = JobUniquenessWindow::TtlMs(1_000);
    let outcome = |steps: &[u64]| {
        let clock = TickingClock::starting_at(epoch);
        let coordination = LocalJobCoordination::with_clock(Arc::new(clock.clone()));
        let mut seen = Vec::new();
        seen.push(coordination.try_acquire_unique("p", "k", "a", window));
        for step in steps {
            clock.advance(Duration::from_millis(*step));
            seen.push(coordination.try_acquire_unique("p", "k", "b", window));
        }
        seen
    };
    let steps = [200, 300, 600, 100];
    assert_eq!(outcome(&steps), outcome(&steps));
    assert_eq!(outcome(&steps), vec![true, false, false, true, false]);
}
