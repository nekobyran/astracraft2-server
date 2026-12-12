//! Offline-baked navigation for the 3v3 control venues.
//!
//! The bake walks the exported `game_3v3control` collision mesh once with the
//! same capsule and collision query the arena uses, then writes a compact
//! reverse-Dijkstra field per capture goal. The server only maps a position to
//! a cell and reads one direction; it never runs a search at runtime.
//!
//! Each cell centre is sampled once per layer and settled by the real capsule
//! query, so a stored node `y` is the standing capsule centre rather than a
//! raw ray hit. `walkable` sweeps both endpoints at the source centre height,
//! so the shared `STEP_HEIGHT` climb/landing policy owns uphill edges instead
//! of an upward probe that could never report `grounded`. `snap` matches the
//! grounded centre first and the raw spawn hull y as a fallback.
//!
//! The asset stores native scene coordinates only. It contains no original
//! resources; the collision mesh itself stays in the existing scene bundle.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fmt;

use crate::arena_geometry::{ArenaGeometry, CapsuleBody, MotionOptions, STEP_HEIGHT};
use crate::client_gameplay::ClientSnapshot;

const NAV_MAGIC: &[u8; 4] = b"CNV1";
const NAV_VERSION: u16 = 1;
const HEADER_BYTES: usize = 32;
const GOAL_COUNT: usize = 3;
/// cell(u32) + surface y(f32) + three (distance u16, next node u32).
const RECORD_BYTES: usize = 4 + 4 + GOAL_COUNT * 6;
const NO_NODE: u32 = u32::MAX;
const MAX_LAYERS: usize = 4;
const CAPSULE_RADIUS: f32 = 5.0;
const CAPSULE_HALF_HEIGHT: f32 = 2.0;
const CAPSULE_REST: f32 = CAPSULE_RADIUS + CAPSULE_HALF_HEIGHT;
/// Start the bake sweep just above a surface so a downward cast always lands.
const BAKE_LIFT: f32 = 1.0;
/// The real static capsule centre sits about this far above the surface
/// (spawn hull y is surface + 19.343, but the grounded body centre is ~7.5).
const GROUNDED_CENTER_CLEARANCE: f32 = 7.5;
/// A settled node may rest this far above its ray-sampled surface; this is
/// exactly the "max rise" a standing capsule shows on a ramp or a stair tread.
const MAX_NODE_RISE: f32 = 2.5;
/// A layer is probed from this height and dropped by the same distance.
const SETTLE_LIFT: f32 = STEP_HEIGHT + BAKE_LIFT;
/// Vertical difference between nodes that an edge may cross.
const MAX_STEP: f32 = STEP_HEIGHT;
const KIT_ARRIVAL_RADIUS: f32 = 12.0;
/// Coverage around the recovered tower. The exported mesh bounds include
/// distant scenery; this crop keeps only the playable control map.
const CROP_HALF_X: f32 = 200.0;
const CROP_HALF_Z: f32 = 220.0;
const CROP_Y_BELOW: f32 = 60.0;
const CROP_Y_ABOVE: f32 = 140.0;
const CELL_SIZE: f32 = 5.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureGoal {
    Tower,
    /// Left (0) / right (1) kit wing, matching `CaptureMap::repair_kits`.
    RepairKit(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptureStep {
    /// Next route point as the real standing capsule centre (`y` is the
    /// grounded body centre, not the surface it stands on).
    pub waypoint: [f32; 3],
    /// Remaining route length in scene units.
    pub distance: f32,
    pub arrived: bool,
}

#[derive(Debug)]
pub enum CaptureNavError {
    Io(std::io::Error),
    Geometry(crate::arena_geometry::GeometryError),
    Invalid(&'static str),
}

impl fmt::Display for CaptureNavError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "capture navigation I/O: {error}"),
            Self::Geometry(error) => write!(formatter, "capture navigation geometry: {error}"),
            Self::Invalid(reason) => {
                write!(formatter, "invalid capture navigation asset: {reason}")
            }
        }
    }
}

