//! Universal combat skill-state engine for the original protocol buff channel.
//!
//! The engine only reads official skill-row fields passed in by the caller.
//! Duration comes from `info_skill.persist_time`; `type_id` must be a key of
//! the original `info_buff` table (see [`resolve_buff_type_id`]), because the
//! client calls `info_buff.DATA[type_id]` before it renders Game324. No
//! damage, healing or numeric strength is derived here, because none of the
//! nine supported skill rows carries such a field.
//!
                                                               //! * 324 `c_combat_add_buff_player`: guid uint64, type_id uint32, skin_type uint32
//! * 325 `c_combat_del_buff_player`: guid uint64, type_id uint32, skin_type uint32
//! * 394 `c_combat_refresh_buff_player`: guid uint64, type_id uint32, time_remain float

use std::collections::BTreeMap;
use std::fmt;

use serde::Deserialize;

use crate::{fields, wire};

pub const GAME_COMBAT_ADD_BUFF_PLAYER: u16 = 324;
pub const GAME_COMBAT_DEL_BUFF_PLAYER: u16 = 325;
pub const GAME_COMBAT_REFRESH_BUFF_PLAYER: u16 = 394;

/// Recovered `share_const.COMBAT_SPEC_*` values consumed by the server.
pub const COMBAT_SPEC_IMMUTE: u8 = 1;
pub const COMBAT_SPEC_CANT_AUTO_SHOOT: u8 = 5;
pub const COMBAT_SPEC_LOCK_FREE: u8 = 7;
pub const COMBAT_SPEC_INVISIBLE: u8 = 8;
pub const COMBAT_SPEC_LOCK_BAN: u8 = 12;

/// Verbatim `info_buff.spec_perm` rows for the buffs whose complete state
/// lifecycle is currently owned by this server.
const RECOVERED_SPEC_PERM: &[(u32, &[u8])] = &[
    (1_011, &[1, 14, 15]),
    (10_001, &[1, 14, 15]),
    (1_031, &[1]),
    (1_071, &[7, 5, 8]),
    (10_010, &[2]),
    (10_011, &[5]),
    (10_071, &[7, 5, 8]),
    (11_010, &[7, 5, 8]),
    (11_011, &[7, 5, 8]),
    (11_012, &[7, 5, 8]),
    (11_030, &[7]),
    (11_040, &[7, 5, 8]),
    (11_041, &[7, 5, 8]),
    (10_110_10, &[7, 5, 8]),
    (10_110_40, &[7, 5, 8]),
    (1_204_060, &[1]),
    (2_011_010, &[7, 5, 8]),
    (2_011_030, &[7]),
    (2_011_040, &[7, 5, 8]),
    (2_013_020, &[1]),
    (3_511_020, &[12]),
    (311_104_000, &[7, 5]),
    (311_104_001, &[7, 5, 8]),
];

/// One original `info_buff.spec_perm` list, keyed by canonical buff id.
pub fn recovered_spec_perm(type_id: u32) -> &'static [u8] {
    RECOVERED_SPEC_PERM
        .iter()
        .find(|(id, _)| *id == type_id)
        .map_or(&[], |(_, permissions)| permissions)
}

/// One recovered `info_buff` row, reduced to the fields this engine uses.
///
/// The client's `component_buff.add` indexes `info_buff.DATA[type_id]` before
/// it reads any 324 payload, so a `type_id` that is not a key here is not a
/// renderable buff. `last_time` is carried for reference only: every supported
/// skill takes its duration from `info_skill.persist_time`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InfoBuffRow {
    pub type_id: u32,
    /// Official `info_buff.last_time`, seconds.
    pub last_time: f32,
}

/// Recovered `info_buff` keys for the skill families handled below.
                                                                              /// from the original `info_buff` table. Families whose skill ids are absent
