#![cfg(test)]
//! 计时器与轮询节奏的测试：从 `daemon/tests.rs` 拆出，保持该文件的 size 基线。

use super::*;

/// The loop waits for the nearest timer and never longer than one poll
/// tick: that bound is what keeps shutdown and plugin stdio serviced.
#[test]
fn next_wait_shrinks_for_the_nearest_timer_and_never_exceeds_the_poll_tick() {
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(
        Registry::with_builtin(&crate::platform::limits::test_default()),
        receiver,
        None,
    );
    daemon.host.rescan_interval_ms = 5_000;
    daemon.host.next_rescan_ms = 5_000;
    daemon.host.temp_cleanup_interval_ms = 60_000;
    daemon.host.next_temp_cleanup_ms = 60_000;

    assert_eq!(
        daemon.host.next_wait(now()),
        crate::supervise::ops::host::POLL_WAIT,
        "no timer inside the tick"
    );

    daemon.host.next_rescan_ms = 20;
    assert_eq!(daemon.host.next_wait(now()), Duration::from_millis(20));

    daemon.host.rescan_interval_ms = 0;
    daemon.host.next_rescan_ms = 0;
    assert_eq!(
        daemon.host.next_wait(now()),
        crate::supervise::ops::host::POLL_WAIT,
        "0 disables the timer"
    );
}

/// A due timer is re-armed exactly one interval ahead, so a late tick does
/// not fire the same timer twice.
#[test]
fn tick_rearms_a_due_rescan_timer_without_double_firing() {
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(
        Registry::with_builtin(&crate::platform::limits::test_default()),
        receiver,
        None,
    );
    daemon.host.rescan_interval_ms = 5_000;
    daemon.host.next_rescan_ms = 5_000;
    daemon.host.temp_cleanup_interval_ms = 0;
    daemon.host.next_temp_cleanup_ms = 0;

    daemon.host.tick(Now::at(4_999, 0));
    assert_eq!(daemon.host.next_rescan_ms, 5_000, "not due yet");

    daemon.host.tick(Now::at(5_000, 0));
    assert_eq!(
        daemon.host.next_rescan_ms, 10_000,
        "due: re-armed one interval ahead"
    );
}

/// The temp cleanup cadence is the loop's other timer; a tick past its
/// deadline re-arms it from the tick's own `now`.
#[test]
fn tick_rearms_the_temp_cleanup_timer_from_its_own_now() {
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(
        Registry::with_builtin(&crate::platform::limits::test_default()),
        receiver,
        None,
    );
    daemon.host.rescan_interval_ms = 0;
    daemon.host.next_rescan_ms = 0;
    daemon.host.temp_cleanup_interval_ms = 1_000;
    daemon.host.next_temp_cleanup_ms = 0;

    daemon.host.tick(Now::at(500, 0));
    assert_eq!(
        daemon.host.next_temp_cleanup_ms, 1_500,
        "re-armed from the tick's now, not from a second clock read"
    );
}
