//! Trusted room history and native action pair for 3511030.
//!
//! The client keeps 60 samples at a nominal 0.04 s interval. Archived action
//! pairs instead correlate with positions roughly 3.0–4.3 s old and up to
//! 19.8 scene units from a recorded pose. This server's 4.5 s retention,
//! 20-unit match tolerance and 128-sample cap are compatibility choices.
//! Only positions received through an admitted room pose may be recorded.
//! The caller clears history across every actual body or teleport transition.
//! The chosen position is always a recorded pose, never the client's offset.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crate::arena::combat::{ActionRecord, CombatCatalog, EquipmentControl, grid_position_key};
use crate::arena::volley::block_world_position;
use crate::arena::{ArenaMember, Participation};
use crate::{arena_messages, arena_skills, identity_instruments};

pub(crate) const BLOCK_TYPE: u32 = 3_511_030;
const SAMPLE_INTERVAL: Duration = Duration::from_millis(40);
const MAX_AGE: Duration = Duration::from_millis(4_500);
const MAX_SAMPLES: usize = 128;
const POSITION_TOLERANCE: f32 = 20.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct BeaconSample {
    pos: [f32; 3],
    at: Instant,
    wall_seconds: f64,
    frame: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BeaconHistory {
    tracks: BTreeMap<u64, BeaconTrack>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct BeaconTrack {
    last_frame: Option<u32>,
    samples: VecDeque<BeaconSample>,
}

impl BeaconHistory {
    /// Record a newly accepted Game1028 for this live equipped beacon.
    /// Repeated or out-of-order frame numbers never refresh old positions.
    pub fn record(
        &mut self,
        block_guid: u64,
        frame: u32,
        pos: [f32; 3],
        now: Instant,
        wall_seconds: f64,
    ) -> bool {
        if block_guid == 0
            || !wall_seconds.is_finite()
            || !pos.iter().all(|value| value.is_finite())
        {
            return false;
        }
        let track = self.tracks.entry(block_guid).or_default();
        if let Some(previous) = track.last_frame {
            let next = frame.wrapping_sub(previous);
            if next == 0 || next >= (1_u32 << 31) {
                return false;
            }
        }
        if let Some(last) = track.samples.back() {
            let Some(elapsed) = now.checked_duration_since(last.at) else {
                return false;
            };
            track.last_frame = Some(frame);
            if elapsed < SAMPLE_INTERVAL {
                return false;
            }
        } else {
            track.last_frame = Some(frame);
        }
        while track.samples.front().is_some_and(|sample| {
            now.checked_duration_since(sample.at)
                .is_some_and(|age| age > MAX_AGE)
        }) {
            track.samples.pop_front();
        }
        track.samples.push_back(BeaconSample {
            pos,
            at: now,
            wall_seconds,
            frame,
        });
        while track.samples.len() > MAX_SAMPLES {
            track.samples.pop_front();
        }
        true
    }

    /// Invalidate history at body replacement, death, respawn or teleport.
    pub fn clear(&mut self) {
        self.tracks.clear();
    }

    fn resolve(&self, block_guid: u64, requested: [f32; 3], now: Instant) -> Option<BeaconSample> {
        if !requested.iter().all(|value| value.is_finite()) {
            return None;
        }
        self.tracks
            .get(&block_guid)?
            .samples
            .iter()
            .filter_map(|sample| {
                let age = now.checked_duration_since(sample.at)?;
                if age > MAX_AGE {
                    return None;
                }
                let distance = (0..3)
                    .map(|axis| (sample.pos[axis] - requested[axis]).powi(2))
                    .sum::<f32>();
                (distance.is_finite() && distance <= POSITION_TOLERANCE.powi(2))
                    .then_some((distance, sample))
            })
            .min_by(|(left_distance, left), (right_distance, right)| {
                left_distance
                    .total_cmp(right_distance)
                    .then_with(|| right.at.cmp(&left.at))
            })
            .map(|(_, sample)| *sample)
    }
}

#[derive(Debug)]
pub(crate) enum BeaconError {
    InvalidOwner,
    InvalidEquipment,
    InvalidTarget,
    NoTrustedSample,
    Encoding(crate::fields::FieldError),
}

pub(crate) struct PreparedBeacon {
    pub block_guid: u64,
    pub target_pos: [f32; 3],
    /// Used only by the existing private Game405 compatibility frame.
    pub sample_wall_seconds: f64,
    pub frames: [Vec<u8>; 2],
}

fn session() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    loop {
        let value = NEXT.fetch_add(1, Ordering::Relaxed);
        if value != 0 {
            return value;
        }
    }
}

fn vector(value: [f32; 3]) -> rmpv::Value {
    rmpv::Value::Map(vec![
        ("custom_packb_type".into(), "vector".into()),
        (
            "value".into(),
            rmpv::Value::Array(value.into_iter().map(|v| f64::from(v).into()).collect()),
        ),
    ])
}

fn pack(fields: Vec<(rmpv::Value, rmpv::Value)>) -> Vec<u8> {
    let mut bytes = Vec::new();
    rmpv::encode::write_value(&mut bytes, &rmpv::Value::Map(fields))
        .expect("writing MsgPack to Vec cannot fail");
    bytes
}

/// Prepare before the shared 3041 admission, then commit only if that same
/// request receives Game1047. This does not consume cooldown or move a tank.
pub(crate) fn prepare(
    catalog: &CombatCatalog,
    member: &ArenaMember,
    block_guid: u64,
    extra: &serde_json::Value,
    now: Instant,
) -> Result<PreparedBeacon, BeaconError> {
    if !member.entered
        || member.dismantled
        || member.participation != Participation::Combat
        || !member
            .snapshot
            .pos
            .iter()
            .chain(member.snapshot.rotation.iter())
            .all(|v| v.is_finite())
    {
        return Err(BeaconError::InvalidOwner);
    }
    let block = member
        .plan
        .plan
        .iter()
        .find(|block| block.id == block_guid && block.block_type == BLOCK_TYPE)
        .ok_or(BeaconError::InvalidEquipment)?;
    let weapon = catalog
        .weapon(
            crate::blueprints::garage_mode(member.plan.id),
            block,
            EquipmentControl::Player,
        )
        .filter(|weapon| {
            weapon.weapon_type_id == BLOCK_TYPE
                && weapon.config.component() == Some("skill_space_beacon")
                && weapon.config.cd == Some(10.0)
                && weapon.config.delay_cd == 0
        })
        .ok_or(BeaconError::InvalidEquipment)?;
    let hash = grid_position_key(
        <[i16; 3]>::try_from(block.position.as_slice())
            .map_err(|_| BeaconError::InvalidEquipment)?,
    );
    if !member
        .health
        .get(&hash)
        .is_some_and(|health| health.block_guid == block_guid && health.hp > 0)
    {
        return Err(BeaconError::InvalidEquipment);
    }
    let requested = extra
        .get("target_pos")
        .and_then(identity_instruments::target_pos_from_extra)
        .ok_or(BeaconError::InvalidTarget)?;
    let sample = member
        .beacon
        .resolve(block_guid, requested, now)
        .ok_or(BeaconError::NoTrustedSample)?;
    let source_pos = block_world_position(member.snapshot, hash);
    if !source_pos.iter().all(|value| value.is_finite()) {
        return Err(BeaconError::InvalidOwner);
    }
    let skin = arena_skills::block_skin_type(&member.plan, block_guid);
    let action_session = session();
    let skill_id = crate::world::next_entity_guid();
    let source = vector(source_pos);
    let target = rmpv::Value::Array(
        sample
            .pos
            .into_iter()
            .map(|axis| f64::from(axis).into())
            .collect(),
    );
    let args = pack(vec![
        ("skill_id".into(), skill_id.into()),
        ("block_type".into(), block.block_type.into()),
        ("barrel_idx".into(), 0_u32.into()),
        ("pos".into(), source.clone()),
        (
            "button_aggregate".into(),
            extra
                .get("button_aggregate")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
                .into(),
        ),
        ("target_pos".into(), target),
        ("weapon_type".into(), weapon.weapon_type_id.into()),
        ("shoot_dir".into(), rmpv::Value::Nil),
        ("weapon_hash".into(), hash.into()),
        ("weapon_pos".into(), source.clone()),
        ("skin_type".into(), skin.into()),
    ]);
    let data = pack(vec![
        ("pos".into(), source),
        ("dir".into(), vector([0.0, 1.0, 0.0])),
        ("skin_type".into(), skin.into()),
    ]);
    let mut action = ActionRecord {
        action_type: b"sfx_351103005".to_vec(),
        attacker: member.player.id.get() as u64,
        block_guid,
        emit_guid: 0,
        target: 0,
        session: action_session,
        extra_args: args,
        data,
    };
    let first = arena_messages::combat_action(&action).map_err(BeaconError::Encoding)?;
    action.action_type = b"sfx_351103003".to_vec();
    let second = arena_messages::combat_action(&action).map_err(BeaconError::Encoding)?;
    Ok(PreparedBeacon {
        block_guid,
        target_pos: sample.pos,
        sample_wall_seconds: sample.wall_seconds,
        frames: [first, second],
    })
}