/// (`4011042`, `1204050`, `1204051`, `2013012`, `2013013`, `11031`, `4011032`,
/// `2013022`, `2013023`, `321104*`, `341102*`) stay blocked unless an exact
/// block/action row below binds them.
const RECOVERED_INFO_BUFF: &[InfoBuffRow] = &[
    InfoBuffRow {
        type_id: 4110,
        last_time: 0.6,
    },
    InfoBuffRow {
        type_id: 4111,
        last_time: 0.6,
    },
    InfoBuffRow {
        type_id: 4004112,
        last_time: 0.6,
    },
    InfoBuffRow {
        type_id: 3411010,
        last_time: 0.6,
    },
    InfoBuffRow {
        type_id: 3511020,
        last_time: 4.0,
    },
    InfoBuffRow {
        type_id: 1011,
        last_time: 7.0,
    },
    InfoBuffRow {
        type_id: 11030,
        last_time: 999.0,
    },
    InfoBuffRow {
        type_id: 11010,
        last_time: 10.0,
    },
    InfoBuffRow {
        type_id: 11011,
        last_time: 12.0,
    },
    // Block 11012 casts weapon 4011012 and names `addbuff_11012.buff_type =
    // 11012`; block 11042 casts 4011042 and has its own row. Both values are
    // verbatim `info_buff.last_time` from
    // `work/engine-audit-ds/static_extra.json`.
    InfoBuffRow {
        type_id: 11012,
        last_time: 14.0,
    },
    InfoBuffRow {
        type_id: 1011010,
        last_time: 5.0,
    },
    InfoBuffRow {
        type_id: 11040,
        last_time: 2.0,
    },
    InfoBuffRow {
        type_id: 11041,
        last_time: 2.0,
    },
    InfoBuffRow {
        type_id: 1071,
        last_time: 1.0,
    },
    InfoBuffRow {
        type_id: 11042,
        last_time: 2.0,
    },
    InfoBuffRow {
        type_id: 1011040,
        last_time: 5.0,
    },
    InfoBuffRow {
        type_id: 1204060,
        last_time: 10.0,
    },
    InfoBuffRow {
        type_id: 2013020,
        last_time: 3.0,
    },
    InfoBuffRow {
        type_id: 2013010,
        last_time: 999.0,
    },
    // `healer_core` 1031 and the `addbuff_3111040` target row. The skill
    // 3111040 itself has no `info_buff` key, so the action's `buff_type`
    // resolves to this row. Both values are verbatim `info_buff.last_time`.
    InfoBuffRow {
        type_id: 1031,
        last_time: 3.0,
    },
    InfoBuffRow {
        type_id: 311104001,
        last_time: 30.0,
    },
];

/// Recovered skill-id aliases whose original action key is the block id.
///
/// The two quality-2 camouflage/phantom blocks key their state by block id:
/// 11012 selects skill 4011012 and names `addbuff_11012.buff_type=11012`;
/// 11042 selects skill 4011042 and has `info_buff.DATA[11042]`. The pairs stay
/// explicit so a later table refresh can verify them without widening the
/// resolver.
const SKILL_BUFF_ALIASES: &[(u32, u32)] = &[(4011012, 11012), (4011042, 11042)];

/// Look up one official `info_buff` key, including the recovered action-key
/// aliases above. The returned row always carries the canonical `info_buff`
/// id, never the requested skill id.
pub fn official_info_buff(type_id: u32) -> Option<InfoBuffRow> {
    RECOVERED_INFO_BUFF
        .iter()
        .find(|row| row.type_id == type_id)
        .copied()
        .or_else(|| {
            SKILL_BUFF_ALIASES
                .iter()
                .find(|(skill, _)| *skill == type_id)
                .and_then(|(_, buff)| {
                    RECOVERED_INFO_BUFF
                        .iter()
                        .find(|row| row.type_id == *buff)
                        .copied()
                })
        })
}

/// Resolve the 324/325/394 `type_id` for one cast.
///
/// The `info_buff` key wins: the client dereferences `info_buff.DATA[type_id]`
/// directly, so the skill row's own id is preferred whenever the original
/// table has that row. The `addbuff_<id>.buff_type` action remains a second
/// source for rows whose skill id is absent but whose action is complete. A
/// `buff_type` the native table does not define is rejected instead of being
/// sent to a client that would fault on the lookup.
pub fn resolve_buff_type_id(row_type_id: u32, addbuff_type: Option<u32>) -> Option<u32> {
    if let Some(row) = official_info_buff(row_type_id) {
        return Some(row.type_id);
    }
    addbuff_type.filter(|type_id| official_info_buff(*type_id).is_some())
}

