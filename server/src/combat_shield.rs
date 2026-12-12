//! Shield authority state machine and ultimate-shield energy ledger.
//!
//! The ultimate (`skill_shield_ult`) ledger is wired into the arena runtime;
//! the ordinary 7020 family keeps the existing block-HP behaviour. Only facts
//! that can be tied to the original client and table data are encoded:
//!
//! * Game303 `c_combat_sync_shield` carries
//!   `tank_guid:uint64, block_hash:uint32, shield_enable:uint8,
//!   shield_status:float`.
//! * `xgame/module/shield.nxs::Module.sync_shield` stores `bool(enable)` and
//!   `shield_status` as `energy_per`.
//! * `Module.is_shield_open` returns the stored `enable` flag.
//! * `Module.is_shield_power_low` compares `energy_per` with
//!   `info_ult_skill.DATA[type_id].low_power_per`.
//! * `xgame/system/shield.nxs::on_shield_status_sync` calls
//!   `combat.enable_shield(shield_status != 0.0 and shield_enable)`, so a zero
//!   energy status disables the collision shield even when the toggle remains
//!   true.
//! * `info_skill` rows 3307010/3307011 are `weapon_shield_ult` switch skills.
//!   Their `info_ult_skill` rows carry `low_power_per`, `ready_to_use_per`,
//!   `energy_consume_switch`, `energy_consume_per_sec` and
//!   `energy_inc_per_sec`.
//! * The ordinary 7020-family `info_skill` rows carry only start/stop sound
//!   and component names; they do not carry energy or absorption values.
//! * `share/share_const.nxs::MAX_ULT_SKILL_ENERGY` is the integer `100`;
//!   `component_ult_energy.__init__` stores `0.0` as the initial amount.
//!
//! Recovered hit semantics:
//!
//! * `xgame/system/bullet.nxs::_perform_hit_tank_action` checks
//!   `decode_hash_shield(block_hash)` and calls `_perform_hit_shield_action`
//!   *instead of* `_perform_hit_target_action`. A shield hit therefore never
//!   runs the emitter's normal `action` map (`damage_*`).
//! * `_perform_hit_shield_action` only replays the emitter's shield action
//!   list: `ult_shield_actions` for a `skill_shield_ult` target, otherwise
//!   `action_not_in_effect_time_hit_shield` while
//!   `now - emit_time < effect_time`, else `shield_actions`.
//! * 124 of the 126 `shield_actions` rows that carry `attr_subshield_*` have
//!   no `damage_*`/`overlap_*` child. The two exceptions are the charged
//!   `emit_5104010_3` / `raycast_emit_3104010_3` rows, which name
//!   `damage_3104010_0` and their own `overlap_*`; that is a weapon-specific
//!   action, not a rule that leftover shield damage rolls into HP. So the
//!   ordinary pool absorbs `min(remaining, shield_damage)` and the overflow is
//!   discarded.
//! * None of the 149 non-empty `ult_shield_actions` rows carries
//!   `attr_subshield_*` (they are SFX/sound/crosshair/destroy-server-emitter
//!   rows), and the
//!   `info_ult_skill` schema has no per-hit field: the row only has
//!   `energy_consume_switch` (8), `energy_consume_per_sec` (8) and the regen
//!   fields. `component_ult_energy.on_skill_perform` stores only
//!   `energy_consume_per_sec` and `update_energy_client` subtracts
//!   `sum(per_sec) * dt`; `component_weapon_shield_ult.on_hit` only plays the
//!   hit SFX. `s_bullet_hit_shield` (Game3023) carries no damage or energy
//!   amount either. A landed hit on the ultimate barrier therefore costs no
//!   energy; the 8-point switch cost and the 8/s open drain are the only
//!   debits.
//!
//! The following are deliberately left unresolved because the client tables
//! do not bind them to a shield:
//!
//! * the shield pool (`info_buff` 7046/7047/7048 carries 80/250/500
//!   `max_shield_val`, but no static skill or block row selects those buffs),
//! * the ordinary 7020 player pool cap.
//!
//! [`ShieldConfig::from_official_rows`] preserves the recovered thresholds and
//! costs while leaving those fields as `None`. Callers that have separate
//! evidence can supply `ShieldTuning` explicitly. The API returns
//! [`ShieldError::Unresolved`] instead of substituting a private-server
//! constant.

use std::fmt;
use std::time::Instant;

use serde::Deserialize;

pub const GAME_COMBAT_SYNC_SHIELD: u16 = 303;

/// `share/share_const.nxs::MAX_ULT_SKILL_ENERGY`.
///
/// The module stores the integer `100` (constant index 89, bytecode
/// `LOAD_CONST 100; STORE_NAME MAX_ULT_SKILL_ENERGY` at offset 1517). The
/// client uses it both as the ultimate energy cap and as the Game303
/// `energy_per` denominator (`component_ult_energy`).
pub const MAX_ULT_SKILL_ENERGY: f32 = 100.0;

/// Game303 `energy_per` step that forces a sync. The client only refreshes
/// its HUD when the amount moves by `MAX_ULT_SKILL_ENERGY * 0.08`
/// (`component_ult_energy.FORCE_UPDATE_THRESHOLD`), so this private cadence
/// keeps the wire quiet without starving observers of state changes.
pub const SHIELD_STATUS_SYNC_STEP: f32 = 0.05;

/// `info_config.DATA["SHIELD_RECOVER_RATIO"]` = `0.1`.
///
/// The key exists in the recovered config table, but no client script reads
/// it: ordinary-shield recovery is server-authoritative. Treating it as
/// fraction-of-max per second refills an empty 500-point pool in 10 s, which
/// is consistent with the only player report (~12 s) once its timing noise is
/// taken into account. The unit remains an inference; the literal value is
/// the recovered row.
pub const SHIELD_RECOVER_RATIO: f32 = 0.1;

