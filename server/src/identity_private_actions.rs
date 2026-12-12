//! Private-client operations carried by an existing native report message.
//! Room actions use the live, entered membership supplied by IdentityCore.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const SCOPE: &str = "astracraft.private.v1";
const VOTE_DURATION: Duration = Duration::from_secs(60);
static NEXT_VOTE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Features {
    pub clans: bool,
    pub duels: bool,
    pub vote_kick: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Request {
    FeaturesGet,
    ClanGet,
    Clan(crate::clans::GameClanRequest),
    DuelInvite {
        target: u64,
    },
    DuelAnswer {
        target: u64,
        accept: bool,
    },
    DuelStop {
        target: u64,
    },
    VoteKick {
        target: u64,
    },
    VoteCast {
        target: u64,
        accept: bool,
        vote_id: u64,
    },
}

/// None is an ordinary Game2002 report and must follow the existing path.
/// A malformed request in our namespace gets a client-facing error instead.
pub(crate) fn parse_request(text: &str) -> Option<Result<Request, &'static str>> {
    let value: Value = serde_json::from_str(text).ok()?;
    if value.get("scope").and_then(Value::as_str) != Some(SCOPE) {
        return None;
    }
    let target = || -> Result<u64, &'static str> {
        let text = value
            .get("target_guid")
            .and_then(Value::as_str)
            .ok_or("目标玩家无效")?;
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("目标玩家无效");
        }
        let guid = text.parse::<u64>().map_err(|_| "目标玩家无效")?;
        if guid == 0 || guid > i64::MAX as u64 {
            return Err("目标玩家无效");
        }
        Ok(guid)
    };
    let accept = || {
        value
            .get("accept")
            .and_then(Value::as_bool)
            .ok_or("请选择同意或拒绝")
    };
    let vote_id = || -> Result<u64, &'static str> {
        let text = value
            .get("vote_id")
            .and_then(Value::as_str)
            .ok_or("投票编号无效")?;
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("投票编号无效");
        }
        text.parse::<u64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or("投票编号无效")
    };
    Some(match value.get("op").and_then(Value::as_str) {
        Some("features_get") => Ok(Request::FeaturesGet),
        Some("clan_get") => Ok(Request::ClanGet),
        Some(op) if op.starts_with("clan_") => {
            crate::clans::parse_game_request(&value).map(Request::Clan)
        }
        Some("duel_invite") => target().map(|target| Request::DuelInvite { target }),
        Some("duel_answer") => target()
            .and_then(|target| accept().map(|accept| Request::DuelAnswer { target, accept })),
        Some("duel_stop") => target().map(|target| Request::DuelStop { target }),
        Some("vote_kick") => target().map(|target| Request::VoteKick { target }),
        Some("vote_cast") => target().and_then(|target| {
            accept().and_then(|accept| {
                vote_id().map(|vote_id| Request::VoteCast {
                    target,
                    accept,
                    vote_id,
                })
            })
        }),
        _ => Err("不支持的请求"),
    })
}

#[derive(Clone, Debug)]
pub(crate) struct RoomMember {
    pub guid: u64,
    pub name: String,
}

#[derive(Clone, Debug)]
pub(crate) struct RoomView {
    pub id: u64,
    /// Only online, entered players in this room.
    pub members: Vec<RoomMember>,
}

impl RoomView {
    fn member(&self, guid: u64) -> Option<&RoomMember> {
        self.members.iter().find(|member| member.guid == guid)
    }
}

#[derive(Debug)]
pub(crate) struct Delivery {
    pub to: u64,
    /// A complete c_player_data JSON string under the reserved key.
    pub json: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Kick {
    pub room_id: u64,
    pub target: u64,
}

#[derive(Debug, Default)]
pub(crate) struct ActionOutput {
    pub deliveries: Vec<Delivery>,
    /// The caller must immediately run the existing room-leave/kick path.
    pub kick: Option<Kick>,
}

impl ActionOutput {
    fn push(&mut self, to: u64, event: Value) {
        self.deliveries.push(Delivery {
            to,
            json: json!({"__astracraft_private__": event}).to_string(),
        });
    }

