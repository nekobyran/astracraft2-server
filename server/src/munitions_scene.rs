//! [`SceneSweep`] adapter over scene triangles plus tank collider snapshots.
//!
//! Reviewed interfaces (read-only):
//!
//! - `arena_geometry::ArenaGeometry` exposes `line_of_sight` / `ground_under`
//!   but no hit point or normal, so a munition impact cannot be located from it.
//! - `scene_triangles` decodes a bundle into `vertices: [[f32; 3]]` plus
//!   `indices: [[u32; 3]]` with big-enough `KnownBounds` padding.
//! - `client_gameplay::ClientSnapshot` carries `pos` and a `rotation` quaternion.
//!
//! This module therefore takes the same triangle arrays through
//! [`TriangleScene::from_triangles`] and takes tanks as an explicit
//! [`TankColliders`] snapshot. It never reads `Room`, player state or any other
//! product type, and it does not invent ground or visibility: an unknown point
//! yields no hit.

use std::collections::HashMap;
use std::sync::Arc;

use crate::munitions::{Bounds, SceneSweep, SweepHit, SweepTarget, Vec3};

const EPSILON: f32 = 1.0e-6;
/// Native units per acceleration cell.
const CELL_SIZE: f32 = 40.0;
/// Triangles whose AABB covers more cells than this are kept in one list.
const MAX_CELLS_PER_TRIANGLE: usize = 64;
/// Upper bound for one segment traversal; longer segments are already outside
/// any playable domain and are reported by the engine's bounds check.
const MAX_TRAVERSED_CELLS: usize = 4096;

#[inline]
fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn scale(a: Vec3, factor: f32) -> Vec3 {
    [a[0] * factor, a[1] * factor, a[2] * factor]
}

#[inline]
fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn length(a: Vec3) -> f32 {
    dot(a, a).sqrt()
}

fn normalized(a: Vec3) -> Option<Vec3> {
    let len = length(a);
    (len > EPSILON && len.is_finite()).then(|| scale(a, 1.0 / len))
}

/// Rotate `v` by a unit quaternion, the same layout as `ClientSnapshot::rotation`.
fn rotate(quaternion: [f32; 4], v: Vec3) -> Vec3 {
    let [x, y, z, w] = quaternion;
    let axis = [x, y, z];
    let twice = scale(cross(axis, v), 2.0);
    add(add(v, scale(twice, w)), cross(axis, twice))
}

fn rotate_inverse(quaternion: [f32; 4], v: Vec3) -> Vec3 {
    let [x, y, z, w] = quaternion;
    rotate([-x, -y, -z, w], v)
}

pub(crate) fn vehicle_local_vector(rotation: [f32; 4], world: Vec3) -> Option<Vec3> {
    let norm = rotation
        .iter()
        .map(|value| value * value)
        .sum::<f32>()
        .sqrt();
    (norm.is_finite() && norm > f32::EPSILON)
        .then(|| rotate_inverse(rotation.map(|value| value / norm), world))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SceneError {
    EmptyMesh,
    NonFinite(&'static str),
    IndexOutOfRange(usize),
    InvalidDomain,
}

impl std::fmt::Display for SceneError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyMesh => formatter.write_str("scene mesh has no triangles"),
            Self::NonFinite(field) => write!(formatter, "{field} must be finite"),
            Self::IndexOutOfRange(index) => {
                write!(formatter, "triangle index {index} is out of range")
            }
            Self::InvalidDomain => formatter.write_str("query domain is empty or inverted"),
        }
    }
}

impl std::error::Error for SceneError {}

#[derive(Clone, Copy)]
struct Tri {
    a: Vec3,
    b: Vec3,
    c: Vec3,
    normal: Vec3,
}

impl Tri {
    fn new(a: Vec3, b: Vec3, c: Vec3) -> Self {
        let normal = normalized(cross(sub(b, a), sub(c, a))).unwrap_or([0.0, 1.0, 0.0]);
        Self { a, b, c, normal }
    }

    /// Two-sided segment/triangle test (Möller–Trumbore).
    fn hit(&self, from: Vec3, to: Vec3) -> Option<(f32, Vec3, Vec3)> {
        let direction = sub(to, from);
        let edge1 = sub(self.b, self.a);
        let edge2 = sub(self.c, self.a);
        let pvec = cross(direction, edge2);
        let determinant = dot(edge1, pvec);
        if determinant.abs() < 1.0e-9 {
            return None;
        }
        let inverse = 1.0 / determinant;
        let tvec = sub(from, self.a);
        let u = dot(tvec, pvec) * inverse;
        if !(-1.0e-5..=1.0 + 1.0e-5).contains(&u) {
            return None;
        }
        let qvec = cross(tvec, edge1);
        let v = dot(direction, qvec) * inverse;
        if v < -1.0e-5 || u + v > 1.0 + 1.0e-5 {
            return None;
        }
        let t = dot(edge2, qvec) * inverse;
        if !(0.0..=1.0).contains(&t) {
            return None;
        }
        let point = add(from, scale(direction, t));
        let normal = if dot(self.normal, direction) > 0.0 {
            scale(self.normal, -1.0)
        } else {
            self.normal
        };
        Some((t, point, normal))
    }

