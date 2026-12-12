use super::bot_suspension::terrain_capsule;
use super::{BotObjective, BotPickup, BotPickupKind, BotState};
use crate::arena_geometry::ArenaGeometry;
use crate::client_gameplay::ClientSnapshot;
use std::time::Instant;

pub(super) fn planar_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dz = a[2] - b[2];
    (dx * dx + dz * dz).sqrt()
}

/// Three final-approach lanes inside the capture circle: left, centre and
/// right, offset tangentially to this robot's own approach. `slot` comes from
/// spawn order, so the six-bot squad spreads over three lanes per team.
pub(super) fn objective_slot_point(objective: &BotObjective, from: [f32; 3], slot: u8) -> [f32; 3] {
    if slot == 1 {
        return objective.position;
    }
    let dx = objective.position[0] - from[0];
    let dz = objective.position[2] - from[2];
    let length = (dx * dx + dz * dz).sqrt();
    if length <= f32::EPSILON {
        return objective.position;
    }
    let offset = objective.radius * 0.45;
    let sign = if slot == 0 { -1.0 } else { 1.0 };
    [
        objective.position[0] - dz / length * offset * sign,
        objective.position[1],
        objective.position[2] + dx / length * offset * sign,
    ]
}

pub(super) fn nearest_objective(
    position: [f32; 3],
    team: u8,
    objectives: &[BotObjective],
) -> Option<BotObjective> {
    let contestable =
        |objective: &BotObjective| objective.owner_team == 0 || objective.owner_team != team;
    objectives
        .iter()
        .filter(|objective| contestable(objective))
        .min_by(|a, b| {
            planar_distance(position, a.position).total_cmp(&planar_distance(position, b.position))
        })
        .or_else(|| {
            objectives.iter().min_by(|a, b| {
                planar_distance(position, a.position)
                    .total_cmp(&planar_distance(position, b.position))
            })
        })
        .copied()
}

/// Short straight walk toward the tower centre when the baked ring sends the
/// hull clearly the other way. The wide low spawn floor is walkable straight
/// in, so a real capsule sweep over 12-18 u decides once per 0.4 s; walls,
/// gaps and the authoritative collision solver still rule the actual motion.
pub(super) fn straight_shortcut(
    state: &mut BotState,
    geometry: &ArenaGeometry,
    from: &ClientSnapshot,
    goal: [f32; 3],
    baked: [f32; 3],
    now: Instant,
) -> Option<[f32; 3]> {
    let dx = goal[0] - from.pos[0];
    let dz = goal[2] - from.pos[2];
    let length = (dx * dx + dz * dz).sqrt();
    if length <= 12.0 {
        return None;
    }
    let bx = baked[0] - from.pos[0];
    let bz = baked[2] - from.pos[2];
    let baked_len = (bx * bx + bz * bz).sqrt().max(0.001);
    let align = (bx / baked_len) * (dx / length) + (bz / baked_len) * (dz / length);
    // Only when the baked node clearly does not close the goal: same-level
    // sideways or backward. A node making real inward progress is kept.
    if align > 0.5 || planar_distance(baked, goal) < length * 0.8 {
        return None;
    }
    let fresh = state
        .shortcut_at
        .is_some_and(|at| now.duration_since(at).as_secs_f32() < 0.4);
    if !fresh {
        state.shortcut_at = Some(now);
        let ahead = length.clamp(12.0, 18.0);
        let target = [
            from.pos[0] + dx / length * ahead,
            from.pos[1],
            from.pos[2] + dz / length * ahead,
        ];
        let mut proposed = *from;
        proposed.pos = target;
        let mut options = state.policy.collision;
        options.vertical_displacement = 0.0;
        let clear = geometry
            .resolve_motion(
                terrain_capsule(state.policy.body, state.suspension.as_ref()),
                from,
                &proposed,
                options,
            )
            .ok()
            .flatten()
            .is_some_and(|pose| planar_distance(pose.pos, target) < 1.0);
        state.shortcut = Some(clear);
        if !clear {
            return None;
        }
    }
    if state.shortcut != Some(true) {
        return None;
    }
    let ahead = length.clamp(12.0, 18.0);
    Some([
        from.pos[0] + dx / length * ahead,
        from.pos[1],
        from.pos[2] + dz / length * ahead,
    ])
}

/// One fixed aim along a baked capture route. The freshly snapped node is
/// adopted only when no aim is held, the held node is reached, the goal moved
/// or the hold expired; re-snapping every tick swung mid-slope hulls between
/// two neighbouring nodes without gaining ground.
pub(super) fn held_aim(
    route: &mut Option<([f32; 3], Instant, [f32; 3])>,
    from: &ClientSnapshot,
    step: crate::capture_navigation::CaptureStep,
    goal: [f32; 3],
    now: Instant,
) -> [f32; 3] {
    if let Some((aim, since, held_goal)) = *route
        && !step.arrived
        && planar_distance(from.pos, aim) > 4.0
        && planar_distance(held_goal, goal) <= 1.0
        && planar_distance(aim, step.waypoint) <= 18.0
        && now.duration_since(since).as_secs_f32() <= 1.5
    {
        return aim;
    }
    *route = Some((step.waypoint, now, goal));
    step.waypoint
}