impl std::error::Error for CaptureNavError {}

impl From<std::io::Error> for CaptureNavError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<crate::arena_geometry::GeometryError> for CaptureNavError {
    fn from(error: crate::arena_geometry::GeometryError) -> Self {
        Self::Geometry(error)
    }
}

#[derive(Clone, Copy, Debug)]
struct GoalAnchor {
    position: [f32; 3],
    radius: f32,
    /// Real vertical range of the capture cylinder / kit interaction volume.
    vertical: f32,
}

#[derive(Clone, Copy, Debug)]
struct BakeLayout {
    origin: [f32; 2],
    cell: f32,
    cols: u32,
    rows: u32,
    y_min: f32,
    y_max: f32,
    probe_y: f32,
}

#[derive(Clone, Copy, Debug)]
struct BakeNode {
    x: f32,
    z: f32,
    /// Real standing capsule centre accepted by the original collision query.
    /// The ray-sampled surface is only the candidate height that produced it.
    y: f32,
    cell: u32,
}

/// Immutable per-scene navigation asset, shared through `Arc<ArenaGeometry>`.
pub struct CaptureNavigation {
    origin: [f32; 2],
    cell_size: f32,
    cols: u32,
    rows: u32,
    /// One start node index per cell; `len == cols * rows + 1`.
    cells: Vec<u32>,
    /// Packed node records in cell order.
    records: Vec<u8>,
}

impl CaptureNavigation {
    /// Bake one venue's routes from the same per-scene table used at runtime.
    pub fn bake(
        map: &crate::capture_maps::CaptureMap,
        geometry: &ArenaGeometry,
    ) -> Result<Self, CaptureNavError> {
        let tower = map.tower_position(Some(geometry));
        let layout = BakeLayout {
            origin: [tower[0] - CROP_HALF_X, tower[2] - CROP_HALF_Z],
            cell: CELL_SIZE,
            cols: (CROP_HALF_X * 2.0 / CELL_SIZE) as u32,
            rows: (CROP_HALF_Z * 2.0 / CELL_SIZE) as u32,
            y_min: tower[1] - CROP_Y_BELOW,
            y_max: tower[1] + CROP_Y_ABOVE,
            probe_y: tower[1] + CROP_Y_ABOVE + 5.0,
        };
        Self::bake_with(geometry, layout, &goal_anchors(map, geometry)?)
    }

