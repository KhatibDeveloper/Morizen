//! Dynamic resolution on the game side (`game.rs`): one frame's time in, a new world resolution
//! out. The controller lives in `horizon_client::dynamic_resolution`; this applies what it asks
//! for to the renderer, and only while the player has the setting on.
use std::time::Duration;

use super::Game;

impl Game<'_> {
    /// Steps the resolution from the frame just drawn, when Dynamic Resolution is on. A phone
    /// that runs long lowers the world's resolution instead of dropping frames; a fast one climbs
    /// back to the player's setting, never past it.
    pub(super) fn tick_dynamic_resolution(&mut self, elapsed: Duration) {
        if !self.settings.horizon.dynamic_resolution {
            self.dynamic_resolution.reset();
            return;
        }
        let ceiling = self.settings.horizon.resolution_scale;
        let Some(percent) = self.dynamic_resolution.update(elapsed, ceiling) else {
            return;
        };
        if let Some(r) = self.renderer.as_mut() {
            r.set_world_post(
                percent as f32 / 100.0,
                self.settings.horizon.fxaa,
                self.settings.horizon.taa,
                self.settings.horizon.upscaling.ratio(),
            );
        }
    }
}
