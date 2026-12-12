//! A draft the store keeps refusing: when a claimed draft's very first report is answered 409 ("isn't held with that
//! token"), claiming it again at once just repeats the refusal, a session id and a log line every second, for days
//! (2026-12-10 to 12-12: about 1,900 a hour, one draft). So the project waits before it claims again: 30 s after the
//! first refusal, doubling up to 15 minutes, and forgets it the moment a draft reports fine.
use std::time::{Duration, Instant};

const FIRST: Duration = Duration::from_secs(30);
const LONGEST: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
pub(super) struct DraftBackoff {
    refused: u32,
    until: Option<Instant>,
}

impl DraftBackoff {
    /// A claimed draft's report was refused as not held: wait longer than last time before claiming again.
    pub(super) fn refused(&mut self, now: Instant) {
        self.refused = self.refused.saturating_add(1);
        self.until = Some(now + self.wait());
    }

    /// A draft got through (or none was refused): claim at will again.
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    /// Whether the project must still wait before claiming a draft.
    pub(super) fn waiting(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }

    /// How many refusals in a row, for the words a person sees.
    pub(super) fn count(&self) -> u32 {
        self.refused
    }

    fn wait(&self) -> Duration {
        let doublings = self.refused.saturating_sub(1).min(5);
        (FIRST * 2u32.pow(doublings)).min(LONGEST)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_after_a_refusal_and_longer_each_time_up_to_fifteen_minutes() {
        let now = Instant::now();
        let mut b = DraftBackoff::default();
        assert!(!b.waiting(now));
        b.refused(now);
        assert!(b.waiting(now + Duration::from_secs(29)));
        assert!(!b.waiting(now + Duration::from_secs(31)));
        b.refused(now);
        assert!(b.waiting(now + Duration::from_secs(59)));
        for _ in 0..10 {
            b.refused(now);
        }
        assert!(b.waiting(now + Duration::from_secs(14 * 60)));
        assert!(!b.waiting(now + Duration::from_secs(16 * 60)));
        assert_eq!(b.count(), 12);
    }

    #[test]
    fn clearing_forgets_it() {
        let now = Instant::now();
        let mut b = DraftBackoff::default();
        b.refused(now);
        b.clear();
        assert!(!b.waiting(now));
        assert_eq!(b.count(), 0);
    }
}
