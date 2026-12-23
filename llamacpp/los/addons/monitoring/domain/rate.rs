//! Tokens per second over a recent window, and the values that graph it.
//!
//! The meter is fed a cumulative count (estimated output tokens of a session
//! group) once per frame. It remembers how much output fell in each frame, so
//! the rate it reports is the mean over the window rather than the last frame,
//! and the graph shows the same samples as the number.
//!
//! The whole module is staged: the view's tok/s readout and sparkline
//! (specs/monitoring.md) are its first callers. The module-level allow marks
//! that staging and comes off with the first caller.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// One frame's worth of output: it ended at `at`, carried `tokens`, and covers
/// `secs` of wall clock.
type Interval = (Instant, u64, f64);

pub(crate) struct Meter {
    window: Duration,
    /// Frames inside the window, oldest first.
    intervals: VecDeque<Interval>,
    /// Cumulative count at the previous sample.
    last: Option<(Instant, u64)>,
    /// Tokens counted since startup, monotonic.
    seen: u64,
}

impl Meter {
    pub(crate) fn new(window: Duration) -> Self {
        Self {
            window,
            intervals: VecDeque::new(),
            last: None,
            seen: 0,
        }
    }

    /// Feed the group's current cumulative token count. Only growth counts:
    /// closing a chat lowers the total, and that output was already counted
    /// while the chat was open.
    pub(crate) fn sample(&mut self, total: u64, now: Instant) {
        if let Some((at, last_total)) = self.last {
            let secs = now.saturating_duration_since(at).as_secs_f64();
            if secs > 0.0 {
                let tokens = total.saturating_sub(last_total);
                self.seen = self.seen.saturating_add(tokens);
                self.intervals.push_back((now, tokens, secs));
            }
        }
        self.last = Some((now, total));
        let window = self.window;
        while let Some(&(at, _, _)) = self.intervals.front()
            && now.saturating_duration_since(at) > window
        {
            self.intervals.pop_front();
        }
    }

    /// Mean tokens per second over the window, 0 while nothing streamed in it.
    pub(crate) fn rate(&self, now: Instant) -> f64 {
        let (tokens, secs) = self.summed(now);
        if secs > 0.0 {
            tokens as f64 / secs
        } else {
            0.0
        }
    }

    /// The window split into `points` equal buckets, oldest first: the graph.
    /// An empty bucket reads as 0, so a quiet stretch draws a flat floor.
    pub(crate) fn history(&self, points: usize, now: Instant) -> Vec<f64> {
        if points == 0 {
            return Vec::new();
        }
        let window = self.window.as_secs_f64();
        let bucket = window / points as f64;
        let mut sums = vec![(0u64, 0f64); points];
        for &(at, tokens, secs) in &self.intervals {
            let age = now.saturating_duration_since(at).as_secs_f64();
            if age > window {
                continue;
            }
            // Bucket 0 is the oldest edge of the window, the last one is now.
            let index = ((window - age) / bucket).floor() as usize;
            let slot = &mut sums[index.min(points - 1)];
            slot.0 += tokens;
            slot.1 += secs;
        }
        sums.into_iter()
            .map(|(tokens, secs)| {
                if secs > 0.0 {
                    tokens as f64 / secs
                } else {
                    0.0
                }
            })
            .collect()
    }

    /// Total tokens counted, for the "everything seen so far" figure.
    pub(crate) fn seen(&self) -> u64 {
        self.seen
    }

    /// (tokens, seconds) of the intervals that still fall inside the window.
    fn summed(&self, now: Instant) -> (u64, f64) {
        let mut tokens = 0u64;
        let mut secs = 0f64;
        for &(at, interval_tokens, interval_secs) in self.intervals.iter().rev() {
            if now.saturating_duration_since(at) > self.window {
                break;
            }
            tokens += interval_tokens;
            secs += interval_secs;
        }
        (tokens, secs)
    }
}

/// A rate as the UI shows it: one decimal while it is small, none once it is
/// big enough that the decimal means nothing.
/// Above this the decimal on tok/s is noise, so it is dropped.
const ONE_DECIMAL_MAX_RATE: f64 = 100.0;

pub(crate) fn format_rate(rate: f64) -> String {
    if rate >= ONE_DECIMAL_MAX_RATE {
        format!("{rate:.0} tok/s")
    } else {
        format!("{rate:.1} tok/s")
    }
}
