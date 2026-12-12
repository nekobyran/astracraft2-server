//! Temporary private-server selection guard for match 1201 only.
//!
//! The real 1201 round state is not implemented. This guard uses the first
//! admitted skill, fire control, firing action, missile launch or settled hit
//! as a sticky boundary. It does not claim original-server equivalence.

/// Game42 c_tips_msg with the original info_ui_msg 2604. The client text says
/// editing is unavailable during battle. It is not a selection-success ACK.
pub(super) fn battle_selection_denied() -> Vec<u8> {
    let mut body = crate::wire::encode_message_id(42).expect("fixed Game42 id");
    body.extend(crate::fields::encode_u32(2604));
    body.extend(crate::fields::encode_uleb32(0));
    body
}
