//! Private-server party room entry over the original 5221 and 3201 requests.
use super::*;

impl IdentityCore {
    pub(super) fn game_create_party_room(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let match_type = u16::try_from(input.u64()?).map_err(|_| IdentityError::Protocol)?;
        let capacity = usize::from(input.u8()?);
        let scene_type = u16::try_from(input.u64()?).map_err(|_| IdentityError::Protocol)?;
        for _ in 0..input.count()? {
            input.string()?; // custom_base_setting.key
            input.string()?; // custom_base_setting.value
        }
        for _ in 0..input.count()? {
            input.u32()?;
        }
        let party_id = input.u64()?;
        input.string()?; // team_member_cfg
        input.finish()?;
        let Some(record) = self.load_party_record(party_id)? else {
            return Ok(Vec::new());
        };
        if record.owner != game.player.get() as u64
            || record.editor_match_type != u32::from(match_type)
            || capacity == 0
            || game.arena.is_some()
        {
            return Ok(Vec::new());
        }
        let mut output = self.party_sync_frames(game.player, &record, true)?;
        game.party_editor = Some(party_id);
        let frames = self.game_match_enter(
            game,
            match_type,
            Some((party_id, Some(scene_type), Some(capacity))),
        )?;
        if frames
            .iter()
            .any(|f| f.body == crate::arena_messages::encode_matching_clear())
        {
            game.party_editor = None;
        }
        output.extend(frames);
        Ok(output)
    }

    pub(super) fn game_enter_party(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let party_id = input.u64()?;
        let match_type = u16::try_from(input.u32()?).map_err(|_| IdentityError::Protocol)?;
        input.finish()?;
        let Some(record) = self.load_party_record(party_id)? else {
            return Ok(Vec::new());
        };
        if record.editor_match_type != u32::from(match_type) || game.arena.is_some() {
            return Ok(Vec::new());
        }
        let room = self.rooms.ids().into_iter().find_map(|id| {
            let room = self.rooms.get(id)?;
            (room.party_editor == Some(party_id) && room.match_type == match_type)
                .then_some((room.map_scene_id() as u16, room.capacity))
        });
        let Some((scene_type, capacity)) = room else {
            return Ok(vec![encoded_response(
                crate::arena_messages::encode_matching_clear(),
            )]);
        };
        let mut output = self.party_sync_frames(game.player, &record, true)?;
        game.party_editor = Some(party_id);
        let frames = self.game_match_enter(
            game,
            match_type,
            Some((party_id, Some(scene_type), Some(capacity))),
        )?;
        if frames
            .iter()
            .any(|f| f.body == crate::arena_messages::encode_matching_clear())
        {
            game.party_editor = None;
        }
        output.extend(frames);
        Ok(output)
    }
}
