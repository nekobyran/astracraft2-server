//! Unified `info_match` registry for all 122 recovered match configurations.
//!
//! The registry and the scene entrance lookup use the same recovered world
//! catalog. Static fields alone do not prove gameplay or settlement.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// Variants whose `info_match` row uses the single-tower energy contract
/// (`COMBAT.ENERGY`, scene 211/243/215, `占领进度达到100%`) and can reuse the
/// 600 capture state machine. 601 has no recovered live win text, but its
/// hierarchy, party key and scene are the same single-tower contract.
const SINGLE_TOWER_MATCHES: &[u16] = &[600, 601, 602, 603, 604, 611, 3013];

/// Team-kill rows on the standard hunt scenes. 1100 is filed under the energy
/// family but its recovered win condition is `击破对手获得分数` on scene 163,
/// so it uses the 612 hunt state machine, not the capture one.
const STANDARD_HUNT_MATCHES: &[u16] = &[612, 1100, 1101, 1102, 1105, 1107, 1108];

fn is_single_tower(match_type: u16) -> bool {
    SINGLE_TOWER_MATCHES.contains(&match_type)
}

fn is_standard_hunt(match_type: u16) -> bool {
    STANDARD_HUNT_MATCHES.contains(&match_type)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeFamily {
    BlockShop,
    Builder,
    Circuit,
    DeathMatchFierce,
    DeathMatchStandard,
    DoubleIo,
    Energy,
    Football,
    InfiniteArenaFierce,
    InfiniteArenaStandard,
    PartyEditor,
    PartyTest,
    PkBattle,
    Race,
    RogueMatch,
    Run,
    RunParty,
    RunTeam,
    RunThree,
    SingleIo,
    SingleTrain,
    Stage,
    Train,
}

impl ModeFamily {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BlockShop => "block_shop",
            Self::Builder => "builder",
            Self::Circuit => "circuit",
            Self::DeathMatchFierce => "death_match_fierce",
            Self::DeathMatchStandard => "death_match_standard",
            Self::DoubleIo => "double_io",
            Self::Energy => "energy",
            Self::Football => "football",
            Self::InfiniteArenaFierce => "infinite_arena_fierce",
            Self::InfiniteArenaStandard => "infinite_arena_standard",
            Self::PartyEditor => "party_editor",
            Self::PartyTest => "party_test",
            Self::PkBattle => "pk_battle",
            Self::Race => "race",
            Self::RogueMatch => "rogue_match",
            Self::Run => "run",
            Self::RunParty => "run_party",
            Self::RunTeam => "run_team",
            Self::RunThree => "run_three",
            Self::SingleIo => "single_io",
            Self::SingleTrain => "single_train",
            Self::Stage => "stage",
            Self::Train => "train",
        }
    }

    fn from_game_type(value: &str) -> Option<Self> {
        Some(match value {
            "block_shop" => Self::BlockShop,
            "builder" => Self::Builder,
            "circuit" => Self::Circuit,
            "death_match_fierce" => Self::DeathMatchFierce,
            "death_match_standard" => Self::DeathMatchStandard,
            "double_io" => Self::DoubleIo,
            "energy" => Self::Energy,
            "football" => Self::Football,
            "infinite_arena_fierce" => Self::InfiniteArenaFierce,
            "infinite_arena_standard" => Self::InfiniteArenaStandard,
            "party_editor" => Self::PartyEditor,
            "party_test" => Self::PartyTest,
            "pk_battle" => Self::PkBattle,
            "race" => Self::Race,
            "rogue_match" => Self::RogueMatch,
            "run" => Self::Run,
            "run_party" => Self::RunParty,
            "run_team" => Self::RunTeam,
            "run_three" => Self::RunThree,
            "single_io" => Self::SingleIo,
            "single_train" => Self::SingleTrain,
            "stage" => Self::Stage,
            "train" => Self::Train,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TeamRule {
    Solo,
    Fixed {
        team_size: u8,
        max_players: u8,
        team_match: bool,
    },
}

impl TeamRule {
    pub fn size(self) -> u8 {
        match self {
            Self::Solo => 1,
            Self::Fixed { team_size, .. } => team_size,
        }
    }

    pub fn can_match(self) -> bool {
        matches!(
            self,
            Self::Fixed {
                team_match: true,
                ..
            }
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScoreRule {
    None,
    CapturePercent { target: u16 },
    TeamKills { target: u16 },
    IndividualKills { target: u16 },
    Goals { target: u16 },
    BuildBlocks { target: u16 },
    ModuleCapacity { target: u16 },
    RacePlacement,
    Survival,
    TeamPoints { target: u16 },
    RoundWins { target: u8, max_rounds: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectiveRule {
    SingleTower,
    MultiTower,
    TeamDeathMatch,
    FootballGoal,
    RaceCheckpoints,
    BuildScore,
    ModuleCollect,
    LastStanding,
    InfiniteArena,
    Training,
    DuelRounds,
    NotRecovered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettlementRule {
    Game562,
    DuelResult1751,
    TrainingAck,
    NotRecovered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeRule {
    /// Private-server battle limit. Zero means no time limit is recovered.
    pub limit_seconds: u32,
    pub is_limit_match: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeCapability {
    /// A complete server state machine exists for the match.
    Implemented,
    /// Entry works, but no verified scoring/settlement loop exists.
    EntryOnly(&'static str),
    /// A subset of the lifecycle runs outside ModeMatch.
    Partial(&'static str),
    /// The scene or gameplay contract is missing; never report success.
    MissingEvidence(&'static str),
}

impl ModeCapability {
    pub fn is_implemented(self) -> bool {
        matches!(self, Self::Implemented)
    }

    pub fn diagnostic(self) -> &'static str {
        match self {
            Self::Implemented => "implemented",
            Self::EntryOnly(reason) | Self::Partial(reason) | Self::MissingEvidence(reason) => reason,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModeRule {
    pub match_type: u16,
    pub name: String,
    pub family: ModeFamily,
    pub party_key: String,
    pub scene: Option<u16>,
    pub min_players: u8,
    pub max_players: u8,
    pub team: TeamRule,
    pub revive_buff: u16,
    pub time: TimeRule,
    pub win_condition: String,
    pub scoring: ScoreRule,
    pub objective: ObjectiveRule,
    pub settlement: SettlementRule,
    pub capability: ModeCapability,
    pub disabled: bool,
}

#[derive(Debug, Deserialize)]
struct ModeDocument {
    #[serde(rename = "match")]
    matches: MatchTable,
}

#[derive(Debug, Deserialize)]
struct MatchTable {
    data: BTreeMap<String, RawMatch>,
}

#[derive(Debug, Deserialize)]
struct RawMatch {
    id: u16,
    #[serde(default)]
    name: String,
    game_type: String,
    #[serde(default)]
    party_key: String,
    scene: Option<u16>,
    #[serde(default)]
    min_player_cnt: u8,
    #[serde(default)]
    max_player_cnt: u8,
    #[serde(default)]
    force_team_member: u8,
    #[serde(default)]
    team_max_member: u8,
    #[serde(default)]
    allow_team_match: u8,
    #[serde(default)]
    force_team_match: u8,
    #[serde(default)]
    revive_buff: u16,
    #[serde(default)]
    win_condition: String,
    #[serde(default)]
    is_limit_match: u8,
    #[serde(default)]
    disable: u8,
}

/// `false` is a private-server policy: a recovered scene and a party template
/// do not make an unfinished match playable.
fn capability(match_type: u16, family: ModeFamily) -> ModeCapability {
    if is_single_tower(match_type) || is_standard_hunt(match_type) {
        return ModeCapability::Implemented;
    }
    match match_type {
        700..=704 => ModeCapability::Implemented,
        605..=610 => ModeCapability::Implemented,
        1201 => ModeCapability::Partial(
            "two-player rounds and Game1751 settlement run in the room; spectator handoff is unverified",
        ),
        800 => ModeCapability::Partial(
            "per-stage objectives run in trial rooms; not all stages have a verified completion path",
        ),
        3006 => ModeCapability::MissingEvidence(
            "info_match 3006 has has_ball=0, so the ball gameplay contract is absent",
        ),
        300 | 301 | 400 | 401 | 402 => ModeCapability::EntryOnly(
            "native training/entry path exists; objective scoring and 562 settlement are not recovered",
        ),
        3020 => ModeCapability::MissingEvidence("info_match 3020 has no scene row"),
        _ => match family {
            ModeFamily::Football
            | ModeFamily::Race
            | ModeFamily::Builder
            | ModeFamily::SingleIo
            | ModeFamily::DoubleIo
            | ModeFamily::Run
            | ModeFamily::RunParty
            | ModeFamily::RunTeam
            | ModeFamily::RunThree
            | ModeFamily::DeathMatchFierce
            | ModeFamily::RogueMatch => ModeCapability::Implemented,
            ModeFamily::InfiniteArenaStandard | ModeFamily::InfiniteArenaFierce => {
                ModeCapability::MissingEvidence(
                    "this party/custom infinite-arena row has no dedicated match loop",
                )
            }
            _ => ModeCapability::MissingEvidence(
                "no verified gameplay, scoring and settlement state machine for this family",
            ),
        },
    }
}

fn scoring(match_type: u16, family: ModeFamily) -> ScoreRule {
    if is_single_tower(match_type) {
        return ScoreRule::CapturePercent { target: 100 };
    }
    if is_standard_hunt(match_type) {
        return ScoreRule::TeamKills { target: 30 };
    }
    match match_type {
        700..=704 => ScoreRule::IndividualKills { target: 0 },
        1201 => ScoreRule::RoundWins { target: 2, max_rounds: 3 },
        3006 => ScoreRule::None,
        _ => match family {
            ModeFamily::Energy => ScoreRule::CapturePercent { target: 100 },
            ModeFamily::DeathMatchStandard => ScoreRule::TeamKills { target: 30 },
            ModeFamily::DeathMatchFierce => ScoreRule::TeamKills { target: 40 },
            ModeFamily::Football => ScoreRule::Goals { target: 5 },
            ModeFamily::Race => ScoreRule::RacePlacement,
            ModeFamily::Builder => ScoreRule::BuildBlocks { target: 300 },
            ModeFamily::SingleIo | ModeFamily::DoubleIo => {
                ScoreRule::ModuleCapacity { target: 100 }
            }
            ModeFamily::Run | ModeFamily::RunParty | ModeFamily::RunTeam | ModeFamily::RunThree => {
                ScoreRule::Survival
            }
            ModeFamily::RogueMatch => ScoreRule::TeamPoints { target: 60 },
            ModeFamily::InfiniteArenaStandard | ModeFamily::InfiniteArenaFierce => {
                ScoreRule::IndividualKills { target: 0 }
            }
            _ => ScoreRule::None,
        },
    }
}

fn objective(match_type: u16, family: ModeFamily) -> ObjectiveRule {
    if is_single_tower(match_type) {
        return ObjectiveRule::SingleTower;
    }
    if is_standard_hunt(match_type) {
        return ObjectiveRule::TeamDeathMatch;
    }
    match match_type {
        700..=704 => ObjectiveRule::InfiniteArena,
        1201 => ObjectiveRule::DuelRounds,
        3006 => ObjectiveRule::NotRecovered,
        _ => match family {
            ModeFamily::Energy if matches!(match_type, 605..=610) => ObjectiveRule::MultiTower,
            ModeFamily::Energy => ObjectiveRule::SingleTower,
            ModeFamily::DeathMatchStandard | ModeFamily::DeathMatchFierce => {
                ObjectiveRule::TeamDeathMatch
            }
            ModeFamily::Football => ObjectiveRule::FootballGoal,
            ModeFamily::Race => ObjectiveRule::RaceCheckpoints,
            ModeFamily::Builder => ObjectiveRule::BuildScore,
            ModeFamily::SingleIo | ModeFamily::DoubleIo => ObjectiveRule::ModuleCollect,
            ModeFamily::Run | ModeFamily::RunParty | ModeFamily::RunTeam | ModeFamily::RunThree => {
                ObjectiveRule::LastStanding
            }
            ModeFamily::RogueMatch => ObjectiveRule::TeamDeathMatch,
            ModeFamily::InfiniteArenaStandard | ModeFamily::InfiniteArenaFierce => {
                ObjectiveRule::InfiniteArena
            }
            ModeFamily::Train | ModeFamily::SingleTrain | ModeFamily::BlockShop => {
                ObjectiveRule::Training
            }
            _ => ObjectiveRule::NotRecovered,
        },
    }
}

fn settlement(match_type: u16, family: ModeFamily) -> SettlementRule {
    if is_single_tower(match_type) || is_standard_hunt(match_type) {
        return SettlementRule::Game562;
    }
    match match_type {
        700..=704 => SettlementRule::Game562,
        1201 => SettlementRule::DuelResult1751,
        300 | 301 | 400 | 401 | 402 => SettlementRule::TrainingAck,
        _ if matches!(
            family,
            ModeFamily::Energy
                | ModeFamily::Football
                | ModeFamily::Race
                | ModeFamily::Builder
                | ModeFamily::SingleIo
                | ModeFamily::DoubleIo
                | ModeFamily::Run
                | ModeFamily::RunParty
                | ModeFamily::RunTeam
                | ModeFamily::RunThree
                | ModeFamily::DeathMatchStandard
                | ModeFamily::DeathMatchFierce
                | ModeFamily::RogueMatch
                | ModeFamily::InfiniteArenaStandard
                | ModeFamily::InfiniteArenaFierce
        ) =>
        {
            SettlementRule::Game562
        }
        _ => SettlementRule::NotRecovered,
    }
}

fn time_rule(match_type: u16, family: ModeFamily, is_limit_match: bool) -> TimeRule {
    let limit_seconds = if is_single_tower(match_type) {
        600
    } else if is_standard_hunt(match_type) {
        900
    } else {
        match match_type {
            700..=704 => 1800,
            _ => match family {
                ModeFamily::Football => 300,
                ModeFamily::Race => 7200,
                ModeFamily::Builder => 300,
                ModeFamily::SingleIo | ModeFamily::DoubleIo => 600,
                ModeFamily::Energy if matches!(match_type, 605..=610) => 600,
                ModeFamily::DeathMatchFierce => 600,
                ModeFamily::RogueMatch => 420,
                _ => 0,
            },
        }
    };
    TimeRule {
        limit_seconds,
        is_limit_match,
    }
}

fn build_registry() -> Vec<ModeRule> {
    let document: ModeDocument =
        serde_json::from_str(crate::world::RECOVERED_WORLD_CATALOG)
            .expect("embedded world match table is valid");
    let mut rows: Vec<_> = document
        .matches
        .data
        .into_values()
        .map(|raw| {
            let family = ModeFamily::from_game_type(&raw.game_type)
                .expect("info_match game_type belongs to the recovered family map");
            let team_size = raw.force_team_member.max(1);
            // The two-player football row has one player per side, not a
            // free-for-all roster.
            let football_duel = family == ModeFamily::Football && raw.max_player_cnt == 2;
            let team = if team_size == 1 && raw.team_max_member <= 1 && !football_duel {
                TeamRule::Solo
            } else {
                TeamRule::Fixed {
                    team_size,
                    max_players: raw.max_player_cnt,
                    team_match: raw.allow_team_match != 0 || raw.force_team_match != 0,
                }
            };
            ModeRule {
                match_type: raw.id,
                name: raw.name,
                family,
                party_key: raw.party_key,
                scene: raw.scene,
                min_players: raw.min_player_cnt,
                max_players: raw.max_player_cnt,
                team,
                revive_buff: raw.revive_buff,
                time: time_rule(raw.id, family, raw.is_limit_match != 0),
                win_condition: raw.win_condition,
                scoring: scoring(raw.id, family),
                objective: objective(raw.id, family),
                settlement: settlement(raw.id, family),
                capability: capability(raw.id, family),
                disabled: raw.disable != 0,
            }
        })
        .collect();
    rows.sort_by_key(|row| row.match_type);
    rows
}

static REGISTRY: OnceLock<Vec<ModeRule>> = OnceLock::new();

pub fn all() -> &'static [ModeRule] {
    REGISTRY.get_or_init(build_registry)
}

pub fn get(match_type: u16) -> Option<&'static ModeRule> {
    all().iter().find(|row| row.match_type == match_type)
}

/// Match rows that are advanced by the capture/hunt room state machine.
/// Infinite-arena rows have their own lifecycle and are deliberately excluded.
pub fn state_machine(match_type: u16) -> Option<&'static ModeRule> {
    let rule = get(match_type)?;
    if !rule.capability.is_implemented() {
        return None;
    }
    if rule.objective == ObjectiveRule::InfiniteArena {
        return None;
    }
    let legacy = matches!(
        rule.objective,
        ObjectiveRule::SingleTower | ObjectiveRule::TeamDeathMatch
    );
    (legacy || crate::identity::modes::family::supports(rule)).then_some(rule)
}

pub fn capability_for(match_type: u16) -> Option<ModeCapability> {
    get(match_type).map(|row| row.capability)
}

pub fn implemented_count() -> usize {
    all()
        .iter()
        .filter(|row| row.capability.is_implemented())
        .count()
}


