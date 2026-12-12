//! Stage 1011 uses the native editor and the recovered scene circles.

use super::{GameSession, IdentityCore, IdentityError, encoded_response};
use crate::wire::ClearFrame;

impl IdentityCore {
    pub(super) fn advance_delete_stage(
        &mut self,
        game: &mut GameSession,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some(trial) = game.trial.as_mut() else {
            return Ok(Vec::new());
        };
        let first_pass = if trial.delete_stage_finish_reached() {
            Some(
                self.store
                    .record_stage_completion(
                        game.player,
                        &crate::stages::StageRecord {
                            stage_id: crate::trial::DELETE_STAGE_ID,
                            category: crate::stages::TUTORIAL_STAGE_STAR,
                            stars: 1,
                        },
                    )
                    .map_err(IdentityError::Store)?,
            )
        } else {
            None
        };
        Ok(trial
            .advance_delete_stage_area(first_pass)
            .into_iter()
            .map(encoded_response)
            .collect())
    }
}
