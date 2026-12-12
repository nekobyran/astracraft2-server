//! Per-scene ground profiles derived from exported native model triangles.
//!
//! The infinite-arena fixture only describes one map. Every other scene group
//! left robots floating on the entrance plane or sinking to a fixed height.
//! These profiles sample the scene's own upward-facing triangles into a small
//! layered grid, so a robot can ask for the surface below its own position.
//!
//! A profile is an estimate of the *model* surface: it is not a recovered
//! native collider set. When exported scene triangles are configured they
//! provide obstacle and line-of-sight geometry; these samples remain the
//! fallback for a scene that has no loaded triangle bundle.

use std::collections::BTreeMap;
use std::fmt;

use serde::Deserialize;
use serde::de::{self, Deserializer, SeqAccess, Visitor};

/// Formats this loader accepts.
pub const SCENE_GROUND_FORMAT: u32 = 1;

#[derive(Debug)]
pub enum GroundError {
    Json(serde_json::Error),
    UnsupportedFormat(u32),
    MissingScene(u16),
    InvalidProfile(u16),
}

impl std::fmt::Display for GroundError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json(_) => formatter.write_str("scene ground index is not valid JSON"),
            Self::UnsupportedFormat(format) => {
                write!(
                    formatter,
                    "scene ground index format {format} is unsupported"
                )
            }
            Self::MissingScene(scene) => write!(formatter, "scene ground {scene} is missing"),
            Self::InvalidProfile(scene) => write!(formatter, "scene ground {scene} is malformed"),
        }
    }
}

impl std::error::Error for GroundError {}

/// One scene's layered ground samples in native world coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneGroundProfile {
    grid: f32,
    origin: [f32; 2],
    keys: Vec<u32>,
    offsets: Vec<u32>,
    heights: Vec<f32>,
}

impl SceneGroundProfile {
    /// Highest sampled surface at or below `y` under the given world position.
    ///
    /// `None` means this scene has no sample in that cell, or none below the
    /// query height; the caller keeps its previous floor instead of inventing
    /// a surface.
    pub fn ground_below(&self, x: f32, z: f32, y: f32) -> Option<f32> {
        let i = ((x - self.origin[0]) / self.grid).floor() as i32;
        let j = ((z - self.origin[1]) / self.grid).floor() as i32;
        let heights = self.heights(i, j)?;
        heights
            .iter()
            .rev()
            .find(|height| **height <= y + 0.01)
            .copied()
    }

    /// Nearest sampled surface to `y` within `max_distance`, below or above.
    ///
    /// A body that spawned under the mesh has no surface below it, so
    /// `ground_below` alone would leave it buried forever. This returns the
    /// closest layer instead; `None` still means "keep the previous floor".
    pub fn surface_near(&self, x: f32, z: f32, y: f32, max_distance: f32) -> Option<f32> {
        if !y.is_finite() || !max_distance.is_finite() || max_distance < 0.0 {
            return None;
        }
        let i = ((x - self.origin[0]) / self.grid).floor() as i32;
        let j = ((z - self.origin[1]) / self.grid).floor() as i32;
        let heights = self.heights(i, j)?;
        heights
            .iter()
            .copied()
            .filter(|height| (height - y).abs() <= max_distance)
            .min_by(|left, right| (left - y).abs().total_cmp(&(right - y).abs()))
    }

    pub fn cell_count(&self) -> usize {
        self.keys.len()
    }

    fn heights(&self, i: i32, j: i32) -> Option<&[f32]> {
        let key = cell_key(i, j)?;
        let index = self.keys.binary_search(&key).ok()?;
        let start = *self.offsets.get(index)? as usize;
        let end = *self.offsets.get(index + 1)? as usize;
        self.heights.get(start..end)
    }
}

fn cell_key(i: i32, j: i32) -> Option<u32> {
    if !(0..=0xFFFF).contains(&i) || !(0..=0xFFFF).contains(&j) {
        return None;
    }
    Some((i as u32) << 16 | j as u32)
}

/// All scene ground profiles keyed by the scene group carried in `scene_id`.
#[derive(Debug, Clone, Default)]
pub struct SceneGroundIndex {
    scenes: Vec<SceneGroundProfile>,
    groups: BTreeMap<u16, usize>,
}

impl SceneGroundIndex {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, GroundError> {
        let raw: RawIndex = serde_json::from_slice(bytes).map_err(GroundError::Json)?;
        if raw.format != SCENE_GROUND_FORMAT {
            return Err(GroundError::UnsupportedFormat(raw.format));
        }
        let RawIndex {
            format: _,
            scenes: raw_scenes,
            groups: raw_groups,
        } = raw;
        let mut scenes = Vec::with_capacity(raw_scenes.len());
        let mut order: BTreeMap<String, usize> = BTreeMap::new();
        for (name, scene) in raw_scenes {
            let profile = scene.profile()?;
            order.insert(name, scenes.len());
            scenes.push(profile);
        }
        let mut groups = BTreeMap::new();
        for (group, name) in &raw_groups {
            let Ok(group) = group.parse::<u16>() else {
                return Err(GroundError::InvalidProfile(0));
            };
            let Some(index) = order.get(name) else {
                return Err(GroundError::MissingScene(group));
            };
            groups.insert(group, *index);
        }
        Ok(Self { scenes, groups })
    }