/// Reconstructed pool of the tier-1 `海王盾` (`7020` family).
///
/// Provenance chain:
/// * The 2020-07-08 official patch states that breaking a tier-1 海王盾 needs
///   4/3/2/1 hits from the four charge tiers of `3104010`. The recovered
///   `attr_subshield_3104010_0..3` values are 150/200/300/1000, so every
///   capacity that satisfies all four counts lies in `(450, 600]`.
/// * `info_buff[7048].attr_perm.max_shield_val = 500` is the only
///   `spec_perm 19` / shield-class (`spec_perm_block_type [[7]]`) row inside
///   that interval.
/// * `attr_subshield_4100 = 500` (老派左轮) empties the same pool exactly.
///
/// The client never writes this runtime value. It is a documented
/// reconstruction from original rows, not a literal player-block column, and
/// the 7021/7022 tiers share it because no original row separates their
/// shield capacity.
pub const HAWANG_SHIELD_POOL: f32 = 500.0;

/// Recovered shield families in the original skill table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShieldKind {
    /// `weapon_shield` / `skill_shield` rows such as 7020 and 7021.
    Ordinary,
    /// `weapon_shield_ult` / `skill_shield_ult` switch rows 3307010/3307011.
    Ultimate,
}

impl ShieldKind {
    pub fn from_skill_type(value: &str) -> Option<Self> {
        match value {
            "skill_shield" => Some(Self::Ordinary),
            "skill_shield_ult" => Some(Self::Ultimate),
            _ => None,
        }
    }

    pub fn from_component(value: &str) -> Option<Self> {
        match value {
            "weapon_shield" | "skill_shield" => Some(Self::Ordinary),
            "weapon_shield_ult" | "skill_shield_ult" => Some(Self::Ultimate),
            _ => None,
        }
    }

    fn from_official_row(row: &ShieldSkillRow) -> Result<Self, ShieldError> {
        let mut resolved: Option<Self> = None;
        for (field, value) in [
            ("weapon_component", row.weapon_component.as_deref()),
            ("skill_type", row.skill_type.as_deref()),
            ("component", row.component.as_deref()),
        ] {
            let Some(kind) = value.and_then(Self::from_component) else {
                continue;
            };
            if let Some(existing) = resolved {
                if existing != kind {
                    return Err(ShieldError::InvalidField {
                        field,
                        reason: "conflicts with another shield skill field",
                    });
                }
            } else {
                resolved = Some(kind);
            }
        }
        resolved.ok_or_else(|| {
            ShieldError::UnknownSkillType(
                row.skill_type
                    .clone()
                    .or_else(|| row.weapon_component.clone())
                    .or_else(|| row.component.clone())
                    .unwrap_or_default(),
            )
        })
    }
}

/// Narrow view of one original `info_skill` row.
///
/// The 7020-family rows have neither `persist_time` nor an
/// `info_ult_skill` row. The 3307010/3307011 rows carry both
/// `persist_time:999999.0` and `skill_cancel:1`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShieldSkillRow {
    pub type_id: Option<u32>,
    pub weapon_component: Option<String>,
    pub skill_type: Option<String>,
    pub component: Option<String>,
    pub persist_time: Option<f32>,
    pub skill_cancel: Option<u8>,
}

/// Narrow view of one original `info_ult_skill` row.
///
/// `max_energy` is intentionally absent: the original table stores costs and
/// fractions, but never the denominator.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShieldEnergyRow {
    pub type_id: Option<u32>,
    pub is_ult: Option<u8>,
    pub is_switch: Option<u8>,
    pub low_power_per: Option<f32>,
    pub ready_to_use_per: Option<f32>,
    pub energy_consume_switch: Option<f32>,
    pub energy_consume_per_sec: Option<f32>,
    pub energy_inc_per_sec: Option<f32>,
    pub energy_inc_per_kill: Option<f32>,
    pub energy_inc_per_dmg: Option<f32>,
}

/// Recovered energy rules for one switch shield.
///
/// `max_energy` and `regen_while_active` are caller-owned because the original
/// rows contain neither. The remaining fields come directly from the
/// `info_ult_skill` row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShieldEnergySpec {
    pub max_energy: Option<f32>,
    pub low_fraction: f32,
    pub ready_fraction: f32,
    pub activation_cost: f32,
    pub drain_per_second: f32,
    pub regen_per_second: f32,
    /// `info_ult_skill.energy_inc_per_kill`.
    pub regen_per_kill: f32,
    /// `info_ult_skill.energy_inc_per_dmg`, multiplied by the dealt HP.
    pub regen_per_damage: f32,
    pub regen_while_active: Option<bool>,
}

/// Caller-selected hit settlement policy.
///
/// The original data does not establish that a hit spends a shield pool before
/// hull HP, nor what happens to overflow. These variants are explicit inputs,
/// not claims about the original server.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AbsorptionPolicy {
    /// Spend a finite pool first, then return the remainder to the hull.
    ///
    /// `max_shield` must be positive and `initial_shield` must be in
    /// `0..=max_shield`.
    ShieldPoolThenHull {
        max_shield: f32,
        initial_shield: f32,
    },
    /// While the shield is active, absorb the complete hit. This is available
    /// because `info_block` describes the ultimate shield as blocking all
    /// damage, but it remains an explicit policy until the hit path is proven.
    BlockAll,
}

/// Caller-owned values that are not present in the official shield rows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShieldTuning {
    /// Absolute energy scale in the same units as the `info_ult_skill` costs.
    pub max_energy: Option<f32>,
    /// Optional shield-pool / absorption policy.
    pub absorption: Option<AbsorptionPolicy>,
    /// Whether `energy_inc_per_sec` keeps running while the shield is deployed.
    pub regen_while_active: Option<bool>,
}

/// Validated description of one shield block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShieldConfig {
    pub kind: ShieldKind,
    pub type_id: u32,
    pub persist_time: Option<f32>,
    pub skill_cancel: Option<u8>,
    pub energy: Option<ShieldEnergySpec>,
    pub absorption: Option<AbsorptionPolicy>,
}