    fn bounds(&self) -> (Vec3, Vec3) {
        let min = [
            self.a[0].min(self.b[0]).min(self.c[0]),
            self.a[1].min(self.b[1]).min(self.c[1]),
            self.a[2].min(self.b[2]).min(self.c[2]),
        ];
        let max = [
            self.a[0].max(self.b[0]).max(self.c[0]),
            self.a[1].max(self.b[1]).max(self.c[1]),
            self.a[2].max(self.b[2]).max(self.c[2]),
        ];
        (min, max)
    }
}

type Cell = [i32; 3];

#[derive(Default)]
struct Grid {
    cells: HashMap<Cell, Vec<u32>>,
    /// Triangles too large for a cell list (floors, arena shells).
    large: Vec<u32>,
}

impl Grid {
    fn key(point: Vec3) -> Cell {
        [
            (point[0] / CELL_SIZE).floor() as i32,
            (point[1] / CELL_SIZE).floor() as i32,
            (point[2] / CELL_SIZE).floor() as i32,
        ]
    }

    fn insert(&mut self, index: u32, min: Vec3, max: Vec3) {
        let low = Self::key(min);
        let high = Self::key(max);
        let cells = (0..3)
            .map(|axis| (high[axis] - low[axis] + 1).max(1) as usize)
            .product::<usize>();
        if cells > MAX_CELLS_PER_TRIANGLE {
            self.large.push(index);
            return;
        }
        for x in low[0]..=high[0] {
            for y in low[1]..=high[1] {
                for z in low[2]..=high[2] {
                    self.cells.entry([x, y, z]).or_default().push(index);
                }
            }
        }
    }

    /// Amanatides–Woo traversal; visits every cell the segment passes through.
    fn traverse(&self, from: Vec3, to: Vec3, mut visit: impl FnMut(&[u32])) {
        let start = Self::key(from);
        let end = Self::key(to);
        let direction = sub(to, from);
        let mut cell = start;
        let mut step = [0i32; 3];
        let mut t_max = [f32::INFINITY; 3];
        let mut t_delta = [f32::INFINITY; 3];
        for axis in 0..3 {
            if direction[axis].abs() <= EPSILON {
                continue;
            }
            step[axis] = if direction[axis] > 0.0 { 1 } else { -1 };
            let boundary = (cell[axis] + i32::from(step[axis] > 0)) as f32 * CELL_SIZE;
            t_max[axis] = (boundary - from[axis]) / direction[axis];
            t_delta[axis] = CELL_SIZE / direction[axis].abs();
        }
        for _ in 0..MAX_TRAVERSED_CELLS {
            if let Some(indices) = self.cells.get(&cell) {
                visit(indices);
            }
            if cell == end {
                return;
            }
            let axis = (0..3)
                .min_by(|&left, &right| t_max[left].total_cmp(&t_max[right]))
                .unwrap_or(0);
            if !t_max[axis].is_finite() || t_max[axis] > 1.0 {
                return;
            }
            cell[axis] += step[axis];
            t_max[axis] += t_delta[axis];
        }
    }
}

/// Static scene mesh in native coordinates.
pub struct TriangleScene {
    triangles: Vec<Tri>,
    grid: Grid,
    domain: Bounds,
}

impl TriangleScene {
    /// Same input shape as `ArenaGeometry::from_triangles`.
    pub fn from_triangles(
        vertices: &[Vec3],
        indices: &[[u32; 3]],
        domain: Bounds,
    ) -> Result<Self, SceneError> {
        if indices.is_empty() {
            return Err(SceneError::EmptyMesh);
        }
        if vertices
            .iter()
            .any(|vertex| !vertex.iter().all(|value| value.is_finite()))
        {
            return Err(SceneError::NonFinite("vertices"));
        }
        if !domain
            .min
            .iter()
            .chain(domain.max.iter())
            .all(|value| value.is_finite())
            || (0..3).any(|axis| domain.min[axis] >= domain.max[axis])
        {
            return Err(SceneError::InvalidDomain);
        }
        let mut triangles = Vec::with_capacity(indices.len());
        let mut grid = Grid::default();
        for (index, triangle) in indices.iter().enumerate() {
            let point = |slot: u32| {
                vertices
                    .get(slot as usize)
                    .copied()
                    .ok_or(SceneError::IndexOutOfRange(index))
            };
            let tri = Tri::new(
                point(triangle[0])?,
                point(triangle[1])?,
                point(triangle[2])?,
            );
            let (min, max) = tri.bounds();
            grid.insert(index as u32, min, max);
            triangles.push(tri);
        }
        Ok(Self {
            triangles,
            grid,
            domain,
        })
    }