/// Break a blocked approach: a grounded hull that keeps failing to close the
/// real goal distance for 0.6 s gets a fixed 0.5 s side-step, then the route
/// aim is tried again. Only the aim changes; the authoritative collision
/// solver and the capture objective stay as they are.
pub(super) fn stall_side_step(
    state: &mut BotState,
    from: &ClientSnapshot,
    goal: [f32; 3],
    now: Instant,
) -> Option<[f32; 3]> {
    if let Some((aim, since)) = state.sidestep {
        if now.duration_since(since).as_secs_f32() < 0.5 {
            return Some(aim);
        }
        state.sidestep = None;
        // Give the route aim a fresh 0.6 s window after the nudge.
        state.stall = None;
    }
    let remaining = planar_distance(from.pos, goal);
    let at = [from.pos[0], from.pos[2]];
    let Some((best, since, anchor)) = state.stall else {
        state.stall = Some((remaining, now, at));
        return None;
    };
    let moved = (at[0] - anchor[0]).abs() + (at[1] - anchor[1]).abs();
    // Real progress, a knockback, or meaningful travel along an arc
    // re-anchors: a hull that keeps moving is following the route, not stuck.
    if remaining <= best - 0.5 || remaining >= best + 3.0 || moved > 2.0 {
        state.stall = Some((remaining, now, at));
        return None;
    }
    if now.duration_since(since).as_secs_f32() < 0.6 {
        return None;
    }
    let dx = goal[0] - from.pos[0];
    let dz = goal[2] - from.pos[2];
    let length = (dx * dx + dz * dz).sqrt().max(0.001);
    let side = if state.side_flip { -1.0 } else { 1.0 };
    state.side_flip = !state.side_flip;
    let aim = [
        from.pos[0] - dz / length * 7.0 * side,
        from.pos[1],
        from.pos[2] + dx / length * 7.0 * side,
    ];
    state.sidestep = Some((aim, now));
    state.stall = Some((remaining, now, at));
    Some(aim)
}

/// One baked-navigation steer for a real goal. Until the final route point is
/// reached the waypoint is the aim; afterwards the goal centre plus its legal
/// stop radius takes over, so a hull parked on the last cell of the 35 m
/// contest circle does not idle a further stop radius outside it.
pub(super) fn baked_steer(
    from: &ClientSnapshot,
    step: crate::capture_navigation::CaptureStep,
    aim: [f32; 3],
    target: [f32; 3],
    stop: f32,
    speed: f32,
    braking: f32,
) -> ([f32; 3], f32, f32) {
    let (point, stop, remaining, aim, arrive_stop) = if step.arrived {
        (
            target,
            stop,
            planar_distance(from.pos, target),
            target,
            stop,
        )
    } else {
        (aim, 3.0, step.distance, aim, 0.0)
    };
    (
        point,
        stop,
        navigation_speed_scale(from, aim, remaining, arrive_stop, speed, braking),
    )
}

/// Speed fraction for one baked navigation waypoint. Straight merged
/// waypoints keep full throttle; only a real direction change or the final
/// stop radius reduces it, so following the path is not a per-cell stop.
pub(super) fn navigation_speed_scale(
    from: &ClientSnapshot,
    waypoint: [f32; 3],
    remaining: f32,
    stop_radius: f32,
    speed: f32,
    braking: f32,
) -> f32 {
    let dx = waypoint[0] - from.pos[0];
    let dz = waypoint[2] - from.pos[2];
    let distance = (dx * dx + dz * dz).sqrt();
    if distance <= 0.001 {
        return 0.0;
    }
    let want = [dx / distance, dz / distance];
    // Same yaw as the trig form, as (sin, cos) straight from the quaternion.
    let [qx, qy, qz, qw] = from.rotation;
    let heading = [2.0 * (qx * qz + qw * qy), 1.0 - 2.0 * (qy * qy + qz * qz)];
    let heading_len = (heading[0] * heading[0] + heading[1] * heading[1])
        .sqrt()
        .max(0.001);
    let align = ((heading[0] * want[0] + heading[1] * want[1]) / heading_len).clamp(-1.0, 1.0);
    // Monotone stand-in for the old 1 - angle*0.85/PI curve: 0° -> 1.0,
    // 90° -> 0.575, 180° -> 0.25.
    let corner = if align >= 0.0 {
        0.575 + 0.425 * align
    } else {
        0.25 + 0.325 * (align + 1.0)
    };
    let brake_span = (speed * speed / (2.0 * braking.max(0.001))).max(stop_radius + 4.0);
    let arrival = ((remaining - stop_radius) / brake_span).clamp(0.12, 1.0);
    corner.min(arrival)
}

pub(super) fn nearest_available_pickup(
    position: [f32; 3],
    pickups: &[BotPickup],
) -> Option<(BotPickup, f32)> {
    pickups
        .iter()
        .filter(|pickup| pickup.available && pickup.kind == BotPickupKind::RepairKit)
        .map(|pickup| (*pickup, planar_distance(position, pickup.position)))
        .min_by(|a, b| a.1.total_cmp(&b.1))
}
