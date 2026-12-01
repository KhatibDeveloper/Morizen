//! Dynamic resolution: moves the world's resolution scale between the player's setting (the
//! ceiling) and [`min_resolution_scale`](crate::graphics::min_resolution_scale) so a frame that
//! runs long costs less fill rate next time, and the picture sharpens again once it doesn't.
//!
//! The controller looks at the last second of frames, not a single frame: one hitch (a chunk
//! arriving, a menu opening) must not move the resolution, while a sustained drop must. It reads
//! the 75th percentile of that second's frame times, so one long frame among sixty short ones is
//! ignored but five long frames out of five are not. It steps 5% at most once a second, because
//! the frames after a change are still settling.
use crate::graphics::min_resolution_scale;
use std::collections::VecDeque;
use std::time::Duration;

/// Above this percentile the resolution steps down (about 48 fps).
const SLOW_MS: f32 = 21.0;
/// Below this percentile it steps back up (about 71 fps): the gap between the two is the
/// deadband that keeps 60 Hz, 90 Hz and 120 Hz panels from oscillating.
const FAST_MS: f32 = 14.0;
/// How much of the recent past the percentile covers, in seconds.
const WINDOW_SECONDS: f32 = 1.0;
/// Seconds between steps.
const STEP_SECONDS: f32 = 1.0;
/// The smallest step, in percent.
const STEP: u32 = 5;

#[derive(Debug)]
pub struct DynamicResolution {
    /// The last second's frame times in milliseconds, oldest first, with the seconds each took.
    window: VecDeque<(f32, f32)>,
    /// Seconds of frame time in `window`.
    spanned: f32,
    /// The percent last handed to the renderer, if any.
    applied: Option<u32>,
    /// Seconds since the last step.
    since_step: f32,
}
impl Default for DynamicResolution {
    fn default() -> Self {
        Self {
            window: VecDeque::new(),
            spanned: 0.0,
            applied: None,
            since_step: STEP_SECONDS,
        }
    }
}
impl DynamicResolution {
    /// Forgets the applied scale, so the next frame starts again at the player's setting.
    /// Called when a settings change re-applies the resolution itself.
    pub fn reset(&mut self) {
        self.window.clear();
        self.spanned = 0.0;
        self.applied = None;
        self.since_step = STEP_SECONDS;
    }
    /// One frame took `elapsed`; `ceiling` is the player's resolution scale. Returns the new
    /// scale percent when it changed (the caller applies it), else `None`.
    pub fn update(&mut self, elapsed: Duration, ceiling: u32) -> Option<u32> {
        let dt = elapsed.as_secs_f32();
        let ms = dt * 1000.0;
        if !(dt.is_finite() && ms.is_finite()) || dt <= 0.0 || dt > WINDOW_SECONDS {
            // A paused or stalled frame says nothing about the GPU's speed.
            return None;
        }
        let min = min_resolution_scale();
        let ceiling = ceiling.clamp(min, 200);
        let current = self.applied.unwrap_or(ceiling).clamp(min, ceiling);
        self.window.push_back((ms, dt));
        self.spanned += dt;
        while self.spanned > WINDOW_SECONDS {
            if let Some((_, old)) = self.window.pop_front() {
                self.spanned -= old;
            }
        }
        self.since_step += dt;
        let mut next = current;
        // A percentile needs a few frames to mean anything; before that, keep the setting.
        if self.since_step >= STEP_SECONDS && self.window.len() >= 4 {
            let percentile = self.percentile();
            if percentile > SLOW_MS && current > min {
                next = current.saturating_sub(STEP).max(min);
            } else if percentile < FAST_MS && current < ceiling {
                next = (current + STEP).min(ceiling);
            }
        }
        if self.applied == Some(next) {
            return None;
        }
        if next != current {
            self.since_step = 0.0;
        }
        self.applied = Some(next);
        Some(next)
    }

    /// The 75th percentile of the window's frame times: the time a frame usually takes, with a
    /// quarter of the samples allowed to be slower than it.
    fn percentile(&self) -> f32 {
        let mut times: Vec<f32> = self.window.iter().map(|f| f.0).collect();
        times.sort_by(|a, b| a.total_cmp(b));
        times[(times.len() - 1) * 3 / 4]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs about `seconds` of `ms`-long frames and returns the last scale handed out.
    fn run(c: &mut DynamicResolution, ms: u32, seconds: f32, ceiling: u32) -> Option<u32> {
        let n = (seconds * 1000.0 / ms as f32) as usize;
        let mut last = None;
        for _ in 0..n {
            if let Some(scale) = c.update(Duration::from_millis(u64::from(ms)), ceiling) {
                last = Some(scale);
            }
        }
        last
    }

    #[test]
    fn starts_at_the_players_setting() {
        let mut c = DynamicResolution::default();
        assert_eq!(c.update(Duration::from_millis(16), 75), Some(75));
    }

    #[test]
    fn slow_frames_lower_the_scale_down_to_the_floor() {
        let mut c = DynamicResolution::default();
        run(&mut c, 16, 1.0, 100);
        // 33 ms frames: the picture drops 5% a second until the floor.
        let mut seen = Vec::new();
        for _ in 0..40 {
            if let Some(s) = run(&mut c, 33, 1.5, 100) {
                seen.push(s);
            }
        }
        assert!(seen.contains(&min_resolution_scale()), "{seen:?}");
        assert!(seen.windows(2).all(|w| w[0] >= w[1]), "{seen:?}");
    }

    #[test]
    fn a_very_slow_device_still_reaches_the_floor() {
        // Five frames a second: every sample is long, so the resolution must give way.
        let mut c = DynamicResolution::default();
        run(&mut c, 200, 20.0, 100);
        assert_eq!(c.applied, Some(min_resolution_scale()));
    }

    #[test]
    fn fast_frames_raise_it_back_to_the_ceiling_only() {
        let mut c = DynamicResolution::default();
        run(&mut c, 33, 30.0, 100);
        assert_eq!(c.applied, Some(min_resolution_scale()));
        // Fast frames climb back, and never past the player's setting.
        run(&mut c, 8, 40.0, 100);
        assert_eq!(c.applied, Some(100));
        run(&mut c, 8, 40.0, 60);
        assert_eq!(c.applied, Some(60));
    }

    #[test]
    fn a_single_hitch_moves_nothing() {
        let mut c = DynamicResolution::default();
        assert_eq!(c.update(Duration::from_millis(16), 100), Some(100));
        // A second of healthy frames, then one 200 ms hitch: the percentile stays healthy.
        run(&mut c, 16, 1.0, 100);
        assert_eq!(c.update(Duration::from_millis(200), 100), None);
        assert_eq!(c.applied, Some(100));
    }

    #[test]
    fn a_paused_frame_is_ignored() {
        let mut c = DynamicResolution::default();
        assert_eq!(c.update(Duration::from_millis(1), 100), Some(100));
        assert_eq!(c.update(Duration::from_secs(5), 100), None);
    }
}
