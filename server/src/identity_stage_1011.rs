//! Sequential circle objectives in stages 1011 and 1060.

use super::{GameSession, IdentityCore, IdentityError, encoded_response};
use crate::wire::ClearFrame;

impl IdentityCore {
    pub(super) fn advance_course(
        &mut self,
        game: &mut GameSession,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some(trial) = game.trial.as_mut() else {
            return Ok(Vec::new());
        };
        let first_pass = if trial.course_finish_reached() {
            Some(
                self.store
                    .record_stage_completion(
                        game.player,
                        &crate::stages::StageRecord {
                            stage_id: trial.stage(),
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
            .advance_course_area(first_pass)
            .into_iter()
            .map(encoded_response)
            .collect())
    }
}
