//! Private-server collision queries over original model triangles in native
//! scene coordinates. This is a private collision policy, not a recovered
//! interpretation of native Flag/ModelFlag or the original physics engine.
//!
//! The caller supplies the known query domain, sight positions, upright
//! capsule dimensions and motion inputs. Missing domains or bodies remain
//! unknown; the adapter must not manufacture visibility or supporting ground.
//!
//! Queries reuse Parry 0.31.1 (Apache-2.0), https://github.com/dimforge/parry:
//! its triangle-mesh BVH, RayCast and linear capsule shape cast. The upright
//! capsule is an explicit private-server body proxy, not an original tank
//! collider. Horizontal movement stops at obstacles; this layer invents no
//! gravity, jet force or native Flag interpretation. Steps no higher than
//! `STEP_HEIGHT` are climbed by the private policy below; taller obstacles
//! keep blocking, and every climbed step must have a real supporting surface.

use std::collections::BTreeMap;
use std::fmt;

use parry3d_f64::math::{Pose, Vector};
use parry3d_f64::query::{
    Ray, RayCast, ShapeCastHit, ShapeCastOptions, ShapeCastStatus, Unsupported, cast_shapes,
};
use parry3d_f64::shape::{Ball, Capsule, Cuboid, TriMesh, TriMeshBuilderError};
use serde::Deserialize;

use crate::arena_bots::BotWorld;
use crate::capture_navigation::CaptureNavigation;

pub(crate) fn checked_ray_normal(normal: [f32; 3]) -> Option<[f32; 3]> {
    let length_sq = normal.iter().map(|axis| axis * axis).sum::<f32>();
    (length_sq.is_finite() && length_sq > f32::EPSILON).then_some(normal)
}
use crate::client_gameplay::ClientSnapshot;

/// Private step policy in native units: a blocked horizontal sweep is retried
/// from a body lifted by this distance, and the lift is accepted only when the
/// landing point has a supporting surface within the same distance. This is
/// not a recovered native step height.
pub(crate) const STEP_HEIGHT: f32 = 5.0;
/// The lifted sweep must clear at least this much more of the same request.
const STEP_ADVANCE: f32 = 0.05;

/// Explicitly known native-space query region. Mesh bounds alone do not prove
/// coverage, especially for a thin floor or a collection with missing models.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KnownBounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl KnownBounds {
    fn contains(&self, point: [f32; 3]) -> bool {
        (0..3).all(|axis| self.min[axis] <= point[axis] && point[axis] <= self.max[axis])
    }

    fn contains_capsule(&self, position: [f32; 3], capsule: CapsuleBody) -> bool {
        let center_y = position[1] + capsule.center_offset_y;
        let extent_y = capsule.half_height + capsule.radius;
        self.contains([
            position[0] - capsule.radius,
            center_y - extent_y,
            position[2] - capsule.radius,
        ]) && self.contains([
            position[0] + capsule.radius,
            center_y + extent_y,
            position[2] + capsule.radius,
        ])
    }
}

/// Caller-selected upright capsule in native scene units. `half_height` is
/// half the central segment length; the full height is twice (half_height +
/// radius). This shape is invariant under the actor's yaw rotation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CapsuleBody {
    pub radius: f32,
    pub half_height: f32,
    pub center_offset_y: f32,
}

/// Explicit per-tick motion policy. The caller supplies positive `dt`,
/// nonnegative skin/probe distances and the minimum upward support normal.
/// Additional vertical displacement comes from the caller's real force or
/// gravity integration; this query layer does not choose an acceleration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionOptions {
    pub dt: f32,
    pub vertical_displacement: f32,
    pub ground_probe: f32,
    pub skin: f32,
    pub min_ground_normal_y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BotGeometryBody {
    pub capsule: CapsuleBody,
    pub motion: MotionOptions,
}

/// World-axis bounds of the occupied blueprint grid relative to the tank origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CollisionBounds {
    pub center: [f32; 3],
    pub half_extents: [f32; 3],
}

