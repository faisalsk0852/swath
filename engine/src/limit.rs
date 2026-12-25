//! Speed limit: one line for all bytes, which moves on at the limit.
use crate::lock;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

/// Unused time that may be made up. Windows wakes sleepers up to 16 ms late.
const BURST: Duration = Duration::from_millis(100);

pub struct Limiter(Mutex<Line>);

/// Places in the line are bytes, not times, so they still hold when the limit changes.
struct Line {
    /// Bytes per second.
    rate: Option<u64>,
    at: Instant,
    /// Up to here bytes were allowed at `at`, and up to here places are taken.
    allowed: f64,
    taken: f64,
}

impl Limiter {
    pub fn new(rate: Option<u64>) -> Limiter {
        Limiter(Mutex::new(Line { rate, at: Instant::now(), allowed: 0.0, taken: 0.0 }))
    }

    pub fn set(&self, rate: Option<u64>) {
        lock(&self.0).set(rate, Instant::now());
    }

    pub fn rate(&self) -> Option<u64> {
        lock(&self.0).rate
    }

    /// Waits until `n` more bytes are allowed.
    pub async fn take(&self, n: usize) {
        let place = lock(&self.0).join(n);
        loop {
            let left = lock(&self.0).left(place, Instant::now());
            if left.is_zero() {
                return;
            }
            // Short naps, so that a changed limit counts at once.
            tokio::time::sleep(left.min(BURST)).await;
        }
    }
}

impl Line {
    fn set(&mut self, rate: Option<u64>, now: Instant) {
        if self.rate != rate {
            self.move_on(now);
            if self.rate.is_none() {
                self.allowed = self.taken;
            }
            self.rate = rate;
        }
    }

    fn move_on(&mut self, now: Instant) {
        let rate = self.rate.unwrap_or(0) as f64;
        let more = now.saturating_duration_since(self.at).as_secs_f64() * rate;
        self.allowed = (self.allowed + more).min(self.taken + BURST.as_secs_f64() * rate);
        self.at = now;
    }

    fn join(&mut self, n: usize) -> f64 {
        self.taken += n as f64;
        self.taken
    }

    /// How long until this place has its turn.
    fn left(&mut self, place: f64, now: Instant) -> Duration {
        self.move_on(now);
        match self.rate {
            Some(rate) if place - self.allowed >= 1.0 => Duration::from_secs_f64((place - self.allowed) / rate as f64),
            _ => Duration::ZERO,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// 32 connections take 50 KB each, again and again. Returns the bytes let through in `secs`.
    fn ride(l: &mut Line, from: Instant, secs: u32, limit: impl Fn(u32) -> Option<u64>) -> u64 {
        let mut places = [0.0; 32].map(|_| l.join(50_000));
        let mut through = 0;
        for ms in 0..secs * 1000 {
            let now = from + ms * MS;
            l.set(limit(ms), now);
            for p in &mut places {
                if l.left(*p, now).is_zero() {
                    through += 50_000;
                    *p = l.join(50_000);
                }
            }
        }
        through
    }

    #[test]
    fn holds_however_often_it_changes() {
        for every in [16, 100, 1000] {
            let start = Instant::now();
            let mut l = Line { rate: Some(1_000_000), at: start, allowed: 0.0, taken: 0.0 };
            let got = ride(&mut l, start, 20, |ms| Some(if ms / every % 2 == 0 { 1_000_000 } else { 500_000 }));
            assert!((14_800_000..=15_200_000).contains(&got), "every {every} ms: {got}");
        }
    }

    #[test]
    fn makes_up_a_moment_and_no_more() {
        let start = Instant::now();
        let mut l = Line { rate: Some(1_000_000), at: start, allowed: 0.0, taken: 0.0 };
        let later = start + Duration::from_secs(60);
        l.move_on(later);
        let (a, b) = (l.join(100_000), l.join(100_000));
        assert_eq!(l.left(a, later), Duration::ZERO);
        assert_eq!(l.left(b, later), BURST);
        // Without a limit nobody waits, and those who came meanwhile hold up nobody later.
        l.set(None, later);
        let c = l.join(50_000_000);
        assert_eq!(l.left(c, later), Duration::ZERO);
        l.set(Some(1_000_000), later);
        let d = l.join(1_000_000);
        assert_eq!(l.left(d, later), Duration::from_secs(1));
    }
}
