//! Original-client **Game1221 stage progress** model (server -> client).
//!
//! Contract from `ReferenceData/stage-entry-20261030/README.md` §4, recovered
//! from `share_protocol/game2client.nxs` plus the bytecode of
//! `xgame/module/global_stage.nxs:Module.on_sync`:
//!
//! ```text
//! game2client 1221 c_stage_sync { finished_stages: uint32[], star_json_string: string }
//! ```
//!
//! * `finished_stages` holds the completed stage ids; the client tests
//!   membership with `stage_id in finished_stages` (`Module.has_finished`).
//! * `star_json_string` keys are **star categories**, not stage ids:
//!   `0 = TUTORIAL_STAGE_STAR` (tutorial/newbie stages) and
//!   `1 = TUTORIAL_BUILD_STAR` (build tutorial stages). The client does
//!   `self.star[int(key)] = value` and later `star.get(unlock_star_type, 0)`,
//!   so a missing category means zero.
//!
//! Normal completion counts are supplied by the caller. The private-server
//! catalog separately grants a one-star minimum under the all-trials-cleared
//! policy; this is not a recovered original-server reward formula.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::OnceLock;

use crate::fields;
use crate::wire;

/// `game2client 1221 c_stage_sync`.
pub const STAGE_SYNC_ID: u16 = 1221;
/// Star category for tutorial/newbie stages (`share_const.TUTORIAL_STAGE_STAR`).
pub const TUTORIAL_STAGE_STAR: u8 = 0;
/// Star category for build tutorial stages (`share_const.TUTORIAL_BUILD_STAR`).
pub const TUTORIAL_BUILD_STAR: u8 = 1;

const STAR_CATEGORIES: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrialStageEntry {
    pub scene_group: u16,
    pub first_task: Option<u32>,
    pub init_tank: Option<u32>,
    pub items: Option<Vec<(u32, u16)>>,
}

/// Scene, starter and explicit inventory for one recovered `info_stage` row.
pub fn trial_stage_entry(stage: u32) -> Option<&'static TrialStageEntry> {
    static ENTRIES: OnceLock<BTreeMap<u32, TrialStageEntry>> = OnceLock::new();
    ENTRIES
        .get_or_init(|| {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Contract {
                module_trials: Vec<Trial>,
                build_trials: Vec<Trial>,
            }
            #[derive(serde::Deserialize)]
            struct Trial {
                stage: u32,
                scene_group: u16,
                tasks: Option<Vec<u32>>,
                init_tank: Option<u32>,
                items: Option<Vec<(u32, u16)>>,
            }
            let contract: Contract = serde_json::from_str(include_str!("../defaults/trial-stage-catalog-20261030.json"))
            .expect("checked-in trial scene catalog");
            contract
                .module_trials
                .into_iter()
                .chain(contract.build_trials)
                .map(|trial| {
                    (
                        trial.stage,
                        TrialStageEntry {
                            scene_group: trial.scene_group,
                            first_task: trial.tasks.and_then(|tasks| tasks.first().copied()),
                            init_tank: trial.init_tank,
                            items: trial.items,
                        },
                    )
                })
                .collect()
        })
        .get(&stage)
}

// Recovered IDs from trial-stage-catalog-20261030.json; test data contains no
// game assets. The one-star grant is an explicit private-server policy.


/// One authoritative stage completion: which stage, which category, and the
/// stars awarded for this clear. The count is supplied by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StageRecord {
    pub stage_id: u32,
    pub category: u8,
    pub stars: u32,
}

/// Recovered trial ids with the private server's minimum one-star grants.
#[derive(Debug, Clone, Default)]
pub struct PrivateTrialCatalog {
    records: Vec<StageRecord>,
}

impl PrivateTrialCatalog {
    pub fn from_recovered_contract(input: &[u8]) -> Result<Self, serde_json::Error> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Contract {
            module_trials: Vec<Trial>,
            build_trials: Vec<Trial>,
        }
        #[derive(serde::Deserialize)]
        struct Trial {
            stage: u32,
        }
        let contract: Contract = serde_json::from_slice(input)?;
        let records = [
            (contract.module_trials, TUTORIAL_STAGE_STAR),
            (contract.build_trials, TUTORIAL_BUILD_STAR),
        ]
        .into_iter()
        .flat_map(|(trials, category)| {
            trials.into_iter().map(move |trial| StageRecord {
                stage_id: trial.stage,
                category,
                stars: 1,
            })
        })
        .collect();
        Ok(Self { records })
    }

    pub fn records(&self) -> &[StageRecord] {
        &self.records
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageError {
    /// Only the two recovered star categories exist.
    UnknownCategory,
    /// The star JSON could not be encoded as a native string.
    Encode,
}

impl fmt::Display for StageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::UnknownCategory => "unknown stage star category",
            Self::Encode => "stage sync encoding failed",
        })
    }
}

impl std::error::Error for StageError {}

/// Whether `category` is one of the two recovered star categories.
pub fn supports_category(category: u8) -> bool {
    usize::from(category) < STAR_CATEGORIES
}

/// Finished stage ids plus the summed stars of each category.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StageProgress {
    finished: Vec<u32>,
    stars: [u32; STAR_CATEGORIES],
}

impl StageProgress {
    /// Rebuild progress from persisted per-stage records.
    pub fn from_records(records: &[StageRecord]) -> Result<Self, StageError> {
        let mut progress = Self::default();
        for record in records {
            progress.record(record.stage_id, record.category, record.stars)?;
        }
        Ok(progress)
    }

    /// Record one clear. Returns `true` only for the first clear of a stage;
    /// repeats keep the original stars instead of adding them again.
    pub fn record(&mut self, stage_id: u32, category: u8, stars: u32) -> Result<bool, StageError> {
        if !supports_category(category) {
            return Err(StageError::UnknownCategory);
        }
        if self.has_finished(stage_id) {
            return Ok(false);
        }
        let index = self.finished.partition_point(|&known| known < stage_id);
        self.finished.insert(index, stage_id);
        self.stars[usize::from(category)] += stars;
        Ok(true)
    }

    pub fn has_finished(&self, stage_id: u32) -> bool {
        self.finished.binary_search(&stage_id).is_ok()
    }

    /// Total stars of one category; a missing category reads as zero.
    pub fn stars(&self, category: u8) -> u32 {
        self.stars.get(usize::from(category)).copied().unwrap_or(0)
    }

    pub fn finished(&self) -> &[u32] {
        &self.finished
    }

    /// `star_json_string` body: keys are star categories, never stage ids.
    pub fn star_json(&self) -> String {
        format!(
            "{{\"{TUTORIAL_STAGE_STAR}\":{},\"{TUTORIAL_BUILD_STAR}\":{}}}",
            self.stars[usize::from(TUTORIAL_STAGE_STAR)],
            self.stars[usize::from(TUTORIAL_BUILD_STAR)]
        )
    }

    /// Native `c_stage_sync` body: id, u32 array, then the star JSON string.
    pub fn encode_sync(&self) -> Result<Vec<u8>, StageError> {
        let mut body =
            wire::encode_message_id(STAGE_SYNC_ID).expect("constant original message ID");
        body.extend(fields::encode_uleb32(self.finished.len()));
        for stage in &self.finished {
            body.extend(fields::encode_u32(*stage));
        }
        body.extend(
            fields::encode_string(self.star_json().as_bytes()).map_err(|_| StageError::Encode)?,
        );
        Ok(body)
    }
}