    fn broadcast(&mut self, room: &RoomView, event: Value) {
        for member in &room.members {
            self.push(member.guid, event.clone());
        }
    }
}

pub(crate) fn error(to: u64, message: &str) -> ActionOutput {
    event(to, json!({"event": "error", "message": message}))
}

pub(crate) fn event(to: u64, value: Value) -> ActionOutput {
    let mut output = ActionOutput::default();
    output.push(to, value);
    output
}

fn pair(first: u64, second: u64) -> (u64, u64) {
    if first < second {
        (first, second)
    } else {
        (second, first)
    }
}

fn peer_event(kind: &str, peer: u64, name: &str) -> Value {
    json!({"event": kind, "peer_guid": peer.to_string(), "peer_name": name})
}

struct Vote {
    id: u64,
    deadline: Instant,
    target: u64,
    target_name: String,
    ballots: BTreeMap<u64, bool>,
    notified: BTreeSet<u64>,
}

#[derive(Default)]
struct RoomState {
    /// Directed pairs: inviter, recipient.
    invites: BTreeSet<(u64, u64)>,
    duels: BTreeSet<(u64, u64)>,
    names: BTreeMap<u64, String>,
    vote: Option<Vote>,
}

impl RoomState {
    fn observe(&mut self, members: &[RoomMember]) {
        for member in members {
            self.names.insert(member.guid, member.name.clone());
        }
    }

    fn empty(&self) -> bool {
        self.invites.is_empty() && self.duels.is_empty() && self.vote.is_none()
    }

    fn dueling(&self, player: u64) -> bool {
        self.duels.iter().any(|&(a, b)| a == player || b == player)
    }
}

#[derive(Default)]
pub(crate) struct PrivateActions {
    rooms: BTreeMap<u64, RoomState>,
}

impl PrivateActions {
    pub(crate) fn move_room(&mut self, old_id: u64, new_id: u64) {
        if let Some(room) = self.rooms.remove(&old_id) {
            assert!(self.rooms.insert(new_id, room).is_none(), "successor room id already used");
        }
    }

    pub(crate) fn has_room(&self, room_id: u64) -> bool {
        self.rooms.contains_key(&room_id)
    }

    /// The caller resolves `clan` from the authenticated actor's database row;
    /// do not convert a database failure into a null clan.
    pub(crate) fn apply(
        &mut self,
        actor: u64,
        request: Request,
        room: Option<&RoomView>,
        features: Features,
        clan: Option<Value>,
    ) -> ActionOutput {
        self.apply_at(actor, request, room, features, clan, Instant::now())
    }

    /// Explicit time makes the vote boundary deterministic for tests.
    pub(crate) fn apply_at(
        &mut self,
        actor: u64,
        request: Request,
        room: Option<&RoomView>,
        features: Features,
        clan: Option<Value>,
        now: Instant,
    ) -> ActionOutput {
        let mut expired = room
            .map(|room| self.expire_vote(room.id, now, &room.members))
            .unwrap_or_default();
        let mut result = self.apply_inner(actor, request, room, features, clan, now);
        expired.deliveries.append(&mut result.deliveries);
        expired.kick = result.kick;
        expired
    }