    pub fn domain(&self) -> Bounds {
        self.domain
    }

    /// Nearest mesh hit along `from -> to`.
    fn mesh_hit(&self, from: Vec3, to: Vec3) -> Option<SweepHit> {
        let segment = length(sub(to, from));
        let mut best: Option<SweepHit> = None;
        let mut consider = |index: u32| {
            let Some(triangle) = self.triangles.get(index as usize) else {
                return;
            };
            let Some((t, point, normal)) = triangle.hit(from, to) else {
                return;
            };
            let distance = t * segment;
            if best.as_ref().is_none_or(|hit| distance < hit.distance) {
                best = Some(SweepHit {
                    distance,
                    point,
                    normal,
                    target: None,
                });
            }
        };
        self.grid.traverse(from, to, |indices| {
            for &index in indices {
                consider(index);
            }
        });
        for &index in &self.grid.large {
            consider(index);
        }
        best
    }

    /// Highest mesh surface below `at` inside the query domain.
    fn ground(&self, at: Vec3) -> Option<f32> {
        if !at.iter().all(|value| value.is_finite()) || !self.domain.contains(at) {
            return None;
        }
        let floor = self.domain.min[1] - 1.0;
        let hit = self.mesh_hit(at, [at[0], floor, at[2]])?;
        Some(hit.point[1])
    }
}

impl SceneSweep for TriangleScene {
    fn sweep(&self, from: Vec3, to: Vec3) -> Option<SweepHit> {
        self.mesh_hit(from, to)
    }

    fn ground_height(&self, at: Vec3) -> Option<f32> {
        self.ground(at)
    }

    fn bounds(&self) -> Option<Bounds> {
        Some(self.domain)
    }
}

/// One box of a tank blueprint in world space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlockCollider {
    pub block: u64,
    pub center: Vec3,
    pub half_extents: Vec3,
}

/// Independent tank snapshot; the caller builds it from its own pose/blocks.
#[derive(Clone, Debug, PartialEq)]
pub struct TankColliders {
    pub player: u64,
    pub team: u32,
    pub position: Vec3,
    /// Unit quaternion, same layout as `ClientSnapshot::rotation`.
    pub rotation: [f32; 4],
    /// Block boxes whose centres are already in world space.
    pub blocks: Vec<BlockCollider>,
}

impl TankColliders {
    /// Build world-space boxes from blueprint-local centres and half extents.
    pub fn from_local(
        player: u64,
        team: u32,
        position: Vec3,
        rotation: [f32; 4],
        blocks: &[(u64, Vec3, Vec3)],
    ) -> Self {
        Self {
            player,
            team,
            position,
            rotation,
            blocks: blocks
                .iter()
                .map(|&(block, center, half_extents)| BlockCollider {
                    block,
                    center: add(position, rotate(rotation, center)),
                    half_extents,
                })
                .collect(),
        }
    }

    fn block_hit(&self, from: Vec3, to: Vec3) -> Option<(f32, Vec3, u64)> {
        let direction = sub(to, from);
        let mut best: Option<(f32, Vec3, u64)> = None;
        for block in &self.blocks {
            let local_from = rotate_inverse(self.rotation, sub(from, block.center));
            let local_to = rotate_inverse(self.rotation, sub(to, block.center));
            let local = sub(local_to, local_from);
            let mut enter = 0.0_f32;
            let mut exit = 1.0_f32;
            let mut axis_hit = 0;
            let mut sign = 1.0_f32;
            let mut clean = true;
            for axis in 0..3 {
                if local[axis].abs() <= EPSILON {
                    if local_from[axis].abs() > block.half_extents[axis] {
                        clean = false;
                        break;
                    }
                    continue;
                }
                let inverse = 1.0 / local[axis];
                let mut near = (-block.half_extents[axis] - local_from[axis]) * inverse;
                let mut far = (block.half_extents[axis] - local_from[axis]) * inverse;
                let mut near_sign = -1.0;
                if near > far {
                    std::mem::swap(&mut near, &mut far);
                    near_sign = 1.0;
                }
                if near > enter {
                    enter = near;
                    axis_hit = axis;
                    sign = near_sign;
                }
                exit = exit.min(far);
                if enter > exit {
                    clean = false;
                    break;
                }
            }
            if !clean || enter > 1.0 || exit < 0.0 {
                continue;
            }
            let t = enter.clamp(0.0, 1.0);
            let mut normal = [0.0; 3];
            normal[axis_hit] = sign;
            let normal = rotate(self.rotation, normal);
            let distance = t * length(direction);
            if best.is_none_or(|(current, _, _)| distance < current) {
                best = Some((distance, normal, block.block));
            }
        }
        best
    }