impl ShieldConfig {
    /// Build a config from original `info_skill` and `info_ult_skill` rows.
    ///
    /// Ordinary shields never receive an energy spec. Ultimate shields require
    /// a switch row; the recovered cost/threshold fields are copied verbatim.
    /// `tuning.max_energy` stays `None` unless the caller supplies separate
    /// evidence.
    pub fn from_official_rows(
        skill: &ShieldSkillRow,
        ult: Option<&ShieldEnergyRow>,
        tuning: ShieldTuning,
    ) -> Result<Self, ShieldError> {
        let kind = ShieldKind::from_official_row(skill)?;
        let type_id = skill.type_id.ok_or(ShieldError::MissingField("type_id"))?;
        let energy = match kind {
            ShieldKind::Ordinary => {
                if tuning.max_energy.is_some() {
                    return Err(ShieldError::InvalidField {
                        field: "max_energy",
                        reason: "ordinary shield rows have no info_ult_skill energy row",
                    });
                }
                None
            }
            ShieldKind::Ultimate => {
                let row = ult.ok_or(ShieldError::MissingField("info_ult_skill"))?;
                Some(energy_spec_from_row(row, type_id, tuning)?)
            }
        };
        Ok(Self {
            kind,
            type_id,
            persist_time: skill.persist_time,
            skill_cancel: skill.skill_cancel,
            energy,
            absorption: tuning.absorption,
        })
    }
}

fn energy_spec_from_row(
    row: &ShieldEnergyRow,
    type_id: u32,
    tuning: ShieldTuning,
) -> Result<ShieldEnergySpec, ShieldError> {
    if row.type_id.is_some_and(|value| value != type_id) {
        return Err(ShieldError::InvalidField {
            field: "type_id",
            reason: "info_ult_skill row does not match the skill row",
        });
    }
    if row.is_ult != Some(1) {
        return Err(ShieldError::InvalidField {
            field: "is_ult",
            reason: "shield switch energy requires is_ult=1",
        });
    }
    if row.is_switch != Some(1) {
        return Err(ShieldError::InvalidField {
            field: "is_switch",
            reason: "shield energy ledger requires a switch ultimate",
        });
    }
    let low_fraction = row
        .low_power_per
        .ok_or(ShieldError::MissingField("low_power_per"))?;
    let ready_fraction = row
        .ready_to_use_per
        .ok_or(ShieldError::MissingField("ready_to_use_per"))?;
    let activation_cost = row
        .energy_consume_switch
        .ok_or(ShieldError::MissingField("energy_consume_switch"))?;
    let drain_per_second = row
        .energy_consume_per_sec
        .ok_or(ShieldError::MissingField("energy_consume_per_sec"))?;
    let regen_per_second = row
        .energy_inc_per_sec
        .ok_or(ShieldError::MissingField("energy_inc_per_sec"))?;
    let regen_per_kill = row
        .energy_inc_per_kill
        .ok_or(ShieldError::MissingField("energy_inc_per_kill"))?;
    let regen_per_damage = row
        .energy_inc_per_dmg
        .ok_or(ShieldError::MissingField("energy_inc_per_dmg"))?;
    ensure_fraction("low_power_per", low_fraction)?;
    ensure_fraction("ready_to_use_per", ready_fraction)?;
    ensure_non_negative("energy_consume_switch", activation_cost)?;
    ensure_non_negative("energy_consume_per_sec", drain_per_second)?;
    ensure_non_negative("energy_inc_per_sec", regen_per_second)?;
    ensure_non_negative("energy_inc_per_kill", regen_per_kill)?;
    ensure_non_negative("energy_inc_per_dmg", regen_per_damage)?;
    if let Some(max_energy) = tuning.max_energy {
        ensure_positive("max_energy", max_energy)?;
        if activation_cost > max_energy {
            return Err(ShieldError::InvalidField {
                field: "energy_consume_switch",
                reason: "activation cost exceeds max_energy",
            });
        }
    }
    Ok(ShieldEnergySpec {
        max_energy: tuning.max_energy,
        low_fraction,
        ready_fraction,
        activation_cost,
        drain_per_second,
        regen_per_second,
        regen_per_kill,
        regen_per_damage,
        regen_while_active: tuning.regen_while_active,
    })
}

/// Game303-shaped authoritative state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShieldSync {
    pub enabled: bool,
    pub destroyed: bool,
    /// Normalized `energy_per` from 0.0 to 1.0.
    ///
    /// `None` means the original tables do not provide enough information to
    /// derive it. An enabled ordinary shield currently has this value as
    /// `None`; a disabled ordinary shield can still report `0.0`.
    pub status: Option<f32>,
    pub low_energy: Option<bool>,
}

/// Result of advancing one shield by a caller-supplied interval.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShieldTick {
    pub sync: ShieldSync,
    pub energy_depleted: bool,
}

/// Result of applying one hit to an active shield.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitResolution {
    pub absorbed: f32,
    pub overflow: f32,
    pub shield_broken: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnresolvedField {
    MaxEnergy,
    InitialEnergy,
    AbsorptionPolicy,
    MaxShield,
    EnergyStatus,
    EnergyRateComposition,
}

