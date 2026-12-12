//! Visibility through server-managed builder blocks with known geometry.
//!
//! The scene origins and cell size come from the local builder configuration.
//! This query covers type 0 boxes and nominal type 1 convex slopes. Unknown
//! block types and scenes do not have inferred geometry, so a `false` result
//! does not establish complete visibility.
//!
//! Uses the existing Parry 0.31.1 dependency (Apache-2.0). The ray and cuboid
//! API is illustrated at <https://github.com/dimforge/parry/blob/master/crates/parry3d/examples/solid_ray_cast3d.rs>.
//! The convex hull API is at <https://github.com/dimforge/parry/blob/master/src/shape/convex_polyhedron.rs>.

use std::sync::OnceLock;

use parry3d_f64::math::{Pose, Rotation, Vector};
use parry3d_f64::query::Ray;
use parry3d_f64::shape::{ConvexPolyhedron, Cuboid, Shape};

fn scene_origin(scene_id: u32) -> Option<[f64; 3]> {
    match scene_id {
        224 | 226 | 240 | 241 => Some([-1000.0, -2.0, -1000.0]),
        227 | 228 => Some([-18.0, 2.0, 38.0]),
        203 | 204 | 216 | 217 | 236 => Some([0.0, -50.0, 0.0]),
        157 | 196 | 199 | 212 | 219 | 221 | 235 | 237 | 238 => Some([0.0, -45.0, 0.0]),
        158 | 211 | 222 | 243 => Some([0.0, -30.0, 0.0]),
        159 | 213 | 223 | 244 => Some([0.0, -12.0, 0.0]),
        154 | 156 | 160..=169 | 197 | 198 | 200 | 214 | 215 | 220 | 230 | 234 | 239 | 245..=255 => {
            Some([0.0, 0.0, 0.0])
        }
        15 | 225 | 229 | 231 | 242 => Some([2.0, -10.0, -3.0]),
        _ => None,
    }
}

fn block_pose(origin: [f64; 3], coord: [f32; 3], rotation: [f32; 4]) -> Option<Pose> {
    if !coord.iter().chain(rotation.iter()).all(|v| v.is_finite()) {
        return None;
    }

    // All known builder scenes use block_size (20, 12, 20). The original
    // coordinate conversion adds origin after scaling the cell coordinates.
    let center = Vector::new(
        origin[0] + (f64::from(coord[0]) + 0.5) * 200.0,
        origin[1] + (f64::from(coord[1]) + 0.5) * 120.0,
        origin[2] + (f64::from(coord[2]) + 0.5) * 200.0,
    );
    let [x, y, z, w] = rotation.map(f64::from);
    let length = (x * x + y * y + z * z + w * w).sqrt();
    // Match the existing vehicle-cell pose convention for an empty rotation.
    let rotation = if length <= f64::from(f32::EPSILON) {
        Rotation::IDENTITY
    } else {
        Rotation::from_xyzw(x / length, y / length, z / length, w / length)
    };
    Some(Pose::from_parts(center, rotation))
}

fn slope() -> &'static ConvexPolyhedron {
    static SLOPE: OnceLock<ConvexPolyhedron> = OnceLock::new();
    SLOPE.get_or_init(|| {
        let mut points = Vec::with_capacity(6);
        for x in [-100.0, 100.0] {
            points.extend([
                Vector::new(x, -60.0, 100.0),
                Vector::new(x, -60.0, -100.0),
                Vector::new(x, 60.0, -100.0),
            ]);
        }
        ConvexPolyhedron::from_convex_hull(&points)
            .expect("the nominal builder slope is a non-degenerate convex wedge")
    })
}

fn block_shape(kind: u8) -> Option<&'static dyn Shape> {
    static BOX: OnceLock<Cuboid> = OnceLock::new();
    match kind {
        0 => Some(BOX.get_or_init(|| Cuboid::new(Vector::new(100.0, 60.0, 100.0)))),
        1 => Some(slope()),
        _ => None,
    }
}

pub(crate) fn builder_shape(
    scene_id: u32,
    kind: u8,
    coord: [f32; 3],
    rotation: [f32; 4],
) -> Option<(Pose, &'static dyn Shape)> {
    Some((
        block_pose(scene_origin(scene_id)?, coord, rotation)?,
        block_shape(kind)?,
    ))
}

/// Reports intersections with known builder blocks along the finite segment.
pub(crate) fn builder_blocks_line(
    scene_id: u32,
    from: [f32; 3],
    to: [f32; 3],
    blocks: impl IntoIterator<Item = (u8, [f32; 3], [f32; 4])>,
) -> bool {
    let Some(origin) = scene_origin(scene_id) else {
        return false;
    };
    if !from.iter().chain(to.iter()).all(|v| v.is_finite()) {
        return false;
    }

    let start = Vector::new(f64::from(from[0]), f64::from(from[1]), f64::from(from[2]));
    let end = Vector::new(f64::from(to[0]), f64::from(to[1]), f64::from(to[2]));
    let ray = Ray::new(start, end - start);
    blocks.into_iter().any(|(kind, coord, rotation)| {
        let (Some(pose), Some(shape)) = (block_pose(origin, coord, rotation), block_shape(kind))
        else {
            return false;
        };
        shape.cast_ray(&pose, &ray, 1.0, true).is_some()
    })
}