    fn bake_with(
        geometry: &ArenaGeometry,
        layout: BakeLayout,
        goals: &[GoalAnchor; GOAL_COUNT],
    ) -> Result<Self, CaptureNavError> {
        let cells = layout.cols as usize * layout.rows as usize;
        // One column per cell centre. Every sampled layer is settled by the
        // real capsule query and the node stores that standing centre, so
        // snap/walkable compare equal quantities.
        let mut nodes = Vec::new();
        for row in 0..layout.rows {
            for col in 0..layout.cols {
                let cell = row as usize * layout.cols as usize + col as usize;
                let x = layout.origin[0] + (col as f32 + 0.5) * layout.cell;
                let z = layout.origin[1] + (row as f32 + 0.5) * layout.cell;
                let mut cursor = layout.probe_y;
                let mut layers = 0;
                while layers < MAX_LAYERS {
                    let Some(surface) = geometry.ground_under([x, cursor, z]) else {
                        break;
                    };
                    if surface < layout.y_min {
                        break;
                    }
                    if surface <= layout.y_max {
                        layers += 1;
                        if let Some(center) = settle_node(geometry, x, z, surface) {
                            let duplicate = nodes.iter().any(|node: &BakeNode| {
                                node.cell == cell as u32 && (node.y - center).abs() < 0.75
                            });
                            if !duplicate {
                                nodes.push(BakeNode {
                                    x,
                                    z,
                                    y: center,
                                    cell: cell as u32,
                                });
                            }
                        }
                    }
                    cursor = surface - 0.6;
                }
            }
        }
        if nodes.is_empty() {
            return Err(CaptureNavError::Invalid("no supported capture surface"));
        }
        let mut cell_starts = vec![0u32; cells + 1];
        let mut cursor = 0u32;
        for cell in 0..cells {
            cell_starts[cell] = cursor;
            while (cursor as usize) < nodes.len() && nodes[cursor as usize].cell == cell as u32 {
                cursor += 1;
            }
        }
        cell_starts[cells] = nodes.len() as u32;

        // Directed edges: every direction is validated by its own capsule
        // sweep. The reverse field therefore walks the real incoming graph.
        let mut incoming = vec![Vec::new(); nodes.len()];
        for row in 0..layout.rows {
            for col in 0..layout.cols {
                let cell = row as usize * layout.cols as usize + col as usize;
                for (dc, dr) in [(1u32, 0u32), (0, 1)] {
                    let nc = col + dc;
                    let nr = row + dr;
                    if nc >= layout.cols || nr >= layout.rows {
                        continue;
                    }
                    let neighbour = nr as usize * layout.cols as usize + nc as usize;
                    for a in cell_starts[cell]..cell_starts[cell + 1] {
                        for b in cell_starts[neighbour]..cell_starts[neighbour + 1] {
                            let from = nodes[a as usize];
                            let to = nodes[b as usize];
                            if (to.y - from.y).abs() > MAX_STEP {
                                continue;
                            }
                            if let Some(cost) = walkable(geometry, from, to) {
                                incoming[b as usize].push((a, cost));
                            }
                            if let Some(cost) = walkable(geometry, to, from) {
                                incoming[a as usize].push((b, cost));
                            }
                        }
                    }
                }
            }
        }

        let fields: Vec<_> = (0..GOAL_COUNT)
            .map(|goal| dijkstra(&nodes, &incoming, goals, goal))
            .collect();
        // Keep only the components connected to a capture goal. The crop
        // reaches the whole control map, but the playable island is the only
        // part the field needs; disconnected ring/pit nodes would only bloat
        // the asset and always return `None`.
        let keep: Vec<bool> = (0..nodes.len())
            .map(|index| fields.iter().any(|field| field.distance[index] != u32::MAX))
            .collect();
        let mut remap = vec![NO_NODE; nodes.len()];
        let mut kept = 0u32;
        for (index, keep) in keep.iter().enumerate() {
            if *keep {
                remap[index] = kept;
                kept += 1;
            }
        }
        if kept == 0 {
            return Err(CaptureNavError::Invalid("no route to a capture goal"));
        }
        let mut compact_cells = vec![0u32; cells + 1];
        let mut records = Vec::with_capacity(kept as usize * RECORD_BYTES);
        let mut written = 0u32;
        for cell in 0..cells {
            compact_cells[cell] = written;
            for index in cell_starts[cell]..cell_starts[cell + 1] {
                let index = index as usize;
                if !keep[index] {
                    continue;
                }
                let node = nodes[index];
                records.extend_from_slice(&node.cell.to_le_bytes());
                records.extend_from_slice(&node.y.to_le_bytes());
                for field in &fields {
                    let dist = field.distance[index];
                    records.extend_from_slice(
                        &(if dist == u32::MAX {
                            u16::MAX
                        } else {
                            ((dist as f32) / 1000.0).round().clamp(0.0, 65535.0) as u16
                        })
                        .to_le_bytes(),
                    );
                    let next = field.next[index];
                    records.extend_from_slice(
                        &(if next == NO_NODE {
                            NO_NODE
                        } else {
                            remap[next as usize]
                        })
                        .to_le_bytes(),
                    );
                }
                written += 1;
            }
        }
        compact_cells[cells] = written;

        Ok(Self {
            origin: layout.origin,
            cell_size: layout.cell,
            cols: layout.cols,
            rows: layout.rows,
            cells: compact_cells,
            records,
        })
    }

