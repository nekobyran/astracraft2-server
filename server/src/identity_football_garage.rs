//! Football garage selection for match entry and in-room blueprint requests.

use super::{IdentityCore, IdentityError, PlayerId, modes};
use crate::trial_messages::{BlueprintData, StaticBlueprintData};

pub(super) const FOOTBALL_GARAGE_MODE: u32 = 15;
const FOOTBALL_DEFAULT_BLUEPRINT: u32 = FOOTBALL_GARAGE_MODE * 100 + 1;
const COMBAT_GARAGE_MODES: [u32; 6] = [17, 4, 1, 18, 10, 5];

/// A memory-only default has no player_blueprints row to select in SQLite.
pub(super) struct FootballBlueprint {
    pub(super) plan: StaticBlueprintData,
    pub(super) stored: bool,
}

pub(super) fn is_football_match(match_type: u16, party_editor: bool) -> bool {
    !party_editor
        && modes::registry::get(match_type)
            .is_some_and(|rule| rule.family == modes::registry::ModeFamily::Football)
}

/// Preserve the current selection modes for every other arena family.
pub(super) fn arena_blueprint_allowed(
    match_type: u16,
    party_editor: bool,
    garage_mode: u32,
) -> bool {
    if is_football_match(match_type, party_editor) {
        garage_mode == FOOTBALL_GARAGE_MODE
    } else {
        COMBAT_GARAGE_MODES.contains(&garage_mode)
    }
}

impl IdentityCore {
    pub(super) fn sync_football_combat_roster(&mut self, room_id: crate::arena::RoomId) {
        let (Some(mode), Some(room)) =
            (self.mode_matches.get(&room_id), self.rooms.get_mut(room_id))
        else {
            return;
        };
        if !is_football_match(room.match_type(), room.party_editor.is_some()) {
            return;
        }
        // Football rooms can have only human players, so their friendly-fire
        // and alive state cannot depend on the bot and projectile tick.
        room.combat_teams.clear();
        room.combat_alive.clear();
        for guid in room
            .members
            .values()
            .map(|member| member.player.id.get() as u64)
            .chain(room.bots.guids())
        {
            if let Some(team) = mode.participant_team(guid) {
                room.combat_teams.insert(guid, team);
            }
            if let Some(alive) = mode.participant_alive(guid) {
                room.combat_alive.insert(guid, alive);
            }
        }
    }

    /// `None` resolves the entry vehicle. An explicit index resolves a native
    /// in-room selection. Existing garage rows always retain their real body.
    pub(super) fn football_blueprint(
        &self,
        player: PlayerId,
        requested: Option<u32>,
    ) -> Result<FootballBlueprint, IdentityError> {
        if requested
            .is_some_and(|index| crate::blueprints::garage_mode(index) != FOOTBALL_GARAGE_MODE)
        {
            return Err(IdentityError::Protocol);
        }

        let records = self
            .store
            .blueprints(player, FOOTBALL_GARAGE_MODE)
            .map_err(IdentityError::Store)?;
        let selected = if requested.is_none() {
            self.store
                .selected_blueprint(player, FOOTBALL_GARAGE_MODE)
                .map_err(IdentityError::Store)?
        } else {
            None
        };
        let index = requested
            .or(selected)
            .or_else(|| records.first().map(|record| record.id));

        if let Some(index) = index {
            if records.iter().any(|record| record.id == index) {
                return Ok(FootballBlueprint {
                    plan: self.stored_plan(player, index)?,
                    stored: true,
                });
            }
            if !records.is_empty() || index != FOOTBALL_DEFAULT_BLUEPRINT {
                return Err(IdentityError::Protocol);
            }
        }

        // The existing training path also keeps the first core-only vehicle in
        // memory until the player saves a design. Garage 15 is not eligible
        // for the store's automatic combat-garage cloning.
        let core = self
            .store
            .game_init_cores(player)
            .map_err(IdentityError::Store)?
            .into_iter()
            .find(|(kind, _)| kind == "football")
            .map(|(_, core)| core)
            .unwrap_or(1001);
        let mut plan = BlueprintData::stage_core(b"", 0);
        plan.id = FOOTBALL_DEFAULT_BLUEPRINT;
        plan.plan[0].block_type = core;
        Ok(FootballBlueprint {
            plan: StaticBlueprintData::from_blueprint(&plan),
            stored: false,
        })
    }
}