/// The nine skill families handled by this engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BuffSkill {
    Emp,
    Frost,
    Smoke,
    Phantom,
    Camouflage,
    Healer,
    Repulsion,
    Magnet,
    BlackHole,
}

impl BuffSkill {
    pub fn from_skill_type(value: &str) -> Result<Self, BuffError> {
        match value {
            "skill_emp" => Ok(Self::Emp),
            "skill_frost" => Ok(Self::Frost),
            "skill_smoke" => Ok(Self::Smoke),
            "skill_phantom" | "skill_phantom_core" => Ok(Self::Phantom),
            "skill_camouflage" => Ok(Self::Camouflage),
            "skill_healer" | "skill_healer_core" => Ok(Self::Healer),
            "skill_repulsion" => Ok(Self::Repulsion),
            "skill_magnet" => Ok(Self::Magnet),
            "skill_black_hole" => Ok(Self::BlackHole),
            other => Err(BuffError::UnknownSkillType(other.to_owned())),
        }
    }

    pub const fn skill_type(self) -> &'static str {
        match self {
            Self::Emp => "skill_emp",
            Self::Frost => "skill_frost",
            Self::Smoke => "skill_smoke",
            Self::Phantom => "skill_phantom",
            Self::Camouflage => "skill_camouflage",
            Self::Healer => "skill_healer",
            Self::Repulsion => "skill_repulsion",
            Self::Magnet => "skill_magnet",
            Self::BlackHole => "skill_black_hole",
        }
    }
}

/// Team relation relative to the buff source. Official rows do not state a
/// team relation for these skills, so the caller selects it explicitly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TeamScope {
    Any,
    SameTeam,
    EnemyTeam,
}

impl TeamScope {
    pub const fn allows(self, source_team: u32, target_team: u32) -> bool {
        match self {
            Self::Any => true,
            Self::SameTeam => source_team == target_team,
            Self::EnemyTeam => source_team != target_team,
        }
    }
}

/// What a repeated application of the same target/type/skin does. Official
/// rows do not carry reapply semantics, so the caller selects one policy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReapplyPolicy {
    /// Replace the previous state and reset `remaining` to the full duration.
    Refresh,
    /// Reset the duration and multiply the current intensity by `factor`,
    /// never dropping below `floor`.
    Diminish { factor: f32, floor: f32 },
    /// Keep the existing state untouched; the second application is a no-op.
    Ignore,
}

/// Narrow view of an official `info_skill` row. Every field is optional so a
/// missing official value surfaces as `BuffError::MissingField` at validation
/// time instead of silently becoming zero.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct SkillBuffRow {
    pub type_id: Option<u32>,
    pub skill_type: Option<String>,
    pub component: Option<String>,
    /// Official `info_skill.persist_time`, seconds.
    pub persist_time: Option<f32>,
    pub cd: Option<f32>,
    pub delay_cd: Option<u8>,
    pub cd_with_left_time: Option<u8>,
    pub skill_cancel: Option<u8>,
    pub target_radius: Option<f32>,
}

/// Caller-owned values that are not part of the official skill row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BuffParams {
    pub skin_type: u32,
    /// Effect magnitude from the combat layer that owns the actual gameplay
    /// effect. No supported official row carries a numeric intensity, so this
    /// must be supplied explicitly and is never defaulted.
    pub intensity: Option<f32>,
    pub team_scope: TeamScope,
    pub reapply: ReapplyPolicy,
}

/// Validated description of one buff application.
#[derive(Clone, Debug, PartialEq)]
pub struct BuffSpec {
    pub skill: BuffSkill,
    pub type_id: u32,
    pub skin_type: u32,
    pub duration: f32,
    pub intensity: f32,
    pub cooldown: Option<f32>,
    pub cd_with_left_time: Option<u8>,
    pub delay_cd: Option<u8>,
    pub skill_cancel: Option<u8>,
    pub target_radius: Option<f32>,
    pub component: Option<String>,
    pub team_scope: TeamScope,
    pub reapply: ReapplyPolicy,
}

