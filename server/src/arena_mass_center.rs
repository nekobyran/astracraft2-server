//! Mass centers recovered from original Game1000 blueprints.

use crate::arena::combat::CombatCatalog;
use crate::trial_messages::BlueprintData;

#[path = "arena_barycenter_data.rs"]
mod data;
#[path = "arena_occupied_ranges_data.rs"]
mod occupied;

pub(super) struct MassCenter {
    pub horizontal: [f32; 2],
    pub vertical: Result<f32, String>,
}

/// An empty plan keeps the existing center. Missing mass or barycenter keeps
/// both existing components, while missing occupied geometry only keeps Y.
pub(super) fn centers(
    catalog: &CombatCatalog,
    garage_mode: u32,
    plan: &BlueprintData,
) -> Result<Option<MassCenter>, String> {
    if plan.plan.is_empty() {
        return Ok(None);
    }
    let mut total = 0.0_f64;
    let mut weighted = [0.0_f64; 2];
    let mut weighted_y = 0.0_f64;
    let mut lowest_occupied = Ok(f64::INFINITY);
    for block in &plan.plan {
        let index = data::BARYCENTERS
            .binary_search_by_key(&block.block_type, |row| row.0)
            .map_err(|_| format!("missing barycenter for block {}", block.block_type))?;
        let mass = catalog
            .block_mass(garage_mode, block.block_type)
            .ok_or_else(|| format!("missing mass for block {}", block.block_type))?;
        let position: [i16; 3] = block
            .position
            .as_slice()
            .try_into()
            .map_err(|_| format!("invalid position for block {}", block.block_type))?;
        let offset = crate::arena_bot_runtime::rotate_ortho_position(
            block.rotation,
            data::BARYCENTERS[index].1,
        )
        .ok_or_else(|| format!("invalid rotation for block {}", block.block_type))?;
        if !mass.is_finite() || mass < 0.0 {
            return Err(format!("invalid mass for block {}", block.block_type));
        }
        let mass = f64::from(mass);
        total += mass;
        for (slot, axis) in [0, 2].into_iter().enumerate() {
            let coordinate = f64::from(position[axis]) * 10.0 + f64::from(offset[axis]);
            weighted[slot] += mass * coordinate;
        }
        weighted_y += mass * (f64::from(position[1]) * 10.0 + f64::from(offset[1]));
        if let Ok(current_min) = &mut lowest_occupied {
            match occupied::OCCUPIED_RANGES.binary_search_by_key(&block.block_type, |row| row.0) {
                Ok(range_index) => {
                    let range = occupied::OCCUPIED_RANGES[range_index].1;
                    let low = range.map(|bounds| f32::from(bounds[0]));
                    let high = range.map(|bounds| f32::from(bounds[1]));
                    // Every orthogonal basis is a signed permutation, so Y is
                    // determined by one local axis at either range endpoint.
                    let rotate = |point| {
                        crate::arena_bot_runtime::rotate_ortho_position(block.rotation, point)
                            .expect("block rotation was already checked")
                    };
                    let local_y = rotate(low)[1].min(rotate(high)[1]);
                    *current_min = (*current_min).min(f64::from(position[1]) + f64::from(local_y));
                }
                Err(_) => {
                    lowest_occupied = Err(format!(
                        "missing occupied range for block {}",
                        block.block_type
                    ));
                }
            }
        }
    }
    if total <= 0.0 {
        return Err("blueprint has no positive mass".to_owned());
    }
    Ok(Some(MassCenter {
        horizontal: [(weighted[0] / total) as f32, (weighted[1] / total) as f32],
        vertical: lowest_occupied
            .map(|lowest| (0.4 * (weighted_y / total) + 6.0 * lowest - 3.0) as f32),
    }))
}

/// Diagonal moments of rotated occupied boxes about the vehicle mass center.
pub(super) fn inertia(
    catalog: &CombatCatalog,
    garage_mode: u32,
    plan: &BlueprintData,
    center: [f32; 3],
) -> Result<[f32; 3], String> {
    let mut tensor = [0.0_f64; 3];
    for block in &plan.plan {
        let mass = catalog
            .block_mass(garage_mode, block.block_type)
            .ok_or_else(|| format!("missing mass for block {}", block.block_type))?;
        let index = data::BARYCENTERS
            .binary_search_by_key(&block.block_type, |row| row.0)
            .map_err(|_| format!("missing barycenter for block {}", block.block_type))?;
        let position: [i16; 3] = block
            .position
            .as_slice()
            .try_into()
            .map_err(|_| format!("invalid position for block {}", block.block_type))?;
        let offset = crate::arena_bot_runtime::rotate_ortho_position(
            block.rotation,
            data::BARYCENTERS[index].1,
        )
        .ok_or_else(|| format!("invalid rotation for block {}", block.block_type))?;
        let local: [f64; 3] = std::array::from_fn(|axis| {
            f64::from(position[axis]) * 10.0 + f64::from(offset[axis]) - f64::from(center[axis])
        });
        let range_index = occupied::OCCUPIED_RANGES
            .binary_search_by_key(&block.block_type, |row| row.0)
            .map_err(|_| format!("missing occupied range for block {}", block.block_type))?;
        let range = occupied::OCCUPIED_RANGES[range_index].1;
        let mut low = [0.0_f64; 3];
        let mut high = [0.0_f64; 3];
        for axis in 0..3 {
            low[axis] = f64::from(range[axis][0]);
            high[axis] = f64::from(range[axis][1]);
        }
        let rotate = |point: [f64; 3]| {
            crate::arena_bot_runtime::rotate_ortho_position(
                block.rotation,
                point.map(|value| value as f32),
            )
            .map(|rotated| rotated.map(f64::from))
            .expect("block rotation was already checked")
        };
        let a = rotate(low);
        let b = rotate(high);
        // One occupied cell is ten scene units, so the box spans the rotated
        // corner pair plus one cell.
        let extent: [f64; 3] =
            std::array::from_fn(|axis| ((a[axis] - b[axis]).abs() + 1.0) * 10.0);
        let mass = f64::from(mass);
        let own = [
            mass * (extent[1] * extent[1] + extent[2] * extent[2]) / 12.0,
            mass * (extent[0] * extent[0] + extent[2] * extent[2]) / 12.0,
            mass * (extent[0] * extent[0] + extent[1] * extent[1]) / 12.0,
        ];
        tensor[0] += mass * (local[1] * local[1] + local[2] * local[2]) + own[0];
        tensor[1] += mass * (local[0] * local[0] + local[2] * local[2]) + own[1];
        tensor[2] += mass * (local[0] * local[0] + local[1] * local[1]) + own[2];
    }
    if !tensor.iter().all(|value| value.is_finite() && *value > 0.0) {
        return Err("blueprint has no positive inertia".to_owned());
    }
    Ok(tensor.map(|value| value as f32))
}
