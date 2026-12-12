//! Batch B1 evidence-gated skill effects: cast phase, cooldown, target
//! selection and the Game324/325/394 buff lifecycle.
//!
//! Scope is the nine buff families driven by `identify.combat_buff_decision`:
//! `emp` (4110/4111/4004112), `smoke` (1011/11030), `healer`
//! (1204060/2013020), `healer_core` (1031), `camouflage_ult`
//! (3111040/3111041), `frost` (3411010), `repulsion` (3211040), plus
//! `phantom`/`camouflage` (self-only visibility states), `magnet` and
//! `black_hole`. The last four keep their 324/325 lifecycle here so the room
//! has exactly one buff-state owner.
//!
//! Only fields closed by the original static tables are encoded:
//!
//! * `info_skill.persist_time` is the cast phase, never the target state.
//! * `info_skill.cd` is the only cooldown field with a recovered meaning;
//!   `delay_cd` and `cd_with_left_time` are carried opaquely for the caller.
//! * `info_buff[type_id].last_time` is the target-state duration.
//! * 324/325/394 bodies come from [`crate::combat_status`]; this module does
//!   not re-implement the wire codec.
//!
//! The seven rows carry no `target_radius`, target count or team relation.
//! [`TargetPolicy`] and [`BuffEffect::team_scope`] therefore stay `None` until
//! the caller supplies separate evidence, and [`select_targets`] /
//! [`EffectEngine::apply`] return `Blocked` instead of inventing a radius or a
//! team rule. No 301 (HP), 331 (effect area) or 355/356/390 (force) frame is
//! produced here: heal amount, area type and the repulsion wire/direction are
//! still unresolved.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::combat_status::{
    self, TeamScope, encode_buff_add, encode_buff_del, encode_buff_refresh,
};

/// The seven batch-B1 skill families.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SkillFamily {
    Emp,
    Smoke,
    Healer,
    HealerCore,
    CamouflageUlt,
    Frost,
    Flash,
    Repulsion,
    /// Timed self-concealment, shared by `skill_phantom` and `skill_phantom_core`.
    Phantom,
    /// `skill_camouflage`. Same split as [`Self::Phantom`].
    Camouflage,
    /// `skill_magnet`. Duration and cd are recovered; pull strength is not.
    Magnet,
    /// `skill_black_hole`. Duration and cd are recovered; the pull wire is
    /// not.
    BlackHole,
}

impl SkillFamily {
    /// Map an original `info_skill.skill_type` value.
    pub fn from_skill_type(value: &str) -> Option<Self> {
        match value {
            "skill_emp" => Some(Self::Emp),
            "skill_smoke" => Some(Self::Smoke),
            "skill_healer" => Some(Self::Healer),
            "skill_healer_core" => Some(Self::HealerCore),
            "skill_camouflage_ult" => Some(Self::CamouflageUlt),
            "skill_frost" => Some(Self::Frost),
            "skill_flash_bomb" => Some(Self::Flash),
            "skill_repulsion" => Some(Self::Repulsion),
            "skill_phantom" | "skill_phantom_core" => Some(Self::Phantom),
            "skill_camouflage" => Some(Self::Camouflage),
            "skill_magnet" => Some(Self::Magnet),
            "skill_black_hole" => Some(Self::BlackHole),
            _ => None,
        }
    }

