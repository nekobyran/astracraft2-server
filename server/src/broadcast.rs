//! Original protocol broadcast frames.
//!
//! Evidence:
//! * `share_protocol/game2client.nxs` defines `c_add_announce(720)`,
//!   `c_tank_hero_damage(1030)`, the `c_combat_report_*` family (1210-1214)
//!   and `c_multi_tower_enter_overtime(1339)`.
//! * `net/game_server_call_func.nxs` forwards the combat-report fields to the
//!   `combat_report_*` events without reordering them.
//! * `xgame/system/combat_report.nxs` selects the original display text.
//! * `staticdata/info_ui_msg.nxs` carries those text ids and rich-text markup.
//!
//! This module only writes the byte layouts recovered from that IDL. Localized
//! wording stays in the client; the server reports facts and never invents a
//! second text protocol.

use crate::fields::{self, FieldError};
use crate::wire;

/// Lobby bulletin / marquee. `content_data` is the native rich-text JSON string.
pub const C_ADD_ANNOUNCE: u16 = 720;
/// Victim-only damage hint; not a match kill feed.
pub const C_TANK_HERO_DAMAGE: u16 = 1030;
/// Match-wide elimination report.
pub const C_COMBAT_REPORT_ELIMINATE: u16 = 1210;
/// Match-wide airdrop occupancy report.
pub const C_COMBAT_REPORT_AIRDROP_OCCUPY: u16 = 1211;
/// Match-wide fall-death report.
pub const C_COMBAT_REPORT_FALLDIE: u16 = 1212;
/// Match-wide storm-circle death report.
pub const C_COMBAT_REPORT_CIRCLE_POISON_DIE: u16 = 1214;
/// Multi-tower overtime notification. The original frame has no fields.
pub const C_MULTI_TOWER_ENTER_OVERTIME: u16 = 1339;

/// Original `info_ui_msg` ids used by `xgame/system/combat_report.nxs`.
pub const UI_MSG_ELIMINATE_FRIEND: u32 = 1200;
pub const UI_MSG_ELIMINATE_OTHER: u32 = 1201;
pub const UI_MSG_FALLDIE_FRIEND: u32 = 1202;
pub const UI_MSG_FALLDIE_OTHER: u32 = 1205;
pub const UI_MSG_AIRDROP_OCCUPY_FRIEND: u32 = 1206;
pub const UI_MSG_AIRDROP_OCCUPY_OTHER: u32 = 1210;
pub const UI_MSG_ELIMINATED_BY_OTHER: u32 = 1338;
pub const UI_MSG_CIRCLE_POISON_FRIEND: u32 = 2803;
pub const UI_MSG_CIRCLE_POISON_OTHER: u32 = 2804;

fn message(id: u16) -> Vec<u8> {
    wire::encode_message_id(id).expect("constant original message id")
}

fn string(out: &mut Vec<u8>, value: &str) -> Result<(), FieldError> {
    out.extend(fields::encode_string(value.as_bytes())?);
    Ok(())
}

/// One lobby announcement. Rich-text conversion is the caller's responsibility;
/// the stored client notice already contains the same markup consumed by
/// `bulletin_message_panel.nxs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LobbyAnnouncement<'a> {
    pub notice_id: i64,
    pub start_time_epoch_sec: i64,
    pub timeout_secs: u32,
    pub interval_secs: u32,
    pub content: &'a str,
}

impl LobbyAnnouncement<'_> {
    pub fn encode(self) -> Result<Vec<u8>, FieldError> {
        let content = serde_json::json!({
            "notice_id": self.notice_id,
            "start_time_epoch_sec": self.start_time_epoch_sec,
            "timeout": self.timeout_secs,
            "interval": self.interval_secs,
            "content": self.content,
        });
        crate::client_notice::encode_add_announce(&content.to_string())
    }
}

/// `c_combat_report_eliminate`.
pub fn encode_eliminate(
    killer_guid: u64,
    killer_name: &str,
    killer_suffix: &str,
    victim_guid: u64,
    victim_name: &str,
    victim_suffix: &str,
    kill_goal: u32,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message(C_COMBAT_REPORT_ELIMINATE);
    out.extend(fields::encode_u64(killer_guid));
    string(&mut out, killer_name)?;
    string(&mut out, killer_suffix)?;
    out.extend(fields::encode_u64(victim_guid));
    string(&mut out, victim_name)?;
    string(&mut out, victim_suffix)?;
    out.extend(fields::encode_u32(kill_goal));
    Ok(out)
}

/// `c_combat_report_airdrop_occupy`.
pub fn encode_airdrop_occupy(
    operator_guid: u64,
    operator_name: &str,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message(C_COMBAT_REPORT_AIRDROP_OCCUPY);
    out.extend(fields::encode_u64(operator_guid));
    string(&mut out, operator_name)?;
    Ok(out)
}

/// `c_combat_report_falldie`.
pub fn encode_fall_die(
    victim_guid: u64,
    victim_name: &str,
    suffix_name: &str,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message(C_COMBAT_REPORT_FALLDIE);
    out.extend(fields::encode_u64(victim_guid));
    string(&mut out, victim_name)?;
    string(&mut out, suffix_name)?;
    Ok(out)
}

/// `c_combat_report_circle_poison_die`.
pub fn encode_circle_poison_die(
    victim_guid: u64,
    victim_name: &str,
    victim_suffix: &str,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message(C_COMBAT_REPORT_CIRCLE_POISON_DIE);
    out.extend(fields::encode_u64(victim_guid));
    string(&mut out, victim_name)?;
    string(&mut out, victim_suffix)?;
    Ok(out)
}

/// `c_multi_tower_enter_overtime`.
pub fn encode_multi_tower_enter_overtime() -> Vec<u8> {
    message(C_MULTI_TOWER_ENTER_OVERTIME)
}

/// `c_tank_hero_damage`: the victim's own hit indicator. This is deliberately
/// separate from the elimination feed.
pub fn encode_tank_hero_damage(
    attacker_id: u64,
    source_type: u16,
    attacker_pos: [f32; 3],
) -> Vec<u8> {
    crate::arena_messages::hero_damage(attacker_id, source_type, attacker_pos)
}