impl BuffSpec {
    /// Build a spec from an official skill row plus caller-owned parameters.
    ///
    /// Required official fields: `type_id`, `skill_type`, `persist_time`.
    pub fn from_official_row(row: &SkillBuffRow, params: BuffParams) -> Result<Self, BuffError> {
        let skill_type = row
            .skill_type
            .as_deref()
            .ok_or(BuffError::MissingField("skill_type"))?;
        let skill = BuffSkill::from_skill_type(skill_type)?;
        let type_id = row.type_id.ok_or(BuffError::MissingField("type_id"))?;
        let duration = row
            .persist_time
            .ok_or(BuffError::MissingField("persist_time"))?;
        let intensity = params
            .intensity
            .ok_or(BuffError::MissingField("intensity"))?;

        if !duration.is_finite() || duration <= 0.0 {
            return Err(BuffError::InvalidField {
                field: "persist_time",
                reason: "must be finite and greater than zero",
            });
        }
        if !intensity.is_finite() || intensity < 0.0 {
            return Err(BuffError::InvalidField {
                field: "intensity",
                reason: "must be finite and non-negative",
            });
        }
        if let Some(cd) = row.cd
            && (!cd.is_finite() || cd < 0.0)
        {
            return Err(BuffError::InvalidField {
                field: "cd",
                reason: "must be finite and non-negative",
            });
        }
        if let Some(radius) = row.target_radius
            && (!radius.is_finite() || radius < 0.0)
        {
            return Err(BuffError::InvalidField {
                field: "target_radius",
                reason: "must be finite and non-negative",
            });
        }
        if let ReapplyPolicy::Diminish { factor, floor } = params.reapply {
            if !factor.is_finite() || !(0.0..=1.0).contains(&factor) || factor == 0.0 {
                return Err(BuffError::InvalidField {
                    field: "reapply factor",
                    reason: "must be finite and in (0, 1]",
                });
            }
            if !floor.is_finite() || floor < 0.0 || floor > intensity {
                return Err(BuffError::InvalidField {
                    field: "reapply floor",
                    reason: "must be finite, non-negative and no greater than intensity",
                });
            }
        }

        Ok(Self {
            skill,
            type_id,
            skin_type: params.skin_type,
            duration,
            intensity,
            cooldown: row.cd,
            cd_with_left_time: row.cd_with_left_time,
            delay_cd: row.delay_cd,
            skill_cancel: row.skill_cancel,
            target_radius: row.target_radius,
            component: row.component.clone(),
            team_scope: params.team_scope,
            reapply: params.reapply,
        })
    }
}

/// One active buff. Identity can inspect this directly when wiring 323/324.
#[derive(Clone, Debug, PartialEq)]
pub struct BuffState {
    pub target: u64,
    pub type_id: u32,
    pub skin_type: u32,
    pub skill: BuffSkill,
    pub source: u64,
    pub source_team: u32,
    pub target_team: u32,
    pub team_scope: TeamScope,
    pub duration: f32,
    pub remaining: f32,
    pub intensity: f32,
    pub reapply: ReapplyPolicy,
}

