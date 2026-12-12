//! Trial-stage editor records and initial tasks.

use std::collections::{BTreeMap, BTreeSet};

use super::{GameSession, IdentityCore, IdentityError, Phase, Reader, encoded_response, response, unix_millis};
use crate::arena::attachment::block_geometry;
use crate::trial_messages::{self, BlueprintData, TankUpdateSource};
use crate::wire::ClearFrame;

type Point = [i32; 3];

/// The stage inventory, core and attachment cells are recovered rows. These
/// checks do not change ordinary garage validation.
pub(super) fn valid_first_stage_plan(plan: &BlueprintData) -> bool {
    valid_stage_plan(plan, crate::trial::FIRST_STAGE_ID)
}

pub(super) fn valid_melee_stage_plan(plan: &BlueprintData) -> bool {
    valid_stage_plan(plan, crate::trial::MELEE_STAGE_ID)
}

pub(super) fn valid_emp_stage_plan(plan: &BlueprintData) -> bool {
    valid_stage_plan(plan, crate::trial::EMP_STAGE_ID)
}

pub(super) fn valid_shield_stage_plan(plan: &BlueprintData) -> bool {
    valid_stage_plan(plan, crate::trial::SHIELD_STAGE_ID)
}


pub(super) fn valid_delete_stage_plan(plan: &BlueprintData) -> bool {
    valid_stage_plan(plan, crate::trial::DELETE_STAGE_ID)
}

pub(super) fn valid_builder_stage_plan(plan: &BlueprintData) -> bool {
    valid_stage_plan(plan, crate::trial::BUILDER_STAGE_ID)
}

pub(super) fn valid_stage_plan(plan: &BlueprintData, stage: u32) -> bool {
    if plan.id != crate::trial::STAGE_SLOT_BLUEPRINT_ID {
        return false;
    }
    let Some(entry) = crate::stages::trial_stage_entry(stage) else {
        return false;
    };
    // 1011 grants no extra bag. Its available blocks are the recovered
    // starter itself, including parts returned by the editor.
    let items = if matches!(stage, crate::trial::DELETE_STAGE_ID | crate::trial::EMP_STAGE_ID) {
        let Some(available) = crate::trial::starter_inventory(stage) else {
            return false;
        };
        available
    } else if stage == crate::trial::BUILDER_STAGE_ID {
        let Some(starter) = entry.init_tank.and_then(crate::world::recovered_tank_blueprint) else {
            return false;
        };
        let Some(grants) = entry.items.as_ref() else { return false };
        let mut available = BTreeMap::<u32, u16>::new();
        for block in starter.plan.iter().filter(|block| block.block_type != 1001) {
            *available.entry(block.block_type).or_default() += 1;
        }
        for &(kind, amount) in grants {
            *available.entry(kind).or_default() += amount;
        }
        available.into_iter().collect::<Vec<_>>()
    } else {
        let Some(items) = entry.items.clone() else { return false };
        items
    };
    let mut counts = vec![0_u16; items.len()];
    let mut root = None;
    let mut occupied = BTreeMap::<Point, usize>::new();
    let mut points = Vec::<Vec<(Point, Point)>>::new();
    for (index, block) in plan.plan.iter().enumerate() {
        if block.block_type == 1001 {
            if root.replace(index).is_some() {
                return false;
            }
        } else if let Some(slot) = items.iter()
            .position(|(kind, _)| *kind == block.block_type)
        {
            counts[slot] += 1;
            if counts[slot] > items[slot].1 {
                return false;
            }
        } else {
            return false;
        }
        let Ok(grid) = <[i16; 3]>::try_from(block.position.as_slice()) else {
            return false;
        };
        let Ok(geometry) = block_geometry(block.block_type, grid, block.rotation) else {
            return false;
        };
        for cell in geometry.cells {
            if occupied.insert(cell, index).is_some() {
                return false;
            }
        }
        points.push(geometry.points);
    }
    let Some(root) = root else {
        return false;
    };
    let mut reached = BTreeSet::from([root]);
    let mut pending = vec![root];
    while let Some(index) = pending.pop() {
        for &(outside, inside) in &points[index] {
            let Some(&other) = occupied.get(&outside) else {
                continue;
            };
            if other != index && points[other].contains(&(inside, outside)) && reached.insert(other)
            {
                pending.push(other);
            }
        }
    }
    reached.len() == plan.plan.len()
}

/// The trial catalog stores only block layouts. Resolve native bindings in the
/// stage garage, not the template's numeric garage, and keep authored groups.
pub(super) fn bind_trial_controls(
    stage: u32,
    plan: &mut BlueprintData,
    combat: &crate::arena::combat::CombatCatalog,
) {
    if !matches!(stage, 1030 | 1060 | 1170 | 1220) || !plan.skill_plan.is_empty() {
        return;
    }
    let mut layout = trial_messages::StaticBlueprintData::from_blueprint(plan);
    layout.id = crate::trial::STAGE_SLOT_BLUEPRINT_ID;
    plan.skill_plan = combat.with_default_skill_plan(&layout).skill_plan;
}