    pub const fn skill_type(self) -> &'static str {
        match self {
            Self::Emp => "skill_emp",
            Self::Smoke => "skill_smoke",
            Self::Healer => "skill_healer",
            Self::HealerCore => "skill_healer_core",
            Self::CamouflageUlt => "skill_camouflage_ult",
            Self::Frost => "skill_frost",
            Self::Flash => "skill_flash_bomb",
            Self::Repulsion => "skill_repulsion",
            Self::Phantom => "skill_phantom",
            Self::Camouflage => "skill_camouflage",
            Self::Magnet => "skill_magnet",
            Self::BlackHole => "skill_black_hole",
        }
    }

    const fn residual_gaps(self) -> &'static [EvidenceGap] {
        match self {
            Self::Emp => &[EvidenceGap::EmpDisableSemantics, EvidenceGap::HpDamage],
            Self::Smoke => &[
                EvidenceGap::AreaTypeId,
                EvidenceGap::BuffDeliveryPath,
                EvidenceGap::HpDamage,
            ],
            Self::Healer => &[EvidenceGap::HealAmount, EvidenceGap::StatusEffectClass],
            Self::HealerCore => &[EvidenceGap::StatusEffectClass],
            Self::CamouflageUlt => &[
                EvidenceGap::AuxiliaryBuffSemantics,
                EvidenceGap::AreaTypeId,
                EvidenceGap::StatusEffectClass,
            ],
            Self::Frost => &[
                EvidenceGap::ControlStrength,
                EvidenceGap::ControlDuration,
                EvidenceGap::HpDamage,
            ],
            Self::Flash => &[EvidenceGap::TargetRadius, EvidenceGap::BuffDeliveryPath],
            Self::Repulsion => &[
                EvidenceGap::ForceWire,
                EvidenceGap::ForceDirection,
                EvidenceGap::HpDamage,
            ],
            Self::Phantom | Self::Camouflage => &[EvidenceGap::StatusEffectClass],
            Self::Magnet => &[EvidenceGap::ControlStrength],
            Self::BlackHole => &[EvidenceGap::ControlStrength],
        }
    }
}

/// One unrecovered field. Each variant names the missing original evidence, so
/// a blocked call says why instead of substituting a private-server constant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum EvidenceGap {
    TargetRadius,
    TargetCount,
    TeamRelation,
    HealAmount,
    StatusEffectClass,
    EmpDisableSemantics,
    ControlStrength,
    ControlDuration,
    AreaTypeId,
    BuffDeliveryPath,
    ForceWire,
    ForceDirection,
    HpDamage,
    AuxiliaryBuffSemantics,
}

impl EvidenceGap {
    pub const fn reason(self) -> &'static str {
        match self {
            Self::TargetRadius => "target search radius is not present in the original rows",
            Self::TargetCount => "maximum target count is not present in the original rows",
            Self::TeamRelation => "team relation is not present in the original rows",
            Self::HealAmount => "heal amount is not present in the heal_* action rows",
            Self::StatusEffectClass => {
                "the buff's actual effect class (heal, shield, damage reduction or visibility) is not established"
            }
            Self::EmpDisableSemantics => {
                "whether the 0.6 s buff or the persist_time phase disables input is not established"
            }
            Self::ControlStrength => "slow/freeze strength has no numeric field",
            Self::ControlDuration => "actual control duration is not established",
            Self::AreaTypeId => "the 331 effect-area type_id is not established",
            Self::BuffDeliveryPath => {
                "whether the area targets receive 324 or only 331 is not established"
            }
            Self::ForceWire => "355/356/390 selection and frame length are not established",
            Self::ForceDirection => "force direction recomputation is not established",
            Self::HpDamage => "the damage_* rows carry only drop_impulse, not HP damage",
            Self::AuxiliaryBuffSemantics => "buff 311104002 semantics are not established",
        }
    }
}

impl fmt::Display for EvidenceGap {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.reason())
    }
}

/// Narrow view of one original `info_skill` row.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct SkillRow {
    pub type_id: Option<u32>,
    pub skill_type: Option<String>,
    pub component: Option<String>,
    /// Official `info_skill.persist_time`, seconds.
    pub persist_time: Option<f32>,
    /// Official `info_skill.cd`, seconds.
    pub cd: Option<f32>,
    pub delay_cd: Option<u8>,
    pub cd_with_left_time: Option<u8>,
    pub skill_cancel: Option<u8>,
    pub target_radius: Option<f32>,
}

/// One official `info_buff` row, reduced to the fields used here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BuffRow {
    pub type_id: u32,
    /// Official `info_buff.last_time`, seconds.
    pub last_time: f32,
    /// Official `info_buff.spec_perm`.
    pub spec_perm: &'static [u8],
}