impl BuffState {
    pub fn is_expired(&self) -> bool {
        self.remaining <= 0.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuffEventKind {
    Added,
    Refreshed,
    Diminished,
    Expired,
    Removed,
}

/// Durable record for later identity wiring; `frame()` returns the exact
/// game2client body for this transition.
#[derive(Clone, Debug, PartialEq)]
pub struct BuffEvent {
    pub kind: BuffEventKind,
    pub target: u64,
    pub type_id: u32,
    pub skin_type: u32,
    pub skill: BuffSkill,
    pub source: u64,
    pub source_team: u32,
    pub target_team: u32,
    pub remaining: f32,
    pub intensity: f32,
}

impl BuffEvent {
    fn from_state(kind: BuffEventKind, state: &BuffState) -> Self {
        Self {
            kind,
            target: state.target,
            type_id: state.type_id,
            skin_type: state.skin_type,
            skill: state.skill,
            source: state.source,
            source_team: state.source_team,
            target_team: state.target_team,
            remaining: state.remaining,
            intensity: state.intensity,
        }
    }

    pub fn frame(&self) -> Vec<u8> {
        match self.kind {
            BuffEventKind::Added => encode_buff_add(self.target, self.type_id, self.skin_type),
            BuffEventKind::Refreshed | BuffEventKind::Diminished => {
                encode_buff_refresh(self.target, self.type_id, self.remaining)
            }
            BuffEventKind::Expired | BuffEventKind::Removed => {
                encode_buff_del(self.target, self.type_id, self.skin_type)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct BuffKey {
    target: u64,
    type_id: u32,
    skin_type: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BuffError {
    UnknownSkillType(String),
    MissingField(&'static str),
    InvalidField {
        field: &'static str,
        reason: &'static str,
    },
    TeamRejected {
        scope: TeamScope,
        source_team: u32,
        target_team: u32,
    },
    InvalidTick(f32),
}

impl fmt::Display for BuffError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownSkillType(value) => {
                write!(formatter, "unsupported skill type for buff state: {value}")
            }
            Self::MissingField(field) => {
                write!(
                    formatter,
                    "official skill row is missing required field `{field}`"
                )
            }
            Self::InvalidField { field, reason } => {
                write!(formatter, "invalid `{field}`: {reason}")
            }
            Self::TeamRejected {
                scope,
                source_team,
                target_team,
            } => write!(
                formatter,
                "team scope {scope:?} rejected source team {source_team} -> target team {target_team}"
            ),
            Self::InvalidTick(value) => {
                write!(
                    formatter,
                    "tick delta must be finite and non-negative: {value}"
                )
            }
        }
    }
}

impl std::error::Error for BuffError {}

#[derive(Default)]
pub struct BuffEngine {
    buffs: BTreeMap<BuffKey, BuffState>,
}

impl BuffEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply a validated buff. Returns `Ok(None)` only when the reapply policy
    /// is `Ignore` and the buff is already active.
    pub fn apply(
        &mut self,
        source: u64,
        source_team: u32,
        target: u64,
        target_team: u32,
        spec: &BuffSpec,
    ) -> Result<Option<BuffEvent>, BuffError> {
        if !spec.team_scope.allows(source_team, target_team) {
            return Err(BuffError::TeamRejected {
                scope: spec.team_scope,
                source_team,
                target_team,
            });
        }

        let key = BuffKey {
            target,
            type_id: spec.type_id,
            skin_type: spec.skin_type,
        };

        if let Some(state) = self.buffs.get_mut(&key) {
            return match spec.reapply {
                ReapplyPolicy::Ignore => Ok(None),
                ReapplyPolicy::Refresh => {
                    state.source = source;
                    state.source_team = source_team;
                    state.target_team = target_team;
                    state.team_scope = spec.team_scope;
                    state.duration = spec.duration;
                    state.remaining = spec.duration;
                    state.intensity = spec.intensity;
                    Ok(Some(BuffEvent::from_state(BuffEventKind::Refreshed, state)))
                }
                ReapplyPolicy::Diminish { factor, floor } => {
                    state.source = source;
                    state.source_team = source_team;
                    state.target_team = target_team;
                    state.team_scope = spec.team_scope;
                    state.duration = spec.duration;
                    state.remaining = spec.duration;
                    state.intensity = (state.intensity * factor).max(floor);
                    Ok(Some(BuffEvent::from_state(
                        BuffEventKind::Diminished,
                        state,
                    )))
                }
            };
        }

        let state = BuffState {
            target,
            type_id: spec.type_id,
            skin_type: spec.skin_type,
            skill: spec.skill,
            source,
            source_team,
            target_team,
            team_scope: spec.team_scope,
            duration: spec.duration,
            remaining: spec.duration,
            intensity: spec.intensity,
            reapply: spec.reapply,
        };
        let event = BuffEvent::from_state(BuffEventKind::Added, &state);
        self.buffs.insert(key, state);
        Ok(Some(event))
    }

    /// Advance all tick timers and return one `Expired` event per finished buff.
    pub fn tick(&mut self, elapsed_seconds: f32) -> Result<Vec<BuffEvent>, BuffError> {
        if !elapsed_seconds.is_finite() || elapsed_seconds < 0.0 {
            return Err(BuffError::InvalidTick(elapsed_seconds));
        }
        if elapsed_seconds == 0.0 {
            return Ok(Vec::new());
        }

        let expired_keys: Vec<BuffKey> = self
            .buffs
            .iter()
            .filter(|(_, state)| state.remaining <= elapsed_seconds)
            .map(|(key, _)| *key)
            .collect();
        let mut events = Vec::with_capacity(expired_keys.len());
        for key in expired_keys {
            if let Some(mut state) = self.buffs.remove(&key) {
                state.remaining = 0.0;
                events.push(BuffEvent::from_state(BuffEventKind::Expired, &state));
            }
        }
        for state in self.buffs.values_mut() {
            state.remaining -= elapsed_seconds;
        }
        Ok(events)
    }

    pub fn remove(&mut self, target: u64, type_id: u32, skin_type: u32) -> Option<BuffEvent> {
        let key = BuffKey {
            target,
            type_id,
            skin_type,
        };
        self.buffs.remove(&key).map(|mut state| {
            state.remaining = 0.0;
            BuffEvent::from_state(BuffEventKind::Removed, &state)
        })
    }

    pub fn remove_all_from(&mut self, target: u64) -> Vec<BuffEvent> {
        let keys: Vec<BuffKey> = self
            .buffs
            .keys()
            .filter(|key| key.target == target)
            .copied()
            .collect();
        keys.into_iter()
            .filter_map(|key| self.remove(target, key.type_id, key.skin_type))
            .collect()
    }

    pub fn get(&self, target: u64, type_id: u32, skin_type: u32) -> Option<&BuffState> {
        self.buffs.get(&BuffKey {
            target,
            type_id,
            skin_type,
        })
    }

    pub fn active_buffs(&self, target: u64) -> impl Iterator<Item = &BuffState> {
        self.buffs
            .values()
            .filter(move |state| state.target == target)
    }

    pub fn len(&self) -> usize {
        self.buffs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buffs.is_empty()
    }
}

/// Game324 `c_combat_add_buff_player`.
pub fn encode_buff_add(guid: u64, type_id: u32, skin_type: u32) -> Vec<u8> {
    let mut output = message_id(GAME_COMBAT_ADD_BUFF_PLAYER);
    output.extend(fields::encode_u64(guid));
    output.extend(fields::encode_u32(type_id));
    output.extend(fields::encode_u32(skin_type));
    output
}

/// Game325 `c_combat_del_buff_player`.
pub fn encode_buff_del(guid: u64, type_id: u32, skin_type: u32) -> Vec<u8> {
    let mut output = message_id(GAME_COMBAT_DEL_BUFF_PLAYER);
    output.extend(fields::encode_u64(guid));
    output.extend(fields::encode_u32(type_id));
    output.extend(fields::encode_u32(skin_type));
    output
}

/// Game394 `c_combat_refresh_buff_player`.
pub fn encode_buff_refresh(guid: u64, type_id: u32, time_remain: f32) -> Vec<u8> {
    let mut output = message_id(GAME_COMBAT_REFRESH_BUFF_PLAYER);
    output.extend(fields::encode_u64(guid));
    output.extend(fields::encode_u32(type_id));
    output.extend(fields::encode_f32(time_remain));
    output
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuffMutation {
    pub guid: u64,
    pub type_id: u32,
    pub skin_type: u32,
}

/// Decode a full Game324 frame. Used by wiring and tests to prove field order.
pub fn decode_buff_add(frame: &[u8]) -> Option<BuffMutation> {
    decode_buff_mutation(frame, GAME_COMBAT_ADD_BUFF_PLAYER)
}

/// Decode a full Game325 frame. Used by wiring and tests to prove field order.
pub fn decode_buff_del(frame: &[u8]) -> Option<BuffMutation> {
    decode_buff_mutation(frame, GAME_COMBAT_DEL_BUFF_PLAYER)
}

fn decode_buff_mutation(frame: &[u8], expected_id: u16) -> Option<BuffMutation> {
    let (message_id, offset) = wire::decode_message_id(frame)?;
    if message_id != expected_id {
        return None;
    }
    let mut rest = &frame[offset..];
    let (guid, size) = fields::read_u64(rest)?;
    rest = &rest[size..];
    let (type_id, size) = fields::read_u32(rest)?;
    rest = &rest[size..];
    let (skin_type, _) = fields::read_u32(rest)?;
    Some(BuffMutation {
        guid,
        type_id,
        skin_type,
    })
}

fn message_id(id: u16) -> Vec<u8> {
    wire::encode_message_id(id).expect("constant original message ID")
}


