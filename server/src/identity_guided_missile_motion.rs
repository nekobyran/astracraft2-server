//! 4060 observer poses from the owner's actual Game3031 samples.
//!
//! Game3031 contains no physics frame or velocity. Use this service's existing
//! 30 Hz room clock and estimate linear velocity between transmitted samples;
//! angular velocity is unavailable. This is not an original-server trace.

use std::time::Instant;

use crate::client_gameplay::ClientSnapshot;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct MissileMotion {
    last_frame: u32,
    last_pos: [f32; 3],
}

fn room_frame(epoch: Instant, now: Instant) -> u32 {
    let elapsed = now.saturating_duration_since(epoch);
    (elapsed.as_nanos() * u128::from(crate::arena::SCENE_PHYSICS_HZ) / 1_000_000_000) as u32
}

fn pose(frame_cnt: u32, pos: [f32; 3], rotation: [f32; 4], velocity: [f32; 3]) -> ClientSnapshot {
    ClientSnapshot {
        frame_cnt,
        pos,
        rotation,
        velocity,
        angular_velocity: [0.0; 3],
        grounded: 0,
        in_contact: 0,
    }
}

impl MissileMotion {
    pub(super) fn first(
        epoch: Instant,
        now: Instant,
        bullet: u64,
        pos: [f32; 3],
        rot: [f32; 4],
    ) -> (Self, Vec<u8>) {
        let frame = room_frame(epoch, now);
        let body = crate::arena_messages::physics(bullet, &pose(frame, pos, rot, [0.0; 3]));
        (
            Self {
                last_frame: frame,
                last_pos: pos,
            },
            body,
        )
    }

    pub(super) fn advance(
        &mut self,
        epoch: Instant,
        now: Instant,
        bullet: u64,
        pos: [f32; 3],
        rot: [f32; 4],
    ) -> Option<Vec<u8>> {
        let frame = room_frame(epoch, now);
        let elapsed_frames = frame.wrapping_sub(self.last_frame);
        if elapsed_frames == 0 || elapsed_frames > u32::MAX / 2 {
            return None;
        }
        let velocity: [f32; 3] = std::array::from_fn(|axis| {
            ((f64::from(pos[axis]) - f64::from(self.last_pos[axis]))
                * f64::from(crate::arena::SCENE_PHYSICS_HZ)
                / f64::from(elapsed_frames)) as f32
        });
        if !velocity.iter().all(|value| value.is_finite()) {
            return None;
        }
        self.last_frame = frame;
        self.last_pos = pos;
        Some(crate::arena_messages::physics_interval(
            bullet,
            &pose(frame, pos, rot, velocity),
            elapsed_frames.min(u32::from(u8::MAX)) as u8,
        ))
    }
}


