//! Runtime adapter for the evidence-gated B1 skill engine.
//!
//! This module joins the authoritative room roster to
//! [`crate::combat_skill_effects::EffectEngine`]. It deliberately keeps target
//! radius, target count and team relation optional: a missing value becomes
//! [`SkillRuntimeError::Blocked`] instead of a private-server default.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Instant;

use crate::arena::{ArenaRoom, Participation};
use crate::arena_infinite::ArenaFrame;
use crate::combat_skill_effects::{
    BuffEffect, EffectEngine, EffectEvent, EffectEventKind, EvidenceGap, Reapply, SkillCooldown,
    SkillEffectError, SkillEffectSpec, SkillPhase, TargetCandidate, TargetError, TargetPolicy,
    select_targets,
};

/// One combat participant assembled from `ArenaRoom` authority. Dead members
/// remain in the snapshot so reconciliation can distinguish death from leave.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoomSkillParticipant {
    pub guid: u64,
    /// Latest authoritative tank position.
    pub position: [f32; 3],
    /// `None` means neither the combat team map nor the robot entry has a team.
    pub team: Option<u32>,
    /// Combined `combat_alive`/infinite-rules state.
    pub alive: bool,
    pub bot: bool,
}

/// Stable key for one skill block on one tank.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SkillBlock {
    pub owner: u64,
    pub block_guid: u64,
}

/// One participant snapshot sorted by GUID.
pub fn room_participants(room: &ArenaRoom) -> Vec<RoomSkillParticipant> {
    let mut participants = BTreeMap::new();
    for member in room.members.values().filter(|member| {
        member.entered && !member.dismantled && member.participation == Participation::Combat
    }) {
        let guid = member.player.id.get() as u64;
        let alive = room.combat_alive.get(&guid).copied().unwrap_or(true)
            && room
                .infinite
                .as_ref()
                .and_then(|rules| rules.competitor(guid))
                .is_none_or(|competitor| competitor.alive);
        participants.insert(
            guid,
            RoomSkillParticipant {
                guid,
                position: member.snapshot.pos,
                team: room.combat_teams.get(&guid).map(|team| u32::from(*team)),
                alive,
                bot: false,
            },
        );
    }
    for guid in room.bots.guids() {
        let Some(actor) = room.bots.actor(guid) else {
            continue;
        };
        let team = room
            .combat_teams
            .get(&guid)
            .map(|team| u32::from(*team))
            .or_else(|| room.bots.entry(guid).map(|entry| entry.team_id));
        let alive = actor.is_alive()
            && room.combat_alive.get(&guid) != Some(&false)
            && room
                .infinite
                .as_ref()
                .and_then(|rules| rules.competitor(guid))
                .is_none_or(|competitor| competitor.alive);
        participants.entry(guid).or_insert(RoomSkillParticipant {
            guid,
            position: actor.snapshot().pos,
            team,
            alive,
            bot: true,
        });
    }
    participants.into_values().collect()
}

/// GUIDs currently alive according to the room's authoritative state.
pub fn room_alive_guids(room: &ArenaRoom) -> BTreeSet<u64> {
    room_participants(room)
        .into_iter()
        .filter(|participant| participant.alive)
        .map(|participant| participant.guid)
        .collect()
}

/// Convert buff lifecycle events into room-broadcast frames.
pub fn event_frames(events: &[EffectEvent]) -> Vec<ArenaFrame> {
    events
        .iter()
        .map(|event| ArenaFrame {
            to: None,
            body: event.frame(),
        })
        .collect()
}

/// The B1 row only supplies a radius. Team relation and target cap stay
/// unresolved until the caller records separate evidence.
pub fn policy_from_spec(spec: &SkillEffectSpec) -> TargetPolicy {
    TargetPolicy {
        radius: spec.target_radius,
        scope: None,
        max_targets: None,
    }
}

