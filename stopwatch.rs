use std::time::{Duration, Instant};

pub const LIMIT: Duration = Duration::from_secs(99 * 60 * 60 + 59 * 60 + 59);

#[derive(Default)]
pub struct Stopwatch {
    accumulated: Duration,
    start: Option<Instant>,
}

impl Stopwatch {
    pub fn elapsed(&self, now: Instant) -> Duration {
        let interval = self
            .start
            .map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
        self.accumulated.saturating_add(interval).min(LIMIT)
    }

    pub fn start(&mut self, now: Instant) -> bool {
        if self.start.is_some() || self.accumulated == LIMIT {
            return false;
        }
        self.start = Some(now);
        true
    }

    pub fn pause(&mut self, now: Instant) {
        self.accumulated = self.elapsed(now);
        self.start = None;
    }

    pub fn is_running(&self, now: Instant) -> bool {
        self.start.is_some() && self.elapsed(now) < LIMIT
    }

    // Each deadline is anchored to the start, even if the previous frame was late.
    pub fn next_deadline(&mut self, now: Instant) -> Option<Instant> {
        let start = self.start?;
        let elapsed = self.elapsed(now);
        if elapsed == LIMIT {
            self.pause(now);
            return None;
        }
        Some(start + (Duration::from_secs(elapsed.as_secs() + 1) - self.accumulated))
    }
}

pub fn format_time(elapsed: Duration) -> String {
    let seconds = elapsed.min(LIMIT).as_secs();
    if seconds < 100 * 60 {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    } else {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Duration as D;

    #[test]
    fn minute_and_limit() {
        for (seconds, expected) in [
            (0, "00:00"),
            (59, "00:59"),
            (60, "01:00"),
            (5999, "99:59"),
            (6000, "1:40:00"),
            (86399, "23:59:59"),
            (86400, "24:00:00"),
            (359999, "99:59:59"),
            (360000, "99:59:59"),
        ] {
            assert_eq!(format_time(D::from_secs(seconds)), expected);
        }
    }

    #[test]
    fn pause_retains_fraction_and_excludes_idle_time() {
        let t = Instant::now();
        let mut s = Stopwatch::default();
        assert!(s.start(t));
        assert!(!s.start(t + D::from_millis(500)));
        s.pause(t + D::from_micros(999_900));
        let resume = t + D::from_secs(400);
        assert_eq!(s.next_deadline(resume), None);
        assert!(s.start(resume));
        assert_eq!(s.next_deadline(resume), Some(resume + D::from_micros(100)));
        assert_eq!(s.elapsed(resume + D::from_micros(100)), D::from_secs(1));
    }

    #[test]
    fn delayed_wakeups_do_not_accumulate() {
        let t = Instant::now();
        let mut s = Stopwatch::default();
        s.start(t);
        for second in (0..5999).step_by(7) {
            let now = t + D::from_millis(second * 1000 + 743);
            assert_eq!(s.elapsed(now).as_secs(), second);
            assert_eq!(s.next_deadline(now), Some(t + D::from_secs(second + 1)));
        }
    }

    #[test]
    fn limit_holds_until_reset_even_after_long_stall() {
        let t = Instant::now();
        let mut s = Stopwatch::default();
        s.start(t);
        assert!(s.is_running(t + LIMIT - D::from_nanos(1)));
        assert!(!s.is_running(t + LIMIT));
        let now = t + LIMIT + D::from_secs(9000);
        assert_eq!(s.next_deadline(now), None);
        assert!(!s.start(now));
        assert_eq!(s.elapsed(now), LIMIT);
        s = Stopwatch::default();
        assert!(s.start(now));
        assert_eq!(s.elapsed(now), D::ZERO);
    }
}
