//! Every connection starts on a relay and moves to a direct path once hole
//! punching succeeds, so the route at connect time says little: the logs
//! must show when it changes, and where each viewer stands now and then.

use std::time::{Duration, Instant};

use janjinha_core::route::{Route, RouteLog, RouteReport};

fn secs(value: u64) -> Duration {
    Duration::from_secs(value)
}

#[test]
fn a_switch_from_relay_to_direct_is_reported_when_it_happens() {
    let t0 = Instant::now();
    let mut log = RouteLog::new(t0, Route::Relay);

    assert_eq!(log.observe(t0 + secs(1), Route::Relay), None);
    assert_eq!(
        log.observe(t0 + secs(2), Route::Direct),
        Some(RouteReport::Switched {
            from: Route::Relay,
            to: Route::Direct,
        })
    );
    assert_eq!(log.observe(t0 + secs(3), Route::Direct), None);
}

#[test]
fn a_route_that_does_not_change_is_reported_every_30_s() {
    let t0 = Instant::now();
    let mut log = RouteLog::new(t0, Route::Direct);

    let reports: Vec<_> = (1..=61)
        .filter_map(|s| log.observe(t0 + secs(s), Route::Direct).map(|report| (s, report)))
        .collect();

    assert_eq!(
        reports,
        [(30, RouteReport::Still(Route::Direct)), (60, RouteReport::Still(Route::Direct))]
    );
}
