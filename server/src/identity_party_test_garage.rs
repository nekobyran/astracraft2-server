//! Garage selection policy for a player's own party test-drive room.

const PARTY_TEST_MATCH_TYPE: u16 = 3020;
// info_game_type.DATA["party_test"].limit_garage_type
const PARTY_TEST_GARAGES: [u32; 8] = [3, 5, 4, 1, 18, 10, 14, 15];

/// Returns an override only for the native test-drive tank selection requests.
pub(super) fn party_test_garage_allowed(
    room: &crate::arena::ArenaRoom,
    party: Option<u64>,
    message_id: u16,
    garage: u32,
) -> Option<bool> {
    (room.match_type() == PARTY_TEST_MATCH_TYPE
        && room.party_editor.is_some()
        && room.party_editor == party
        && matches!(message_id, 4673 | 4675))
    .then(|| PARTY_TEST_GARAGES.contains(&garage))
}
