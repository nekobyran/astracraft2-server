//! Client relation prechecks for garage copies and team invitations.
//!
//! Original server result samples are unavailable. The local policy uses the
//! existing symmetric friend records and the target's actual garage setting;
//! it does not interpret the separate chat-block list as a friendship rule.

use super::{
    ClearFrame, GameSession, IdentityCore, IdentityError, PlayerId, PlayerStoreError, Reader,
    fields, response,
};

const LIMIT_EVERY_ONE: i32 = 0;
const LIMIT_RELATION_LIST: i32 = 1;

impl IdentityCore {
    fn relation_check_target(&self, guid: u64) -> Result<Option<PlayerId>, IdentityError> {
        let Ok(id) = i64::try_from(guid) else {
            return Ok(None);
        };
        if id <= 0 {
            return Ok(None);
        }
        let target = PlayerId::from_i64(id);
        match self.store.load(target) {
            Ok(player) if player.enabled => Ok(Some(target)),
            Ok(_) | Err(PlayerStoreError::NotFound) => Ok(None),
            Err(error) => Err(IdentityError::Store(error)),
        }
    }

    fn mutual_friendship(&self, source: u64, target: u64) -> Result<bool, IdentityError> {
        if source == target {
            return Ok(false);
        }
        let Some(social) = self.social.as_ref() else {
            return Ok(false);
        };
        let store = social.store();
        Ok(store
            .are_friends(source, target)
            .map_err(IdentityError::Social)?
            && store
                .are_friends(target, source)
                .map_err(IdentityError::Social)?)
    }

    /// 1620 requests a friend check before the client copies another garage.
    pub(super) fn game_relation_check_garage(
        &self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let guid = input.u64()?;
        input.finish()?;
        let allowed = if let Some(target) = self.relation_check_target(guid)? {
            let settings = self
                .store
                .game_settings(target)
                .map_err(IdentityError::Store)?;
            let download = settings
                .iter()
                .find(|(key, _)| key == "limit_download_garage")
                .map(|(_, value)| *value)
                .unwrap_or(LIMIT_RELATION_LIST);
            matches!(download, LIMIT_EVERY_ONE | LIMIT_RELATION_LIST)
                && self.mutual_friendship(game.player.get() as u64, guid)?
        } else {
            false
        };
        Ok(vec![response(625, vec![u8::from(allowed)])?])
    }

    /// 1621 carries a 32-bit mode; the client uses 626 to send 1252 itself.
    pub(super) fn game_relation_check_invite(
        &self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let guid = input.u64()?;
        let match_type = input.u32()?;
        input.finish()?;
        let allowed = self.relation_check_target(guid)?.is_some()
            && self.mutual_friendship(game.player.get() as u64, guid)?;
        let mut output = vec![u8::from(allowed)];
        output.extend(fields::encode_u64(guid));
        output.extend(fields::encode_u32(match_type));
        Ok(vec![response(626, output)?])
    }
}