impl IdentityCore {
    /// The native stage curtain waits for cinema_begin. The client requests
    /// its opening track during PREPARE, sometimes before the scene ACK.
    pub(super) fn game_stage_cinema(
        game: &mut GameSession,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some(trial) = game.trial.as_mut() else { return Ok(Vec::new()) };
        if game.scene_id != trial.scene_id() || trial.started() {
            return Ok(Vec::new());
        }
        // info_stage.cinema_on_start. Other trials have no opening track.
        let track: u32 = match trial.stage() {
            1150 => 20,
            1170 => 10,
            1220 => 30,
            1230 => 110,
            1231 => 111,
            1232 => 112,
            _ => return Ok(Vec::new()),
        };
        if payload != track.to_be_bytes() {
            return Ok(Vec::new());
        }
        if message_id == 4661 {
            let editor = trial.finish_intro().map_err(|_| IdentityError::Protocol)?;
            return Ok(editor.into_iter().map(encoded_response).collect());
        }
        Ok(vec![response(1280, crate::fields::encode_u32(track))?])
    }

    /// Game4630: switch this session into one recovered trial stage.
    pub(super) fn game_stage_play_request(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if game.phase != Phase::GameConnected || game.arena.is_some() || game.trial.is_some() {
            return Err(IdentityError::WrongPhase);
        }
        let mut input = Reader::new(payload);
        let stage = input.u32()?;
        input.finish()?;
        self.enter_fresh_trial(game, stage, false)
    }

    /// A delayed retry for an old scene must not reset the next attempt.
    pub(super) fn game_stage_restart(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let scene = input.u64()?;
        input.finish()?;
        let Some(trial) = game.trial.as_ref() else { return Ok(Vec::new()) };
        if game.phase != Phase::GameConnected || scene != game.scene_id || scene != trial.scene_id() {
            return Ok(Vec::new());
        }
        self.enter_fresh_trial(game, trial.stage(), true)
    }

    fn enter_fresh_trial(
        &mut self,
        game: &mut GameSession,
        stage: u32,
        restart: bool,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let scene = crate::world::trial_scene(stage).ok_or(IdentityError::Protocol)?;
        let entity = self.store.load(game.player).map_err(IdentityError::Store)?;
        let mut trial = crate::trial::TrialState::new(stage, scene);
        trial.restore_recovered_starter().map_err(|_| IdentityError::Protocol)?;
        if matches!(stage, 1030 | 1060) {
            let mut plan = trial.plan();
            bind_trial_controls(stage, &mut plan, &self.config.combat);
            trial.sync_live_plan(plan);
        }
        let frames = trial
            .entry_frames(&entity, unix_millis()?, &self.config.combat)
            .map_err(|_| IdentityError::Protocol)?;
        let mut output = Vec::new();
        if restart {
            if let Some(room) = game.arena {
                output.extend(self.leave_arena_services(game.player.get() as u64, room)?);
                self.rooms.leave(room, game.ticket);
                game.arena = None;
                self.pending_physics.remove(&room);
            }
            game.physics_heartbeat = None;
            output.push(response(220, Vec::new())?);
        }
        game.scene_id = trial.scene_id();
        game.trial = Some(trial);
        game.phase = Phase::GameLoading;
        output.extend(frames.into_iter().map(encoded_response));
        Ok(output)
    }

    /// Sync the 1150 shield after editor refits and scene reloads. A live room
    /// retains its authoritative pool instead of reporting every shield full.
    pub(super) fn stage_1150_shield_sync_frames(
        &mut self,
        game: &GameSession,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let Some(room_id) = game.arena else {
            let trial = game.trial.as_ref().ok_or(IdentityError::WrongPhase)?;
            return Ok(crate::arena::combat::shield_spawn_frames(
                game.player.get() as u64,
                &trial.plan(),
            ));
        };
        let member = self.rooms.get_mut(room_id)
            .and_then(|room| room.members.get_mut(&game.ticket))
            .ok_or(IdentityError::WrongPhase)?;
        let blocks: Vec<(u32, u32)> = member.health.iter()
            .filter_map(|(hash, block)| {
                crate::combat_shield::ordinary_shield_capacity(block.block_type)
                    .map(|_| (*hash, block.block_type))
            })
            .collect();
        member.shields.sync_blocks(blocks.iter().copied());
        let guid = member.player.id.get() as u64;
        Ok(blocks.into_iter().filter_map(|(hash, _)| {
            let sync = member.shields.get(hash)?.sync();
            Some(crate::arena_messages::combat_sync_shield(
                guid, hash, sync.enabled, sync.status?,
            ))
        }).collect())
    }