    pub fn step(&self, position: [f32; 3], goal: CaptureGoal) -> Option<CaptureStep> {
        let goal = match goal {
            CaptureGoal::Tower => 0,
            CaptureGoal::RepairKit(index) if index < GOAL_COUNT - 1 => index + 1,
            CaptureGoal::RepairKit(_) => return None,
        };
        if !position.iter().all(|value| value.is_finite()) {
            return None;
        }
        let node = self.snap(position)?;
        let (distance, next) = self.goal_record(node, goal);
        if distance == u16::MAX {
            return None;
        }
        if next == NO_NODE {
            return Some(CaptureStep {
                waypoint: self.node_position(node),
                distance: 0.0,
                arrived: true,
            });
        }
        let mut waypoint = next;
        // Bounded forward lookahead on a straight run. A 4-neighbour field
        // changes axis at every corner, so an identical direction cannot skip
        // one.
        let mut direction = unit(
            self.node_position(next)[0] - self.node_position(node)[0],
            self.node_position(next)[2] - self.node_position(node)[2],
        );
        for _ in 0..2 {
            let (_, following) = self.goal_record(waypoint, goal);
            if following == NO_NODE {
                break;
            }
            let current = self.node_position(waypoint);
            let ahead = self.node_position(following);
            let next_direction = unit(ahead[0] - current[0], ahead[2] - current[2]);
            if direction[0] * next_direction[0] + direction[1] * next_direction[1] < 0.99 {
                break;
            }
            direction = next_direction;
            waypoint = following;
        }
        Some(CaptureStep {
            waypoint: self.node_position(waypoint),
            distance: f32::from(distance),
            arrived: false,
        })
    }

    pub fn node_count(&self) -> usize {
        self.records.len() / RECORD_BYTES
    }

    pub fn cell_count(&self) -> usize {
        self.cols as usize * self.rows as usize
    }

