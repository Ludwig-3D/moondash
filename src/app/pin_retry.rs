use std::time::{Duration, Instant};

const FIRST_DELAY: Duration = Duration::from_secs(2);
const MAX_DELAY: Duration = Duration::from_secs(8 * 60 * 60);

#[derive(Default)]
pub(super) struct PinRetry {
    delay: Duration,
    deadline: Option<Instant>,
}

impl PinRetry {
    pub fn fail(&mut self, now: Instant) {
        self.delay = (self.delay * 2).clamp(FIRST_DELAY, MAX_DELAY);
        self.deadline = Some(now + self.delay);
    }

    pub fn remaining_seconds(&self, now: Instant) -> u64 {
        let remaining = self
            .deadline
            .map_or(Duration::ZERO, |until| until.saturating_duration_since(now));
        remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)
    }
}

pub(super) fn countdown(seconds: u64) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours == 0 {
        format!("{minutes}:{seconds:02}")
    } else {
        format!("{hours}:{minutes:02}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_double_to_eight_hours_and_expire_at_the_deadline() {
        let mut retry = PinRetry::default();
        let mut now = Instant::now();
        assert_eq!(retry.remaining_seconds(now), 0);
        for expected in [
            2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048, 4096, 8192, 16384, 28800, 28800,
        ] {
            retry.fail(now);
            assert_eq!(retry.remaining_seconds(now), expected);
            now += Duration::from_secs(expected);
            assert_eq!(retry.remaining_seconds(now - Duration::from_millis(1)), 1);
            assert_eq!(retry.remaining_seconds(now), 0);
        }
        assert_eq!(countdown(28800), "8:00:00");
        assert_eq!(countdown(65), "1:05");
    }
}
