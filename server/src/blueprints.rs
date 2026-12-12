//! Original garage blueprint synchronization contract.

use crate::fields::{self, FieldError};
use crate::wire;

/// An already encoded original `blueprint_static_data` record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlueprintRecord {
    pub id: u32,
    pub native_data: Vec<u8>,
}

pub fn record_from_blueprint(
    plan: &crate::trial_messages::BlueprintData,
) -> Result<BlueprintRecord, FieldError> {
    let static_plan = crate::trial_messages::StaticBlueprintData::from_blueprint(plan);
    Ok(BlueprintRecord {
        id: plan.id,
        native_data: crate::trial_messages::encode_blueprint_static_data(&static_plan)?,
    })
}

/// Game1251 success response contains the same static record stored for 1258.
pub fn encode_save_blueprint_response(record: &BlueprintRecord) -> Vec<u8> {
    let mut out = wire::encode_message_id(1251).expect("constant original message ID");
    out.push(1);
    out.extend(fields::encode_u32(0));
    out.extend_from_slice(&record.native_data);
    out
}

/// `share_func.get_garage_type`: `id == 0 ? COMMON3 : int(id / 100)`.
pub fn garage_mode(id: u32) -> u32 {
    if id == 0 { 3 } else { id / 100 }
}

pub fn encode_sync_blueprints(
    mode: u32,
    records: &[BlueprintRecord],
) -> Result<Vec<u8>, FieldError> {
    if records.len() >= 0x8000_0000 {
        return Err(FieldError::ArrayTooLong);
    }
    let mut out = wire::encode_message_id(1258).expect("constant original message ID");
    out.extend(fields::encode_u32(mode));
    out.extend(fields::encode_uleb32(records.len()));
    for record in records {
        out.extend_from_slice(&record.native_data);
    }
    Ok(out)
}