/// `info_buff` rows required by B1 that `combat_status::official_info_buff`
/// does not carry yet. `311104002` is deliberately absent: it is an auxiliary
/// state whose semantics are unresolved.
const B1_ONLY_INFO_BUFF: &[BuffRow] = &[
    BuffRow {
        type_id: 1031,
        last_time: 3.0,
        spec_perm: &[1],
    },
    BuffRow {
        type_id: 311104001,
        last_time: 30.0,
        spec_perm: &[7, 5, 8],
    },
];

/// Resolve one `info_buff` key, reusing `combat_status` for the ids it already
/// holds.
pub fn official_buff_row(type_id: u32) -> Option<BuffRow> {
    combat_status::official_info_buff(type_id)
        .map(|row| BuffRow {
            type_id: row.type_id,
            last_time: row.last_time,
            spec_perm: combat_status::recovered_spec_perm(row.type_id),
        })
        .or_else(|| {
            B1_ONLY_INFO_BUFF
                .iter()
                .copied()
                .find(|row| row.type_id == type_id)
        })
}

/// Official 324/325/394 `type_id` for a cast.
///
/// The `info_buff` key of the skill row wins; otherwise the
/// `addbuff_<id>.buff_type` action is accepted when that id is an `info_buff`
/// key. `3111040` therefore resolves to `311104001` through
/// `addbuff_3111040`, while an unknown id is rejected.
pub fn resolve_buff_type(row_type_id: u32, addbuff_type: Option<u32>) -> Option<u32> {
    if official_buff_row(row_type_id).is_some() {
        return Some(row_type_id);
    }
    addbuff_type.filter(|type_id| official_buff_row(*type_id).is_some())
}

/// Caller-owned values that no B1 skill row carries.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SkillParams {
    pub skin_type: u32,
    /// Team relation for the resulting state; `None` keeps the 324/325 path
    /// blocked until separate evidence selects one.
    pub team_scope: Option<TeamScope>,
}

/// The state to add through Game324 and remove through Game325.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BuffEffect {
    pub family: SkillFamily,
    pub type_id: u32,
    /// Official `info_buff.last_time`, seconds.
    pub duration: f32,
    /// Official `info_buff.spec_perm`.
    pub spec_perm: &'static [u8],
    pub skin_type: u32,
    pub team_scope: Option<TeamScope>,
}

/// `force_3211040` values. This is a force coefficient recovered from the
/// action row, not HP damage; the wire frame and direction rule stay unknown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ForceTemplate {
    pub magnitude: f32,
    pub pos_delta: [f32; 3],
}

/// `force_<id>.value` / `pos_delta` from
                                                                              /// has no recovered `pos_delta`, so it stays `None` instead of borrowing a
/// sibling vector.
pub(crate) const fn force_template(type_id: u32) -> Option<ForceTemplate> {
    match type_id {
        3_211_040 => Some(ForceTemplate {
            magnitude: 40_000.0,
            pos_delta: [0.0, -50.0, 0.0],
        }),
        3_211_042 => Some(ForceTemplate {
            magnitude: 30_000.0,
            pos_delta: [0.0, -40.0, 0.0],
        }),
        _ => None,
    }
}

/// Validated description of one B1 cast.
#[derive(Clone, Debug, PartialEq)]
pub struct SkillEffectSpec {
    pub family: SkillFamily,
    pub type_id: u32,
    /// `info_skill.persist_time`.
    pub phase_seconds: f32,
    /// `info_skill.cd`.
    pub cooldown_seconds: f32,
    pub delay_cd: Option<u8>,
    pub cd_with_left_time: Option<u8>,
    pub skill_cancel: Option<u8>,
    /// Official `info_skill.target_radius`; `None` is unresolved, not zero.
    pub target_radius: Option<f32>,
    pub buff: Option<BuffEffect>,
    pub force: Option<ForceTemplate>,
}

