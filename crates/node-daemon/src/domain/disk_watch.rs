//! Poll more often as free space approaches the node's critical floor.
use std::time::Duration;

/// Leave room for a sudden 2 GiB/s write burst even after a quiet period.
/// If the measured drain is faster, check at least four times within the
/// projected time to the floor. Bound polling cost when close to the floor.
pub(crate) fn interval(
    free_mb: Option<u64>,
    floor_mb: u64,
    previous: Option<(u64, Duration)>,
) -> Duration {
    let Some(free) = free_mb else {
        return Duration::from_secs(2);
    };
    let remaining = free.saturating_sub(floor_mb) as f64;
    let mut seconds = remaining / 2048.0;
    if let Some((before, elapsed)) = previous {
        let spent = before.saturating_sub(free);
        if spent > 0 {
            seconds = seconds.min(remaining * elapsed.as_secs_f64() / (4.0 * spent as f64));
        }
    }
    Duration::from_secs_f64(seconds.clamp(0.25, 30.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_disk_backs_off_and_low_space_accelerates() {
        for (headroom, millis) in [
            (72000, 30000),
            (16384, 8000),
            (4096, 2000),
            (1024, 500),
            (0, 250),
        ] {
            let free = headroom + 1024;
            assert_eq!(
                interval(Some(free), 1024, Some((free, Duration::from_secs(10)))),
                Duration::from_millis(millis)
            );
        }
        assert_eq!(interval(None, 1024, None), Duration::from_secs(2));
    }

    #[test]
    fn fast_drain_shortens_the_next_wait() {
        // 8 GiB written in 2 seconds, 16 GiB until the floor.
        let delay = interval(
            Some(17 * 1024),
            1024,
            Some((25 * 1024, Duration::from_secs(2))),
        );
        assert_eq!(delay, Duration::from_secs(1));
        assert_eq!(
            interval(Some(17 * 1024), 1024, Some((1024, delay))),
            Duration::from_secs(8)
        );
    }

    #[test]
    fn simulated_burst_is_detected_before_exhaustion() {
        for rate in [128., 512., 1024., 2048.] {
            let mut free = 72. * 1024.;
            let mut previous = None;
            while free >= 1024. {
                let delay = interval(Some(free as u64), 1024, previous);
                previous = Some((free as u64, delay));
                free -= rate * delay.as_secs_f64();
            }
            assert!(free > 0., "rate {rate} MiB/s");
        }
    }
}