    fn apply_inner(
        &mut self,
        actor: u64,
        request: Request,
        room: Option<&RoomView>,
        features: Features,
        clan: Option<Value>,
        now: Instant,
    ) -> ActionOutput {
        if request == Request::FeaturesGet {
            return self.feature_reply(actor, room, features);
        }
        if request == Request::ClanGet {
            if !features.clans {
                return error(actor, "当前服务器尚未开放战队");
            }
            let mut output = ActionOutput::default();
            output.push(actor, json!({"event": "clan_snapshot", "clan": clan}));
            return output;
        }
        let enabled = match &request {
            Request::DuelInvite { .. } | Request::DuelAnswer { .. } | Request::DuelStop { .. } => {
                features.duels
            }
            Request::VoteKick { .. } | Request::VoteCast { .. } => features.vote_kick,
            _ => false,
        };
        if !enabled {
            return error(actor, "当前服务器尚未开放该功能");
        }
        let Some(room) = room else {
            return error(actor, "只能在游戏房间内使用");
        };
        if room.member(actor).is_none() {
            return error(actor, "你不在当前房间中");
        }
        let target = match &request {
            Request::DuelInvite { target }
            | Request::DuelAnswer { target, .. }
            | Request::DuelStop { target }
            | Request::VoteKick { target }
            | Request::VoteCast { target, .. } => *target,
            _ => unreachable!(),
        };
        if target == actor {
            return error(actor, "不能对自己执行此操作");
        }
        if room.member(target).is_none() {
            return error(actor, "目标不在当前房间或已离线");
        }
        if !self.rooms.contains_key(&room.id) {
            match &request {
                Request::DuelAnswer { .. } => return error(actor, "单挑邀请已失效"),
                Request::DuelStop { .. } => return error(actor, "你们当前没有单挑"),
                Request::VoteCast { .. } => return error(actor, "当前没有进行中的投票"),
                _ => {}
            }
        }
        let state = self.rooms.entry(room.id).or_default();
        state.observe(&room.members);
        let mut output = ActionOutput::default();
        match request {
            Request::DuelInvite { .. } => {
                if state.dueling(actor) || state.dueling(target) {
                    return error(actor, "你或目标已在单挑中");
                }
                if state.invites.contains(&(actor, target))
                    || state.invites.contains(&(target, actor))
                {
                    return error(actor, "已有待处理的单挑邀请");
                }
                state.invites.insert((actor, target));
                output.push(
                    target,
                    peer_event("duel_invite", actor, &state.names[&actor]),
                );
            }
            Request::DuelAnswer { accept, .. } => {
                if !state.invites.remove(&(target, actor)) {
                    return error(actor, "单挑邀请已失效");
                }
                if accept {
                    if state.dueling(actor) || state.dueling(target) {
                        return error(actor, "你或对方已在单挑中");
                    }
                    let mut cancelled = BTreeSet::new();
                    state.invites.retain(|&(from, to)| {
                        let involved =
                            from == actor || to == actor || from == target || to == target;
                        if involved {
                            for peer in [from, to] {
                                if peer != actor && peer != target {
                                    cancelled.insert(peer);
                                }
                            }
                        }
                        !involved
                    });
                    state.duels.insert(pair(actor, target));
                    output.push(
                        actor,
                        peer_event("duel_started", target, &state.names[&target]),
                    );
                    output.push(
                        target,
                        peer_event("duel_started", actor, &state.names[&actor]),
                    );
                    for peer in cancelled {
                        if room.member(peer).is_some() {
                            output.push(
                                peer,
                                json!({"event":"error", "message":"对方已开始单挑，邀请已取消"}),
                            );
                        }
                    }
                } else {
                    output.push(
                        target,
                        peer_event("duel_rejected", actor, &state.names[&actor]),
                    );
                }
            }
            Request::DuelStop { .. } => {
                if !state.duels.remove(&pair(actor, target)) {
                    return error(actor, "你们当前没有单挑");
                }
                output.push(
                    actor,
                    peer_event("duel_ended", target, &state.names[&target]),
                );
                output.push(
                    target,
                    peer_event("duel_ended", actor, &state.names[&actor]),
                );
            }
            Request::VoteKick { .. } => {
                if state.vote.is_some() {
                    return error(actor, "当前房间已有投票");
                }
                let Ok(id) =
                    NEXT_VOTE_ID.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                        value.checked_add(1)
                    })
                else {
                    return error(actor, "投票编号已耗尽");
                };
                let mut vote = Vote {
                    id,
                    deadline: now + VOTE_DURATION,
                    target,
                    target_name: state.names[&target].clone(),
                    ballots: BTreeMap::new(),
                    notified: BTreeSet::new(),
                };
                for member in &room.members {
                    if member.guid != target && vote.notified.insert(member.guid) {
                        output.push(member.guid, vote_opened(&vote));
                    }
                }
                state.vote = Some(vote);
            }
            Request::VoteCast {
                accept, vote_id, ..
            } => {
                let Some(vote) = state.vote.as_mut() else {
                    return error(actor, "当前没有进行中的投票");
                };
                if vote.target != target || vote.id != vote_id {
                    return error(actor, "投票已结束或已更新");
                }
                if vote.ballots.contains_key(&actor) {
                    return error(actor, "你已经投过票");
                }
                vote.ballots.insert(actor, accept);
                output = evaluate_vote(state, room);
            }
            _ => unreachable!(),
        }
        if state.empty() {
            self.rooms.remove(&room.id);
        }
        output
    }

    fn feature_reply(
        &mut self,
        actor: u64,
        room: Option<&RoomView>,
        features: Features,
    ) -> ActionOutput {
        let mut list = Vec::new();
        if features.clans {
            list.push("clans");
        }
        if features.duels {
            list.push("duels");
        }
        if features.vote_kick {
            list.push("vote_kick");
        }
        let mut peers = Vec::new();
        let mut pending_vote = None;
        if let Some(room) = room.filter(|room| room.member(actor).is_some())
            && let Some(state) = self.rooms.get_mut(&room.id)
        {
            state.observe(&room.members);
            if features.duels {
                for &(a, b) in &state.duels {
                    let other = if a == actor {
                        Some(b)
                    } else if b == actor {
                        Some(a)
                    } else {
                        None
                    };
                    if let Some(other) = other.filter(|guid| room.member(*guid).is_some()) {
                        peers.push(other.to_string());
                    }
                }
            }
            if features.vote_kick
                && let Some(vote) = state.vote.as_mut()
                && vote.target != actor
                && room.member(vote.target).is_some()
                && !vote.ballots.contains_key(&actor)
                && vote.notified.insert(actor)
            {
                pending_vote = Some(vote_opened(vote));
            }
        }
        let mut output = ActionOutput::default();
        output.push(
            actor,
            json!({"event": "features", "features": list, "duel_peers": peers}),
        );
        if let Some(vote) = pending_vote {
            output.push(actor, vote);
        }
        output
    }

    /// Called immediately for a real room exit or current transport loss.
    /// `remaining` excludes the leaving/disconnected player and stale seats.
    pub(crate) fn leave(
        &mut self,
        room_id: u64,
        actor: u64,
        remaining: &[RoomMember],
    ) -> ActionOutput {
        self.leave_at(room_id, actor, remaining, Instant::now())
    }

    fn leave_at(
        &mut self,
        room_id: u64,
        actor: u64,
        remaining: &[RoomMember],
        now: Instant,
    ) -> ActionOutput {
        let mut output = self.expire_vote(room_id, now, remaining);
        let Some(state) = self.rooms.get_mut(&room_id) else {
            return output;
        };
        let room = RoomView {
            id: room_id,
            members: remaining.to_vec(),
        };
        state.observe(remaining);
        let actor_name = state
            .names
            .get(&actor)
            .cloned()
            .unwrap_or_else(|| actor.to_string());
        let mut cancelled = BTreeSet::new();
        state.invites.retain(|&(from, to)| {
            if from == actor || to == actor {
                cancelled.insert(if from == actor { to } else { from });
                false
            } else {
                true
            }
        });
        for peer in cancelled {
            if room.member(peer).is_some() {
                output.push(
                    peer,
                    json!({"event": "error", "message": "对方已离开，单挑邀请已取消"}),
                );
            }
        }
        state.duels.retain(|&(a, b)| {
            if a == actor || b == actor {
                let peer = if a == actor { b } else { a };
                if room.member(peer).is_some() {
                    output.push(peer, peer_event("duel_ended", actor, &actor_name));
                }
                false
            } else {
                true
            }
        });
        state.names.remove(&actor);
        let vote = evaluate_vote(state, &room);
        output.deliveries.extend(vote.deliveries);
        output.kick = vote.kick;
        if state.empty() {
            self.rooms.remove(&room_id);
        }
        output
    }

    /// Only due rooms need their live membership gathered by the caller.
    pub(crate) fn due_vote_rooms(&self, now: Instant) -> Vec<u64> {
        self.rooms
            .iter()
            .filter_map(|(&id, room)| {
                room.vote
                    .as_ref()
                    .filter(|vote| now >= vote.deadline)
                    .map(|_| id)
            })
            .collect()
    }

    /// End an expired vote and notify only the current online members.
    pub(crate) fn expire_vote(
        &mut self,
        room_id: u64,
        now: Instant,
        remaining: &[RoomMember],
    ) -> ActionOutput {
        let mut output = ActionOutput::default();
        let Some(state) = self.rooms.get_mut(&room_id) else {
            return output;
        };
        let Some(vote_id) = state
            .vote
            .as_ref()
            .filter(|vote| now >= vote.deadline)
            .map(|vote| vote.id)
        else {
            return output;
        };
        state.vote = None;
        let room = RoomView {
            id: room_id,
            members: remaining.to_vec(),
        };
        output.broadcast(&room, json!({"event":"vote_result", "vote_id":vote_id.to_string(), "message":"投票超时，未通过"}));
        if state.empty() {
            self.rooms.remove(&room_id);
        }
        output
    }

    /// Sorted GUID pairs currently authorized to damage each other.
    pub(crate) fn duel_pairs(&self, room_id: u64) -> BTreeSet<(u64, u64)> {
        self.rooms
            .get(&room_id)
            .map(|state| state.duels.clone())
            .unwrap_or_default()
    }


}

