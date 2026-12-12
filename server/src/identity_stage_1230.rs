//! Builder tutorial uses real room placements and a conservative support probe.

use parry3d_f64::math::Vector;
use parry3d_f64::query::Ray;

use super::{GameSession, IdentityCore, IdentityError, encoded_response};
use crate::wire::ClearFrame;

impl IdentityCore {
    fn builder_stage_supported(&self, game: &GameSession) -> bool {
        let Some(room_id) = game.arena else {
            return false;
        };
        let Some(room) = self.rooms.get(room_id) else {
            return false;
        };
        let Some(member) = room.members.get(&game.ticket) else {
            return false;
        };
        let snapshot = member.snapshot;
        if snapshot.grounded == 0 {
            return false;
        }
        let Some(core) = member
            .plan
            .plan
            .iter()
            .find(|block| block.block_type == 1001)
        else {
            return false;
        };
        let Ok(grid) = <[i16; 3]>::try_from(core.position.as_slice()) else {
            return false;
        };
        if grid
            .iter()
            .any(|coordinate| !(-512..=511).contains(coordinate))
        {
            return false;
        }
        let point = crate::arena::volley::block_world_position(
            snapshot,
            crate::arena::combat::grid_position_key(grid),
        );
        let ray = Ray::new(
            Vector::new(
                f64::from(point[0]),
                f64::from(point[1]),
                f64::from(point[2]),
            ),
            Vector::new(0.0, -1.0, 0.0),
        );
        let Some(placed) = self.skill_placements.get(&room_id) else {
            return false;
        };
        placed.iter().any(|item| {
            if item.owner != game.player.get() as u64 || item.hp <= 0.0 {
                return false;
            }
            let crate::arena_skills::PlacedKind::BuildBlock { block_type } = item.kind else {
                return false;
            };
            let Some((pose, shape)) = crate::arena_builder_visibility::builder_shape(
                room.map_scene_id(),
                block_type,
                item.pos,
                item.rot,
            ) else {
                return false;
            };
            let Some(hit) = shape.cast_ray_and_get_normal(&pose, &ray, 10.0, true) else {
                return false;
            };
            // A hit at zero starts inside the placement, not on its top.
            hit.time_of_impact > 0.0 && hit.normal.y > 0.5
        })
    }

    pub(super) fn advance_builder_stage(
        &mut self,
        game: &mut GameSession,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let supported = self.builder_stage_supported(game);
        let Some(trial) = game.trial.as_mut() else {
            return Ok(Vec::new());
        };
        let first_pass = if trial.builder_stage_finish_reached(supported) {
            Some(
                self.store
                    .record_stage_completion(
                        game.player,
                        &crate::stages::StageRecord {
                            stage_id: crate::trial::BUILDER_STAGE_ID,
                            category: crate::stages::TUTORIAL_BUILD_STAR,
                            stars: 1,
                        },
                    )
                    .map_err(IdentityError::Store)?,
            )
        } else {
            None
        };
        Ok(trial
            .advance_builder_stage_area(supported, first_pass)
            .into_iter()
            .map(encoded_response)
            .collect())
    }
}