    pub fn profile(&self, scene_group: u16) -> Option<&SceneGroundProfile> {
        self.scenes.get(*self.groups.get(&scene_group)?)
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    pub fn cell_count(&self) -> usize {
        self.scenes.iter().map(SceneGroundProfile::cell_count).sum()
    }

    pub fn scene_groups(&self) -> impl Iterator<Item = u16> + '_ {
        self.groups.keys().copied()
    }
}

fn default_layers() -> usize {
    1
}

#[derive(Deserialize)]
struct RawIndex {
    format: u32,
    scenes: BTreeMap<String, RawScene>,
    groups: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RawScene {
    grid: f32,
    origin: [f32; 2],
    size: [i32; 2],
    #[serde(default = "default_layers")]
    layers: usize,
    cells: GroundCells,
}

impl RawScene {
    fn profile(self) -> Result<SceneGroundProfile, GroundError> {
        if !self.grid.is_finite() || self.grid <= 0.0 || self.layers == 0 {
            return Err(GroundError::InvalidProfile(0));
        }
        if self.size[0] < 0 || self.size[1] < 0 {
            return Err(GroundError::InvalidProfile(0));
        }
        if self.cells.keys.len() + 1 != self.cells.offsets.len() {
            return Err(GroundError::InvalidProfile(0));
        }
        for (index, key) in self.cells.keys.iter().copied().enumerate() {
            let i = (key >> 16) as i32;
            let j = (key & 0xFFFF) as i32;
            if i < 0 || j < 0 || i >= self.size[0] || j >= self.size[1] {
                return Err(GroundError::InvalidProfile(0));
            }
            let start = self.cells.offsets[index] as usize;
            let end = self.cells.offsets[index + 1] as usize;
            let heights = self
                .cells
                .heights
                .get(start..end)
                .ok_or(GroundError::InvalidProfile(0))?;
            if heights.is_empty()
                || heights.len() > self.layers
                || !heights.windows(2).all(|pair| pair[0] <= pair[1])
            {
                return Err(GroundError::InvalidProfile(0));
            }
        }
        Ok(SceneGroundProfile {
            grid: self.grid,
            origin: self.origin,
            keys: self.cells.keys,
            offsets: self.cells.offsets,
            heights: self.cells.heights,
        })
    }
}

#[derive(Default)]
struct GroundCells {
    keys: Vec<u32>,
    offsets: Vec<u32>,
    heights: Vec<f32>,
}

const MAX_GROUND_ROW_VALUES: usize = 16;

struct GroundRow {
    values: [f32; MAX_GROUND_ROW_VALUES],
    len: usize,
}

impl<'de> Deserialize<'de> for GroundRow {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct RowVisitor;

        impl<'de> Visitor<'de> for RowVisitor {
            type Value = GroundRow;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("one [i, j, height..] ground row")
            }

            fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut row = GroundRow {
                    values: [0.0; MAX_GROUND_ROW_VALUES],
                    len: 0,
                };
                while let Some(value) = sequence.next_element::<f32>()? {
                    if row.len == MAX_GROUND_ROW_VALUES {
                        return Err(de::Error::custom("ground cell row is too long"));
                    }
                    row.values[row.len] = value;
                    row.len += 1;
                }
                Ok(row)
            }
        }

        deserializer.deserialize_seq(RowVisitor)
    }
}

impl<'de> Deserialize<'de> for GroundCells {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct CellsVisitor;

        impl<'de> Visitor<'de> for CellsVisitor {
            type Value = GroundCells;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a list of [i, j, height..] ground rows")
            }

            fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut cells = GroundCells::default();
                cells.offsets.push(0);
                while let Some(row) = sequence.next_element::<GroundRow>()? {
                    if row.len < 3 {
                        return Err(de::Error::custom("ground cell row is too short"));
                    }
                    let i = row.values[0];
                    let j = row.values[1];
                    if !i.is_finite()
                        || !j.is_finite()
                        || i.fract() != 0.0
                        || j.fract() != 0.0
                        || i < 0.0
                        || j < 0.0
                        || i > 0xFFFF as f32
                        || j > 0xFFFF as f32
                    {
                        return Err(de::Error::custom("ground cell index is invalid"));
                    }
                    let key = cell_key(i as i32, j as i32)
                        .ok_or_else(|| de::Error::custom("ground cell overflow"))?;
                    if cells.keys.last().is_some_and(|previous| *previous >= key) {
                        return Err(de::Error::custom("ground cells are not strictly ordered"));
                    }
                    let heights = &row.values[2..row.len];
                    if !heights.iter().all(|height| height.is_finite()) {
                        return Err(de::Error::custom("ground height is not finite"));
                    }
                    cells.keys.push(key);
                    cells.heights.extend_from_slice(heights);
                    let offset = u32::try_from(cells.heights.len())
                        .map_err(|_| de::Error::custom("too many ground samples"))?;
                    cells.offsets.push(offset);
                }
                Ok(cells)
            }
        }

        deserializer.deserialize_seq(CellsVisitor)
    }
}