/// Build an oriented grid envelope from live block anchors and the recovered
/// BLOCK_SIZE=10. Special models can extend beyond their anchor cell.
pub fn blueprint_collision_bounds(
    plan: &crate::trial_messages::BlueprintData,
    rotation: [f32; 4],
) -> CollisionBounds {
    let [x, y, z, w] = rotation;
    let m = [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - z * w),
            2.0 * (x * z + y * w),
        ],
        [
            2.0 * (x * y + z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - x * w),
        ],
        [
            2.0 * (x * z - y * w),
            2.0 * (y * z + x * w),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ];
    let half = m.map(|row| 5.0 * row.into_iter().map(f32::abs).sum::<f32>());
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for block in &plan.plan {
        if let Ok(grid) = <[i16; 3]>::try_from(block.position.as_slice()) {
            let local = grid.map(|v| f32::from(v) * 10.0);
            for axis in 0..3 {
                let center = (0..3).map(|i| m[axis][i] * local[i]).sum::<f32>();
                min[axis] = min[axis].min(center - half[axis]);
                max[axis] = max[axis].max(center + half[axis]);
            }
        }
    }
    CollisionBounds {
        center: std::array::from_fn(|i| (min[i] + max[i]) * 0.5),
        half_extents: std::array::from_fn(|i| (max[i] - min[i]) * 0.5),
    }
}

/// A live tank's grid envelope and current authoritative position.
#[derive(Clone, Copy, Debug)]
pub struct MovingTankBody {
    pub position: [f32; 3],
    pub bounds: CollisionBounds,
}

