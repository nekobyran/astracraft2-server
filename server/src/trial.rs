//! Per-session trial state, including stages 1010, 1011 and 1012.
//!
//! One `TrialState` per game session: it owns that session's stage `World`
//! instance (config + entry clock), the stage start flag, the editor flag and
//! the last typed client state/input/physics snapshots. The lobby keeps using
//! the shared global `World`, so stage entry never changes other players.
//!
//! Entry frames (`Game4630` reply) are the recovered first-stage order:
//! 45/207 scene+hero, 529 match type 800, 1257 stage garage 9, 1000 INIT3 tank
//! with the observed stage-1010 mass/COM/inertia sample, 423 the confirmed
//! editor bag, 1015 opening the editor, 1223 prepare state and the stage's
//! first recovered task.
//!
//! Client physics and input are retained as typed session data. The first
//! editor objective is advanced from an accepted stage blueprint.

use crate::client_gameplay::{
    self, Action, ClientSnapshot, InputSync, StateSync, ToggleClientSimulateReply,
};
use crate::players::{Player, PlayerId};
use crate::trial_messages::{self, BlueprintData, ItemAmount, TankUpdateSource};
use crate::world::{SceneConfig, World};

/// The first tutorial stage.
pub const FIRST_STAGE_ID: u32 = 1010;
/// The delete-module tutorial, independent of the same-numbered core type.
pub const DELETE_STAGE_ID: u32 = 1011;
pub const WAVE_STAGE_ID: u32 = 1030;
pub const LEAP_STAGE_ID: u32 = 1060;
/// First melee tutorial, with three independently identified NPC objectives.
pub const MELEE_STAGE_ID: u32 = 1012;
/// EMP tutorial with one original shielded NPC objective.
pub const EMP_STAGE_ID: u32 = 1110;
/// Sea shield tutorial with three distinct instances of trigger 5027.
pub const SHIELD_STAGE_ID: u32 = 1150;
/// Builder tutorial, with a recovered starter and one builder in the bag.
pub const BUILDER_STAGE_ID: u32 = 1230;
pub const JET_STAGE_ID: u32 = 1170;

struct RingCourse {
    task: u32,
    kind: u32,
    positions: [[f32; 3]; 3],
}

const JET_COURSE: RingCourse = RingCourse {
    task: 300,
    kind: 5026,
    positions: [[140., 6., 340.], [140., -44., 700.], [140., -119., 1040.]],
};
const SHIELD_COURSE: RingCourse = RingCourse {
    task: 280,
    kind: 5027,
    positions: [
        [-2030.0, 13.0, 1510.0],
        [-2565.0, 13.0, 2035.0],
        [-2000.0, 13.0, 2620.0],
    ],
};
/// Stage garage slot (`get_garage_start_index(GARAGE_STAGE_MODE)`), not the
/// 61030 template id.
pub const STAGE_SLOT_BLUEPRINT_ID: u32 = 901;
/// `GAMEPLAY_PREPARE_STATE` sent by `c_stage_state(1223)`.
pub const PREPARE_STATE: u8 = 1;
/// `s_editor_state{is_open}`.
pub const MSG_EDITOR_STATE: u16 = 3007;
/// `s_task_online_time_report{}` - intentionally not turned into progress.
pub const MSG_TASK_ONLINE_TIME: u16 = 5452;
/// `s_fps_log{ave_fps, ave_rtt, ave_kcp_rtt}` telemetry.
pub const MSG_FPS_LOG: u16 = 2000;
/// `s_check_delta_time{time_stamp}`.
pub const MSG_CHECK_DELTA_TIME: u16 = 5131;

const STAGE_GARAGE_MODE: u32 = 9;
const MATCH_TYPE: u16 = 800;
/// Recovered single-sample physics of the stage-1010 core tank.
const MASS: f32 = 1.0;
const MASS_CENTER: [f32; 3] = [0.0, -3.0, 0.0];
const INERTIA: [f32; 3] = [400.0, 200.0, 400.0];
/// 1011 grants no extra bag; only its original starter parts are available.
pub(crate) fn delete_stage_inventory() -> Option<Vec<(u32, u16)>> {
    starter_inventory(DELETE_STAGE_ID)
}