fn vote_opened(vote: &Vote) -> Value {
    json!({"event": "vote_opened", "vote_id":vote.id.to_string(), "target_guid": vote.target.to_string(), "target_name": vote.target_name})
}

fn evaluate_vote(state: &mut RoomState, room: &RoomView) -> ActionOutput {
    let mut output = ActionOutput::default();
    let Some(vote) = state.vote.as_mut() else {
        return output;
    };
    let vote_id = vote.id.to_string();
    if room.member(vote.target).is_none() {
        state.vote = None;
        output.broadcast(
            room,
            json!({"event":"vote_result", "vote_id":vote_id, "message":"投票目标已离开，投票结束"}),
        );
        return output;
    }
    let eligible: BTreeSet<u64> = room
        .members
        .iter()
        .map(|member| member.guid)
        .filter(|guid| *guid != vote.target)
        .collect();
    vote.ballots.retain(|guid, _| eligible.contains(guid));
    vote.notified.retain(|guid| eligible.contains(guid));
    let yes = vote.ballots.values().filter(|accept| **accept).count();
    let total = eligible.len();
    let undecided = total.saturating_sub(vote.ballots.len());
    if total > 0 && yes > total / 2 {
        let target = vote.target;
        state.vote = None;
        output.broadcast(
            room,
            json!({"event":"vote_result", "vote_id":vote_id, "message":"投票已通过，正在移出目标"}),
        );
        output.kick = Some(Kick {
            room_id: room.id,
            target,
        });
    } else if total == 0 || yes + undecided <= total / 2 {
        state.vote = None;
        output.broadcast(
            room,
            json!({"event":"vote_result", "vote_id":vote_id, "message":"投票未通过"}),
        );
    } else {
        output.broadcast(
            room,
            json!({"event":"vote_status", "vote_id":vote_id, "message":format!("投票中：{yes}/{total} 人同意")}),
        );
    }
    output
}