/// Sweep a bot's accepted map movement against the other living tanks.
pub fn resolve_tank_contacts(
    actor: u64,
    body: CollisionBounds,
    from: &ClientSnapshot,
    accepted: &mut ClientSnapshot,
    others: &BTreeMap<u64, MovingTankBody>,
    dt: f32,
) -> bool {
    let movement = Vector::new(
        f64::from(accepted.pos[0] - from.pos[0]),
        f64::from(accepted.pos[1] - from.pos[1]),
        f64::from(accepted.pos[2] - from.pos[2]),
    );
    if movement.length_squared() == 0.0 {
        return false;
    }
    let own_shape = Cuboid::new(Vector::new(
        f64::from(body.half_extents[0]),
        f64::from(body.half_extents[1]),
        f64::from(body.half_extents[2]),
    ));
    let own_center = [body.center[0], body.center[1], body.center[2]];
    let sweep = |origin: [f32; 3], movement: Vector| {
        let pose = Pose::translation(
            f64::from(origin[0] + own_center[0]),
            f64::from(origin[1] + own_center[1]),
            f64::from(origin[2] + own_center[2]),
        );
        let mut travel = 1.0_f64;
        let mut normal = None;
        for (&guid, other) in others {
            if guid == actor {
                continue;
            }
            let shape = Cuboid::new(Vector::new(
                f64::from(other.bounds.half_extents[0]),
                f64::from(other.bounds.half_extents[1]),
                f64::from(other.bounds.half_extents[2]),
            ));
            let pose_other = Pose::translation(
                f64::from(other.position[0] + other.bounds.center[0]),
                f64::from(other.position[1] + other.bounds.center[1]),
                f64::from(other.position[2] + other.bounds.center[2]),
            );
            let hit = cast_shapes(
                &pose_other,
                Vector::ZERO,
                &shape,
                &pose,
                movement,
                &own_shape,
                ShapeCastOptions {
                    max_time_of_impact: travel,
                    target_distance: 0.0,
                    stop_at_penetration: false,
                    compute_impact_geometry_on_penetration: true,
                },
            );
            if let Ok(Some(hit)) = hit
                && hit.time_of_impact < travel
            {
                travel = hit.time_of_impact;
                normal = Some(hit.normal1);
            }
        }
        (travel, normal)
    };
    let (travel, normal) = sweep(from.pos, movement);
    if travel >= 1.0 {
        return false;
    }
    // Hard tanks still stop translation into each other, but the remaining
    // horizontal step is projected onto the contact plane and re-swept. Two
    // robots converging on the same tower no longer freeze nose-to-nose.
    // Vertical follows the first sweep's TOI, so a hop cannot pass through a
    // hull even when the horizontal component is partly slid.
    let blocked_y = from.pos[1] + (accepted.pos[1] - from.pos[1]) * travel as f32;
    let blocked = [
        from.pos[0] + (accepted.pos[0] - from.pos[0]) * travel as f32,
        blocked_y,
        from.pos[2] + (accepted.pos[2] - from.pos[2]) * travel as f32,
    ];
    let remaining = Vector::new(
        f64::from(accepted.pos[0] - blocked[0]),
        0.0,
        f64::from(accepted.pos[2] - blocked[2]),
    );
    let mut slid = blocked;
    if let Some(normal) = normal {
        let normal = [normal.x, 0.0, normal.z];
        let length = (normal[0] * normal[0] + normal[2] * normal[2]).sqrt();
        if length > 1e-6 {
            let normal = [normal[0] / length, 0.0, normal[2] / length];
            let into = remaining.x * normal[0] + remaining.z * normal[2];
            let tangent = Vector::new(
                remaining.x - normal[0] * into,
                0.0,
                remaining.z - normal[2] * into,
            );
            if tangent.length_squared() > 1e-8 {
                let origin = [
                    blocked[0] + normal[0] as f32 * 0.05,
                    blocked_y,
                    blocked[2] + normal[2] as f32 * 0.05,
                ];
                let (slide, _) = sweep(origin, tangent);
                // Sweep and final pose share one outward-shifted origin, so
                // the slide can never end inside the other hull.
                slid[0] = origin[0] + tangent.x as f32 * slide as f32;
                slid[2] = origin[2] + tangent.z as f32 * slide as f32;
            }
        } else if remaining.length_squared() > 1e-8 {
            // Head-on vertical contact leaves the whole horizontal step tangential.
            let (slide, _) = sweep(blocked, remaining);
            slid[0] += (remaining.x * slide) as f32;
            slid[2] += (remaining.z * slide) as f32;
        }
    }
    accepted.pos[0] = slid[0];
    accepted.pos[1] = slid[1];
    accepted.pos[2] = slid[2];
    accepted.velocity[0] = (accepted.pos[0] - from.pos[0]) / dt;
    accepted.velocity[1] = (accepted.pos[1] - from.pos[1]) / dt;
    accepted.velocity[2] = (accepted.pos[2] - from.pos[2]) / dt;
    accepted.in_contact = 1;
    true
}

#[derive(Deserialize)]
enum NativeCoordinates {
    #[serde(rename = "native_xyz")]
    Native,
}

#[derive(Deserialize)]
enum CollisionPolicy {
    #[serde(rename = "private_server_model_triangles")]
    ModelTriangles,
}

#[derive(Deserialize)]
struct NativeBundle {
    #[serde(rename = "coordinateSystem")]
    _coordinates: NativeCoordinates,
    #[serde(rename = "policy")]
    _policy: CollisionPolicy,
    vertices: Vec<[f32; 3]>,
    indices: Vec<[u32; 3]>,
}

#[derive(Debug)]
pub enum GeometryError {
    Json(serde_json::Error),
    InvalidMeshData,
    Mesh(TriMeshBuilderError),
    Unsupported(Unsupported),
    ShapeCastFailed,
}

impl fmt::Display for GeometryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Json(_) => "invalid native geometry bundle",
            Self::InvalidMeshData => "nonfinite vertex or out-of-range triangle index",
            Self::Mesh(_) => "native triangle mesh could not be built",
            Self::Unsupported(_) => "unsupported collision query",
            Self::ShapeCastFailed => "collision query did not converge",
        })
    }
}

impl std::error::Error for GeometryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Json(error) => Some(error),
            Self::Mesh(error) => Some(error),
            Self::Unsupported(error) => Some(error),
            _ => None,
        }
    }
}