impl fmt::Display for UnresolvedField {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::MaxEnergy => "maximum shield energy is not present in the original rows",
            Self::InitialEnergy => "initial shield energy was not supplied by the caller",
            Self::AbsorptionPolicy => "shield hit order and overflow are not established",
            Self::MaxShield => "shield pool / max_shield is not established",
            Self::EnergyStatus => "Game303 shield_status cannot be derived",
            Self::EnergyRateComposition => "active energy regen composition is not established",
        };
        formatter.write_str(message)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ShieldError {
    UnknownSkillType(String),
    MissingField(&'static str),
    InvalidField {
        field: &'static str,
        reason: &'static str,
    },
    Unresolved(UnresolvedField),
    NotReady {
        energy: f32,
        required: f32,
    },
    Destroyed,
    Broken,
    InvalidTick(f32),
    InvalidDamage(f32),
    InvalidEnergy(f32),
}

impl fmt::Display for ShieldError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownSkillType(value) => {
                write!(formatter, "row does not name a shield skill: {value}")
            }
            Self::MissingField(field) => {
                write!(formatter, "official shield row is missing `{field}`")
            }
            Self::InvalidField { field, reason } => {
                write!(formatter, "invalid `{field}`: {reason}")
            }
            Self::Unresolved(field) => write!(formatter, "unresolved shield field: {field}"),
            Self::NotReady { energy, required } => {
                write!(
                    formatter,
                    "shield energy {energy} is below activation requirement {required}"
                )
            }
            Self::Destroyed => formatter.write_str("shield block is destroyed"),
            Self::Broken => formatter.write_str("shield pool is broken"),
            Self::InvalidTick(value) => {
                write!(
                    formatter,
                    "tick delta must be finite and non-negative: {value}"
                )
            }
            Self::InvalidDamage(value) => {
                write!(formatter, "damage must be finite and non-negative: {value}")
            }
            Self::InvalidEnergy(value) => {
                write!(formatter, "energy gain must be finite and non-negative: {value}")
            }
        }
    }
}

impl std::error::Error for ShieldError {}

/// One ordinary 海王盾 block's independent `shield` attribute.
///
/// `info_all_attr.nxs` defines `shield.max_from = "max_shield"` and separates
/// it from `hp.max_from = "max_hp"`, so a shield hit never lowers the block's
/// HP. `enabled` is the logical switch the server publishes through Game303;
/// the wire `enable` is the conjunction of this switch and a non-empty pool,
/// exactly the `shield_status > 0 && shield_enable` gate the client applies.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OrdinaryShieldPool {
    pub block_hash: u32,
    pub max_shield: f32,
    pub remaining: f32,
    pub enabled: bool,
}

impl OrdinaryShieldPool {
    pub fn status(&self) -> f32 {
        if self.max_shield <= 0.0 {
            return 0.0;
        }
        (self.remaining / self.max_shield).clamp(0.0, 1.0)
    }

    pub fn sync(&self) -> ShieldSync {
        ShieldSync {
            enabled: self.enabled && self.remaining > 0.0,
            destroyed: false,
            status: Some(self.status()),
            low_energy: None,
        }
    }
}

/// One settled hit against an open ordinary shield.
///
/// `overflow` is reported for tests and callers that want the arithmetic, but
/// the recovered shield branch never applies it to block HP: the client runs
/// only the emitter's shield action list on a shield hit. The arena keeps the
/// hit on the 303 state frame and leaves every Game301 HP value untouched.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OrdinaryShieldHit {
    pub absorbed: f32,
    pub overflow: f32,
    pub broken: bool,
    pub sync: ShieldSync,
}

/// Every ordinary shield block of one tank, keyed by the Game301/303 block
/// hash.
///
/// Pools are created lazily from the live block table, so spawn, revive and a
/// blueprint swap only have to `clear()` the ledger; the next settlement or
/// tick seeds full shields from the recovered capacity. Only blocks with a
/// recovered capacity get a pool; every other hit keeps the existing path.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OrdinaryShieldLedger {
    pools: std::collections::BTreeMap<u32, OrdinaryShieldPool>,
    /// Last status published for this block, so recovery frames stay quiet
    /// until they cross [`SHIELD_STATUS_SYNC_STEP`].
    last_sent: std::collections::BTreeMap<u32, f32>,
}

impl OrdinaryShieldLedger {
    pub fn is_empty(&self) -> bool {
        self.pools.is_empty()
    }

    pub fn clear(&mut self) {
        self.pools.clear();
        self.last_sent.clear();
    }

    /// Drop pools whose block left the chassis and seed every live shield
    /// block at full capacity. Returns block hashes that were newly seeded.
    pub fn sync_blocks(
        &mut self,
        blocks: impl IntoIterator<Item = (u32, u32)>,
    ) -> Vec<u32> {
        let mut live = std::collections::BTreeSet::new();
        let mut seeded = Vec::new();
        for (block_hash, block_type) in blocks {
            let Some(max_shield) = ordinary_shield_capacity(block_type) else {
                continue;
            };
            live.insert(block_hash);
            if !self.pools.contains_key(&block_hash) {
                self.pools.insert(
                    block_hash,
                    OrdinaryShieldPool {
                        block_hash,
                        max_shield,
                        remaining: max_shield,
                        enabled: true,
                    },
                );
                // Entry/revive already published `enable=1, status=1.0`.
                self.last_sent.insert(block_hash, 1.0);
                seeded.push(block_hash);
            }
        }
        self.pools.retain(|hash, _| live.contains(hash));
        self.last_sent.retain(|hash, _| live.contains(hash));
        seeded
    }

    pub fn get(&self, block_hash: u32) -> Option<&OrdinaryShieldPool> {
        self.pools.get(&block_hash)
    }

    pub fn get_mut(&mut self, block_hash: u32) -> Option<&mut OrdinaryShieldPool> {
        self.pools.get_mut(&block_hash)
    }

    /// Settle one `attr_subshield_*` hit. `None` when the block has no pool or
    /// the shield is closed/broken; a closed shield does not fall through to
    /// block HP because the client only reports Game3023 while
    /// `shield_status > 0 && shield_enable` holds.
    ///
    /// The returned `overflow` is never routed to block HP for the same
    /// reason: `_perform_hit_tank_action` replaces the normal damage action
    /// with the shield action list instead of appending it.
    pub fn absorb(&mut self, block_hash: u32, damage: f32) -> Option<OrdinaryShieldHit> {
        if !damage.is_finite() || damage < 0.0 {
            return None;
        }
        let pool = self.pools.get_mut(&block_hash)?;
        if !pool.enabled || pool.remaining <= 0.0 {
            return None;
        }
        let absorbed = pool.remaining.min(damage);
        pool.remaining -= absorbed;
        let broken = pool.remaining <= 0.0;
        if broken {
            pool.remaining = 0.0;
        }
        let sync = pool.sync();
        self.last_sent.insert(block_hash, sync.status.unwrap_or(0.0));
        Some(OrdinaryShieldHit {
            absorbed,
            overflow: damage - absorbed,
            broken,
            sync,
        })
    }