/// Select living room participants using an explicit target policy.
pub fn select_room_targets(
    room: &ArenaRoom,
    policy: &TargetPolicy,
    origin: [f32; 3],
    source_team: u32,
) -> Result<Vec<RoomSkillParticipant>, SkillRuntimeError> {
    select_participants(policy, origin, source_team, &room_participants(room))
}

/// Select living participants from an already assembled room snapshot.
pub fn select_participants(
    policy: &TargetPolicy,
    origin: [f32; 3],
    source_team: u32,
    participants: &[RoomSkillParticipant],
) -> Result<Vec<RoomSkillParticipant>, SkillRuntimeError> {
    if policy.radius.is_none() {
        return Err(SkillRuntimeError::Blocked(EvidenceGap::TargetRadius));
    }
    if policy.scope.is_none() {
        return Err(SkillRuntimeError::Blocked(EvidenceGap::TeamRelation));
    }
    if policy.max_targets.is_none() {
        return Err(SkillRuntimeError::Blocked(EvidenceGap::TargetCount));
    }

    let mut by_guid = BTreeMap::new();
    let mut candidates = Vec::new();
    for participant in participants.iter().filter(|participant| participant.alive) {
        let team = participant
            .team
            .ok_or(SkillRuntimeError::Blocked(EvidenceGap::TeamRelation))?;
        by_guid.insert(participant.guid, *participant);
        candidates.push(TargetCandidate {
            guid: participant.guid,
            team,
            pos: participant.position,
        });
    }
    let selected = select_targets(policy, origin, source_team, &candidates)
        .map_err(SkillRuntimeError::from)?;
    Ok(selected
        .into_iter()
        .filter_map(|target| by_guid.remove(&target.guid))
        .collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct EffectKey {
    target: u64,
    type_id: u32,
    skin_type: u32,
}

struct BlockState {
    cooldown: SkillCooldown,
    phase: Option<SkillPhase>,
}

impl Default for BlockState {
    fn default() -> Self {
        Self {
            cooldown: SkillCooldown::new(),
            phase: None,
        }
    }
}

/// Room-owned B1 runtime state. The numeric skill rows remain in
/// [`SkillEffectSpec`], and all 324/394/325 encoding remains in
/// [`EffectEngine`].
#[derive(Default)]
pub struct CombatSkillRuntime {
    blocks: BTreeMap<SkillBlock, BlockState>,
    effects: EffectEngine,
    effect_sources: BTreeMap<EffectKey, u64>,
}

impl CombatSkillRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    /// Accept a cast for one owner/block pair and open its phase and `cd`.
    pub fn begin_block_cast(
        &mut self,
        block: SkillBlock,
        spec: &SkillEffectSpec,
        now: Instant,
    ) -> Result<SkillPhase, SkillRuntimeError> {
        let state = self.blocks.entry(block).or_default();
        let phase = state
            .cooldown
            .begin(spec, now)
            .map_err(SkillRuntimeError::from)?;
        state.phase = Some(phase);
        Ok(phase)
    }

    pub fn phase(&self, block: SkillBlock) -> Option<SkillPhase> {
        self.blocks.get(&block).and_then(|state| state.phase)
    }

    pub fn cooldown_remaining(&self, block: SkillBlock, now: Instant) -> f32 {
        self.blocks
            .get(&block)
            .map_or(0.0, |state| state.cooldown.remaining_seconds(now))
    }

    /// Apply one buff using explicit participant teams.
    pub fn apply_participant_effect(
        &mut self,
        source: &RoomSkillParticipant,
        target: &RoomSkillParticipant,
        buff: &BuffEffect,
        reapply: Reapply,
    ) -> Result<Option<EffectEvent>, SkillRuntimeError> {
        if !source.alive {
            return Err(SkillRuntimeError::ParticipantNotAlive(source.guid));
        }
        if !target.alive {
            return Err(SkillRuntimeError::ParticipantNotAlive(target.guid));
        }
        let source_team = source
            .team
            .ok_or(SkillRuntimeError::Blocked(EvidenceGap::TeamRelation))?;
        let target_team = target
            .team
            .ok_or(SkillRuntimeError::Blocked(EvidenceGap::TeamRelation))?;
        let event = self
            .effects
            .apply(
                source.guid,
                source_team,
                target.guid,
                target_team,
                buff,
                reapply,
            )
            .map_err(SkillRuntimeError::from)?;
        if let Some(event) = &event {
            self.track_event(event);
        }
        Ok(event)
    }

    /// Apply one buff after reading both participants from `ArenaRoom`.
    pub fn apply_room_effect(
        &mut self,
        room: &ArenaRoom,
        source: u64,
        target: u64,
        buff: &BuffEffect,
        reapply: Reapply,
    ) -> Result<Option<EffectEvent>, SkillRuntimeError> {
        let participants = room_participants(room);
        let source = find_participant(&participants, source)?;
        let target = find_participant(&participants, target)?;
        self.apply_participant_effect(&source, &target, buff, reapply)
    }

    /// Advance cast phases and buff timers. Expired buffs are Game325 events.
    pub fn tick(&mut self, elapsed_seconds: f32) -> Result<Vec<EffectEvent>, SkillRuntimeError> {
        for state in self.blocks.values_mut() {
            if let Some(phase) = state.phase.as_mut() {
                phase
                    .advance(elapsed_seconds)
                    .map_err(SkillRuntimeError::from)?;
                if phase.is_finished() {
                    state.phase = None;
                }
            }
        }
        let events = self
            .effects
            .tick(elapsed_seconds)
            .map_err(SkillRuntimeError::from)?;
        for event in &events {
            self.track_event(event);
        }
        Ok(events)
    }

    /// Tick the runtime and immediately clear states for dead or departed
    /// participants.
    pub fn tick_room(
        &mut self,
        room: &ArenaRoom,
        elapsed_seconds: f32,
    ) -> Result<Vec<EffectEvent>, SkillRuntimeError> {
        let mut events = self.tick(elapsed_seconds)?;
        events.extend(self.reconcile_room(room));
        Ok(events)
    }

    /// Tick the room runtime and return broadcast-ready Game324/325/394
    /// frames. Invalid tick deltas remain an explicit [`SkillEffectError`].
    pub fn tick_room_frames(
        &mut self,
        room: &ArenaRoom,
        elapsed_seconds: f32,
    ) -> Result<Vec<ArenaFrame>, SkillRuntimeError> {
        let events = self.tick_room(room, elapsed_seconds)?;
        Ok(event_frames(&events))
    }

    /// Remove every buff targeting one participant.
    pub fn remove_target(&mut self, target: u64) -> Vec<EffectEvent> {
        let events = self.effects.remove_all_from(target);
        for event in &events {
            self.track_event(event);
        }
        events
    }

    /// Remove every buff produced by one source.
    pub fn remove_source(&mut self, source: u64) -> Vec<EffectEvent> {
        let keys: Vec<_> = self
            .effect_sources
            .iter()
            .filter(|(_, effect_source)| **effect_source == source)
            .map(|(key, _)| *key)
            .collect();
        let mut events = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(event) = self.effects.remove(key.target, key.type_id, key.skin_type) {
                self.track_event(&event);
                events.push(event);
            }
        }
        events
    }

    /// Remove one exact target/type/skin state, the 1036 cancel path.
    pub fn remove_effect(
        &mut self,
        target: u64,
        type_id: u32,
        skin_type: u32,
    ) -> Option<EffectEvent> {
        let event = self.effects.remove(target, type_id, skin_type);
        if let Some(event) = &event {
            self.track_event(event);
        }
        event
    }

    /// Reconcile against a full combat roster. A participant that disappeared
    /// or is no longer alive loses both its own buffs and the buffs it sourced.
    pub fn reconcile_participants(
        &mut self,
        participants: &[RoomSkillParticipant],
    ) -> Vec<EffectEvent> {
        let present: BTreeSet<_> = participants
            .iter()
            .map(|participant| participant.guid)
            .collect();
        let alive: BTreeSet<_> = participants
            .iter()
            .filter(|participant| participant.alive)
            .map(|participant| participant.guid)
            .collect();
        self.blocks
            .retain(|block, _| present.contains(&block.owner));

        let stale: Vec<_> = self
            .effect_sources
            .iter()
            .filter(|(key, source)| !alive.contains(&key.target) || !alive.contains(*source))
            .map(|(key, _)| *key)
            .collect();
        let mut events = Vec::with_capacity(stale.len());
        for key in stale {
            if let Some(event) = self.effects.remove(key.target, key.type_id, key.skin_type) {
                self.track_event(&event);
                events.push(event);
            }
        }
        events
    }

    pub fn reconcile_room(&mut self, room: &ArenaRoom) -> Vec<EffectEvent> {
        self.reconcile_participants(&room_participants(room))
    }

    /// Reconcile death/leave state and return broadcast-ready Game325 frames.
    pub fn reconcile_room_frames(&mut self, room: &ArenaRoom) -> Vec<ArenaFrame> {
        let events = self.reconcile_room(room);
        event_frames(&events)
    }

    pub fn remaining(&self, target: u64, type_id: u32, skin_type: u32) -> Option<f32> {
        self.effects.remaining(target, type_id, skin_type)
    }

    pub fn spec_perms(&self, target: u64) -> BTreeSet<u8> {
        self.effects.spec_perms(target)
    }

    pub fn effect_count(&self) -> usize {
        self.effects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.effects.is_empty()
    }

    fn track_event(&mut self, event: &EffectEvent) {
        let key = EffectKey {
            target: event.target,
            type_id: event.type_id,
            skin_type: event.skin_type,
        };
        match event.kind {
            EffectEventKind::Added | EffectEventKind::Refreshed => {
                self.effect_sources.insert(key, event.source);
            }
            EffectEventKind::Removed | EffectEventKind::Expired => {
                self.effect_sources.remove(&key);
            }
        }
    }
}