/// A static native-space mesh with Parry's own acceleration structure.
pub struct ArenaGeometry {
    mesh: TriMesh,
    known: KnownBounds,
    /// The construction input, kept as typed `f32` arrays so a scene adapter
    /// can borrow the mesh instead of re-converting Parry's `f64` copy.
    source_vertices: Vec<[f32; 3]>,
    source_indices: Vec<[u32; 3]>,
    /// Optional offline-baked capture route field for scene groups 211/243.
    capture_navigation: Option<CaptureNavigation>,
}

/// Outcome of a finite first-hit query.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RaySample {
    /// First scene triangle along the ray, in native coordinates.
    Hit { point: [f32; 3], distance: f32 },
    /// Nothing inside the exported domain was hit within the requested range.
    Clear,
    /// The question cannot be answered: non-finite input, an unusable
    /// direction or a start point outside the exported query region.
    OutsideDomain,
}

impl ArenaGeometry {
    /// Build the mesh from triangles that were already decoded from a scene
    /// bundle. Validation matches the JSON loader so a truncated or
    /// out-of-range file is rejected instead of silently mis-placed.
    pub fn from_triangles(
        vertices: Vec<[f32; 3]>,
        indices: Vec<[u32; 3]>,
        known: KnownBounds,
    ) -> Result<Self, GeometryError> {
        if vertices.iter().flatten().any(|value| !value.is_finite())
            || indices
                .iter()
                .flatten()
                .any(|&index| index as usize >= vertices.len())
        {
            return Err(GeometryError::InvalidMeshData);
        }
        let mesh_vertices = vertices
            .iter()
            .map(|point| {
                Vector::new(
                    f64::from(point[0]),
                    f64::from(point[1]),
                    f64::from(point[2]),
                )
            })
            .collect();
        let mesh = TriMesh::new(mesh_vertices, indices.clone()).map_err(GeometryError::Mesh)?;
        Ok(Self {
            mesh,
            known,
            source_vertices: vertices,
            source_indices: indices,
            capture_navigation: None,
        })
    }

    /// Load an external local bundle once. Original geometry remains outside
    /// the executable; source metadata is retained in the bundle on disk.
    pub fn from_bundle(bytes: &[u8], known: KnownBounds) -> Result<Self, GeometryError> {
        let bundle: NativeBundle = serde_json::from_slice(bytes).map_err(GeometryError::Json)?;
        if bundle
            .vertices
            .iter()
            .flatten()
            .any(|value| !value.is_finite())
            || bundle
                .indices
                .iter()
                .flatten()
                .any(|&index| index as usize >= bundle.vertices.len())
        {
            return Err(GeometryError::InvalidMeshData);
        }
        let mesh_vertices = bundle
            .vertices
            .iter()
            .map(|point| {
                Vector::new(
                    f64::from(point[0]),
                    f64::from(point[1]),
                    f64::from(point[2]),
                )
            })
            .collect();
        let mesh =
            TriMesh::new(mesh_vertices, bundle.indices.clone()).map_err(GeometryError::Mesh)?;
        Ok(Self {
            mesh,
            known,
            source_vertices: bundle.vertices,
            source_indices: bundle.indices,
            capture_navigation: None,
        })
    }

    /// Offline-baked reverse-Dijkstra field for the 3v3 control map. `None`
    /// keeps every other scene on the previous steering policy.
    pub fn capture_navigation(&self) -> Option<&CaptureNavigation> {
        self.capture_navigation.as_ref()
    }

    pub(crate) fn attach_capture_navigation(&mut self, navigation: CaptureNavigation) {
        self.capture_navigation = Some(navigation);
    }

    /// Borrowed triangle arrays the mesh was built from, in native coordinates.
    ///
    /// `line_of_sight` only answers yes/no, so a munition impact point cannot
    /// be located from it. This accessor hands the same construction input to
    /// `munitions_scene::TriangleScene` without copying it, and without
    /// approximating the room with boxes or a plane.
    pub fn triangle_slices(&self) -> (&[[f32; 3]], &[[u32; 3]]) {
        (&self.source_vertices, &self.source_indices)
    }