    /// 3041/345 on an ordinary shield block flips the logical switch.
    pub fn toggle(&mut self, block_hash: u32) -> Option<ShieldSync> {
        let pool = self.pools.get_mut(&block_hash)?;
        pool.enabled = !pool.enabled;
        let sync = pool.sync();
        self.last_sent.insert(block_hash, sync.status.unwrap_or(0.0));
        Some(sync)
    }

    /// Regenerate every pool by [`SHIELD_RECOVER_RATIO`] of its capacity per
    /// second. Returns the frames that crossed the sync step, keyed by block
    /// hash, plus the ones that just refilled or broke.
    pub fn advance(&mut self, seconds: f32) -> Vec<(u32, ShieldSync)> {
        if !seconds.is_finite() || seconds <= 0.0 {
            return Vec::new();
        }
        let mut frames = Vec::new();
        for (block_hash, pool) in self.pools.iter_mut() {
            if pool.remaining >= pool.max_shield {
                continue;
            }
            pool.remaining =
                (pool.remaining + pool.max_shield * SHIELD_RECOVER_RATIO * seconds)
                    .min(pool.max_shield);
            let sync = pool.sync();
            let status = sync.status.unwrap_or(0.0);
            let last = self
                .last_sent
                .get(block_hash)
                .copied()
                .unwrap_or(0.0);
            if status >= 1.0 || (status - last).abs() >= SHIELD_STATUS_SYNC_STEP {
                self.last_sent.insert(*block_hash, status);
                frames.push((*block_hash, sync));
            }
        }
        frames
    }
}

/// Recovered capacity of an ordinary shield block.
///
/// Only the `海王盾` family has a reconstructed pool. `苍穹守护` is the
/// ultimate ledger and every other block returns `None`, which keeps it on the
/// existing HP path. `1007020..=1007022` are the AI-instanced rows of the same
/// three tiers, so they spend the same pool; without this the 7022 tier's AI
/// instance would accept Game303 but drop every ordinary hit unresolved.
pub fn ordinary_shield_capacity(block_type: u32) -> Option<f32> {
    matches!(block_type, 7020..=7022 | 1007020..=1007022).then_some(HAWANG_SHIELD_POOL)
}

/// One shield block's authoritative state.
#[derive(Clone, Debug, PartialEq)]
pub struct ShieldAuthority {
    config: ShieldConfig,
    enabled: bool,
    destroyed: bool,
    energy: Option<f32>,
    shield: Option<f32>,
}

impl ShieldAuthority {
    /// Create a shield state.
    ///
    /// `energy` is in the same units as `energy_consume_switch` and
    /// `energy_consume_per_sec`. It is required for a usable ultimate shield,
    /// but may be `None` while the caller has no original initial value.
    /// Ordinary shields must pass `None`.
    pub fn new(config: ShieldConfig, energy: Option<f32>) -> Result<Self, ShieldError> {
        if config.kind == ShieldKind::Ultimate && config.energy.is_none() {
            return Err(ShieldError::InvalidField {
                field: "energy",
                reason: "ultimate shield requires an info_ult_skill energy row",
            });
        }
        if config.kind == ShieldKind::Ordinary && config.energy.is_some() {
            return Err(ShieldError::InvalidField {
                field: "energy",
                reason: "ordinary shield must not carry an energy row",
            });
        }
        if let Some(value) = energy {
            ensure_non_negative("energy", value)?;
            if let Some(spec) = config.energy {
                if let Some(max_energy) = spec.max_energy {
                    ensure_positive("max_energy", max_energy)?;
                    if value > max_energy {
                        return Err(ShieldError::InvalidField {
                            field: "energy",
                            reason: "initial energy exceeds max_energy",
                        });
                    }
                }
            } else {
                return Err(ShieldError::InvalidField {
                    field: "energy",
                    reason: "energy was supplied without an energy row",
                });
            }
        }
        let shield = match config.absorption {
            Some(AbsorptionPolicy::ShieldPoolThenHull {
                max_shield,
                initial_shield,
            }) => {
                ensure_positive("max_shield", max_shield)?;
                ensure_non_negative("initial_shield", initial_shield)?;
                if initial_shield > max_shield {
                    return Err(ShieldError::InvalidField {
                        field: "initial_shield",
                        reason: "initial shield exceeds max_shield",
                    });
                }
                Some(initial_shield)
            }
            Some(AbsorptionPolicy::BlockAll) | None => None,
        };
        Ok(Self {
            config,
            enabled: false,
            destroyed: false,
            energy,
            shield,
        })
    }

