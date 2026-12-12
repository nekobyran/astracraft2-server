//! Native skill-button grouping for equipped blocks.

use super::*;

impl CombatCatalog {
    /// Build the native button binding list from the recovered
    /// `generate_default_skill_plan` rules. Weapon blocks with the same
    /// component are aggregated onto one button; jet, jump, ult and trumpet
    /// keep their fixed original indices. The root core is not part of the
    /// generated plan.
    pub fn with_default_skill_plan(
        &self,
        plan: &crate::trial_messages::StaticBlueprintData,
    ) -> crate::trial_messages::StaticBlueprintData {
        self.with_default_skill_plan_for(plan, EquipmentControl::Player)
    }

    /// Build the same native button list with the weapon row selected for the
    /// actual controller. Autonomous robots use `ai_weapon_id`; player and
    /// controlled robots keep the player weapon id.
    pub(crate) fn with_default_skill_plan_for(
        &self,
        plan: &crate::trial_messages::StaticBlueprintData,
        control: EquipmentControl,
    ) -> crate::trial_messages::StaticBlueprintData {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Kind {
            Jet,
            Jump,
            Ult,
            Trumpet,
            Regular,
        }
        struct Group {
            component: String,
            kind: Kind,
            positions: Vec<[f32; 3]>,
        }
        let garage = crate::blueprints::garage_mode(plan.id);
        let mut groups: Vec<Group> = Vec::new();
        for block in &plan.plan {
            if is_core(block.block_type) {
                continue;
            }
            let Some(weapon_id) = self.weapon_type_id(garage, block.block_type, control) else {
                continue;
            };
            let Some(skill) = self.skills.get(&weapon_id) else {
                continue;
            };
            let Some(skill_type) = skill.skill_type.as_deref() else {
                continue;
            };
            if self
                .skill_properties
                .get(skill_type)
                .and_then(|property| property.rocker_type)
                .is_some_and(|rocker_type| rocker_type == -1)
            {
                continue;
            }
            let component = skill
                .component
                .clone()
                .unwrap_or_else(|| skill_type.to_owned());
            let kind = match component.as_str() {
                "skill_jet" => Kind::Jet,
                "skill_jump" => Kind::Jump,
                "skill_trumpet" => Kind::Trumpet,
                _ if RECOVERED_ULT_SKILL_IDS.contains(&weapon_id) => Kind::Ult,
                _ => Kind::Regular,
            };
            let position = block
                .position
                .iter()
                .map(|value| *value as f32)
                .collect::<Vec<_>>();
            if position.len() != 3 {
                continue;
            }
            let position = [position[0], position[1], position[2]];
            if let Some(group) = groups.iter_mut().find(|group| group.component == component) {
                group.positions.push(position);
            } else {
                groups.push(Group {
                    component,
                    kind,
                    positions: vec![position],
                });
            }
        }
        let mut output = plan.clone();
        // A stored garage plan can be partial (older client version or a
        // module added after the save). Keep every existing binding and add
        // only the positions that no button covers yet. A partially bound
        // component is merged into its existing button instead of skipped.
        let mut used_buttons: std::collections::BTreeSet<u8> = output
            .skill_plan
            .iter()
            .map(|button| button.index)
            .collect();
        let mut used_keys: Vec<u8> = output
            .skill_plan
            .iter()
            .map(|button| button.key_index)
            .collect();
        for group in groups {
            let uncovered: Vec<[f32; 3]> = group
                .positions
                .iter()
                .copied()
                .filter(|position| {
                    !output.skill_plan.iter().any(|button| {
                        button
                            .block_positions
                            .iter()
                            .any(|candidate| candidate == position)
                    })
                })
                .collect();
            if uncovered.is_empty() {
                continue;
            }
            if let Some(button) = output.skill_plan.iter_mut().find(|button| {
                button.block_positions.iter().any(|position| {
                    group
                        .positions
                        .iter()
                        .any(|candidate| candidate == position)
                })
            }) {
                button.block_positions.extend(uncovered);
                continue;
            }
            let index = match group.kind {
                Kind::Jet => Some(3),
                Kind::Jump => Some(4),
                Kind::Ult => Some(5),
                Kind::Trumpet => Some(6),
                Kind::Regular => [0u8, 1, 2]
                    .into_iter()
                    .chain(7..=24)
                    .find(|index| !used_buttons.contains(index)),
            };
            if let Some(index) = index
                && let Some(button) = output
                    .skill_plan
                    .iter_mut()
                    .find(|button| button.index == index && button.block_positions.is_empty())
            {
                button.block_positions.extend(uncovered);
                continue;
            }
            let Some(index) = index.filter(|index| used_buttons.insert(*index)) else {
                continue;
            };
            let key_index = if let Some(fixed @ 3..=5) =
                (index == 3 || index == 4 || index == 5).then_some(index)
            {
                used_keys.push(fixed);
                fixed
            } else {
                let mut key_candidates = used_keys.clone();
                for fixed in [3, 4, 5] {
                    if !key_candidates.contains(&fixed) {
                        key_candidates.push(fixed);
                    }
                }
                let max_key = key_candidates.iter().copied().max().unwrap_or(0);
                let key = if used_keys.is_empty() {
                    0
                } else {
                    (0..max_key)
                        .find(|key| !key_candidates.contains(key))
                        .unwrap_or(max_key + 1)
                };
                used_keys.push(key);
                key
            };
            output.skill_plan.push(crate::trial_messages::SkillButton {
                index,
                block_positions: uncovered,
                btn_props: Vec::new(),
                key_index,
            });
        }
        output
    }
}