    /// The explicitly known query region supplied when the mesh was built.
    pub fn known_bounds(&self) -> KnownBounds {
        self.known
    }

    /// Visibility of a finite segment. The direction is the complete segment
    /// displacement and time-of-impact is limited to 1, without a unit change.
    pub fn line_of_sight(&self, from: [f32; 3], to: [f32; 3]) -> Option<bool> {
        if !self.known.contains(from) || !self.known.contains(to) {
            return None;
        }
        let start = Vector::new(f64::from(from[0]), f64::from(from[1]), f64::from(from[2]));
        let end = Vector::new(f64::from(to[0]), f64::from(to[1]), f64::from(to[2]));
        let ray = Ray::new(start, end - start);
        Some(self.mesh.cast_local_ray(&ray, 1.0, true).is_none())
    }

    /// Clear travel for a ball swept along a unit direction. An unknown scene
    /// region or a failed shape cast cannot be used to place a flame hit.
    pub(crate) fn sphere_cast_distance(
        &self,
        origin: [f32; 3],
        direction: [f32; 3],
        distance: f32,
        radius: f32,
    ) -> Option<f32> {
        let end = std::array::from_fn(|axis| origin[axis] + direction[axis] * distance);
        if !self.known.contains(origin) || !self.known.contains(end) {
            return None;
        }
        let [x, y, z] = origin.map(f64::from);
        let [dx, dy, dz] = direction.map(f64::from);
        let hit = cast_shapes(
            &Pose::IDENTITY,
            Vector::ZERO,
            &self.mesh,
            &Pose::translation(x, y, z),
            Vector::new(dx, dy, dz),
            &Ball::new(f64::from(radius)),
            ShapeCastOptions {
                max_time_of_impact: f64::from(distance),
                stop_at_penetration: false,
                ..ShapeCastOptions::default()
            },
        )
        .ok()?;
        match hit {
            None => Some(distance),
            Some(hit)
                if matches!(
                    hit.status,
                    ShapeCastStatus::Failed | ShapeCastStatus::OutOfIterations
                ) =>
            {
                None
            }
            Some(hit) => Some(hit.time_of_impact as f32),
        }
    }

    /// Highest model surface directly under `from`, in native units.
    ///
    /// The ray stops at the exported domain floor, so a spawn pose that sits
    /// far above the map (an editor/camera entrance point) still finds the
    /// playable surface. `None` means the point is outside the exported region
    /// or nothing is below it: callers must keep their own height rather than
    /// invent a floor.
    pub fn ground_under(&self, from: [f32; 3]) -> Option<f32> {
        if !from.iter().all(|value| value.is_finite()) || !self.known.contains(from) {
            return None;
        }
        let drop = f64::from(from[1]) - f64::from(self.known.min[1]);
        if !drop.is_finite() || drop <= 0.0 {
            return None;
        }
        let start = Vector::new(f64::from(from[0]), f64::from(from[1]), f64::from(from[2]));
        let ray = Ray::new(start, Vector::new(0.0, -1.0, 0.0));
        let toi = self.mesh.cast_local_ray(&ray, drop, true)?;
        let surface = from[1] - toi as f32;
        surface.is_finite().then_some(surface)
    }

    /// First scene surface along a finite ray, used to place a munition that
    /// the native client anchored to its own muzzle barrel. `Clear` reports a
    /// ray that the exported mesh does not obstruct, so the caller decides
    /// where the projectile stops; `OutsideDomain` never becomes a guess.
    pub fn raycast(&self, from: [f32; 3], direction: [f32; 3], max_distance: f32) -> RaySample {
        self.raycast_scene(from, direction, max_distance, false).0
    }

    pub(crate) fn raycast_with_normal(
        &self,
        from: [f32; 3],
        direction: [f32; 3],
        max_distance: f32,
    ) -> (RaySample, Option<[f32; 3]>) {
        self.raycast_scene(from, direction, max_distance, true)
    }

