//! Full-map native scene triangles with per-room lazy loading.
//!
//! `tools/export_scene_collision_bundles.py` writes one binary per scene plus
//! a small index. Only the index is read at startup; a scene's triangles are
//! decoded the first time a room needs that scene and released when the last
//! room holding it leaves.
//!
//! The triangles are exported *model* geometry in native world coordinates.
//! They are this private server's collision policy, not a recovered native
//! collider set, and the engine's own physics proxies may differ.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;

use crate::arena_geometry::{ArenaGeometry, GeometryError, KnownBounds};

pub const SCENE_TRIANGLE_FORMAT: u32 = 1;
const MAGIC: &[u8; 4] = b"SCTB";
/// magic + version + vertex count + triangle count + two bound vectors.
const HEADER_BYTES: usize = 4 + 4 + 4 + 4 + 24;
/// Queries slightly outside the exported bounds still see the mesh.
const BOUNDS_PADDING: f32 = 1000.0;

#[derive(Debug)]
pub enum SceneTriangleError {
    Json(serde_json::Error),
    UnsupportedFormat(u32),
    MissingScene(u16),
    Io(std::io::Error),
    Bundle(&'static str),
    Geometry(GeometryError),
    Navigation(crate::capture_navigation::CaptureNavError),
}

impl std::fmt::Display for SceneTriangleError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json(_) => formatter.write_str("scene triangle index is not valid JSON"),
            Self::UnsupportedFormat(format) => {
                write!(
                    formatter,
                    "scene triangle index format {format} is unsupported"
                )
            }
            Self::MissingScene(scene) => write!(formatter, "scene triangle {scene} is missing"),
            Self::Io(_) => formatter.write_str("scene triangle bundle cannot be read"),
            Self::Bundle(reason) => write!(formatter, "scene triangle bundle is invalid: {reason}"),
            Self::Geometry(error) => write!(formatter, "scene triangle mesh is invalid: {error}"),
            Self::Navigation(error) => {
                write!(formatter, "capture navigation asset is invalid: {error}")
            }
        }
    }
}

impl std::error::Error for SceneTriangleError {}

impl From<std::io::Error> for SceneTriangleError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<GeometryError> for SceneTriangleError {
    fn from(error: GeometryError) -> Self {
        Self::Geometry(error)
    }
}

impl From<crate::capture_navigation::CaptureNavError> for SceneTriangleError {
    fn from(error: crate::capture_navigation::CaptureNavError) -> Self {
        Self::Navigation(error)
    }
}

/// One scene directory that the preserved archive cannot supply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingScene {
    pub scene: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SceneBundleInfo {
    pub file: String,
    pub bytes: u64,
    pub vertices: u32,
    pub triangles: u32,
    pub bounds: [[f32; 3]; 2],
}

#[derive(Debug, Clone, PartialEq)]
pub struct SceneTriangleIndex {
    scenes: BTreeMap<String, SceneBundleInfo>,
    groups: BTreeMap<u16, String>,
    missing: Vec<MissingScene>,
}

impl SceneTriangleIndex {
    pub fn from_json(bytes: &[u8]) -> Result<Self, SceneTriangleError> {
        let raw: RawIndex = serde_json::from_slice(bytes).map_err(SceneTriangleError::Json)?;
        if raw.format != SCENE_TRIANGLE_FORMAT {
            return Err(SceneTriangleError::UnsupportedFormat(raw.format));
        }
        let mut scenes = BTreeMap::new();
        for (name, entry) in raw.scenes {
            scenes.insert(
                name,
                SceneBundleInfo {
                    file: entry.file,
                    bytes: entry.bytes,
                    vertices: entry.vertices,
                    triangles: entry.triangles,
                    bounds: [entry.bounds.min, entry.bounds.max],
                },
            );
        }
        let mut groups = BTreeMap::new();
        for (group, name) in raw.groups {
            let Ok(group) = group.parse::<u16>() else {
                return Err(SceneTriangleError::MissingScene(0));
            };
            if !scenes.contains_key(&name) {
                return Err(SceneTriangleError::MissingScene(group));
            }
            groups.insert(group, name);
        }
        Ok(Self {
            scenes,
            groups,
            missing: raw
                .missing
                .into_iter()
                .map(|entry| MissingScene {
                    scene: entry.scene,
                    reason: entry.reason,
                })
                .collect(),
        })
    }