impl SkillEffectSpec {
    /// Build a spec from an official `info_skill` row and the optional
    /// `addbuff_<id>.buff_type` value of the original action table.
    pub fn from_official_rows(
        skill: &SkillRow,
        addbuff_type: Option<u32>,
        params: SkillParams,
    ) -> Result<Self, SkillEffectError> {
        let skill_type = skill
            .skill_type
            .as_deref()
            .ok_or(SkillEffectError::MissingField("skill_type"))?;
        let family = SkillFamily::from_skill_type(skill_type)
            .ok_or_else(|| SkillEffectError::UnsupportedSkillType(skill_type.to_owned()))?;
        let type_id = skill
            .type_id
            .ok_or(SkillEffectError::MissingField("type_id"))?;
        let phase_seconds = skill
            .persist_time
            .ok_or(SkillEffectError::MissingField("persist_time"))?;
        let cooldown_seconds = skill.cd.ok_or(SkillEffectError::MissingField("cd"))?;
        ensure_positive("persist_time", phase_seconds)?;
        ensure_non_negative("cd", cooldown_seconds)?;
        if let Some(radius) = skill.target_radius {
            ensure_positive("target_radius", radius)?;
        }

        let buff = resolve_buff_type(type_id, addbuff_type)
            .and_then(official_buff_row)
            .map(|row| {
                ensure_positive("info_buff.last_time", row.last_time)?;
                Ok(BuffEffect {
                    family,
                    type_id: row.type_id,
                    duration: row.last_time,
                    spec_perm: row.spec_perm,
                    skin_type: params.skin_type,
                    team_scope: params.team_scope,
                })
            })
            .transpose()?;

        Ok(Self {
            family,
            type_id,
            phase_seconds,
            cooldown_seconds,
            delay_cd: skill.delay_cd,
            cd_with_left_time: skill.cd_with_left_time,
            skill_cancel: skill.skill_cancel,
            target_radius: skill.target_radius,
            buff,
            force: (family == SkillFamily::Repulsion)
                .then(|| force_template(type_id))
                .flatten(),
        })
    }

