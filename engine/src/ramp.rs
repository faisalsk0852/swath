//! Measuring speed, and what follows from it: more connections or not, and the time left.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub const TICK: Duration = Duration::from_millis(100);
const SECOND: Duration = Duration::from_secs(1);
/// Twice as long after each look that changed nothing.
const PATIENCE: Duration = Duration::from_secs(15);

/// How many connections to use: so many to begin with, and twice as many each time that was worth it.
pub struct Ramp {
    pub target: usize,
    /// The target before the last step, and the speed it brought.
    before: usize,
    base: u64,
    /// `base` covers a whole second. The first moments of a connection are often faster than the rest.
    sure: bool,
    /// Since when all connections of this step bring data.
    flowing: Option<Instant>,
    /// Since when the last step has been judged.
    settled: Option<Instant>,
    /// When settled for this long, try one step more.
    patience: Duration,
    /// Since when the speed differs from the one it settled at.
    other: Option<Instant>,
    limited: bool,
    /// The target before `fewer`.
    full: usize,
}

impl Default for Ramp {
    fn default() -> Self {
        Ramp {
            target: 1,
            before: 1,
            base: 0,
            sure: false,
            flowing: None,
            settled: None,
            patience: PATIENCE,
            other: None,
            limited: false,
            full: 0,
        }
    }
}

impl Ramp {
    /// Begins with so many at once.
    pub fn from(target: usize) -> Ramp {
        Ramp { target, ..Default::default() }
    }

    /// More than this many are of no use.
    pub fn enough(&self) -> usize {
        if self.settled.is_some() { self.target } else { usize::MAX }
    }

    /// So many are enough to fill the limit, and each one more has a buffer that fills beyond it.
    pub fn fewer(&mut self, target: usize, base: u64, now: Instant) {
        self.full = self.full.max(self.target);
        (self.before, self.target) = (target, target);
        (self.base, self.sure, self.patience) = (base, true, PATIENCE);
        (self.flowing, self.settled, self.other) = (None, Some(now), None);
    }

    /// The limit went up: some of those that `fewer` took away.
    pub fn again(&mut self, target: usize, speed: u64) {
        let target = target.min(self.full);
        if target > self.target {
            self.go(target, speed, false);
        }
    }

    /// Takes what there is now as the base and goes to `target` connections.
    fn go(&mut self, target: usize, base: u64, sure: bool) {
        (self.before, self.target) = (self.target, target);
        (self.base, self.sure) = (base, sure);
        (self.flowing, self.settled, self.other) = (None, None, None);
    }

    pub fn step(&mut self, flowing: usize, total: &Rate, most: usize, limited: bool) {
        let (now, speed) = (total.last().0, total.over(SECOND));
        let more = (self.target * 2).min(most.max(self.target));
        if self.limited && !limited {
            // What was too much under the limit may be worth it now.
            self.go(self.target.max(self.full), speed, false);
            self.full = 0;
        }
        self.limited = limited;
        if let Some(since) = self.settled {
            // Some servers slow connections down after a while, others speed up. A new speed
            // that stays means that the last answer no longer holds.
            let other = speed * 10 < self.base * 7 || speed * 10 >= self.base * 11;
            self.other = self.other.or(Some(now)).filter(|_| other);
            if self.other.is_some_and(|w| now - w >= 3 * SECOND) {
                self.patience = PATIENCE;
                self.go(more, speed, true);
            } else if now - since >= self.patience && more > self.target {
                // The answer may have been wrong, or be out of date without a change in speed.
                self.patience *= 2;
                self.go(more, speed, true);
            }
            return;
        }
        if self.target >= most || flowing < self.target {
            self.flowing = None;
            return;
        }
        let steady = now - *self.flowing.get_or_insert(now);
        // Under a limit there is no hurry, and the first second is too uneven to compare with it.
        if steady < if limited { SECOND } else { 2 * TICK } {
            return;
        }
        let short = total.over(steady.min(SECOND));
        if short * 10 >= self.base * 11 {
            self.go(more, short, steady >= SECOND);
        } else if steady >= 2 * SECOND {
            // New connections need a moment to get up to speed, so "no gain" takes longer to believe.
            if !self.sure {
                return self.go(more, speed, true);
            }
            if speed * 20 < self.base * 21 {
                self.target = self.before;
            }
            (self.base, self.settled) = (speed, Some(now));
        }
    }
}

/// Byte counts of the last second or so.
pub struct Rate {
    seen: VecDeque<(Instant, u64)>,
    /// Anything at all came since the start.
    pub moved: bool,
}

impl Rate {
    pub fn new(now: Instant, bytes: u64) -> Rate {
        Rate { seen: [(now, bytes)].into(), moved: false }
    }
    pub fn last(&self) -> (Instant, u64) {
        self.seen[self.seen.len() - 1]
    }
    pub fn push(&mut self, now: Instant, bytes: u64) {
        self.moved |= bytes > self.last().1;
        self.seen.push_back((now, bytes));
        while self.seen.len() > 2 && now - self.seen[1].0 >= SECOND {
            self.seen.pop_front();
        }
    }
    /// Bytes per second in the last `d`.
    pub fn over(&self, d: Duration) -> u64 {
        let (now, bytes) = self.last();
        let from = self.seen.iter().rev().find(|s| now - s.0 >= d).unwrap_or(&self.seen[0]);
        let secs = (now - from.0).as_secs_f64();
        if secs == 0.0 { 0 } else { (bytes.saturating_sub(from.1) as f64 / secs) as u64 }
    }
}

