//! Dispatch from an `info_match` family to its state machine module.

use super::machine::ModeStateMachine;
use super::registry::{ModeFamily, ModeRule, ObjectiveRule};
use super::{
    builder::BuilderMatch, fierce_hunt::FierceHuntMatch, football::FootballMatch, io::IoMatch,
    multi_tower::MultiTowerMatch, race::RaceMatch, rogue::RogueMatch, survive::SurviveMatch,
};

pub fn build(rule: &'static ModeRule) -> Option<Box<dyn ModeStateMachine>> {
    if rule.objective == ObjectiveRule::MultiTower {
        return MultiTowerMatch::new(rule)
            .ok()
            .map(|machine| Box::new(machine) as Box<dyn ModeStateMachine>);
    }
    Some(match rule.family {
        ModeFamily::Football => Box::new(FootballMatch::new(rule).ok()?),
        ModeFamily::Race => Box::new(RaceMatch::new(rule).ok()?),
        ModeFamily::Builder => Box::new(BuilderMatch::new(rule).ok()?),
        ModeFamily::SingleIo | ModeFamily::DoubleIo => Box::new(IoMatch::new(rule).ok()?),
        ModeFamily::Run | ModeFamily::RunParty | ModeFamily::RunTeam | ModeFamily::RunThree => {
            Box::new(SurviveMatch::new(rule).ok()?)
        }
        ModeFamily::DeathMatchFierce => Box::new(FierceHuntMatch::new(rule).ok()?),
        ModeFamily::RogueMatch => Box::new(RogueMatch::new(rule).ok()?),
        _ => return None,
    })
}

pub fn supports(rule: &ModeRule) -> bool {
    rule.objective == ObjectiveRule::MultiTower
        || matches!(
            rule.family,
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
                | ModeFamily::RogueMatch
        )
}