    /// Static closure report: recovered durations plus every field that is
    /// still missing from the original tables. A caller-supplied
    /// [`TargetPolicy`] or team scope is policy, not recovered evidence, and is
    /// therefore not reflected here.
    pub fn evidence(&self) -> EvidenceReport {
        let mut unresolved = Vec::new();
        if self.target_radius.is_none() {
            unresolved.push(EvidenceGap::TargetRadius);
        }
        unresolved.push(EvidenceGap::TargetCount);
        unresolved.push(EvidenceGap::TeamRelation);
        unresolved.extend_from_slice(self.family.residual_gaps());
        EvidenceReport {
            family: self.family,
            type_id: self.type_id,
            phase_seconds: self.phase_seconds,
            cooldown_seconds: self.cooldown_seconds,
            buff_type_id: self.buff.map(|buff| buff.type_id),
            buff_seconds: self.buff.map(|buff| buff.duration),
            target_radius: self.target_radius,
            unresolved,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct EvidenceReport {
    pub family: SkillFamily,
    pub type_id: u32,
    pub phase_seconds: f32,
    pub cooldown_seconds: f32,
    pub buff_type_id: Option<u32>,
    pub buff_seconds: Option<f32>,
    pub target_radius: Option<f32>,
    pub unresolved: Vec<EvidenceGap>,
}

/// Radius, team relation and target cap used for one target search. Every
/// missing value blocks the search; the module never fills one in.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TargetPolicy {
    pub radius: Option<f32>,
    pub scope: Option<TeamScope>,
    pub max_targets: Option<u32>,
}

impl TargetPolicy {
    /// Exactly the official row values; team relation and target cap stay
    /// `None` because no B1 row carries them.
    pub fn from_official_row(row: &SkillRow) -> Self {
        Self {
            radius: row.target_radius,
            scope: None,
            max_targets: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TargetCandidate {
    pub guid: u64,
    pub team: u32,
    pub pos: [f32; 3],
}

#[derive(Clone, Debug, PartialEq)]
pub enum TargetError {
    Blocked(Vec<EvidenceGap>),
    InvalidPolicy(&'static str),
    InvalidOrigin([f32; 3]),
    InvalidPosition(u64),
}

impl fmt::Display for TargetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blocked(gaps) => {
                write!(formatter, "target selection is blocked: ")?;
                write_gaps(formatter, gaps)
            }
            Self::InvalidPolicy(field) => write!(formatter, "invalid target policy `{field}`"),
            Self::InvalidOrigin(pos) => write!(formatter, "invalid target origin {pos:?}"),
            Self::InvalidPosition(guid) => {
                write!(formatter, "target {guid} has a non-finite position")
            }
        }
    }
}

impl std::error::Error for TargetError {}

/// Filter `candidates` by the explicit policy and return them nearest-first.
///
/// The caller computes authoritative positions; this function only applies
/// the supplied radius, team relation and cap.
pub fn select_targets(
    policy: &TargetPolicy,
    origin: [f32; 3],
    source_team: u32,
    candidates: &[TargetCandidate],
) -> Result<Vec<TargetCandidate>, TargetError> {
    let mut gaps = Vec::new();
    if policy.radius.is_none() {
        gaps.push(EvidenceGap::TargetRadius);
    }
    if policy.scope.is_none() {
        gaps.push(EvidenceGap::TeamRelation);
    }
    if policy.max_targets.is_none() {
        gaps.push(EvidenceGap::TargetCount);
    }
    if !gaps.is_empty() {
        return Err(TargetError::Blocked(gaps));
    }

    let radius = policy.radius.expect("checked above");
    if !radius.is_finite() || radius <= 0.0 {
        return Err(TargetError::InvalidPolicy("radius"));
    }
    let max_targets = policy.max_targets.expect("checked above");
    if max_targets == 0 {
        return Err(TargetError::InvalidPolicy("max_targets"));
    }
    if !origin.iter().all(|value| value.is_finite()) {
        return Err(TargetError::InvalidOrigin(origin));
    }
    let scope = policy.scope.expect("checked above");

    let mut selected = Vec::new();
    for candidate in candidates {
        if !candidate.pos.iter().all(|value| value.is_finite()) {
            return Err(TargetError::InvalidPosition(candidate.guid));
        }
        if !scope.allows(source_team, candidate.team) {
            continue;
        }
        let delta = [
            candidate.pos[0] - origin[0],
            candidate.pos[1] - origin[1],
            candidate.pos[2] - origin[2],
        ];
        let distance = (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt();
        if distance <= radius {
            selected.push((distance, *candidate));
        }
    }
    selected.sort_by(|left, right| {
        left.0
            .total_cmp(&right.0)
            .then_with(|| left.1.guid.cmp(&right.1.guid))
    });
    selected.truncate(max_targets as usize);
    Ok(selected
        .into_iter()
        .map(|(_, candidate)| candidate)
        .collect())
}

/// What a repeated 324 for the same target/type/skin does. The metadata has no
/// reapply row, so the caller selects the policy explicitly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reapply {
    Refresh,
    Ignore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectEventKind {
    Added,
    Refreshed,
    Removed,
    Expired,
}

/// One Game324/325/394 transition.
#[derive(Clone, Debug, PartialEq)]
pub struct EffectEvent {
    pub kind: EffectEventKind,
    pub target: u64,
    pub type_id: u32,
    pub skin_type: u32,
    pub family: SkillFamily,
    pub source: u64,
    pub remaining: f32,
}

impl EffectEvent {
    pub fn frame(&self) -> Vec<u8> {
        match self.kind {
            EffectEventKind::Added => encode_buff_add(self.target, self.type_id, self.skin_type),
            EffectEventKind::Refreshed => {
                encode_buff_refresh(self.target, self.type_id, self.remaining)
            }
            EffectEventKind::Removed | EffectEventKind::Expired => {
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

#[derive(Clone, Copy, Debug)]
struct ActiveBuff {
    family: SkillFamily,
    source: u64,
    remaining: f32,
    spec_perm: &'static [u8],
}

/// Authoritative 324/325/394 state, keyed by target, buff id and skin.
#[derive(Default)]
pub struct EffectEngine {
    buffs: BTreeMap<BuffKey, ActiveBuff>,
}

impl EffectEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply one validated buff. `Ok(None)` means the `Ignore` policy kept the
    /// existing state untouched.
    pub fn apply(
        &mut self,
        source: u64,
        source_team: u32,
        target: u64,
        target_team: u32,
        buff: &BuffEffect,
        reapply: Reapply,
    ) -> Result<Option<EffectEvent>, SkillEffectError> {
        ensure_positive("info_buff.last_time", buff.duration)?;
        let scope = buff
            .team_scope
            .ok_or(SkillEffectError::Blocked(vec![EvidenceGap::TeamRelation]))?;
        if !scope.allows(source_team, target_team) {
            return Err(SkillEffectError::TeamRejected {
                scope,
                source_team,
                target_team,
            });
        }

        let key = BuffKey {
            target,
            type_id: buff.type_id,
            skin_type: buff.skin_type,
        };
        if let Some(state) = self.buffs.get_mut(&key) {
            return match reapply {
                Reapply::Ignore => Ok(None),
                Reapply::Refresh => {
                    state.source = source;
                    state.remaining = buff.duration;
                    Ok(Some(EffectEvent {
                        kind: EffectEventKind::Refreshed,
                        target,
                        type_id: buff.type_id,
                        skin_type: buff.skin_type,
                        family: buff.family,
                        source,
                        remaining: state.remaining,
                    }))
                }
            };
        }

        self.buffs.insert(
            key,
            ActiveBuff {
                family: buff.family,
                source,
                remaining: buff.duration,
                spec_perm: buff.spec_perm,
            },
        );
        Ok(Some(EffectEvent {
            kind: EffectEventKind::Added,
            target,
            type_id: buff.type_id,
            skin_type: buff.skin_type,
            family: buff.family,
            source,
            remaining: buff.duration,
        }))
    }

    /// Advance every state and return one `Expired` event per finished buff.
    pub fn tick(&mut self, elapsed_seconds: f32) -> Result<Vec<EffectEvent>, SkillEffectError> {
        if !elapsed_seconds.is_finite() || elapsed_seconds < 0.0 {
            return Err(SkillEffectError::InvalidTick(elapsed_seconds));
        }
        if elapsed_seconds == 0.0 {
            return Ok(Vec::new());
        }

        let mut finished = Vec::new();
        for (key, state) in &mut self.buffs {
            state.remaining -= elapsed_seconds;
            if state.remaining <= 0.0 {
                finished.push(*key);
            }
        }
        let mut events = Vec::with_capacity(finished.len());
        for key in finished {
            if let Some(mut state) = self.buffs.remove(&key) {
                state.remaining = 0.0;
                events.push(EffectEvent {
                    kind: EffectEventKind::Expired,
                    target: key.target,
                    type_id: key.type_id,
                    skin_type: key.skin_type,
                    family: state.family,
                    source: state.source,
                    remaining: 0.0,
                });
            }
        }
        Ok(events)
    }

    pub fn remove(&mut self, target: u64, type_id: u32, skin_type: u32) -> Option<EffectEvent> {
        let key = BuffKey {
            target,
            type_id,
            skin_type,
        };
        self.buffs.remove(&key).map(|state| EffectEvent {
            kind: EffectEventKind::Removed,
            target,
            type_id,
            skin_type,
            family: state.family,
            source: state.source,
            remaining: 0.0,
        })
    }

    /// Remove every state owned by one tank, for example on death or leave.
    pub fn remove_all_from(&mut self, target: u64) -> Vec<EffectEvent> {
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

    pub fn remaining(&self, target: u64, type_id: u32, skin_type: u32) -> Option<f32> {
        self.buffs
            .get(&BuffKey {
                target,
                type_id,
                skin_type,
            })
            .map(|state| state.remaining)
    }

    /// Union of `info_buff.spec_perm` held by every active buff on one target.
    pub fn spec_perms(&self, target: u64) -> std::collections::BTreeSet<u8> {
        self.buffs
            .iter()
            .filter(|(key, _)| key.target == target)
            .flat_map(|(_, state)| state.spec_perm.iter().copied())
            .collect()
    }

    pub fn len(&self) -> usize {
        self.buffs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buffs.is_empty()
    }
}

/// Per-block cast gate. `cd` is the only recovered cooldown value;
/// `delay_cd`/`cd_with_left_time` are left to their owner.
#[derive(Clone, Debug, Default)]
pub struct SkillCooldown {
    ready_at: Option<Instant>,
}

impl SkillCooldown {
    pub const fn new() -> Self {
        Self { ready_at: None }
    }

    pub fn remaining_seconds(&self, now: Instant) -> f32 {
        self.ready_at.map_or(0.0, |ready| {
            ready.saturating_duration_since(now).as_secs_f32()
        })
    }

    pub fn is_ready(&self, now: Instant) -> bool {
        self.remaining_seconds(now) <= 0.0
    }

    /// Accept one cast and start both the phase and the `cd` timer.
    pub fn begin(
        &mut self,
        spec: &SkillEffectSpec,
        now: Instant,
    ) -> Result<SkillPhase, SkillEffectError> {
        let remaining = self.remaining_seconds(now);
        if remaining > 0.0 {
            return Err(SkillEffectError::Cooldown { remaining });
        }
        self.ready_at = Some(now + Duration::from_secs_f32(spec.cooldown_seconds));
        Ok(SkillPhase::new(spec.phase_seconds))
    }
}

/// The `persist_time` window of one accepted cast.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkillPhase {
    total: f32,
    remaining: f32,
}

impl SkillPhase {
    fn new(seconds: f32) -> Self {
        Self {
            total: seconds,
            remaining: seconds,
        }
    }

    pub fn total_seconds(&self) -> f32 {
        self.total
    }

    pub fn remaining_seconds(&self) -> f32 {
        self.remaining
    }

    pub fn is_finished(&self) -> bool {
        self.remaining <= 0.0
    }

    /// Returns `true` once the phase has finished.
    pub fn advance(&mut self, elapsed_seconds: f32) -> Result<bool, SkillEffectError> {
        if !elapsed_seconds.is_finite() || elapsed_seconds < 0.0 {
            return Err(SkillEffectError::InvalidTick(elapsed_seconds));
        }
        self.remaining = (self.remaining - elapsed_seconds).max(0.0);
        Ok(self.is_finished())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SkillEffectError {
    MissingField(&'static str),
    InvalidField {
        field: &'static str,
        reason: &'static str,
    },
    UnsupportedSkillType(String),
    Blocked(Vec<EvidenceGap>),
    TeamRejected {
        scope: TeamScope,
        source_team: u32,
        target_team: u32,
    },
    Cooldown {
        remaining: f32,
    },
    InvalidTick(f32),
}

impl fmt::Display for SkillEffectError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingField(field) => {
                write!(formatter, "official skill row is missing `{field}`")
            }
            Self::InvalidField { field, reason } => {
                write!(formatter, "invalid `{field}`: {reason}")
            }
            Self::UnsupportedSkillType(value) => {
                write!(formatter, "skill type is outside batch B1: {value}")
            }
            Self::Blocked(gaps) => {
                formatter.write_str("skill effect is blocked: ")?;
                write_gaps(formatter, gaps)
            }
            Self::TeamRejected {
                scope,
                source_team,
                target_team,
            } => write!(
                formatter,
                "team scope {scope:?} rejected source team {source_team} -> target team {target_team}"
            ),
            Self::Cooldown { remaining } => {
                write!(formatter, "skill is on cooldown for {remaining} s")
            }
            Self::InvalidTick(value) => {
                write!(
                    formatter,
                    "tick delta must be finite and non-negative: {value}"
                )
            }
        }
    }
}

impl std::error::Error for SkillEffectError {}

fn write_gaps(formatter: &mut fmt::Formatter<'_>, gaps: &[EvidenceGap]) -> fmt::Result {
    for (index, gap) in gaps.iter().enumerate() {
        if index > 0 {
            formatter.write_str("; ")?;
        }
        write!(formatter, "{gap}")?;
    }
    Ok(())
}

fn ensure_positive(field: &'static str, value: f32) -> Result<(), SkillEffectError> {
    if !value.is_finite() || value <= 0.0 {
        Err(SkillEffectError::InvalidField {
            field,
            reason: "must be finite and positive",
        })
    } else {
        Ok(())
    }
}

fn ensure_non_negative(field: &'static str, value: f32) -> Result<(), SkillEffectError> {
    if !value.is_finite() || value < 0.0 {
        Err(SkillEffectError::InvalidField {
            field,
            reason: "must be finite and non-negative",
        })
    } else {
        Ok(())
    }
}