pub(crate) fn starter_inventory(stage: u32) -> Option<Vec<(u32, u16)>> {
    let starter = crate::stages::trial_stage_entry(stage)?
        .init_tank.and_then(crate::world::recovered_tank_blueprint)?;
    let mut counts = std::collections::BTreeMap::<u32, u16>::new();
    for block in starter.plan.iter().filter(|block| block.block_type != 1001) {
        *counts.entry(block.block_type).or_default() += 1;
    }
    Some(counts.into_iter().collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrialError {
    /// Malformed or out-of-scope message for the active stage.
    Protocol,
}

/// One game session's stage state: its own scene `World`, start/editor flags
/// and the last typed client snapshots.
pub struct TrialState {
    world: Option<World>,
    initial_snapshot: ClientSnapshot,
    stage: u32,
    scene_id: u64,
    /// The initial core block entity allocated when this trial is created.
    block_guid: u64,
    plan: BlueprintData,
    plan_applied: bool,
    current_task: Option<u32>,
    area_trigger: Option<(u64, u32)>,
    course_rings: Option<[u64; 3]>,
    ring_visited: u8,
    ring_pending: Option<usize>,
    npc_guid: Option<u64>,
    pending_npc_kill: Option<u64>,
    wave: Vec<u64>,
    finished: bool,
    started: bool,
    editor_open: bool,
    intro_editor_pending: bool,
    returning_from_fall: bool,
    state_sync: Option<StateSync>,
    input: Option<InputSync>,
    snapshot: Option<ClientSnapshot>,
    simulate: Option<ToggleClientSimulateReply>,
    delta_millis: Option<u64>,
}

impl TrialState {
    pub fn new(stage: u32, config: SceneConfig) -> Self {
        let world = World::new(config);
        let scene_id = world.scene_id();
        let initial_snapshot = world.initial_snapshot();
        let block_guid = crate::world::next_entity_guid();
        let mut plan = BlueprintData::stage_core(b"", block_guid);
        plan.id = STAGE_SLOT_BLUEPRINT_ID;
        Self {
            world: Some(world),
            initial_snapshot,
            stage,
            scene_id,
            block_guid,
            plan,
            plan_applied: false,
            current_task: crate::stages::trial_stage_entry(stage).and_then(|entry| entry.first_task),
            area_trigger: None,
            course_rings: None,
            ring_visited: 0,
            ring_pending: None,
            npc_guid: None,
            pending_npc_kill: None,
            wave: Vec::new(),
            finished: false,
            started: false,
            editor_open: false,
            returning_from_fall: false,
            intro_editor_pending: matches!(stage, 1150 | 1170 | 1220 | 1230),
            state_sync: None,
            input: None,
            snapshot: None,
            simulate: None,
            delta_millis: None,
        }
    }

    pub fn stage(&self) -> u32 {
        self.stage
    }

    pub fn scene_id(&self) -> u64 {
        self.scene_id
    }

    /// Initial core GUID; the current editor plan holds its live block IDs.
    pub fn block_guid(&self) -> u64 {
        self.block_guid
    }

    pub fn started(&self) -> bool {
        self.started
    }

    pub(crate) fn finish_intro(&mut self) -> Result<Option<Vec<u8>>, TrialError> {
        if !self.intro_editor_pending || self.started {
            return Ok(None);
        }
        let editor = trial_messages::encode_init_editor_tank(0, &self.plan, &[], 0)
            .map_err(|_| TrialError::Protocol)?;
        self.intro_editor_pending = false;
        Ok(Some(editor))
    }

    pub fn editor_open(&self) -> bool {
        self.editor_open
    }

    pub fn state_sync(&self) -> Option<&StateSync> {
        self.state_sync.as_ref()
    }

    pub fn input(&self) -> Option<&InputSync> {
        self.input.as_ref()
    }

    pub fn snapshot(&self) -> Option<&ClientSnapshot> {
        self.snapshot.as_ref()
    }

    /// Pose the stage scene was entered with. The scene ACK seeds 110 with it
    /// before the client owns its own simulation, because no client 1028 has
    /// arrived yet.
    pub fn initial_snapshot(&self) -> ClientSnapshot {
        self.initial_snapshot
    }

    /// Each info_stage.scene_group has its own info_scene.min_y. Restore
    /// only the pose, keeping the live blueprint, task history and damage.
    pub(crate) fn recover_fall(&mut self) -> Option<(ClientSnapshot, bool)> {
        if !self.started || self.finished || self.editor_open {
            return None;
        }
        let floor = match self.stage {
            1010 | 1150 => -100.0,
            1011 | 1030 | 1050 | 1100 | 1110 | 1120 | 1160 | 1190 | 1210 => -300.0,
            1012 | 1070 | 1130 => 0.0,
            1020 | 1060 | 1170 => -400.0,
            1040 | 1080 => 4000.0,
            1090 | 1220 => -30.0,
            1140 => -10.0,
            1180 | 1200 | 1230 | 1231 => -500.0,
            1232 => 70.0,
            _ => return None,
        };
        let reported = self.snapshot?;
        if reported.pos[1] >= floor {
            self.returning_from_fall = false;
            return None;
        }
        let mut pose = self.initial_snapshot;
        pose.frame_cnt = reported.frame_cnt;
        pose.velocity = [0.0; 3];
        pose.angular_velocity = [0.0; 3];
        pose.grounded = 0;
        pose.in_contact = 0;
        self.snapshot = Some(pose);
        // Several owner frames may be in transit before the first reset lands.
        let notify = !self.returning_from_fall;
        self.returning_from_fall = true;
        Some((pose, notify))
    }

    pub fn simulate(&self) -> Option<&ToggleClientSimulateReply> {
        self.simulate.as_ref()
    }

    pub fn delta_millis(&self) -> Option<u64> {
        self.delta_millis
    }

    /// Install the stage's recovered starter, keeping the first-stage core
    /// path (61030) and its sampled initialization payload unchanged.
    pub(crate) fn restore_recovered_starter(&mut self) -> Result<(), TrialError> {
        if self.stage == FIRST_STAGE_ID {
            return Ok(());
        }
        let entry = crate::stages::trial_stage_entry(self.stage).ok_or(TrialError::Protocol)?;
        let Some(template) = entry.init_tank else {
            return Ok(());
        };
        let source = crate::world::recovered_tank_blueprint(template).ok_or(TrialError::Protocol)?;
        let mut plan = crate::arena::instantiate_blueprint(&source);
        let root = plan.plan.iter()
            .find(|block| crate::arena::combat::is_core(block.block_type))
            .ok_or(TrialError::Protocol)?;
        self.block_guid = root.id;
        plan.id = STAGE_SLOT_BLUEPRINT_ID;
        self.plan = plan;
        self.plan_applied = true;
        Ok(())
    }

    /// Scene/hero plus every recovered stage initialization frame, in the
    /// observed order. Sequences are assigned by the caller.
    pub fn entry_frames(
        &mut self,
        player: &Player,
        now_millis: u64,
        combat: &crate::arena::combat::CombatCatalog,
    ) -> Result<Vec<Vec<u8>>, TrialError> {
        self.scene_frames(player, now_millis, false, Some(combat), None)
    }

    pub fn reentry_frames(
        &mut self,
        player: &Player,
        now_millis: u64,
        combat: &crate::arena::combat::CombatCatalog,
    ) -> Result<Vec<Vec<u8>>, TrialError> {
        self.scene_frames(player, now_millis, true, Some(combat), None)
    }

    pub(crate) fn take_world(&mut self) -> Option<World> {
        self.world.take()
    }

    pub(crate) fn reentry_frames_with_world(
        &mut self,
        player: &Player,
        now_millis: u64,
        combat: &crate::arena::combat::CombatCatalog,
        world: &mut World,
    ) -> Result<Vec<Vec<u8>>, TrialError> {
        self.scene_frames(player, now_millis, true, Some(combat), Some(world))
    }

    fn scene_frames(
        &mut self,
        player: &Player,
        now_millis: u64,
        reenter: bool,
        combat: Option<&crate::arena::combat::CombatCatalog>,
        shared_world: Option<&mut World>,
    ) -> Result<Vec<Vec<u8>>, TrialError> {
        let world = shared_world.or(self.world.as_mut()).ok_or(TrialError::Protocol)?;
        let mut frames = world
            .enter(player, now_millis, 0, None)
            .map_err(|_| TrialError::Protocol)?;
        let plan = self.plan();
        frames.push(trial_messages::encode_match_game_sync(MATCH_TYPE));
        frames.push(trial_messages::encode_combat_garage_mode(STAGE_GARAGE_MODE));
        let update = if let Some(combat) =
            combat.filter(|_| self.plan_applied)
        {
            crate::arena_messages::update_tank_plan(
                player.id.get() as u64,
                &plan,
                crate::arena_messages::plan_mass(combat, &plan),
                TankUpdateSource::Init3,
                combat,
                crate::blueprints::garage_mode(plan.id),
            )
        } else {
            trial_messages::encode_update_tank(
                player.id.get() as u64,
                TankUpdateSource::Init3,
                &plan,
                MASS,
                MASS_CENTER,
                INERTIA,
            )
        };
        frames.push(update.map_err(|_| TrialError::Protocol)?);
        frames.push(trial_messages::encode_item_sync_bag(&self.editor_bag()));
        if !self.intro_editor_pending && (!reenter || self.editor_open) {
            frames.push(
                trial_messages::encode_init_editor_tank(0, &plan, &[], 0)
                    .map_err(|_| TrialError::Protocol)?,
            );
        }
        frames.push(trial_messages::encode_stage_state(if self.finished {
            3
        } else if self.started {
            2
        } else {
            PREPARE_STATE
        }));
        if let Some(task) = self.current_task {
            frames.push(trial_messages::encode_task_add(task));
            if reenter && self.stage == WAVE_STAGE_ID && task == 100 && self.wave.len() < 3 {
                frames.push(trial_messages::encode_task_update(100, 0, 3 - self.wave.len() as u32));
            }
        }
        if reenter && let Some((guid, task)) = self.area_trigger {
            if let Some((type_id, pos, _)) = Self::area_target(task) {
                frames.push(trial_messages::encode_stage_area_trigger(guid, type_id, pos));
            }
        }
        if reenter && let Some(course) = self.ring_course() {
            if let Some(ids) = self.course_rings {
                for (index, (guid, pos)) in ids.into_iter().zip(course.positions).enumerate() {
                    if self.ring_visited & (1 << index) == 0 || self.ring_pending == Some(index) {
                        frames.push(trial_messages::encode_stage_area_trigger(guid, course.kind, pos));
                    }
                }
                let displayed = self.ring_visited.count_ones().min(2);
                if displayed > 0 {
                    frames.push(trial_messages::encode_task_update(course.task, 0, displayed));
                }
            }
        }
        Ok(frames)
    }

    /// Current session-only stage plan used by entry and the refit editor.
    pub fn plan(&self) -> BlueprintData {
        self.plan.clone()
    }

    /// A shared combat room owns the live body after damage.
    pub(crate) fn sync_live_plan(&mut self, plan: BlueprintData) {
        self.plan = plan;
        self.plan_applied = true;
    }

    pub fn editor_bag(&self) -> Vec<ItemAmount> {
        self.editor_bag_for(&self.plan)
    }

    pub(crate) fn editor_bag_for(&self, plan: &BlueprintData) -> Vec<ItemAmount> {
        if matches!(self.stage, DELETE_STAGE_ID | EMP_STAGE_ID) {
            return starter_inventory(self.stage)
                .expect("stage starter must exist before its editor is entered")
                .into_iter()
                .filter_map(|(type_id, available)| {
                    let used = plan.plan.iter().filter(|block| block.block_type == type_id).count();
                    let amount = available.saturating_sub(used as u16);
                    (amount > 0).then_some(ItemAmount { type_id, amount })
                })
                .collect();
        }
        crate::stages::trial_stage_entry(self.stage)
            .and_then(|entry| entry.items.as_deref())
            .unwrap_or_default()
            .iter()
            .map(|(type_id, amount)| {
                let used = plan.plan
                    .iter()
                    .filter(|block| block.block_type == *type_id)
                    .fold(0_u16, |count, _| count.saturating_add(1));
                ItemAmount {
                    type_id: *type_id,
                    amount: (*amount).saturating_sub(used),
                }
            })
            .collect()
    }

    /// Save this session's editor plan without persisting a garage blueprint.
    pub fn apply_plan(&mut self, mut plan: BlueprintData) {
        let mut reused = std::collections::BTreeSet::new();
        for block in &mut plan.plan {
            if !self
                .plan
                .plan
                .iter()
                .any(|old| old.id == block.id && old.block_type == block.block_type)
                || !reused.insert(block.id)
            {
                block.id = crate::world::next_entity_guid();
            }
        }
        plan.id = STAGE_SLOT_BLUEPRINT_ID;
        self.plan = plan;
        self.plan_applied = true;
    }

    /// Apply a validated 1010 record and advance its first objective once.
    /// The one-block threshold and 10 -> 20 timing are private policy.
    pub(crate) fn record_first_stage_plan(&mut self, plan: BlueprintData) -> (bool, bool) {
        let changed = crate::trial_messages::StaticBlueprintData::from_blueprint(&self.plan)
            != crate::trial_messages::StaticBlueprintData::from_blueprint(&plan);
        if changed {
            self.apply_plan(plan);
        }
        let completed = self.current_task == Some(10)
            && self.plan.plan.iter().any(|block| block.block_type == 1_003_100);
        if completed {
            self.current_task = Some(20);
        }
        (changed, completed)
    }

    /// Private completion rule based on the recovered native removal guide.
    /// The task table's type-5 argument is 2010; its server meaning is unknown.
    pub(crate) fn record_delete_stage_plan(&mut self, plan: BlueprintData) -> (bool, bool) {
        let guided = |block: &crate::trial_messages::BlueprintBlock| {
            block.block_type == 3090 && block.position.as_slice() == &[0, 7, 1]
        };
        let before = self.plan.plan.iter().filter(|block| block.block_type == 3090).count();
        let after = plan.plan.iter().filter(|block| block.block_type == 3090).count();
        let removed = self.plan.plan.iter().any(guided)
            && !plan.plan.iter().any(guided)
            && after < before;
        let changed = crate::trial_messages::StaticBlueprintData::from_blueprint(&self.plan)
            != crate::trial_messages::StaticBlueprintData::from_blueprint(&plan);
        if changed {
            self.apply_plan(plan);
        }
        let completed = self.stage == DELETE_STAGE_ID && self.current_task == Some(61) && removed;
        if completed {
            self.current_task = Some(62);
        }
        (changed, completed)
    }

    /// 1280 follows actual application of a validated 3311020-equipped plan.
    pub(crate) fn record_builder_stage_plan(&mut self, plan: BlueprintData) -> (bool, bool) {
        let changed = crate::trial_messages::StaticBlueprintData::from_blueprint(&self.plan)
            != crate::trial_messages::StaticBlueprintData::from_blueprint(&plan);
        if changed {
            self.apply_plan(plan);
        }
        let completed = self.stage == BUILDER_STAGE_ID && self.current_task == Some(1280)
            && self.plan.plan.iter().any(|block| block.block_type == 3_311_020);
        if completed {
            self.current_task = Some(1200);
        }
        (changed, completed)
    }

    /// Circles from info_temp_trigger_spawn for scene groups 110, 132 and 227.
    fn area_target(task: u32) -> Option<(u32, [f32; 3], f32)> {
        match task {
            20 => Some((5020, [-2565.0, 15.0, 2035.0], 100.0)),
            40 => Some((5021, [-2030.0, 15.0, 1510.0], 100.0)),
            62 => Some((5039, [-880.0, 100.0, 50.0], 100.0)),
            63 => Some((5033, [-880.0, 100.0, 400.0], 200.0)),
            // Scene 115, info_temp_trigger_spawn. The second ring requires task 150.
            150 => Some((5024, [140.0, 15.0, 340.0], 100.0)),
            160 => Some((5025, [120.0, -20.0, -250.0], 100.0)),
            1200 => Some((5042, [-109.0, 2.0, 768.0], 180.0)),
            1210 => Some((5043, [-109.0, 239.0, 2377.0], 180.0)),
            _ => None,
        }
    }

    fn builder_stage_area(&self) -> Option<(u32, u32, [f32; 3], bool)> {
        if self.stage != BUILDER_STAGE_ID || !self.started || self.finished {
            return None;
        }
        let task = self.current_task.filter(|task| matches!(*task, 1200 | 1210))?;
        let (kind, target, radius) = Self::area_target(task)?;
        let snapshot = self.snapshot?;
        if !snapshot.pos.iter().all(|value| value.is_finite()) {
            return None;
        }
        let distance_squared = (0..3).map(|axis| {
            let delta = snapshot.pos[axis] - target[axis];
            delta * delta
        }).sum::<f32>();
        Some((task, kind, target, distance_squared <= radius * radius))
    }

    pub(crate) fn builder_stage_finish_reached(&self, supported: bool) -> bool {
        supported && self.builder_stage_area().is_some_and(|(task, _, _, inside)| task == 1210 && inside)
    }

    /// `supported` comes from a live owner-placed builder shape under the tank.
    /// The caller persists the last task before passing `first_pass`.
    pub(crate) fn advance_builder_stage_area(
        &mut self,
        supported: bool,
        first_pass: Option<bool>,
    ) -> Vec<Vec<u8>> {
        let Some((task, kind, target, inside)) = self.builder_stage_area() else {
            return Vec::new();
        };
        let mut frames = Vec::new();
        if self.area_trigger.is_none() {
            let guid = crate::world::next_entity_guid();
            self.area_trigger = Some((guid, task));
            frames.push(trial_messages::encode_stage_area_trigger(guid, kind, target));
        }
        if !inside || !supported || (task == 1210 && first_pass.is_none()) {
            return frames;
        }
        if let Some((guid, _)) = self.area_trigger.take() {
            frames.push(crate::arena_messages::delete_entity(guid));
        }
        frames.push(trial_messages::encode_task_update(task, 0, 1));
        frames.push(trial_messages::encode_task_finish(task));
        if task == 1200 {
            self.current_task = Some(1210);
            frames.push(trial_messages::encode_task_add(1210));
        } else if let Some(first_pass) = first_pass {
            self.current_task = None;
            self.finished = true;
            frames.push(trial_messages::encode_stage_state(3));
            frames.push(trial_messages::encode_stage_finish(1, u8::from(first_pass), BUILDER_STAGE_ID));
        }
        frames
    }

    fn inside_area(&self, target: [f32; 3], radius: f32) -> Option<bool> {
        let snapshot = self.snapshot?;
        if !snapshot.pos.iter().all(|value| value.is_finite()) {
            return None;
        }
        let dx = snapshot.pos[0] - target[0];
        let dz = snapshot.pos[2] - target[2];
        // The start of the leap course runs below its first platform.
        let dy = if self.stage == LEAP_STAGE_ID { snapshot.pos[1] - target[1] } else { 0.0 };
        Some(dx * dx + dy * dy + dz * dz <= radius * radius)
    }

    fn course_area(&self) -> Option<(u32, u32, [f32; 3], bool)> {
        if !self.started || self.finished {
            return None;
        }
        let task = self.current_task?;
        match (self.stage, task) {
            (DELETE_STAGE_ID, 62 | 63) | (LEAP_STAGE_ID, 150 | 160) => {}
            _ => return None,
        }
        let (kind, target, radius) = Self::area_target(task)?;
        Some((task, kind, target, self.inside_area(target, radius)?))
    }

    pub(crate) fn course_finish_reached(&self) -> bool {
        self.course_area().is_some_and(|(task, _, _, reached)| matches!(task, 63 | 160) && reached)
    }

    /// The caller must persist completion before passing `first_pass` for the final ring.
    pub(crate) fn advance_course_area(&mut self, first_pass: Option<bool>) -> Vec<Vec<u8>> {
        let Some((task, kind, target, reached)) = self.course_area() else {
            return Vec::new();
        };
        let mut frames = Vec::new();
        if self.area_trigger.is_none() {
            let guid = crate::world::next_entity_guid();
            self.area_trigger = Some((guid, task));
            frames.push(trial_messages::encode_stage_area_trigger(guid, kind, target));
        }
        if !reached || (matches!(task, 63 | 160) && first_pass.is_none()) {
            return frames;
        }
        if let Some((guid, _)) = self.area_trigger.take() {
            frames.push(crate::arena_messages::delete_entity(guid));
        }
        frames.push(trial_messages::encode_task_update(task, 0, 1));
        frames.push(trial_messages::encode_task_finish(task));
        if matches!(task, 62 | 150) {
            let next = if task == 62 { 63 } else { 160 };
            self.current_task = Some(next);
            frames.push(trial_messages::encode_task_add(next));
        } else if let Some(first_pass) = first_pass {
            self.current_task = None;
            self.finished = true;
            frames.push(trial_messages::encode_stage_state(3));
            frames.push(trial_messages::encode_stage_finish(1, u8::from(first_pass), self.stage));
        }
        frames
    }

    fn advance_first_stage(&mut self, from: u32, next: u32) -> Vec<Vec<u8>> {
        if self.stage != FIRST_STAGE_ID || self.current_task != Some(from) {
            return Vec::new();
        }
        self.current_task = Some(next);
        vec![
            trial_messages::encode_task_update(from, 0, 1),
            trial_messages::encode_task_finish(from),
            trial_messages::encode_task_add(next),
        ]
    }

    pub(crate) fn first_stage_task_is(&self, task: u32) -> bool {
        self.stage == FIRST_STAGE_ID && self.started && self.current_task == Some(task)
    }

    pub(crate) fn first_stage_npc(&self) -> Option<u64> {
        self.npc_guid
    }

    pub(crate) fn set_first_stage_npc(&mut self, guid: u64) {
        self.npc_guid = Some(guid);
    }

    pub(crate) fn note_first_stage_kill(&mut self, guid: u64) {
        if self.first_stage_task_is(60) && self.npc_guid == Some(guid) {
            self.pending_npc_kill = Some(guid);
        }
    }

    pub(crate) fn pending_first_stage_kill(&self) -> Option<u64> {
        self.pending_npc_kill
    }

    /// Only the stage's own NPC death, already confirmed by room settlement,
    /// can finish the final objective.
    pub(crate) fn advance_first_stage_kill(&mut self, guid: u64, first_pass: bool) -> Vec<Vec<u8>> {
        if !self.first_stage_task_is(60) || self.npc_guid != Some(guid) {
            return Vec::new();
        }
        self.current_task = None;
        self.pending_npc_kill = None;
        self.finished = true;
        vec![
            trial_messages::encode_task_update(60, 0, 1),
            trial_messages::encode_task_finish(60),
            trial_messages::encode_stage_state(3),
            trial_messages::encode_stage_finish(1, u8::from(first_pass), FIRST_STAGE_ID),
        ]
    }

    pub(crate) fn defeat_first_stage(&mut self) -> Vec<Vec<u8>> {
        if self.stage != FIRST_STAGE_ID
            || !self.started
            || self.finished
            || self.pending_npc_kill.is_some()
        {
            return Vec::new();
        }
        self.finished = true;
        self.current_task = None;
        vec![
            trial_messages::encode_stage_state(3),
            trial_messages::encode_stage_finish(0, 0, FIRST_STAGE_ID),
        ]
    }

    pub(crate) fn needs_first_wave(&self) -> bool {
        self.stage == WAVE_STAGE_ID && self.started && !self.finished
            && self.current_task == Some(90) && self.wave.is_empty()
    }

    pub(crate) fn set_wave(&mut self, targets: Vec<u64>) {
        self.wave = targets;
    }

    pub(crate) fn wave_target(&self, guid: u64) -> Option<(u32, usize)> {
        if self.stage != WAVE_STAGE_ID || !self.started || self.finished || !self.wave.contains(&guid) {
            return None;
        }
        Some((self.current_task?, self.wave.len()))
    }

    pub(crate) fn credit_wave_target(
        &mut self, guid: u64, next: Vec<u64>, first_pass: Option<bool>,
    ) -> Vec<Vec<u8>> {
        let Some((task, remaining)) = self.wave_target(guid) else { return Vec::new() };
        if task == 90 && next.len() == 3 {
            self.wave = next;
            self.current_task = Some(100);
            return vec![
                trial_messages::encode_task_update(90, 0, 1),
                trial_messages::encode_task_finish(90),
                trial_messages::encode_task_add(100),
            ];
        }
        if task != 100 || (remaining == 1 && first_pass.is_none()) {
            return Vec::new();
        }
        self.wave.retain(|id| *id != guid);
        let mut frames = vec![trial_messages::encode_task_update(100, 0, 3 - self.wave.len() as u32)];
        if self.wave.is_empty() && let Some(first) = first_pass {
            self.finished = true;
            self.current_task = None;
            frames.extend([
                trial_messages::encode_task_finish(100),
                trial_messages::encode_stage_state(3),
                trial_messages::encode_stage_finish(1, u8::from(first), WAVE_STAGE_ID),
            ]);
        }
        frames
    }

    pub(crate) fn defeat_wave(&mut self) -> Vec<Vec<u8>> {
        if self.stage != WAVE_STAGE_ID || self.finished || !self.started {
            return Vec::new();
        }
        self.finished = true;
        self.wave.clear();
        self.current_task = None;
        vec![trial_messages::encode_stage_state(3), trial_messages::encode_stage_finish(0, 0, WAVE_STAGE_ID)]
    }

    pub(crate) fn melee_stage_task(&self) -> Option<u32> {
        (self.stage == MELEE_STAGE_ID && self.started && !self.finished)
            .then_some(self.current_task)
            .flatten()
            .filter(|task| matches!(*task, 66 | 67 | 68))
    }

    pub(crate) fn melee_stage_npc(&self) -> Option<u64> {
        self.melee_stage_task().and(self.npc_guid)
    }

    pub(crate) fn set_melee_stage_npc(&mut self, guid: u64) {
        self.npc_guid = Some(guid);
    }

    pub(crate) fn note_melee_stage_kill(&mut self, guid: u64) {
        if self.melee_stage_npc() == Some(guid) {
            self.pending_npc_kill = Some(guid);
        }
    }

    pub(crate) fn pending_melee_stage_kill(&self) -> Option<(u32, u64)> {
        Some((self.melee_stage_task()?, self.pending_npc_kill?))
    }

    /// The caller supplies only a confirmed room death and, for the final
    /// task, the result of the persistent completion write.
    pub(crate) fn advance_melee_stage_kill(
        &mut self,
        guid: u64,
        next_npc: Option<u64>,
        first_pass: Option<bool>,
    ) -> Vec<Vec<u8>> {
        let Some((task, pending)) = self.pending_melee_stage_kill() else {
            return Vec::new();
        };
        if guid != pending || self.npc_guid != Some(guid) {
            return Vec::new();
        }
        if task < 68 {
            let Some(next_npc) = next_npc else { return Vec::new() };
            self.npc_guid = Some(next_npc);
            self.pending_npc_kill = None;
            self.current_task = Some(task + 1);
            return vec![
                trial_messages::encode_task_update(task, 0, 1),
                trial_messages::encode_task_finish(task),
                trial_messages::encode_task_add(task + 1),
            ];
        }
        let Some(first_pass) = first_pass else { return Vec::new() };
        self.current_task = None;
        self.npc_guid = None;
        self.pending_npc_kill = None;
        self.finished = true;
        vec![
            trial_messages::encode_task_update(task, 0, 1),
            trial_messages::encode_task_finish(task),
            trial_messages::encode_stage_state(3),
            trial_messages::encode_stage_finish(1, u8::from(first_pass), MELEE_STAGE_ID),
        ]
    }

    pub(crate) fn defeat_melee_stage(&mut self) -> Vec<Vec<u8>> {
        if self.melee_stage_task().is_none() {
            return Vec::new();
        }
        self.current_task = None;
        self.npc_guid = None;
        self.pending_npc_kill = None;
        self.finished = true;
        vec![
            trial_messages::encode_stage_state(3),
            trial_messages::encode_stage_finish(0, 0, MELEE_STAGE_ID),
        ]
    }

    pub(crate) fn emp_stage_npc(&self) -> Option<u64> {
        (self.stage == EMP_STAGE_ID && self.started && !self.finished
            && self.current_task == Some(220)).then_some(self.npc_guid).flatten()
    }

    pub(crate) fn emp_stage_needs_spawn(&self) -> bool {
        self.stage == EMP_STAGE_ID && self.started && !self.finished
            && self.current_task == Some(220) && self.npc_guid.is_none()
    }

    pub(crate) fn set_emp_stage_npc(&mut self, guid: u64) {
        self.npc_guid = Some(guid);
    }

    pub(crate) fn finish_emp_stage(&mut self, guid: u64, first_pass: bool) -> Vec<Vec<u8>> {
        if self.emp_stage_npc() != Some(guid) {
            return Vec::new();
        }
        self.current_task = None;
        self.npc_guid = None;
        self.finished = true;
        vec![
            trial_messages::encode_task_update(220, 0, 1),
            trial_messages::encode_task_finish(220),
            trial_messages::encode_stage_state(3),
            trial_messages::encode_stage_finish(1, u8::from(first_pass), EMP_STAGE_ID),
        ]
    }

    pub(crate) fn defeat_emp_stage(&mut self) -> Vec<Vec<u8>> {
        if self.emp_stage_npc().is_none() { return Vec::new(); }
        self.current_task = None;
        self.npc_guid = None;
        self.finished = true;
        vec![trial_messages::encode_stage_state(3),
             trial_messages::encode_stage_finish(0, 0, EMP_STAGE_ID)]
    }

    fn ring_course(&self) -> Option<&'static RingCourse> {
        let course = match self.stage {
            SHIELD_STAGE_ID => &SHIELD_COURSE,
            JET_STAGE_ID => &JET_COURSE,
            _ => return None,
        };
        (self.started && !self.finished && self.current_task == Some(course.task)).then_some(course)
    }

    /// Each instance has its own stable GUID. The original row does not
    /// impose a traversal order, so the private server accepts any order.
    pub(crate) fn start_course_rings(&mut self) -> Vec<Vec<u8>> {
        let Some(course) = self.ring_course() else { return Vec::new() };
        if self.course_rings.is_some() {
            return Vec::new();
        }
        let ids = std::array::from_fn(|_| crate::world::next_entity_guid());
        self.course_rings = Some(ids);
        ids.into_iter().zip(course.positions)
            .map(|(guid, pos)| trial_messages::encode_stage_area_trigger(guid, course.kind, pos))
            .collect()
    }

    pub(crate) fn advance_course_ring(&mut self) -> Vec<Vec<u8>> {
        let Some(course) = self.ring_course() else { return Vec::new() };
        if self.ring_pending.is_some() {
            return Vec::new();
        }
        let (Some(ids), Some(snapshot)) = (self.course_rings, self.snapshot) else {
            return Vec::new();
        };
        if !snapshot.pos.iter().all(|value| value.is_finite()) {
            return Vec::new();
        }
        for (index, pos) in course.positions.into_iter().enumerate() {
            if self.ring_visited & (1 << index) != 0 {
                continue;
            }
            // The jet course has multiple elevations. Preserve the original
            // horizontal check only for the existing shield course.
            let dx = snapshot.pos[0] - pos[0];
            let dz = snapshot.pos[2] - pos[2];
            let dy = if self.stage == JET_STAGE_ID { snapshot.pos[1] - pos[1] } else { 0.0 };
            if dx * dx + dy * dy + dz * dz > 100.0 * 100.0 {
                continue;
            }
            self.ring_visited |= 1 << index;
            let count = self.ring_visited.count_ones();
            if count == 3 {
                // Do not publish the last update until completion persists.
                self.ring_pending = Some(index);
                return Vec::new();
            }
            return vec![
                crate::arena_messages::delete_entity(ids[index]),
                trial_messages::encode_task_update(course.task, 0, count),
            ];
        }
        Vec::new()
    }

    pub(crate) fn ring_completion_pending(&self) -> bool {
        self.ring_course().is_some() && self.ring_pending.is_some()
    }

    pub(crate) fn finish_ring_course(&mut self, first_pass: bool) -> Vec<Vec<u8>> {
        if !self.ring_completion_pending() {
            return Vec::new();
        }
        let Some(course) = self.ring_course() else { return Vec::new() };
        let ids = self.course_rings.expect("active rings");
        let index = self.ring_pending.take().expect("pending circle");
        self.current_task = None;
        self.finished = true;
        vec![
            crate::arena_messages::delete_entity(ids[index]),
            trial_messages::encode_task_update(course.task, 0, 3),
            trial_messages::encode_task_finish(course.task),
            trial_messages::encode_stage_state(3),
            trial_messages::encode_stage_finish(1, u8::from(first_pass), self.stage),
        ]
    }

    pub(crate) fn defeat_ring_course(&mut self) -> Vec<Vec<u8>> {
        if self.ring_pending.is_some() {
            return Vec::new();
        }
        let mut output = Vec::new();
        if let Some(ids) = self.course_rings {
            for (index, guid) in ids.into_iter().enumerate() {
                if self.ring_visited & (1 << index) == 0 {
                    output.push(crate::arena_messages::delete_entity(guid));
                }
            }
        }
        self.current_task = None;
        self.finished = true;
        output.push(trial_messages::encode_stage_state(3));
        output.push(trial_messages::encode_stage_finish(0, 0, self.stage));
        output
    }

    /// Client positions own native movement. The private stage rule tests the
    /// recovered 100-unit circle in the horizontal plane.
    pub(crate) fn advance_first_stage_area(&mut self) -> Vec<Vec<u8>> {
        let Some(task) = self.current_task else { return Vec::new() };
        if !self.first_stage_task_is(task) {
            return Vec::new();
        }
        let Some((kind, target, radius)) = Self::area_target(task) else { return Vec::new() };
        let Some(reached) = self.inside_area(target, radius) else { return Vec::new() };
        let mut frames = Vec::new();
        if self.area_trigger.is_none() {
            let guid = crate::world::next_entity_guid();
            self.area_trigger = Some((guid, task));
            frames.push(trial_messages::encode_stage_area_trigger(guid, kind, target));
        }
        if reached {
            if let Some((guid, _)) = self.area_trigger.take() {
                frames.push(crate::arena_messages::delete_entity(guid));
            }
            frames.extend(self.advance_first_stage(task, if task == 20 { 30 } else { 41 }));
        }
        frames
    }

    /// Game4633 has no angle field. Its native sender reports the completed
    /// camera alignment, and only the currently active rotation task may use it.
    pub(crate) fn advance_first_stage_rotation(&mut self) -> Vec<Vec<u8>> {
        if self.first_stage_task_is(30) {
            self.advance_first_stage(30, 40)
        } else if self.first_stage_task_is(50) {
            self.advance_first_stage(50, 60)
        } else {
            Vec::new()
        }
    }

    pub(crate) fn advance_first_stage_refit(&mut self) -> Vec<Vec<u8>> {
        if self.first_stage_task_is(41)
            && self.plan.plan.iter().any(|block| block.block_type == 1_004_042)
        {
            self.advance_first_stage(41, 50)
        } else {
            Vec::new()
        }
    }

    /// Game4631 `s_stage_start`; the client drives the countdown itself.
    pub fn start(&mut self) -> Result<(), TrialError> {
        self.started = true;
        Ok(())
    }

    /// Decode one stage message. Nothing is derived from the values: they are
    /// kept as typed per-session state only.
    pub fn handle(
        &mut self,
        player: PlayerId,
        message_id: u16,
        payload: &[u8],
    ) -> Result<(), TrialError> {
        match message_id {
            MSG_EDITOR_STATE => {
                if payload.len() != 1 {
                    return Err(TrialError::Protocol);
                }
                self.editor_open = payload[0] != 0;
            }
            MSG_TASK_ONLINE_TIME => {
                if !payload.is_empty() {
                    return Err(TrialError::Protocol);
                }
            }
            MSG_FPS_LOG => {
                if payload.len() != 6 {
                    return Err(TrialError::Protocol);
                }
            }
            MSG_CHECK_DELTA_TIME => {
                if payload.len() != 8 {
                    return Err(TrialError::Protocol);
                }
                self.delta_millis = Some(u64::from_be_bytes(payload.try_into().unwrap()));
            }
            client_gameplay::MSG_STATE_SYNC
            | client_gameplay::MSG_INPUT_SYNC
            | client_gameplay::MSG_SYNC_CLIENT_PHYSICS
            | client_gameplay::MSG_TOGGLE_CLIENT_SIMULATE_REPLY => {
                match client_gameplay::decode(message_id, payload)
                    .map_err(|_| TrialError::Protocol)?
                {
                    Action::StateSync(sync) => self.state_sync = Some(sync),
                    Action::InputSync(input) => {
                        if input.target_guid != player.get() as u64 {
                            return Err(TrialError::Protocol);
                        }
                        self.input = Some(input);
                    }
                    Action::ClientPhysics(snapshot) => self.snapshot = Some(snapshot),
                    Action::ToggleClientSimulate(reply) => self.simulate = Some(reply),
                }
            }
            _ => return Err(TrialError::Protocol),
        }
        Ok(())
    }
}


