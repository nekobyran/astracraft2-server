//! Read one enabled local player's currently equipped public profile.

use super::{
    ClearFrame, GameSession, IdentityCore, IdentityError, PlayerId, PlayerStoreError,
    encoded_response,
};
use crate::catalog::ItemKind;
use crate::social_messages;

impl IdentityCore {
    pub(super) fn game_player_detail(
        &self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        // The normal session check is periodic; this lookup must not expose a
        // profile after the requesting account has been disabled.
        self.enabled(game.player)?;
        self.reject_banned(game.player, game.client_ip)?;
        let guid = social_messages::decode_guid(payload).map_err(|_| IdentityError::Protocol)?;
        let target = match i64::try_from(guid) {
            Ok(id) if id > 0 => PlayerId::from_i64(id),
            _ => return Ok(Vec::new()),
        };
        let player = match self.store.load(target) {
            Ok(player) if player.enabled => player,
            Ok(_) | Err(PlayerStoreError::NotFound) => return Ok(Vec::new()),
            Err(error) => return Err(IdentityError::Store(error)),
        };
        let inventory = self
            .store
            .account_inventory(target)
            .map_err(IdentityError::Store)?;
        // Zero is the existing local profile fallback for an empty slot.
        let mut avatar = 0;
        let mut frame = 0;
        for (slot, item) in inventory.equipped {
            if slot == 0 {
                match item.kind {
                    ItemKind::Avatar => avatar = item.type_id,
                    ItemKind::AvatarFrame => frame = item.type_id,
                    _ => {}
                }
            }
        }
        let mut profile = serde_json::json!({
            "guid": guid,
            "name": player.name,
            "head_type_id": avatar,
            "head_frame": frame,
        });
        if let Some(social) = self.social.as_ref() {
            profile["state"] = serde_json::json!(if social.is_online(guid) {
                social_messages::PLAYER_STATE_ONLINE
            } else {
                social_messages::PLAYER_STATE_OFFLINE
            });
        }
        // Game608 is this server's compatible reply choice; the original
        // server's response to Game1605 was not observed as a paired sample.
        let body = social_messages::encode_relation_player_detail(&profile.to_string())
            .map_err(|_| IdentityError::Protocol)?;
        Ok(vec![encoded_response(body)])
    }
}
