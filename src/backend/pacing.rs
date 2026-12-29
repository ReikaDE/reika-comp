// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! When programs hear that they may draw again.
//!
//! A frame that reaches the screen limits this by itself: the next one waits
//! for its vertical blank. A frame without a change never reaches the
//! screen, so nothing would keep a program that asks without drawing, or a
//! moving mouse, from asking everything to draw thousands of times a second.

use std::time::{Duration, Instant};

/// When an output's frame callbacks were sent last.
#[derive(Debug, Default)]
pub struct Pace {
    sent: Option<Instant>,
}

impl Pace {
    /// How long the callbacks have to wait after a frame without a change:
    /// until one refresh after the last ones.
    pub fn wait(&self, now: Instant, refresh: Duration) -> Duration {
        self.sent.map_or(Duration::ZERO, |sent| {
            (sent + refresh).saturating_duration_since(now)
        })
    }

    pub fn sent(&mut self, now: Instant) {
        self.sent = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFRESH: Duration = Duration::from_micros(2_778);

    #[test]
    fn a_still_output_answers_at_once() {
        let mut pace = Pace::default();
        let start = Instant::now();
        assert_eq!(pace.wait(start, REFRESH), Duration::ZERO);
        pace.sent(start);
        assert_eq!(pace.wait(start + REFRESH, REFRESH), Duration::ZERO);
        assert_eq!(pace.wait(start + 10 * REFRESH, REFRESH), Duration::ZERO);
    }

    /// A program that asks again as soon as it is answered, for a second.
    #[test]
    fn asking_without_drawing_is_answered_once_per_refresh() {
        let mut pace = Pace::default();
        let start = Instant::now();
        let mut now = start;
        let mut answers = 0;
        loop {
            now += pace.wait(now, REFRESH);
            if now >= start + Duration::from_secs(1) {
                break;
            }
            pace.sent(now);
            answers += 1;
            // Its next request.
            now += Duration::from_micros(200);
        }
        assert_eq!(answers, 360);
    }
}