fn find_participant(
    participants: &[RoomSkillParticipant],
    guid: u64,
) -> Result<RoomSkillParticipant, SkillRuntimeError> {
    participants
        .iter()
        .copied()
        .find(|participant| participant.guid == guid)
        .ok_or(SkillRuntimeError::UnknownParticipant(guid))
}

#[derive(Clone, Debug, PartialEq)]
pub enum SkillRuntimeError {
    Blocked(EvidenceGap),
    Effect(SkillEffectError),
    Target(TargetError),
    UnknownParticipant(u64),
    ParticipantNotAlive(u64),
}

impl From<SkillEffectError> for SkillRuntimeError {
    fn from(error: SkillEffectError) -> Self {
        match error {
            SkillEffectError::Blocked(mut gaps) if !gaps.is_empty() => {
                Self::Blocked(gaps.remove(0))
            }
            other => Self::Effect(other),
        }
    }
}

impl From<TargetError> for SkillRuntimeError {
    fn from(error: TargetError) -> Self {
        match error {
            TargetError::Blocked(mut gaps) if !gaps.is_empty() => Self::Blocked(gaps.remove(0)),
            other => Self::Target(other),
        }
    }
}

impl fmt::Display for SkillRuntimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blocked(gap) => write!(formatter, "skill runtime blocked: {gap}"),
            Self::Effect(error) => error.fmt(formatter),
            Self::Target(error) => error.fmt(formatter),
            Self::UnknownParticipant(guid) => {
                write!(formatter, "participant {guid} is not in the combat roster")
            }
            Self::ParticipantNotAlive(guid) => {
                write!(formatter, "participant {guid} is not alive")
            }
        }
    }
}

impl std::error::Error for SkillRuntimeError {}
