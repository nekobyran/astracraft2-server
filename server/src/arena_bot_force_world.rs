//! Scene and tank collision handling for one authoritative bot tick.

use std::collections::BTreeMap;

use crate::arena_bots::BotWorld;
use crate::arena_geometry::{
    ArenaGeometry, CapsuleBody, CollisionBounds, GeometryBotWorld, MotionOptions, MovingTankBody,
    resolve_tank_contacts,
};
use crate::client_gameplay::ClientSnapshot;

pub(super) struct ForceWorld<'a> {
    pub(super) base: GeometryBotWorld<'a>,
    pub(super) horizontal_displacement: [f32; 3],
    pub(super) geometry: &'a ArenaGeometry,
    /// Fixed lowest island surface for the six capture slots (`home` ground
    /// minus a small margin). `None` keeps the previous step policy.
    pub(super) island_floor: Option<f32>,
    /// Ground queries start above the robot's own scene spawn so an airborne
    /// hull still sees the island below it.
    pub(super) island_probe_y: f32,
    /// Per-bot sample cache keyed by its accepted x/z (see `BotState`).
    pub(super) island_cache: &'a mut Option<([f32; 2], Option<f32>)>,
    pub(super) tank_bodies: &'a BTreeMap<u64, MovingTankBody>,
    pub(super) body: CollisionBounds,
    pub(super) capsule: CapsuleBody,
    pub(super) motion: MotionOptions,
    pub(super) dt: f32,
    #[cfg(test)]
    pub(super) trace: ground_qa::MotionTrace,
}

impl BotWorld for ForceWorld<'_> {
    fn line_of_sight(&mut self, actor: u64, target: u64) -> Option<bool> {
        self.base.line_of_sight(actor, target)
    }
    fn resolve_motion(
        &mut self,
        actor: u64,
        from: &ClientSnapshot,
        proposed: &ClientSnapshot,
    ) -> Option<ClientSnapshot> {
        let mut proposed = *proposed;
        proposed.pos[0] += self.horizontal_displacement[0];
        proposed.pos[2] += self.horizontal_displacement[2];
        let scene = self.base.resolve_motion(actor, from, &proposed);
        #[cfg(test)]
        if ground_qa::enabled() {
            self.trace.requested = Some(proposed);
            self.trace.scene = scene;
        }
        let mut accepted = scene?;
        let tank_contact = resolve_tank_contacts(
            actor,
            self.body,
            from,
            &mut accepted,
            self.tank_bodies,
            self.dt,
        );
        if tank_contact {
            revalidate_tank_ground(self.geometry, self.capsule, &mut accepted, self.motion);
        }
        #[cfg(test)]
        if ground_qa::enabled() {
            self.trace.after_tanks = Some(accepted);
        }
        if let Some(floor) = self.island_floor
            && (accepted.pos[0] - from.pos[0]).abs() + (accepted.pos[2] - from.pos[2]).abs()
                > 1.0e-3
            && self
                .cached_ground(from.pos)
                .is_some_and(|current| current >= floor)
        {
            let next = self.island_ground(accepted.pos);
            if next.is_none_or(|next| next < floor) {
                // The candidate step leaves the island. Keep the vertical
                // part of this tick (jump/gravity/landing) but hold the
                // accepted horizontal pose.
                let mut held = proposed;
                held.pos[0] = from.pos[0];
                held.pos[2] = from.pos[2];
                if let Some(pose) = self.base.resolve_motion(actor, from, &held) {
                    #[cfg(test)]
                    if ground_qa::enabled() {
                        self.trace.island_guard = true;
                        self.trace.final_world = Some(pose);
                    }
                    return Some(pose);
                }
                let mut still = *from;
                still.velocity = [0.0; 3];
                #[cfg(test)]
                if ground_qa::enabled() {
                    self.trace.island_guard = true;
                    self.trace.final_world = Some(still);
                }
                return Some(still);
            }
            *self.island_cache = Some(([accepted.pos[0], accepted.pos[2]], next));
        }
        #[cfg(test)]
        if ground_qa::enabled() {
            self.trace.final_world = Some(accepted);
        }
        Some(accepted)
    }
}

fn revalidate_tank_ground(
    geometry: &ArenaGeometry,
    capsule: CapsuleBody,
    accepted: &mut ClientSnapshot,
    mut motion: MotionOptions,
) {
    if accepted.grounded == 0 {
        return;
    }
    // The ordinary 5-unit probe may find a surface well below the corrected
    // pose. Check the displacement needed to settle, without moving the tank
    // back into the vehicle that caused the correction.
    motion.vertical_displacement = 0.0;
    let tolerance = 2.0 * f32::EPSILON * accepted.pos[1].abs().max(1.0);
    let supported = match geometry.resolve_motion(capsule, accepted, accepted, motion) {
        Ok(Some(ground)) => {
            ground.grounded != 0 && (ground.pos[1] - accepted.pos[1]).abs() <= tolerance
        }
        Ok(None) => false,
        Err(error) => {
            eprintln!("bot tank-ground revalidation failed: {error}");
            false
        }
    };
    if !supported {
        accepted.grounded = 0;
    }
}

impl ForceWorld<'_> {
    /// Island surface under `pos`, reusing the sample already taken for the
    /// same accepted column; only a changed x/z pays for a new ray.
    fn cached_ground(&mut self, pos: [f32; 3]) -> Option<f32> {
        let key = [pos[0], pos[2]];
        if let Some((cached, ground)) = *self.island_cache
            && cached == key
        {
            return ground;
        }
        let ground = self.island_ground(pos);
        *self.island_cache = Some((key, ground));
        ground
    }

    /// Highest island surface under `pos.xz`, sampled from above the scene
    /// spawn. `None` means the mesh has no floor there (the surrounding void).
    fn island_ground(&self, pos: [f32; 3]) -> Option<f32> {
        let probe = [pos[0], self.island_probe_y, pos[2]];
        self.geometry.ground_under(probe)
    }
}