    pub fn config(&self) -> &ShieldConfig {
        &self.config
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn is_destroyed(&self) -> bool {
        self.destroyed
    }

    pub fn is_energy_depleted(&self) -> bool {
        self.config.energy.is_some() && self.energy.is_some_and(|value| value <= 0.0)
    }

    pub fn is_shield_broken(&self) -> bool {
        self.shield.is_some_and(|value| value <= 0.0)
    }

    /// A shield can absorb only while enabled, not destroyed, with non-zero
    /// energy and a non-empty pool. Absent values are treated as unresolved,
    /// not as an implicit zero.
    pub fn is_active(&self) -> bool {
        self.enabled
            && !self.destroyed
            && self.energy.is_none_or(|value| value > 0.0)
            && self.shield.is_none_or(|value| value > 0.0)
    }

    pub fn energy(&self) -> Option<f32> {
        self.energy
    }

    pub fn shield_remaining(&self) -> Option<f32> {
        self.shield
    }

    /// Normalized Game303 `shield_status`, when it can be derived.
    ///
    /// A finite zero is always `0.0`. A positive value needs both the current
    /// energy and a recovered/caller-supplied maximum.
    pub fn energy_per(&self) -> Option<f32> {
        if let Some(spec) = self.config.energy {
            let energy = self.energy?;
            if energy <= 0.0 {
                return Some(0.0);
            }
            let max_energy = spec.max_energy?;
            if max_energy <= 0.0 {
                return None;
            }
            return Some((energy / max_energy).clamp(0.0, 1.0));
        }
        // Ordinary shields have no recovered energy row. Their off state is
        // still unambiguous, while their on state has no defensible status.
        (!self.enabled || self.destroyed).then_some(0.0)
    }

    pub fn low_energy(&self) -> Option<bool> {
        let spec = self.config.energy?;
        Some(self.energy_per()? < spec.low_fraction)
    }

    pub fn sync(&self) -> ShieldSync {
        ShieldSync {
            enabled: self.enabled,
            destroyed: self.destroyed,
            status: self.energy_per(),
            low_energy: self.low_energy(),
        }
    }

    /// Encode a complete Game303 frame.
    ///
    /// An enabled ordinary shield returns
    /// [`ShieldError::Unresolved`] because the original rows do not provide a
    /// status for that state.
    pub fn sync_body(&self, tank: u64, block_hash: u32) -> Result<Vec<u8>, ShieldError> {
        let sync = self.sync();
        let status = sync
            .status
            .ok_or(ShieldError::Unresolved(UnresolvedField::EnergyStatus))?;
        Ok(crate::arena_messages::combat_sync_shield(
            tank,
            block_hash,
            sync.enabled,
            status,
        ))
    }

    /// Flip the shield toggle.
    ///
    /// An ultimate shield pays `energy_consume_switch` when it is turned on and
    /// must have at least both `ready_to_use_per * max_energy` and the switch
    /// cost. Turning it off never spends energy.
    pub fn toggle(&mut self) -> Result<ShieldSync, ShieldError> {
        if self.destroyed {
            return Err(ShieldError::Destroyed);
        }
        if self.enabled {
            self.enabled = false;
            return Ok(self.sync());
        }
        if self.is_shield_broken() {
            return Err(ShieldError::Broken);
        }
        if let Some(spec) = self.config.energy {
            let max_energy = spec
                .max_energy
                .ok_or(ShieldError::Unresolved(UnresolvedField::MaxEnergy))?;
            let energy = self
                .energy
                .ok_or(ShieldError::Unresolved(UnresolvedField::InitialEnergy))?;
            let ready_at = spec.ready_fraction * max_energy;
            let required = ready_at.max(spec.activation_cost);
            if energy < required {
                return Err(ShieldError::NotReady { energy, required });
            }
            self.energy = Some((energy - spec.activation_cost).max(0.0));
        }
        self.enabled = true;
        Ok(self.sync())
    }

    /// Force the toggle off without spending energy.
    pub fn disable(&mut self) -> ShieldSync {
        self.enabled = false;
        self.sync()
    }

    /// Advance energy for one caller-supplied interval in seconds.
    ///
    /// When both drain and regen are non-zero, `regen_while_active` must be
    /// supplied. If it is absent, this method returns
    /// [`UnresolvedField::EnergyRateComposition`] instead of silently picking
    /// one interpretation.
    pub fn tick(&mut self, seconds: f32) -> Result<ShieldTick, ShieldError> {
        if !seconds.is_finite() || seconds < 0.0 {
            return Err(ShieldError::InvalidTick(seconds));
        }
        let Some(spec) = self.config.energy else {
            return Ok(ShieldTick {
                sync: self.sync(),
                energy_depleted: false,
            });
        };
        let Some(mut energy) = self.energy else {
            return Err(ShieldError::Unresolved(UnresolvedField::InitialEnergy));
        };
        let delta_per_second = if self.enabled {
            match spec.regen_while_active {
                Some(true) => spec.regen_per_second - spec.drain_per_second,
                Some(false) => -spec.drain_per_second,
                None => {
                    if spec.drain_per_second != 0.0 && spec.regen_per_second != 0.0 {
                        return Err(ShieldError::Unresolved(
                            UnresolvedField::EnergyRateComposition,
                        ));
                    }
                    spec.regen_per_second - spec.drain_per_second
                }
            }
        } else {
            spec.regen_per_second
        };
        energy = (energy + delta_per_second * seconds).max(0.0);
        if let Some(max_energy) = spec.max_energy {
            energy = energy.min(max_energy);
        }
        self.energy = Some(energy);
        let energy_depleted = self.enabled && energy <= 0.0;
        if energy_depleted {
            self.enabled = false;
        }
        Ok(ShieldTick {
            sync: self.sync(),
            energy_depleted,
        })
    }

    /// Add recovered energy (`energy_inc_per_dmg` / `_per_kill`) up to
    /// `max_energy`. A destroyed block accepts none.
    pub fn grant_energy(&mut self, amount: f32) -> Result<ShieldSync, ShieldError> {
        if !amount.is_finite() || amount < 0.0 {
            return Err(ShieldError::InvalidEnergy(amount));
        }
        if self.destroyed {
            return Err(ShieldError::Destroyed);
        }
        if amount == 0.0 {
            return Ok(self.sync());
        }
        let spec = self
            .config
            .energy
            .ok_or(ShieldError::InvalidField {
                field: "energy",
                reason: "ordinary shields carry no info_ult_skill row",
            })?;
        let max_energy = spec
            .max_energy
            .ok_or(ShieldError::Unresolved(UnresolvedField::MaxEnergy))?;
        let energy = self
            .energy
            .ok_or(ShieldError::Unresolved(UnresolvedField::InitialEnergy))?;
        self.energy = Some((energy + amount).min(max_energy));
        Ok(self.sync())
    }

    /// Apply one hit to this shield.
    ///
    /// A disabled, destroyed, energy-empty or pool-empty shield absorbs
    /// nothing and returns the complete hit as overflow. An active shield
    /// without a caller-selected absorption policy returns
    /// [`UnresolvedField::AbsorptionPolicy`].
    pub fn absorb(&mut self, damage: f32) -> Result<HitResolution, ShieldError> {
        if !damage.is_finite() || damage < 0.0 {
            return Err(ShieldError::InvalidDamage(damage));
        }
        if !self.is_active() {
            return Ok(HitResolution {
                absorbed: 0.0,
                overflow: damage,
                shield_broken: false,
            });
        }
        match self.config.absorption {
            None => Err(ShieldError::Unresolved(UnresolvedField::AbsorptionPolicy)),
            Some(AbsorptionPolicy::BlockAll) => Ok(HitResolution {
                absorbed: damage,
                overflow: 0.0,
                shield_broken: false,
            }),
            Some(AbsorptionPolicy::ShieldPoolThenHull { .. }) => {
                let pool = self
                    .shield
                    .ok_or(ShieldError::Unresolved(UnresolvedField::MaxShield))?;
                let absorbed = pool.min(damage);
                let remaining = pool - absorbed;
                self.shield = Some(remaining);
                let shield_broken = remaining <= 0.0;
                if shield_broken {
                    self.enabled = false;
                }
                Ok(HitResolution {
                    absorbed,
                    overflow: damage - absorbed,
                    shield_broken,
                })
            }
        }
    }

    /// Mark the block destroyed. The shield can never absorb again.
    pub fn destroy(&mut self) -> ShieldSync {
        self.destroyed = true;
        self.enabled = false;
        if self.config.energy.is_some() {
            self.energy = Some(0.0);
        }
        if self.shield.is_some() {
            self.shield = Some(0.0);
        }
        self.sync()
    }
}

/// `info_skill.DATA` row of one ultimate shield.
///
/// Offsets 606-682 and 1685-1761 of `info_skill.nxs` only carry the shared
/// shield row plus `persist_time:999999.0` and `skill_cancel:1`.
fn official_ult_skill_row(type_id: u32) -> Option<ShieldSkillRow> {
    if !matches!(type_id, 3307010 | 3307011) {
        return None;
    }
    Some(ShieldSkillRow {
        type_id: Some(type_id),
        weapon_component: Some("weapon_shield_ult".to_owned()),
        skill_type: Some("skill_shield_ult".to_owned()),
        component: Some("skill_shield_ult".to_owned()),
        persist_time: Some(999_999.0),
        skill_cancel: Some(1),
    })
}

/// `info_ult_skill.DATA` row of one ultimate switch shield.
///
/// Values are the literal rows at bytecode offsets 606-682 (3307010) and
/// 1685-1761 (3307011) of `info_ult_skill.nxs`.
pub fn official_ult_energy_row(type_id: u32) -> Option<ShieldEnergyRow> {
    let (regen_per_second, regen_per_kill, regen_per_damage) = match type_id {
        3307010 => (0.9163, 9.46, 0.0022),
        3307011 => (0.16, 0.0, 0.0005),
        _ => return None,
    };
    Some(ShieldEnergyRow {
        type_id: Some(type_id),
        is_ult: Some(1),
        is_switch: Some(1),
        low_power_per: Some(0.16),
        ready_to_use_per: Some(0.2),
        energy_consume_switch: Some(8.0),
        energy_consume_per_sec: Some(8.0),
        energy_inc_per_sec: Some(regen_per_second),
        energy_inc_per_kill: Some(regen_per_kill),
        energy_inc_per_dmg: Some(regen_per_damage),
    })
}

/// Resolve an ultimate shield from a runtime skill row.
///
/// `SkillConfig::component()` already falls back from `component` to
/// `skill_type`, so `weapon_shield_ult` and `skill_shield_ult` both identify
/// the family; only the two rows with a recovered `info_ult_skill` entry carry
/// the ledger.
pub fn ultimate_shield_type(component: Option<&str>, type_id: Option<u32>) -> Option<u32> {
    if ShieldKind::from_component(component?) != Some(ShieldKind::Ultimate) {
        return None;
    }
    let type_id = type_id?;
    matches!(type_id, 3307010 | 3307011).then_some(type_id)
}

/// Runtime config for a wired ultimate shield.
///
/// `max_energy` is `MAX_ULT_SKILL_ENERGY`; `regen_while_active` is the private
/// composition needed because the recovered `energy_inc_per_sec` has no NXS
/// consumer and the client only predicts the drain. `absorption` stays `None`:
/// the 3023 branch is not changed by this ledger.
pub fn runtime_ultimate_config(type_id: u32) -> Option<ShieldConfig> {
    let skill = official_ult_skill_row(type_id)?;
    let energy = official_ult_energy_row(type_id)?;
    ShieldConfig::from_official_rows(
        &skill,
        Some(&energy),
        ShieldTuning {
            max_energy: Some(MAX_ULT_SKILL_ENERGY),
            absorption: None,
            regen_while_active: Some(false),
        },
    )
    .ok()
}

/// One ultimate shield block's runtime ledger and Game303 emission state.
///
/// `advance` owns the clock: while the shield is off it accrues
/// `energy_inc_per_sec`; while on it spends `energy_consume_per_sec`. It
/// reports `Some` only when the caller should publish a 303 frame (toggle
/// change, depletion, or a `SHIELD_STATUS_SYNC_STEP` move).
///
/// A landed hit is free. The original `info_ult_skill` row has no per-hit
/// cost, the client's energy component only subtracts
/// `energy_consume_per_sec * dt`, and the target-side `ult_shield_actions`
/// list carries no shield-damage attribute. `activate` (8 points) and
/// `advance` (8/s while open) are the only debits; `grant_hit` is the
/// attacker's `energy_inc_per_dmg`/`_per_kill` credit and only adds.
#[derive(Clone, Debug, PartialEq)]
pub struct UltimateShieldLedger {
    authority: ShieldAuthority,
    last_tick: Instant,
    last_sent: Option<(bool, f32)>,
}

impl UltimateShieldLedger {
    /// Seed the ledger at `0.0`.
    ///
    /// The original rows contain no initial-energy field and the client
    /// component starts at `0.0`. The official 2026-11-08 s4 trace shows a
    /// freshly spawned 3307010 tank syncing Game303 `shield_status=0.0`, then
    /// `0.16` after about 17.3 s of `energy_inc_per_sec=0.9163`, so the tank
    /// energy starts empty and fills from the recovered rate.
    pub fn new(type_id: u32, now: Instant) -> Option<Self> {
        let config = runtime_ultimate_config(type_id)?;
        let authority = ShieldAuthority::new(config, Some(0.0)).ok()?;
        Some(Self {
            authority,
            last_tick: now,
            last_sent: None,
        })
    }