    /// Scene directory backing one scene group.
    pub fn scene_of(&self, group: u16) -> Option<&str> {
        self.groups.get(&group).map(String::as_str)
    }

    pub fn bundle(&self, group: u16) -> Option<&SceneBundleInfo> {
        self.scenes.get(self.scene_of(group)?)
    }

    pub fn groups(&self) -> impl Iterator<Item = u16> + '_ {
        self.groups.keys().copied()
    }

    pub fn missing(&self) -> &[MissingScene] {
        &self.missing
    }

    pub fn scene_count(&self) -> usize {
        self.scenes.len()
    }

    /// Decode one scene's triangles. `None` means the scene group has no
    /// exported bundle (missing archive mesh); callers keep their fallback.
    pub fn load(
        &self,
        root: &Path,
        group: u16,
    ) -> Result<Option<Arc<ArenaGeometry>>, SceneTriangleError> {
        let Some(bundle) = self.bundle(group) else {
            return Ok(None);
        };
        let bytes = std::fs::read(root.join(&bundle.file))?;
        let mut geometry = decode_bundle(&bytes, bundle)?;
        // A capture venue ships `<bundle>.nav` beside its `.sctb`. The bake is
        // per geometry, so every scene group that reuses the bundle (for
        // example 211/243) shares one route field. Scenes without the asset
        // keep the previous fixture/steering path.
        let nav_path = root.join(&bundle.file).with_extension("nav");
        if nav_path.is_file() {
            let navigation =
                crate::capture_navigation::CaptureNavigation::read(&std::fs::read(nav_path)?)?;
            geometry.attach_capture_navigation(navigation);
        }
        Ok(Some(Arc::new(geometry)))
    }
}

fn decode_bundle(
    bytes: &[u8],
    info: &SceneBundleInfo,
) -> Result<ArenaGeometry, SceneTriangleError> {
    if bytes.len() < HEADER_BYTES || &bytes[..4] != MAGIC {
        return Err(SceneTriangleError::Bundle("bad magic or truncated header"));
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().expect("four bytes"));
    if version != SCENE_TRIANGLE_FORMAT {
        return Err(SceneTriangleError::Bundle("unsupported bundle version"));
    }
    let vertices = u32::from_le_bytes(bytes[8..12].try_into().expect("four bytes"));
    let triangles = u32::from_le_bytes(bytes[12..16].try_into().expect("four bytes"));
    if vertices != info.vertices || triangles != info.triangles {
        return Err(SceneTriangleError::Bundle("index and bundle counts differ"));
    }
    let expected = HEADER_BYTES + vertices as usize * 12 + triangles as usize * 12;
    if bytes.len() != expected {
        return Err(SceneTriangleError::Bundle(
            "bundle length does not match counts",
        ));
    }
    let mut bounds = [[0.0f32; 3]; 2];
    for (axis, slot) in bounds[0].iter_mut().enumerate() {
        *slot = f32::from_le_bytes(
            bytes[16 + axis * 4..20 + axis * 4]
                .try_into()
                .expect("four bytes"),
        );
    }
    for (axis, slot) in bounds[1].iter_mut().enumerate() {
        *slot = f32::from_le_bytes(
            bytes[28 + axis * 4..32 + axis * 4]
                .try_into()
                .expect("four bytes"),
        );
    }
    let vertex_start = HEADER_BYTES;
    let mut points = Vec::with_capacity(vertices as usize);
    for index in 0..vertices as usize {
        let base = vertex_start + index * 12;
        points.push([
            f32::from_le_bytes(bytes[base..base + 4].try_into().expect("four bytes")),
            f32::from_le_bytes(bytes[base + 4..base + 8].try_into().expect("four bytes")),
            f32::from_le_bytes(bytes[base + 8..base + 12].try_into().expect("four bytes")),
        ]);
    }
    let index_start = vertex_start + vertices as usize * 12;
    let mut faces = Vec::with_capacity(triangles as usize);
    for index in 0..triangles as usize {
        let base = index_start + index * 12;
        faces.push([
            u32::from_le_bytes(bytes[base..base + 4].try_into().expect("four bytes")),
            u32::from_le_bytes(bytes[base + 4..base + 8].try_into().expect("four bytes")),
            u32::from_le_bytes(bytes[base + 8..base + 12].try_into().expect("four bytes")),
        ]);
    }
    ArenaGeometry::from_triangles(
        points,
        faces,
        KnownBounds {
            min: [
                bounds[0][0] - BOUNDS_PADDING,
                bounds[0][1] - BOUNDS_PADDING,
                bounds[0][2] - BOUNDS_PADDING,
            ],
            max: [
                bounds[1][0] + BOUNDS_PADDING,
                bounds[1][1] + BOUNDS_PADDING,
                bounds[1][2] + BOUNDS_PADDING,
            ],
        },
    )
    .map_err(SceneTriangleError::Geometry)
}

