//! Private 1201 scene-36 placement using the existing room geometry.
//! Coordinates are private compatibility candidates, not recorded native spawns.

use crate::arena::{ArenaRoom, MemberId};
use crate::arena_geometry::{
    BotGeometryBody, CapsuleBody, MotionOptions, MovingTankBody, blueprint_collision_bounds,
};

pub(super) fn entry_pose(room: &ArenaRoom, ticket: MemberId) -> Option<([f32; 3], [f32; 4])> {
    selected_pose(room, ticket, &room.members.get(&ticket)?.plan)
}

pub(super) fn selected_pose(
    room: &ArenaRoom,
    ticket: MemberId,
    plan: &crate::trial_messages::BlueprintData,
) -> Option<([f32; 3], [f32; 4])> {
    if room.scene_id() & 0xff != 36 {
        return None;
    }
    let geometry = room.geometry.as_deref()?;
    let initial = room.world.initial_snapshot();
    let bounds = blueprint_collision_bounds(plan, initial.rotation);
    let occupied: Vec<_> = room
        .members
        .iter()
        .filter(|(id, other)| **id != ticket && (other.ready || other.entered) && !other.dismantled)
        .map(|(_, other)| MovingTankBody {
            position: other.snapshot.pos,
            bounds: blueprint_collision_bounds(&other.plan, other.snapshot.rotation),
        })
        .collect();
    let offsets = [[25.0, 0.0, 0.0], [-25.0, 0.0, 0.0]];
    let pose = crate::arena::choose_hunt_spawn(
        Some(geometry),
        initial,
        bounds,
        &occupied,
        &offsets,
        0,
        BotGeometryBody {
            capsule: CapsuleBody {
                radius: 5.0,
                half_height: 2.0,
                center_offset_y: 0.0,
            },
            motion: MotionOptions {
                dt: crate::arena::BOT_TICK_SECONDS,
                vertical_displacement: 0.0,
                ground_probe: 5.0,
                skin: 0.5,
                min_ground_normal_y: 0.5,
            },
        },
    )?;
    Some((pose.pos, pose.rotation))
}