    fn distance_to(&self, point: Vec3) -> f32 {
        self.nearest_block_distance(point)
            .map_or_else(|| length(sub(self.position, point)), |(_, distance)| distance)
    }

    pub(crate) fn nearest_block_distance(&self, point: Vec3) -> Option<(u64, f32)> {
        self.blocks
            .iter()
            .map(|block| {
                let local = rotate_inverse(self.rotation, sub(point, block.center));
                let dx = (local[0].abs() - block.half_extents[0]).max(0.0);
                let dy = (local[1].abs() - block.half_extents[1]).max(0.0);
                let dz = (local[2].abs() - block.half_extents[2]).max(0.0);
                (block.block, (dx * dx + dy * dy + dz * dz).sqrt())
            })
            .min_by(|(a_hash, a), (b_hash, b)| a.total_cmp(b).then_with(|| a_hash.cmp(b_hash)))
    }
}

/// Composed scene: static mesh plus the current tank collider snapshot.
pub struct MunitionScene {
    triangles: Arc<TriangleScene>,
    tanks: Arc<Vec<TankColliders>>,
    /// The tank that fired the munitions this scene is stepped for. A
    /// projectile spawns inside its own barrel block, so without this the
    /// nearest hit is always the shooter's own hull and the round can never
    /// reach anything else.
    ignored: Option<u64>,
}

impl MunitionScene {
    pub fn new(triangles: TriangleScene) -> Self {
        Self {
            triangles: Arc::new(triangles),
            tanks: Arc::new(Vec::new()),
            ignored: None,
        }
    }

    /// Reuse a mesh that is already indexed for every shooter in a room.
    pub fn from_shared(triangles: Arc<TriangleScene>) -> Self {
        Self {
            triangles,
            tanks: Arc::new(Vec::new()),
            ignored: None,
        }
    }

    pub fn shared_mesh(&self) -> Arc<TriangleScene> {
        Arc::clone(&self.triangles)
    }

    pub fn set_tanks(&mut self, tanks: Vec<TankColliders>) {
        self.tanks = Arc::new(tanks);
    }

    /// Share one collider snapshot between several shooters.
    pub fn set_shared_tanks(&mut self, tanks: Arc<Vec<TankColliders>>) {
        self.tanks = tanks;
    }

    pub fn push_tank(&mut self, tank: TankColliders) {
        Arc::make_mut(&mut self.tanks).push(tank);
    }

    /// Exclude one tank from every query (the munitions' owner).
    pub fn ignore_player(&mut self, player: Option<u64>) {
        self.ignored = player;
    }
}

impl SceneSweep for MunitionScene {
    fn sweep(&self, from: Vec3, to: Vec3) -> Option<SweepHit> {
        let mut best = self.triangles.mesh_hit(from, to);
        for tank in self.tanks.iter() {
            if self.ignored == Some(tank.player) {
                continue;
            }
            let Some((distance, normal, block)) = tank.block_hit(from, to) else {
                continue;
            };
            if best.as_ref().is_some_and(|hit| hit.distance <= distance) {
                continue;
            }
            let ratio = if length(sub(to, from)) > EPSILON {
                distance / length(sub(to, from))
            } else {
                0.0
            };
            best = Some(SweepHit {
                distance,
                point: add(from, scale(sub(to, from), ratio)),
                normal,
                target: Some(SweepTarget {
                    player: tank.player,
                    team: tank.team,
                    block,
                }),
            });
        }
        best
    }

    fn ground_height(&self, at: Vec3) -> Option<f32> {
        self.triangles.ground(at)
    }

    fn bounds(&self) -> Option<Bounds> {
        Some(self.triangles.domain())
    }

    fn target_position(&self, player: u64) -> Option<Vec3> {
        if self.ignored == Some(player) {
            return None;
        }
        self.shooter_position(player)
    }

    fn shooter_position(&self, player: u64) -> Option<Vec3> {
        self.tanks
            .iter()
            .find(|tank| tank.player == player)
            .map(|tank| tank.position)
    }

    fn target_within(&self, at: Vec3, radius: f32) -> Option<SweepTarget> {
        self.tanks
            .iter()
            .filter(|tank| self.ignored != Some(tank.player) && tank.distance_to(at) <= radius)
            .min_by(|left, right| left.distance_to(at).total_cmp(&right.distance_to(at)))
            .map(|tank| SweepTarget {
                player: tank.player,
                team: tank.team,
                block: tank.blocks.first().map_or(0, |block| block.block),
            })
    }
}