/// Speed over about 12 s, for the time left.
#[derive(Default)]
pub struct Smooth {
    sum: f64,
    weight: f64,
    secs: f64,
}

impl Smooth {
    pub fn push(&mut self, secs: f64, bytes: u64) {
        let keep = (-secs / 12.0).exp();
        self.sum = self.sum * keep + bytes as f64;
        self.weight = self.weight * keep + secs;
        self.secs += secs;
    }
    /// None in the first 3 s and when nothing moves.
    pub fn eta(&self, left: u64) -> Option<u64> {
        let speed = self.sum / self.weight;
        (self.secs >= 3.0 && speed >= 1.0).then(|| (left as f64 / speed).round() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `secs` of ticks against a line where `speed(connections)` bytes per second arrive.
    fn ride(ramp: &mut Ramp, rate: &mut Rate, secs: u32, limited: bool, speed: impl Fn(u64) -> u64) {
        for _ in 0..secs * 10 {
            let (at, bytes) = rate.last();
            rate.push(at + TICK, bytes + speed(ramp.target as u64) / 10);
            ramp.step(ramp.target, rate, 32, limited);
        }
    }

    #[test]
    fn doubles_while_it_helps() {
        let new = || (Ramp::default(), Rate::new(Instant::now(), 0));
        // Each connection brings 1 MB/s.
        let (mut r, mut t) = new();
        ride(&mut r, &mut t, 2, false, |n| n * 1_000_000);
        assert_eq!(r.target, 32);
        // One fills the line. What was tried beyond that goes away again.
        let (mut r, mut t) = new();
        ride(&mut r, &mut t, 10, false, |_| 30_000_000);
        assert!(r.target <= 2 && r.enough() <= 2, "{}", r.target);
        ride(&mut r, &mut t, 600, false, |_| 30_000_000);
        assert!(r.target <= 4, "{}", r.target);
        // The server slows each connection down after a while.
        ride(&mut r, &mut t, 10, false, |n| n * 1_000_000);
        assert_eq!(r.target, 32);
        // From several at once it goes on in the same way.
        let (mut r, mut t) = (Ramp::from(4), new().1);
        ride(&mut r, &mut t, 1, false, |n| n * 1_000_000);
        assert_eq!(r.target, 32);
        let (mut r, mut t) = (Ramp::from(4), new().1);
        ride(&mut r, &mut t, 10, false, |_| 30_000_000);
        assert!(r.target <= 8 && r.enough() <= 8, "{}", r.target);
        // A limit goes away.
        let (mut r, mut t) = new();
        ride(&mut r, &mut t, 10, true, |_| 1_000_000);
        assert!(r.target <= 4, "{}", r.target);
        ride(&mut r, &mut t, 4, false, |n| n * 1_000_000);
        assert_eq!(r.target, 32);
    }

    #[test]
    fn a_limit_takes_connections_away_for_a_while() {
        let (mut r, mut t) = (Ramp::default(), Rate::new(Instant::now(), 0));
        ride(&mut r, &mut t, 2, false, |n| n * 1_000_000);
        ride(&mut r, &mut t, 1, true, |_| 3_000_000);
        r.fewer(4, 3_000_000, t.last().0);
        assert_eq!((r.target, r.enough()), (4, 4));
        // The limit goes up, but never beyond what was there before.
        r.again(10, 4_000_000);
        assert_eq!(r.target, 10);
        r.again(100, 4_000_000);
        assert_eq!(r.target, 32);
        r.fewer(4, 3_000_000, t.last().0);
        ride(&mut r, &mut t, 1, false, |n| n * 1_000_000);
        assert_eq!(r.target, 32);
    }

    #[test]
    fn a_wrong_start_does_not_last() {
        // The first moments are faster than the rest, but not by so much that it stands out later.
        let (mut r, mut t) = (Ramp::default(), Rate::new(Instant::now(), 0));
        let from = t.last().0;
        for _ in 0..80 {
            let (at, bytes) = t.last();
            let speed = if at - from < 3 * TICK { 2_500_000 } else { r.target as u64 * 1_000_000 };
            t.push(at + TICK, bytes + speed / 10);
            r.step(r.target, &t, 32, false);
        }
        assert_eq!(r.target, 32);
        // At first more connections bring nothing, later they would, and the speed does not show it.
        let (mut r, mut t) = (Ramp::default(), Rate::new(Instant::now(), 0));
        ride(&mut r, &mut t, 10, false, |_| 2_000_000);
        let had = r.target as u64;
        ride(&mut r, &mut t, 25, false, |n| 2_000_000 * n.max(had) / had);
        assert_eq!(r.target, 32);
    }

    #[test]
    fn speed_and_time_left() {
        let start = Instant::now();
        let (mut r, mut s) = (Rate::new(start, 0), Smooth::default());
        for n in 1..=50 {
            r.push(start + n * TICK, n as u64 * 100_000);
            s.push(0.1, 100_000);
            assert_eq!(s.eta(1).is_some(), n >= 30, "tick {n}");
        }
        assert_eq!(r.over(SECOND), 1_000_000);
        assert_eq!(s.eta(10_000_000), Some(10));
        // A stall of 2 s moves the time left only a little.
        (0..20).for_each(|_| s.push(0.1, 0));
        assert!((10..20).contains(&s.eta(10_000_000).unwrap()));
    }
}