    fn raycast_scene(
        &self,
        from: [f32; 3],
        direction: [f32; 3],
        max_distance: f32,
        include_normal: bool,
    ) -> (RaySample, Option<[f32; 3]>) {
        if !from
            .iter()
            .chain(direction.iter())
            .all(|value| value.is_finite())
            || !max_distance.is_finite()
            || max_distance <= 0.0
            || !self.known.contains(from)
        {
            return (RaySample::OutsideDomain, None);
        }
        let length = direction
            .iter()
            .map(|value| value * value)
            .sum::<f32>()
            .sqrt();
        if !length.is_finite() || length < 1e-4 {
            return (RaySample::OutsideDomain, None);
        }
        let unit = direction.map(|value| value / length);
        let start = Vector::new(f64::from(from[0]), f64::from(from[1]), f64::from(from[2]));
        let ray = Ray::new(
            start,
            Vector::new(f64::from(unit[0]), f64::from(unit[1]), f64::from(unit[2])),
        );
        let (toi, normal) = if include_normal {
            let Some(hit) = self.mesh.cast_local_ray_and_get_normal(&ray, f64::from(max_distance), true) else {
                return (RaySample::Clear, None);
            };
            let normal = [hit.normal.x as f32, hit.normal.y as f32, hit.normal.z as f32];
            let normal = (hit.time_of_impact > 0.0).then(|| checked_ray_normal(normal)).flatten();
            (hit.time_of_impact, normal)
        } else {
            let Some(toi) = self.mesh.cast_local_ray(&ray, f64::from(max_distance), true) else {
                return (RaySample::Clear, None);
            };
            (toi, None)
        };
        let distance = toi as f32;
        if !distance.is_finite() {
            return (RaySample::OutsideDomain, None);
        }
        (RaySample::Hit {
            point: std::array::from_fn(|axis| from[axis] + unit[axis] * distance),
            distance,
        }, normal)
    }

    /// Highest surface within `max_drop` below `from`, used for leg foot
    /// probes. Unlike `ground_under`, the ray budget is bounded by the leg's
    /// own reach: a foot above the island edge must report air instead of
    /// snapping to the pit floor. `None` means no surface in that range.
    pub fn support_below(&self, from: [f32; 3], max_drop: f32) -> Option<f32> {
        if !from.iter().all(|value| value.is_finite())
            || !max_drop.is_finite()
            || max_drop <= 0.0
            || !self.known.contains(from)
        {
            return None;
        }
        let start = Vector::new(f64::from(from[0]), f64::from(from[1]), f64::from(from[2]));
        let ray = Ray::new(start, Vector::new(0.0, -1.0, 0.0));
        // A foot at full extension is a contact, not air. Parry treats the
        // maximum TOI as a finite segment, so include the endpoint while
        // keeping the tolerance proportional and numerical rather than a
        // gameplay reach extension.
        let ray_length = f64::from(max_drop) * (1.0 + 1e-6) + 1e-6;
        let toi = self.mesh.cast_local_ray(&ray, ray_length, true)?;
        let surface = from[1] - toi as f32;
        surface.is_finite().then_some(surface)
    }

    /// A tank-contact slide can move an accepted pose away from the surface
    /// that produced its scene `grounded` flag. Re-run the same capsule ground
    /// query at the final pose so collision resolution cannot carry support
    /// from a position the tank no longer occupies. An unavailable query is
    /// not evidence of support and clears a stale flag.
    pub fn revalidate_ground(
        &self,
        body: CapsuleBody,
        snapshot: &mut ClientSnapshot,
        options: MotionOptions,
    ) -> Result<bool, GeometryError> {
        if snapshot.grounded == 0 || options.ground_probe <= 0.0 {
            return Ok(false);
        }
        if !self.known.contains_capsule(snapshot.pos, body) {
            snapshot.grounded = 0;
            return Ok(false);
        }
        let capsule = Capsule::new_y(f64::from(body.half_height), f64::from(body.radius));
        let hit = self.cast_capsule(
            &capsule,
            body,
            snapshot.pos,
            Vector::new(0.0, -f64::from(options.ground_probe), 0.0),
            options.skin,
        )?;
        let supported =
            hit.is_some_and(|hit| hit.normal1.y >= f64::from(options.min_ground_normal_y));
        if !supported {
            snapshot.grounded = 0;
        }
        Ok(supported)
    }

