//! Native round messages populated from the actual room and account.
use super::{IdentityCore, IdentityError};
use crate::arena::ArenaRoom;
use crate::catalog::ItemKind;
use crate::fields::{self, FieldError};
use crate::identity::identity_pk_1201_round_core::{
    ObservedResult, PkRoundObservation, SeatProfile,
};

pub(super) fn profiles(
    core: &IdentityCore,
    room: &ArenaRoom,
) -> Result<Vec<SeatProfile>, IdentityError> {
    room.members
        .values()
        .filter(|member| {
            member.entered
                && !member.dismantled
                && member.participation == crate::arena::Participation::Combat
        })
        .map(|member| {
            let inventory = core
                .store
                .account_inventory(member.player.id)
                .map_err(IdentityError::Store)?;
            let equipped = |kind| {
                inventory
                    .equipped
                    .iter()
                    .find(|(_, item)| item.kind == kind)
                    .map_or(0, |(_, item)| item.type_id)
            };
            Ok(SeatProfile {
                guid: member.player.id.get() as u64,
                name: member.player.name.clone(),
                head: i32::try_from(equipped(ItemKind::Avatar))
                    .map_err(|_| IdentityError::Protocol)?,
                frame: i32::try_from(equipped(ItemKind::AvatarFrame))
                    .map_err(|_| IdentityError::Protocol)?,
                title: equipped(ItemKind::Title),
                blueprint: crate::trial_messages::StaticBlueprintData::from_blueprint(
                    &member.respawn_plan,
                ),
            })
        })
        .collect()
}

pub(super) fn start(round: &PkRoundObservation, now: f64) -> Option<Vec<Vec<u8>>> {
    let profiles = round.profiles()?;
    let mut step = crate::wire::encode_message_id(1752).expect("original message id");
    step.push(round.step);
    step.extend(fields::encode_uleb32(profiles.len()));
    for seat in profiles {
        step.extend(fields::encode_u64(seat.guid));
        step.extend(fields::encode_u32(seat.blueprint.id));
        let wins = round
            .victories
            .get(&seat.guid)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        step.extend(fields::encode_uleb32(wins.len()));
        for blueprint in wins {
            step.extend(fields::encode_u32(*blueprint));
        }
    }
    Some(vec![
        step,
        crate::arena_infinite::encode_gameplay_state(2, now + 120.0, now),
    ])
}

pub(super) fn result(
    round: &PkRoundObservation,
    result: &ObservedResult,
    now: f64,
) -> Result<Vec<Vec<u8>>, FieldError> {
    let profiles = round
        .profiles()
        .expect("a completed round has both profiles");
    let mut out = crate::wire::encode_message_id(1751).expect("original message id");
    out.extend(fields::encode_uleb32(profiles.len()));
    for (profile, seat) in profiles.iter().zip(&result.contestants) {
        let is_win = result.winner == Some(profile.guid);
        out.extend(fields::encode_u64(profile.guid));
        out.extend(fields::encode_i32(profile.head));
        out.extend(fields::encode_i32(profile.frame));
        out.extend(fields::encode_string(profile.name.as_bytes())?);
        out.extend(fields::encode_i8(is_win as i8));
        out.extend(fields::encode_f32(seat.dealt_hp as f32));
        let wins = round
            .victories
            .get(&profile.guid)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        out.extend(fields::encode_i8(wins.len() as i8));
        out.extend(fields::encode_i8(round.step as i8));
        out.extend(fields::encode_uleb32(wins.len()));
        for blueprint in wins {
            out.extend(fields::encode_u32(*blueprint));
        }
        out.extend(fields::encode_u32(profile.title));
        out.extend(fields::encode_u32(round.peak_damage(profile.guid)));
        out.extend(fields::encode_uleb32(1));
        out.extend(crate::trial_messages::encode_blueprint_static_data(
            &profile.blueprint,
        )?);
        out.extend(fields::encode_u32(seat.kills));
    }
    Ok(vec![
        crate::arena_infinite::encode_gameplay_state(10, now + 9.0, now),
        out,
    ])
}