    /// Number of nodes with a route to `goal`.
    pub fn reachable_nodes(&self, goal: CaptureGoal) -> usize {
        let goal = match goal {
            CaptureGoal::Tower => 0,
            CaptureGoal::RepairKit(index) if index < GOAL_COUNT - 1 => index + 1,
            CaptureGoal::RepairKit(_) => return 0,
        };
        (0..self.node_count())
            .filter(|node| self.goal_record(*node as u32, goal).0 != u16::MAX)
            .count()
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_BYTES + self.cells.len() * 4 + self.records.len());
        out.extend_from_slice(NAV_MAGIC);
        out.extend_from_slice(&NAV_VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&self.cell_size.to_le_bytes());
        out.extend_from_slice(&self.origin[0].to_le_bytes());
        out.extend_from_slice(&self.origin[1].to_le_bytes());
        out.extend_from_slice(&self.cols.to_le_bytes());
        out.extend_from_slice(&self.rows.to_le_bytes());
        out.extend_from_slice(&(self.node_count() as u32).to_le_bytes());
        for cell in &self.cells {
            out.extend_from_slice(&cell.to_le_bytes());
        }
        out.extend_from_slice(&self.records);
        out
    }

    pub fn read(bytes: &[u8]) -> Result<Self, CaptureNavError> {
        if bytes.len() < HEADER_BYTES || &bytes[..4] != NAV_MAGIC {
            return Err(CaptureNavError::Invalid("bad magic or truncated header"));
        }
        let version = u16::from_le_bytes(bytes[4..6].try_into().expect("two bytes"));
        if version != NAV_VERSION {
            return Err(CaptureNavError::Invalid("unsupported version"));
        }
        let cell_size = f32::from_le_bytes(bytes[8..12].try_into().expect("four bytes"));
        let origin = [
            f32::from_le_bytes(bytes[12..16].try_into().expect("four bytes")),
            f32::from_le_bytes(bytes[16..20].try_into().expect("four bytes")),
        ];
        let cols = u32::from_le_bytes(bytes[20..24].try_into().expect("four bytes"));
        let rows = u32::from_le_bytes(bytes[24..28].try_into().expect("four bytes"));
        let node_count = u32::from_le_bytes(bytes[28..32].try_into().expect("four bytes")) as usize;
        if !cell_size.is_finite()
            || cell_size <= 0.0
            || !origin.iter().all(|value| value.is_finite())
            || cols == 0
            || rows == 0
        {
            return Err(CaptureNavError::Invalid("invalid header fields"));
        }
        let cell_count = cols as usize * rows as usize;
        let cells_bytes = (cell_count + 1) * 4;
        let expected = HEADER_BYTES + cells_bytes + node_count * RECORD_BYTES;
        if bytes.len() != expected {
            return Err(CaptureNavError::Invalid("length does not match header"));
        }
        let mut cells = Vec::with_capacity(cell_count + 1);
        let mut cursor = HEADER_BYTES;
        for _ in 0..=cell_count {
            cells.push(u32::from_le_bytes(
                bytes[cursor..cursor + 4].try_into().expect("four bytes"),
            ));
            cursor += 4;
        }
        if cells[0] != 0
            || cells[cell_count] as usize != node_count
            || cells.windows(2).any(|pair| pair[0] > pair[1])
        {
            return Err(CaptureNavError::Invalid("cell offsets are not monotonic"));
        }
        let records = bytes[cursor..].to_vec();
        for node in 0..node_count {
            let base = node * RECORD_BYTES;
            if !f32::from_le_bytes(records[base + 4..base + 8].try_into().expect("four bytes"))
                .is_finite()
            {
                return Err(CaptureNavError::Invalid("non-finite surface height"));
            }
            for goal in 0..GOAL_COUNT {
                let next_at = base + 8 + goal * 6 + 2;
                let next = u32::from_le_bytes(
                    records[next_at..next_at + 4]
                        .try_into()
                        .expect("four bytes"),
                );
                if next != NO_NODE && next as usize >= node_count {
                    return Err(CaptureNavError::Invalid("next node is out of range"));
                }
            }
        }
        Ok(Self {
            origin,
            cell_size,
            cols,
            rows,
            cells,
            records,
        })
    }

    fn snap(&self, position: [f32; 3]) -> Option<u32> {
        let col = ((position[0] - self.origin[0]) / self.cell_size).floor();
        let row = ((position[2] - self.origin[1]) / self.cell_size).floor();
        if !col.is_finite() || !row.is_finite() {
            return None;
        }
        // Two rest conventions reach this entry point:
        //  * a grounded capsule: position[1] is already the standing centre;
        //  * the raw spawn hull: position[1] = surface + 19.343, while the
        //    body settles at surface + 7.5. Try both, matching centres.
        // Tight bands first for both conventions; the wide band is only a
        // fallback for a grounded pose on a slope/landing and must never let a
        // spawn hull match a node a full clearance below it.
        let expected_center = [
            (position[1], 6.0f32),
            (
                position[1] - (crate::world::TANK_REST_CLEARANCE - GROUNDED_CENTER_CLEARANCE),
                6.0,
            ),
            (position[1], 15.0),
        ];
        let planar_limit = (self.cell_size * 2.0).powi(2);
        for (center, tolerance) in expected_center {
            let mut best: Option<(u32, f32)> = None;
            for dr in -1i32..=1 {
                for dc in -1i32..=1 {
                    let col = col as i64 + i64::from(dc);
                    let row = row as i64 + i64::from(dr);
                    if col < 0 || row < 0 || col >= self.cols as i64 || row >= self.rows as i64 {
                        continue;
                    }
                    let cell = row as usize * self.cols as usize + col as usize;
                    for node in self.cells[cell]..self.cells[cell + 1] {
                        let point = self.node_position(node);
                        let dx = point[0] - position[0];
                        let dz = point[2] - position[2];
                        let planar2 = dx * dx + dz * dz;
                        if planar2 > planar_limit {
                            continue;
                        }
                        let dy = point[1] - center;
                        if dy.abs() > tolerance {
                            continue;
                        }
                        let score = planar2 + dy * dy * 4.0;
                        if best.is_none_or(|(_, current)| score < current) {
                            best = Some((node, score));
                        }
                    }
                }
            }
            if let Some((node, _)) = best {
                return Some(node);
            }
        }
        None
    }

    fn node_position(&self, node: u32) -> [f32; 3] {
        let base = node as usize * RECORD_BYTES;
        let cell = u32::from_le_bytes(self.records[base..base + 4].try_into().expect("four bytes"))
            as usize;
        let y = f32::from_le_bytes(
            self.records[base + 4..base + 8]
                .try_into()
                .expect("four bytes"),
        );
        let col = cell % self.cols as usize;
        let row = cell / self.cols as usize;
        [
            self.origin[0] + (col as f32 + 0.5) * self.cell_size,
            y,
            self.origin[1] + (row as f32 + 0.5) * self.cell_size,
        ]
    }

    fn goal_record(&self, node: u32, goal: usize) -> (u16, u32) {
        let base = node as usize * RECORD_BYTES + 8 + goal * 6;
        let distance =
            u16::from_le_bytes(self.records[base..base + 2].try_into().expect("two bytes"));
        let next = u32::from_le_bytes(
            self.records[base + 2..base + 6]
                .try_into()
                .expect("four bytes"),
        );
        (distance, next)
    }
}