    /// Sweep horizontally into walls, then vertically to the requested height
    /// and optional supporting ground. No hit on the downward probe means air,
    /// not an invented floor. Unknown path coverage yields no accepted pose.
    pub fn resolve_motion(
        &self,
        body: CapsuleBody,
        from: &ClientSnapshot,
        proposed: &ClientSnapshot,
        options: MotionOptions,
    ) -> Result<Option<ClientSnapshot>, GeometryError> {
        let mut target = proposed.pos;
        target[1] += options.vertical_displacement;
        let vertical = target[1] - from.pos[1];
        let probe = if vertical <= 0.0 {
            vertical.min(-options.ground_probe)
        } else {
            vertical
        };
        let probe_end = [target[0], from.pos[1] + probe, target[2]];
        if !self.known.contains_capsule(from.pos, body)
            || !self.known.contains_capsule(target, body)
            || !self.known.contains_capsule(probe_end, body)
        {
            return Ok(None);
        }

        let capsule = Capsule::new_y(f64::from(body.half_height), f64::from(body.radius));
        let horizontal = Vector::new(
            f64::from(target[0]) - f64::from(from.pos[0]),
            0.0,
            f64::from(target[2]) - f64::from(from.pos[2]),
        );
        let horizontal_hit = if horizontal.length_squared() > 0.0 {
            self.cast_capsule(&capsule, body, from.pos, horizontal, options.skin)?
        } else {
            None
        };
        let mut start = from.pos;
        let mut travel = horizontal_hit.map_or(1.0, |hit| hit.time_of_impact);
        let mut blocked = horizontal_hit.is_some();
        // A low obstacle the tank can drive over: retry the same horizontal
        // sweep from a body lifted by STEP_HEIGHT. A taller wall still reports
        // the same impact distance, and a step without ground under the landing
        // point is not climbed.
        if blocked {
            let lifted = [from.pos[0], from.pos[1] + STEP_HEIGHT, from.pos[2]];
            let lifted_end = [target[0], lifted[1], target[2]];
            if self.known.contains_capsule(lifted, body)
                && self.known.contains_capsule(lifted_end, body)
            {
                let lifted_hit =
                    self.cast_capsule(&capsule, body, lifted, horizontal, options.skin)?;
                let lifted_time = lifted_hit.map_or(1.0, |hit| hit.time_of_impact);
                if lifted_time > travel + f64::from(STEP_ADVANCE) {
                    let landing = [
                        (f64::from(lifted[0]) + horizontal.x * f64::from(lifted_time)) as f32,
                        lifted[1],
                        (f64::from(lifted[2]) + horizontal.z * f64::from(lifted_time)) as f32,
                    ];
                    let support = self.cast_capsule(
                        &capsule,
                        body,
                        landing,
                        Vector::new(0.0, -f64::from(STEP_HEIGHT), 0.0),
                        options.skin,
                    )?;
                    if support
                        .is_some_and(|hit| hit.normal1.y >= f64::from(options.min_ground_normal_y))
                    {
                        start = lifted;
                        travel = lifted_time;
                        blocked = lifted_hit.is_some();
                    }
                }
            }
        }
        let lift = start[1] - from.pos[1];
        let drop_probe = if vertical <= 0.0 {
            // A climbed step has to be swept back down over the lift, or the
            // body would keep the step height and hover over the tread.
            let down = vertical.min(-options.ground_probe);
            if lift > 0.0 { down.min(-lift) } else { down }
        } else {
            vertical
        };
        let mut accepted = *proposed;
        accepted.pos = [
            (f64::from(start[0]) + horizontal.x * travel) as f32,
            start[1],
            (f64::from(start[2]) + horizontal.z * travel) as f32,
        ];
        accepted.velocity = [0.0; 3];
        if !blocked {
            accepted.velocity[0] = (horizontal.x / f64::from(options.dt)) as f32;
            accepted.velocity[2] = (horizontal.z / f64::from(options.dt)) as f32;
        }
        let drop_end = [
            accepted.pos[0],
            accepted.pos[1] + drop_probe,
            accepted.pos[2],
        ];
        if !self.known.contains_capsule(drop_end, body) {
            return Ok(None);
        }

        let vertical_hit = if drop_probe != 0.0 {
            self.cast_capsule(
                &capsule,
                body,
                accepted.pos,
                Vector::new(0.0, f64::from(drop_probe), 0.0),
                options.skin,
            )?
        } else {
            None
        };
        accepted.grounded = 0;
        accepted.in_contact = u8::from(horizontal_hit.is_some() || vertical_hit.is_some());
        match vertical_hit {
            Some(hit) => {
                accepted.pos[1] =
                    (f64::from(start[1]) + f64::from(drop_probe) * hit.time_of_impact) as f32;
                accepted.grounded = u8::from(
                    drop_probe < 0.0 && hit.normal1.y >= f64::from(options.min_ground_normal_y),
                );
            }
            None => {
                accepted.pos[1] = target[1] + lift;
                accepted.velocity[1] = vertical / options.dt;
            }
        }
        Ok(Some(accepted))
    }

