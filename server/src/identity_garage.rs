//! Read-only lookup for the native `component_garage` request.

use super::{
    ClearFrame, GameSession, IdentityCore, IdentityError, PlayerId, PlayerStoreError, Reader,
    fields, response,
};

fn garage_mode(args: &[u8]) -> Result<u32, IdentityError> {
    // The native client packs a one-element tuple, encoded as a fixarray.
    if args.first() != Some(&0x91)
        || !matches!(
            args.get(1).copied(),
            Some(0x00..=0x7f | 0xcc..=0xcf | 0xd0..=0xd3)
        )
    {
        return Err(IdentityError::Protocol);
    }
    let mut input = std::io::Cursor::new(&args[1..]);
    let value = rmpv::decode::read_value(&mut input).map_err(|_| IdentityError::Protocol)?;
    if input.position() as usize != args.len() - 1 {
        return Err(IdentityError::Protocol);
    }
    value
        .as_u64()
        .and_then(|mode| u32::try_from(mode).ok())
        .ok_or(IdentityError::Protocol)
}

// Game42 can display the client's existing privacy messages. This denial
// frame is our service policy; an original-server pairing was not observed.
fn denied(message: u32) -> Result<Vec<ClearFrame>, IdentityError> {
    let mut payload = fields::encode_u32(message);
    payload.extend(fields::encode_uleb32(0));
    Ok(vec![response(42, payload)?])
}

impl IdentityCore {
    pub(super) fn game_other_garage(
        &self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let guid = input.u64()?;
        let component = input.string()?;
        let args = input.bytes()?;
        input.finish()?;
        if component != b"component_garage" {
            return Ok(Vec::new());
        }
        let mode = garage_mode(&args)?;
        let target = match i64::try_from(guid) {
            Ok(id) if id > 0 => PlayerId::from_i64(id),
            _ => return denied(2712),
        };
        match self.store.load(target) {
            Ok(player) if player.enabled => {}
            Ok(_) | Err(PlayerStoreError::NotFound) => return denied(2712),
            Err(error) => return Err(IdentityError::Store(error)),
        }
        let settings = self
            .store
            .game_settings(target)
            .map_err(IdentityError::Store)?;
        let value = |name: &str, default| {
            settings
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| *value)
                .unwrap_or(default)
        };
        let view = value("limit_view_garage", 0);
        let download = value("limit_download_garage", 1);
        if game.player != target {
            match view {
                0 => {}
                1 => {
                    let friends = match self.social.as_ref() {
                        Some(social) => social
                            .store()
                            .are_friends(game.player.get() as u64, guid)
                            .map_err(IdentityError::Social)?,
                        None => false,
                    };
                    if !friends {
                        return denied(2715);
                    }
                }
                _ => return denied(2712),
            }
        }
        let records = self
            .store
            .blueprints(target, mode)
            .map_err(IdentityError::Store)?;
        if records.len() >= 0x8000_0000 {
            return Err(IdentityError::Protocol);
        }
        let mut output = fields::encode_u64(guid);
        output.extend(fields::encode_u32(mode));
        output.extend(fields::encode_uleb32(records.len()));
        for record in records {
            output.extend(record.native_data);
        }
        let limits = serde_json::json!({
            "limit_view_garage": view,
            "limit_download_garage": download,
        });
        output.extend(
            fields::encode_string(limits.to_string().as_bytes())
                .map_err(|_| IdentityError::Protocol)?,
        );
        Ok(vec![response(1501, output)?])
    }
}