    pub fn type_id(&self) -> u32 {
        self.authority.config().type_id
    }

    pub fn enabled(&self) -> bool {
        self.authority.is_enabled()
    }

    pub fn energy(&self) -> f32 {
        self.authority.energy().unwrap_or(0.0)
    }

    /// Game303 `energy_per`, always `energy / 100.0` for this ledger.
    pub fn status(&self) -> f32 {
        self.authority.energy_per().unwrap_or(0.0)
    }

    pub fn sync(&self) -> ShieldSync {
        self.authority.sync()
    }

    /// `max(energy_consume_switch, ready_to_use_per * MAX_ULT_SKILL_ENERGY)`.
    ///
    /// `combat_utils.can_perform_ult_skill` ANDs the two gates; the recovered
    /// rows give `8` and `0.2 * 100`, so the effective requirement is 20.
    pub fn required_energy(&self) -> f32 {
        self.authority
            .config()
            .energy
            .map(|spec| {
                let ready = spec.ready_fraction * spec.max_energy.unwrap_or(MAX_ULT_SKILL_ENERGY);
                ready.max(spec.activation_cost)
            })
            .unwrap_or(0.0)
    }

    pub fn is_ready(&self) -> bool {
        self.energy() >= self.required_energy()
    }

    /// Toggle the shield. Enabling runs the admission gate and then spends
    /// `energy_consume_switch`; disabling costs nothing.
    pub fn activate(&mut self) -> Result<ShieldSync, ShieldError> {
        let sync = self.authority.toggle()?;
        self.record(sync);
        Ok(sync)
    }