    fn cast_capsule(
        &self,
        capsule: &Capsule,
        body: CapsuleBody,
        position: [f32; 3],
        displacement: Vector,
        skin: f32,
    ) -> Result<Option<ShapeCastHit>, GeometryError> {
        let capsule_pose = Pose::translation(
            f64::from(position[0]),
            f64::from(position[1]) + f64::from(body.center_offset_y),
            f64::from(position[2]),
        );
        let hit = cast_shapes(
            &Pose::translation(0.0, 0.0, 0.0),
            Vector::ZERO,
            &self.mesh,
            &capsule_pose,
            displacement,
            capsule,
            ShapeCastOptions {
                max_time_of_impact: 1.0,
                target_distance: f64::from(skin),
                // Tangential floor/wall contact must not stop movement along
                // that surface. Parry computes a reliable contact normal.
                stop_at_penetration: false,
                compute_impact_geometry_on_penetration: true,
            },
        )
        .map_err(GeometryError::Unsupported)?;
        if hit.is_some_and(|hit| {
            matches!(
                hit.status,
                ShapeCastStatus::Failed | ShapeCastStatus::OutOfIterations
            )
        }) {
            return Err(GeometryError::ShapeCastFailed);
        }
        Ok(hit)
    }
}

/// Adapter over actual room-supplied sight points and body parameters. These
/// maps are frame inputs, not guessed positions or synthetic player records.
pub struct GeometryBotWorld<'a> {
    geometry: &'a ArenaGeometry,
    sight_points: &'a BTreeMap<u64, [f32; 3]>,
    bodies: &'a BTreeMap<u64, BotGeometryBody>,
}

impl<'a> GeometryBotWorld<'a> {
    pub fn new(
        geometry: &'a ArenaGeometry,
        sight_points: &'a BTreeMap<u64, [f32; 3]>,
        bodies: &'a BTreeMap<u64, BotGeometryBody>,
    ) -> Self {
        Self {
            geometry,
            sight_points,
            bodies,
        }
    }
}

impl BotWorld for GeometryBotWorld<'_> {
    fn line_of_sight(&mut self, actor: u64, target: u64) -> Option<bool> {
        self.geometry.line_of_sight(
            *self.sight_points.get(&actor)?,
            *self.sight_points.get(&target)?,
        )
    }

    fn resolve_motion(
        &mut self,
        actor: u64,
        from: &ClientSnapshot,
        proposed: &ClientSnapshot,
    ) -> Option<ClientSnapshot> {
        let body = self.bodies.get(&actor)?;
        // BotWorld represents an unavailable query as None; the public query
        // above retains the concrete error for callers that need diagnostics.
        self.geometry
            .resolve_motion(body.capsule, from, proposed, body.motion)
            .ok()
            .flatten()
    }
}