    /// The original camera sends this empty report after its alignment check.
    pub(super) fn game_stage_rotate(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some(trial) = game.trial.as_mut() else {
            return Ok(Vec::new());
        };
        if trial.stage() != crate::trial::FIRST_STAGE_ID {
            return Ok(Vec::new());
        }
        if game.phase != Phase::GameConnected || game.scene_id != trial.scene_id() {
            return Err(IdentityError::WrongPhase);
        }
        if !payload.is_empty() {
            return Err(IdentityError::Protocol);
        }
        if let Some(room_id) = game.arena
            && !self
                .rooms
                .get(room_id)
                .and_then(|room| room.members.get(&game.ticket))
                .is_some_and(|member| {
                    member.entered
                        && !member.dismantled
                        && member.participation == crate::arena::Participation::Combat
                })
        {
            return Ok(Vec::new());
        }
        let will_spawn = trial.first_stage_task_is(50) && trial.first_stage_npc().is_none();
        let spawned = if will_spawn {
            Some(self.spawn_first_stage_npc(game)?)
        } else {
            None
        };
        let trial = game.trial.as_mut().ok_or(IdentityError::Protocol)?;
        if let Some((guid, _)) = spawned.as_ref() {
            trial.set_first_stage_npc(*guid);
        }
        let mut output: Vec<_> = trial
            .advance_first_stage_rotation()
            .into_iter()
            .map(encoded_response)
            .collect();
        if let Some((_, frames)) = spawned {
            output.extend(frames.into_iter().map(encoded_response));
        }
        Ok(output)
    }

    /// Game4636 is sent by the native editor before the stage countdown.
    pub(super) fn game_stage_record_tank(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some(trial) = game.trial.as_mut() else {
            return Ok(Vec::new());
        };
        let stage = trial.stage();
        if !matches!(stage, crate::trial::FIRST_STAGE_ID | crate::trial::DELETE_STAGE_ID | crate::trial::SHIELD_STAGE_ID | crate::trial::BUILDER_STAGE_ID) {
            return Ok(Vec::new());
        }
        if game.phase != Phase::GameConnected || game.scene_id != trial.scene_id() {
            return Err(IdentityError::WrongPhase);
        }
        let plan = crate::blueprint_codec::decode_stage_record(payload)
            .map_err(|_| IdentityError::Protocol)?;
        let valid = match stage {
            crate::trial::FIRST_STAGE_ID => valid_first_stage_plan(&plan),
            crate::trial::DELETE_STAGE_ID => valid_delete_stage_plan(&plan),
            crate::trial::SHIELD_STAGE_ID => valid_shield_stage_plan(&plan),
            crate::trial::BUILDER_STAGE_ID => valid_builder_stage_plan(&plan),
            _ => false,
        };
        if !valid {
            return Err(IdentityError::Protocol);
        }
        let (changed, completed) = match stage {
            crate::trial::FIRST_STAGE_ID => trial.record_first_stage_plan(plan),
            crate::trial::DELETE_STAGE_ID => trial.record_delete_stage_plan(plan),
            crate::trial::BUILDER_STAGE_ID => trial.record_builder_stage_plan(plan),
            crate::trial::SHIELD_STAGE_ID => {
                let changed = trial_messages::StaticBlueprintData::from_blueprint(&trial.plan())
                    != trial_messages::StaticBlueprintData::from_blueprint(&plan);
                if changed {
                    trial.apply_plan(plan);
                }
                (changed, false)
            }
            _ => unreachable!("stage checked above"),
        };
        let mut output = Vec::new();
        if changed {
            let plan = trial.plan();
            if let Some(room_id) = game.arena {
                let (frames, recipients) =
                    self.refit_member_plan(room_id, game.ticket, plan, TankUpdateSource::Editor1)?;
                for ticket in recipients {
                    self.deliver(ticket, frames.clone())?;
                }
                output.extend(frames.into_iter().map(encoded_response));
            } else {
                let body = crate::arena_messages::update_tank_plan(
                    game.player.get() as u64,
                    &plan,
                    crate::arena_messages::plan_mass(&self.config.combat, &plan),
                    TankUpdateSource::Editor1,
                    &self.config.combat,
                    crate::blueprints::garage_mode(plan.id),
                )
                .map_err(|_| IdentityError::Protocol)?;
                output.push(encoded_response(body));
            }
            if stage == crate::trial::SHIELD_STAGE_ID {
                output.extend(self.stage_1150_shield_sync_frames(game)?
                    .into_iter().map(encoded_response));
            }
        }
        if completed {
            let (task, next) = match stage {
                crate::trial::DELETE_STAGE_ID => (61, 62),
                crate::trial::BUILDER_STAGE_ID => (1280, 1200),
                _ => (10, 20),
            };
            output.push(encoded_response(trial_messages::encode_task_update(task, 0, 1)));
            output.push(encoded_response(trial_messages::encode_task_finish(task)));
            output.push(encoded_response(trial_messages::encode_task_add(next)));
        }
        Ok(output)
    }
}