fn unit(dx: f32, dz: f32) -> [f32; 2] {
    let length = (dx * dx + dz * dz).sqrt().max(0.001);
    [dx / length, dz / length]
}

/// One real static settle for a ray-sampled layer.
///
/// The capsule starts `SETTLE_LIFT` above its resting height and is dropped
/// with the same `resolve_motion` the arena uses. The accepted centre is the
/// node height that `snap`/`walkable` compare later. A start that begins
/// buried under a ramp or ceiling either fails to ground or stays far above
/// the sampled layer; `MAX_NODE_RISE` rejects both, so the old 1.0 hover band
/// (which deleted every ramp tread) is gone without accepting ray hits inside
/// geometry.
fn settle_node(geometry: &ArenaGeometry, x: f32, z: f32, surface: f32) -> Option<f32> {
    let body = CapsuleBody {
        radius: CAPSULE_RADIUS,
        half_height: CAPSULE_HALF_HEIGHT,
        center_offset_y: 0.0,
    };
    let pose = ClientSnapshot {
        frame_cnt: 0,
        pos: [x, surface + CAPSULE_REST + SETTLE_LIFT, z],
        rotation: [0.0, 0.0, 0.0, 1.0],
        velocity: [0.0; 3],
        angular_velocity: [0.0; 3],
        grounded: 0,
        in_contact: 0,
    };
    let options = MotionOptions {
        dt: 1.0 / 30.0,
        vertical_displacement: -SETTLE_LIFT,
        ground_probe: SETTLE_LIFT,
        skin: 0.5,
        min_ground_normal_y: 0.5,
    };
    let accepted = geometry
        .resolve_motion(body, &pose, &pose, options)
        .ok()??;
    if accepted.grounded == 0
        || (accepted.pos[0] - x).abs() > 0.75
        || (accepted.pos[2] - z).abs() > 0.75
    {
        return None;
    }
    let rise = accepted.pos[1] - (surface + CAPSULE_REST);
    (rise.is_finite() && (-1.0..=MAX_NODE_RISE).contains(&rise)).then_some(accepted.pos[1])
}

