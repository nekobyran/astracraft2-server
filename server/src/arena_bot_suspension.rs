//! Terrain support and suspension for room-owned bots.

use super::rotate_ortho_position;
use crate::arena::combat::CombatCatalog;
use crate::arena_bots::{BotActor, WHEEL_SCENE_SCALE};
use crate::arena_geometry::CapsuleBody;
use crate::trial_messages::BlueprintData;

const PROBE_LIFT: f32 = 1.0;

#[derive(Clone, Copy, Debug)]
pub(super) struct WheelContact {
    pub(super) block: u64,
    pub(super) local: [f32; 3],
    /// World distance from the lifted ray origin to this wheel at full extension.
    pub(super) probe_length: f32,
}

/// The private body-height controller and its individual wheel/leg probes.
#[derive(Clone, Debug)]
pub(super) struct WheelSuspension {
    pub(super) contacts: Vec<WheelContact>,
    pub(super) initial_contacts: usize,
    pub(super) rest: f32,
    pub(super) short: f32,
    pub(super) drop: f32,
    pub(super) spring: f32,
    pub(super) damper: f32,
}

impl WheelSuspension {
    pub(super) fn anchors(&self) -> &[WheelContact] {
        &self.contacts
    }

    pub(super) fn initial_contacts(&self) -> usize {
        self.initial_contacts
    }

    fn target(&self, support: f32) -> f32 {
        let support = support.clamp(0.0, 1.0);
        self.short + (self.rest - self.short) * support
    }

    pub(super) fn clearance(&self, support: f32) -> f32 {
        self.drop + self.target(support)
    }
}

pub(super) fn wheel_suspension(
    catalog: &CombatCatalog,
    plan: &BlueprintData,
) -> Option<WheelSuspension> {
    let garage = crate::blueprints::garage_mode(plan.id);
    let mut contacts = Vec::new();
    let mut modules = 0usize;
    let mut rest = f32::NEG_INFINITY;
    let mut short = 0.0_f32;
    let mut drop = 0.0_f32;
    let mut spring = 0.0_f32;
    let mut damper = 0.0_f32;
    for block in &plan.plan {
        if crate::arena::combat::is_core(block.block_type) {
            continue;
        }
        let Some(spec) = catalog.wheel_spec(garage, block.block_type) else {
            continue;
        };
        let Ok(anchor) = <[i16; 3]>::try_from(block.position.as_slice()) else {
            continue;
        };
        let anchor = anchor.map(|value| f32::from(value) * 10.0);
        let Some(positions) = catalog.wheel_positions(garage, block.block_type, 0) else {
            continue;
        };
        for position in positions {
            if position.len() < 3 {
                continue;
            }
            let Some(local) =
                rotate_ortho_position(block.rotation, [position[0], position[1], position[2]])
            else {
                continue;
            };
            let contact = std::array::from_fn(|axis| anchor[axis] + local[axis]);
            contacts.push(WheelContact {
                block: block.id,
                local: contact,
                probe_length: PROBE_LIFT
                    + (spec.radius + spec.suspension_travel) * WHEEL_SCENE_SCALE,
            });
            drop = drop.max(-contact[1]);
        }
        modules += 1;
        rest = rest.max(spec.suspension_travel);
        short = short.max(spec.short_travel.unwrap_or(0.0));
        spring = spring.max(spec.spring);
        damper = damper.max(spec.damper);
    }
    if modules == 0 || contacts.is_empty() || !rest.is_finite() {
        return None;
    }
    let initial_contacts = contacts.len();
    Some(WheelSuspension {
        contacts,
        initial_contacts,
        rest,
        short,
        drop,
        spring,
        damper,
    })
}

pub(super) fn ground_suspension(
    catalog: &CombatCatalog,
    plan: &BlueprintData,
) -> Option<WheelSuspension> {
    wheel_suspension(catalog, plan)
}

/// Body-origin height above a plane when the capsule's bottom touches it.
pub(super) fn ground_clearance(body: CapsuleBody) -> f32 {
    body.half_height + body.radius - body.center_offset_y
}

/// Move the terrain capsule up only when its original bottom extends below
/// the nominal foot support. Horizontal dimensions remain unchanged.
pub(super) fn terrain_capsule(
    mut body: CapsuleBody,
    suspension: Option<&WheelSuspension>,
) -> CapsuleBody {
    if let Some(suspension) = suspension {
        let lift = (ground_clearance(body) - suspension.clearance(1.0)).max(0.0);
        body.center_offset_y += lift;
    }
    body
}

/// Preserve the existing profile floor when there is no suspension.
pub(super) fn floor_clearance(body: CapsuleBody, suspension: Option<&WheelSuspension>) -> f32 {
    if suspension.is_some() {
        ground_clearance(terrain_capsule(body, suspension))
    } else {
        body.half_height + body.radius
    }
}

/// Extra suspension height beyond the terrain capsule's own bottom clearance.
pub(super) fn extra_clearance(clearance: f32, body: CapsuleBody) -> f32 {
    (clearance - ground_clearance(body)).max(0.0)
}

pub(super) fn probe_origin(position: [f32; 3], contact: [f32; 3]) -> [f32; 3] {
    [
        position[0] + contact[0],
        position[1] + contact[1] + PROBE_LIFT,
        position[2] + contact[2],
    ]
}

/// A support probe may only release the floor that it previously set itself.
pub(super) fn update_owned_floor(
    actor: &mut BotActor,
    owned: &mut bool,
    ground: Option<f32>,
    offset: f32,
) {
    match ground {
        Some(ground) if actor.scene_floor().is_none() || *owned => {
            actor.set_floor(ground + offset);
            *owned = true;
        }
        None if *owned => {
            actor.clear_floor();
            *owned = false;
        }
        _ => {}
    }
}

/// One damped clearance step. This is the existing private-server spring
/// approximation; the state remains the full body-origin clearance.
pub(super) fn step_suspension(
    clearance: f32,
    velocity: &mut f32,
    target: f32,
    spring: f32,
    damper: f32,
    _mass: f32,
    dt: f32,
) -> f32 {
    if dt <= 0.0 {
        return clearance;
    }
    let rate = (spring / damper.max(1.0)).clamp(0.05, 4.0) * 6.0;
    let alpha = 1.0 - (-rate * dt).exp();
    let next = (clearance + (target - clearance) * alpha).clamp(0.0, 64.0);
    *velocity = (next - clearance) / dt;
    next
}


