//! Arena control and native physics synchronization messages.

use super::*;

pub(super) struct ScenePhysicsHeartbeat {
    scope: (u64, Option<crate::arena::RoomId>),
    epoch: Instant,
    last_pose_probe: Instant,
}

impl ScenePhysicsHeartbeat {
    /// Preserve only the 1010 scene clock when its World enters its room.
    pub(super) fn attach_trial_room(current: &mut Option<Self>, scene: u64, room: crate::arena::RoomId) {
        if let Some(clock) = current.as_mut()
            && clock.scope == (scene, None)
        {
            clock.scope = (scene, Some(room));
        }
    }

    /// Game103 follows the 30 Hz scene timeline. The transport heartbeat
    /// samples it, while Game111 is paced separately for each client.
    pub(super) fn sample(
        current: &mut Option<Self>,
        scene: u64,
        room: Option<(crate::arena::RoomId, Instant)>,
        now: Instant,
        allow_pose_probe: bool,
    ) -> (u32, bool) {
        let scope = (scene, room.map(|(id, _)| id));
        if current.as_ref().is_none_or(|clock| clock.scope != scope) {
            *current = Some(Self {
                scope,
                epoch: room.map_or(now, |(_, epoch)| epoch),
                last_pose_probe: now,
            });
        }
        let clock = current
            .as_mut()
            .expect("physics scope has been initialized");
        let elapsed = now.saturating_duration_since(clock.epoch);
        let frame = (elapsed.as_nanos() * u128::from(crate::arena::SCENE_PHYSICS_HZ)
            / 1_000_000_000) as u32;
        let probe_due = allow_pose_probe
            && now.saturating_duration_since(clock.last_pose_probe) >= Duration::from_secs(10);
        if probe_due {
            clock.last_pose_probe = now;
        }
        (frame, probe_due)
    }
}

/// Forward the recovered aim-state indices in their original wire form. Game102
/// reads the vector array before the uint64 array and indexes the four-entry
/// `share_const.STATE` table; other states are left unbroadcast until known.
pub(super) fn aim_state_frame(
    guid: u64,
    sync: &crate::client_gameplay::StateSync,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, IdentityError> {
    if sync.idx.is_empty()
        || sync.idx.iter().any(|&index| index > 3)
        || sync.idx.windows(2).any(|pair| pair[0] >= pair[1])
        || sync.value_vec.len() != usize::from(sync.idx.contains(&0))
        || sync.value_uint64.len() != sync.idx.iter().filter(|&&index| index != 0).count()
        || !sync
            .value_vec
            .iter()
            .flatten()
            .all(|value| value.is_finite())
    {
        return Ok(None);
    }
    let mut body = wire::encode_message_id(102).map_err(|_| IdentityError::Protocol)?;
    body.extend(fields::encode_u64(guid));
    body.extend_from_slice(payload);
    Ok(Some(body))
}

impl IdentityCore {
    /// Game1034 `s_snipper_magnification` updates the observing clients' tank
    /// camera FOV through Game335 `c_snipper_magnification`.
    pub(super) fn game_sniper_magnification(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let magnification = input.u32()?;
        input.finish()?;
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        let Some(room) = self.rooms.get(room_id) else {
            return Ok(Vec::new());
        };
        let Some(owner) = room.members.get(&game.ticket) else {
            return Ok(Vec::new());
        };
        if owner.player.id != game.player
            || !owner.entered
            || owner.dismantled
            || owner.participation != crate::arena::Participation::Combat
        {
            return Ok(Vec::new());
        }
        let recipients: Vec<_> = room
            .members
            .iter()
            .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
            .map(|(ticket, _)| *ticket)
            .collect();
        let mut body = wire::encode_message_id(335).map_err(|_| IdentityError::Protocol)?;
        body.extend(fields::encode_u64(game.player.get() as u64));
        body.extend(fields::encode_u32(magnification));
        for ticket in recipients {
            self.deliver(ticket, vec![body.clone()])?;
        }
        Ok(Vec::new())
    }
}