    /// Force the shield off (Game345 cancel) without spending energy.
    pub fn deactivate(&mut self) -> ShieldSync {
        let sync = self.authority.disable();
        self.record(sync);
        sync
    }

    /// Advance by the elapsed wall time and report a frame only when due.
    pub fn advance(&mut self, now: Instant) -> Option<ShieldSync> {
        let seconds = now.saturating_duration_since(self.last_tick).as_secs_f32();
        if seconds <= 0.0 {
            return None;
        }
        self.last_tick = now;
        let tick = self.authority.tick(seconds).ok()?;
        self.should_emit(tick.energy_depleted, tick.sync)
            .then_some(tick.sync)
    }

    /// Credit `energy_inc_per_dmg * damage + energy_inc_per_kill * kills`.
    pub fn grant_hit(&mut self, damage: f32, kills: u32) -> Option<ShieldSync> {
        let spec = self.authority.config().energy?;
        let damage = if damage.is_finite() { damage.max(0.0) } else { 0.0 };
        let amount = damage * spec.regen_per_damage + kills as f32 * spec.regen_per_kill;
        if amount <= 0.0 {
            return None;
        }
        let sync = self.authority.grant_energy(amount).ok()?;
        self.should_emit(false, sync).then_some(sync)
    }

    /// Mirror one tank-level energy value onto another ultimate-shield block.
    ///
    /// The official s4 trace syncs every 3307010 block of a tank to the same
    /// `shield_status` value, including two-block and ten-block blueprints.
    /// The caller activates one block and mirrors the resulting state onto the
    /// remaining blocks of the same type.
    pub fn mirror_state(&mut self, energy: f32, enabled: bool) {
        let max = self
            .authority
            .config()
            .energy
            .and_then(|spec| spec.max_energy)
            .unwrap_or(MAX_ULT_SKILL_ENERGY);
        let energy = if energy.is_finite() {
            energy.clamp(0.0, max)
        } else {
            0.0
        };
        self.authority.energy = Some(energy);
        self.authority.enabled = enabled && energy > 0.0;
        let sync = self.authority.sync();
        self.record(sync);
    }

    pub fn sync_body(&self, tank: u64, block_hash: u32) -> Vec<u8> {
        crate::arena_messages::combat_sync_shield(
            tank,
            block_hash,
            self.authority.is_enabled(),
            self.status(),
        )
    }

    fn record(&mut self, sync: ShieldSync) {
        self.last_sent = Some((sync.enabled, sync.status.unwrap_or(0.0)));
    }

    fn should_emit(&mut self, energy_depleted: bool, sync: ShieldSync) -> bool {
        let status = sync.status.unwrap_or(0.0);
        let due = self.last_sent.is_none_or(|(enabled, sent)| {
            enabled != sync.enabled || (status - sent).abs() >= SHIELD_STATUS_SYNC_STEP
        });
        if due || energy_depleted {
            self.record(sync);
            true
        } else {
            false
        }
    }
}

fn ensure_positive(field: &'static str, value: f32) -> Result<(), ShieldError> {
    if !value.is_finite() || value <= 0.0 {
        Err(ShieldError::InvalidField {
            field,
            reason: "must be finite and positive",
        })
    } else {
        Ok(())
    }
}

fn ensure_non_negative(field: &'static str, value: f32) -> Result<(), ShieldError> {
    if !value.is_finite() || value < 0.0 {
        Err(ShieldError::InvalidField {
            field,
            reason: "must be finite and non-negative",
        })
    } else {
        Ok(())
    }
}

fn ensure_fraction(field: &'static str, value: f32) -> Result<(), ShieldError> {
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        Err(ShieldError::InvalidField {
            field,
            reason: "must be a finite fraction from 0.0 to 1.0",
        })
    } else {
        Ok(())
    }
}