/// Per-scene lazy cache keyed by scene group.
///
/// A room acquires its scene when it is created and releases it when it is
/// dropped. The geometry is shared between rooms of the same scene and decoded
/// only once while at least one room holds it.
#[derive(Clone)]
pub struct SceneGeometryCache {
    index: Arc<SceneTriangleIndex>,
    root: PathBuf,
    loaded: BTreeMap<u16, (Arc<ArenaGeometry>, usize)>,
}

impl SceneGeometryCache {
    pub fn new(index: Arc<SceneTriangleIndex>, root: impl Into<PathBuf>) -> Self {
        Self {
            index,
            root: root.into(),
            loaded: BTreeMap::new(),
        }
    }

    pub fn index(&self) -> &SceneTriangleIndex {
        &self.index
    }

    pub fn acquire(
        &mut self,
        group: u16,
    ) -> Result<Option<Arc<ArenaGeometry>>, SceneTriangleError> {
        if let Some((geometry, rooms)) = self.loaded.get_mut(&group) {
            *rooms += 1;
            return Ok(Some(geometry.clone()));
        }
        let Some(geometry) = self.index.load(&self.root, group)? else {
            return Ok(None);
        };
        self.loaded.insert(group, (geometry.clone(), 1));
        Ok(Some(geometry))
    }

    pub fn release(&mut self, group: u16) {
        let drop_now = match self.loaded.get_mut(&group) {
            Some((_, rooms)) => {
                *rooms = rooms.saturating_sub(1);
                *rooms == 0
            }
            None => false,
        };
        if drop_now {
            self.loaded.remove(&group);
        }
    }

    pub fn resident(&self) -> usize {
        self.loaded.len()
    }

    pub fn room_refs(&self, group: u16) -> Option<usize> {
        self.loaded.get(&group).map(|(_, rooms)| *rooms)
    }
}

#[derive(Deserialize)]
struct RawIndex {
    format: u32,
    scenes: BTreeMap<String, RawScene>,
    groups: BTreeMap<String, String>,
    #[serde(default)]
    missing: Vec<RawMissing>,
}

#[derive(Deserialize)]
struct RawScene {
    file: String,
    bytes: u64,
    vertices: u32,
    triangles: u32,
    bounds: RawBounds,
}

#[derive(Deserialize)]
struct RawBounds {
    min: [f32; 3],
    max: [f32; 3],
}

#[derive(Deserialize)]
struct RawMissing {
    scene: String,
    reason: String,
}


