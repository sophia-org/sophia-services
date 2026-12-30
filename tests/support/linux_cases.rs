#![cfg(target_os = "linux")]
use super::{cpu, facts};
#[test]
fn storage_wait_is_idle_and_guest_time_is_not_counted_twice() {
    let old = cpu("cpu 1 2 3 4 5 6 7 8 9 10").unwrap();
    let new = cpu("cpu 2 3 4 5 6 7 8 9 12 15").unwrap();
    assert_eq!(new.delta(old), Some((6, 2)));
    assert_eq!(old.delta(new), None);
    assert!(cpu("cpu 1 2 3").is_none());
}
#[test]
fn memory_uses_available_and_zero_swap_is_present() {
    let f = facts(
        "cpu 0\ncpu0 0\ncpu7 1\n",
        "MemTotal: 40 kB\nMemAvailable: 14 kB\nMemFree: 1 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n",
    );
    assert_eq!(f.logical_cpus, Some(2));
    assert_eq!(f.memory.unwrap().used_bytes, 26 * 1024);
    assert_eq!(f.swap.unwrap().total_bytes, 0);
    assert_eq!(
        facts("", "MemTotal: 1 kB\nMemAvailable: 4 kB\n").memory,
        None
    );
    assert_eq!(facts("", "").swap, None);
}