fn walkable(geometry: &ArenaGeometry, from: BakeNode, to: BakeNode) -> Option<u32> {
    let body = CapsuleBody {
        radius: CAPSULE_RADIUS,
        half_height: CAPSULE_HALF_HEIGHT,
        center_offset_y: 0.0,
    };
    // Unified source-height sweep: both endpoints use the source's standing
    // centre, so `vertical` inside resolve_motion is always `-BAKE_LIFT`.
    // That removes the old `vertical > 0` upward-probe branch (grounded was
    // permanently 0 on any uphill of more than one unit) and lets the original
    // STEP_HEIGHT lift/support/drop policy own the climb. A step too tall for
    // that policy stays blocked instead of teleporting into the terrain.
    let sweep = from.y + BAKE_LIFT;
    let snapshot = |node: BakeNode| ClientSnapshot {
        frame_cnt: 0,
        pos: [node.x, sweep, node.z],
        rotation: [0.0, 0.0, 0.0, 1.0],
        velocity: [0.0; 3],
        angular_velocity: [0.0; 3],
        grounded: 1,
        in_contact: 1,
    };
    let options = MotionOptions {
        dt: 1.0 / 30.0,
        vertical_displacement: -BAKE_LIFT,
        ground_probe: MAX_STEP + BAKE_LIFT,
        skin: 0.5,
        min_ground_normal_y: 0.5,
    };
    let accepted = geometry
        .resolve_motion(body, &snapshot(from), &snapshot(to), options)
        .ok()??;
    if accepted.grounded == 0
        || (accepted.pos[0] - to.x).abs() > 1.5
        || (accepted.pos[2] - to.z).abs() > 1.5
        || (accepted.pos[1] - to.y).abs() > MAX_NODE_RISE
    {
        return None;
    }
    let distance =
        ((to.x - from.x).powi(2) + (to.y - from.y).powi(2) + (to.z - from.z).powi(2)).sqrt();
    Some((distance * 1000.0).round().max(1.0) as u32)
}

struct Field {
    distance: Vec<u32>,
    next: Vec<u32>,
}

fn dijkstra(
    nodes: &[BakeNode],
    edges: &[Vec<(u32, u32)>],
    goals: &[GoalAnchor; GOAL_COUNT],
    goal: usize,
) -> Field {
    let mut distance = vec![u32::MAX; nodes.len()];
    let mut next = vec![NO_NODE; nodes.len()];
    let mut heap = BinaryHeap::new();
    for (index, node) in nodes.iter().enumerate() {
        if reached(node, goals[goal]) {
            distance[index] = 0;
            heap.push(Reverse((0u32, index as u32)));
        }
    }
    while let Some(Reverse((cost, node))) = heap.pop() {
        if cost > distance[node as usize] {
            continue;
        }
        for &(neighbour, weight) in &edges[node as usize] {
            let Some(candidate) = cost.checked_add(weight) else {
                continue;
            };
            if candidate < distance[neighbour as usize] {
                distance[neighbour as usize] = candidate;
                next[neighbour as usize] = node;
                heap.push(Reverse((candidate, neighbour)));
            }
        }
    }
    Field { distance, next }
}

fn reached(node: &BakeNode, goal: GoalAnchor) -> bool {
    let planar = ((node.x - goal.position[0]).powi(2) + (node.z - goal.position[2]).powi(2)).sqrt();
    if planar > goal.radius {
        return false;
    }
    // Nodes store the standing capsule centre; goal anchors keep the
    // recovered surface height (tower cylinder / kit ground + 1).
    let surface = node.y - GROUNDED_CENTER_CLEARANCE;
    (surface - goal.position[1]).abs() <= goal.vertical
}

fn goal_anchors(
    map: &crate::capture_maps::CaptureMap,
    geometry: &ArenaGeometry,
) -> Result<[GoalAnchor; GOAL_COUNT], CaptureNavError> {
    let mut goals = [GoalAnchor {
        position: map.tower_position(Some(geometry)),
        radius: map.tower_radius,
        vertical: map.vertical_tolerance,
    }; GOAL_COUNT];
    for index in 0..GOAL_COUNT - 1 {
        let Some(position) = map.repair_kit_position(index, Some(geometry)) else {
            return Err(CaptureNavError::Invalid("missing repair kit position"));
        };
        goals[index + 1] = GoalAnchor {
            position,
            radius: KIT_ARRIVAL_RADIUS,
            vertical: map.vertical_tolerance,
        };
    }
    Ok(goals)
}


