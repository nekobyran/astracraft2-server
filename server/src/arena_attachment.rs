//! Private-server reconstruction of the editor's attachment graph.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::combat::{self, BlockHealth};
use crate::trial_messages::BlueprintData;

#[path = "arena_attachment_data.rs"]
mod data;

type Point = [i32; 3];

pub(crate) struct BlockGeometry {
    pub(crate) cells: Vec<Point>,
    pub(crate) points: Vec<(Point, Point)>,
}

struct Node {
    guid: u64,
    hash: u32,
    cells: Vec<Point>,
    // Each pair is the target cell followed by the owner's cell at this AP.
    points: Vec<(Point, Point)>,
    links: Vec<Option<usize>>,
}

fn point(position: [i16; 3], rotation: u8, local: [i8; 3]) -> Option<Point> {
    let local = local.map(f32::from);
    let rotated = crate::arena_bot_runtime::rotate_ortho_position(rotation, local)?;
    Some(std::array::from_fn(|axis| {
        i32::from(position[axis]) + rotated[axis] as i32
    }))
}

pub(crate) fn block_geometry(
    block_type: u32,
    position: [i16; 3],
    rotation: u8,
) -> Result<BlockGeometry, String> {
    let row = data::ROWS.binary_search_by_key(&block_type, |row| row.0)
        .map_err(|_| format!("missing attachment geometry for block {block_type}"))?;
    let (_, bounds, attach, empty) = data::ROWS[row];
    let transform = |local| point(position, rotation, local)
        .ok_or_else(|| format!("invalid rotation for block {block_type}"));
    let mut cells = Vec::new();
    for x in bounds[0][0]..=bounds[0][1] {
        for y in bounds[1][0]..=bounds[1][1] {
            for z in bounds[2][0]..=bounds[2][1] {
                let local = [x, y, z];
                if !empty.contains(&local) {
                    cells.push(transform(local)?);
                }
            }
        }
    }
    let mut points = Vec::with_capacity(attach.len());
    for &ap in attach {
        let mut inside = ap;
        for axis in 0..3 {
            if inside[axis] < bounds[axis][0] {
                inside[axis] += 1;
            } else if inside[axis] > bounds[axis][1] {
                inside[axis] -= 1;
            }
        }
        points.push((transform(ap)?, transform(inside)?));
    }
    Ok(BlockGeometry { cells, points })
}

fn reachable(nodes: &[Node], root: usize, removed: Option<usize>) -> BTreeSet<usize> {
    let mut seen = BTreeSet::from([root]);
    let mut queue = VecDeque::from([root]);
    while let Some(current) = queue.pop_front() {
        for next in nodes[current].links.iter().flatten().copied() {
            if Some(next) != removed && seen.insert(next) {
                queue.push_back(next);
            }
        }
    }
    seen
}

/// Returns the hit block and only those blocks newly separated from the root.
/// The original client computes this graph for editor tanks, not combat tanks.
pub(super) fn detached(
    plan: &BlueprintData,
    health: &BTreeMap<u32, BlockHealth>,
    hit_guid: u64,
) -> Result<Vec<(u32, u64)>, String> {
    let mut nodes = Vec::with_capacity(plan.plan.len());
    let mut root = None;
    let mut hit = None;
    for block in &plan.plan {
        let position: [i16; 3] = block.position.as_slice().try_into()
            .map_err(|_| format!("invalid position for block {}", block.block_type))?;
        let hash = combat::grid_position_key(position);
        let live = health.get(&hash).ok_or_else(|| format!("missing health for block {}", block.block_type))?;
        if live.block_guid != block.id || (live.hp == 0 && block.id != hit_guid) {
            return Err(format!("inconsistent health for block {}", block.block_type));
        }
        let index = nodes.len();
        if combat::is_core(block.block_type) && root.replace(index).is_some() {
            return Err("multiple roots in blueprint".to_owned());
        }
        if block.id == hit_guid {
            hit = Some(index);
        }
        let BlockGeometry { cells, points } = block_geometry(block.block_type, position, block.rotation)?;
        nodes.push(Node {
            guid: block.id,
            hash,
            cells,
            links: vec![None; points.len()],
            points,
        });
    }
    let root = root.ok_or_else(|| "missing root in blueprint".to_owned())?;
    let hit = hit.ok_or_else(|| "hit block absent from blueprint".to_owned())?;
    if root == hit {
        return Err("root destruction is not handled by this path".to_owned());
    }

    // Match add_block_table_cell and link_block in blueprint order. The
    // editor keeps the first occupant when cells overlap.
    let mut occupied = BTreeMap::<Point, usize>::new();
    for index in 0..nodes.len() {
        for &cell in &nodes[index].cells {
            occupied.entry(cell).or_insert(index);
        }
        for ap in 0..nodes[index].points.len() {
            let (target, inside) = nodes[index].points[ap];
            let Some(other) = occupied.get(&target).copied() else { continue };
            if other == index {
                continue;
            }
            let Some(other_ap) = nodes[other].points.iter().enumerate().find_map(|(slot, point)| {
                (nodes[other].links[slot].is_none() && point.0 == inside).then_some(slot)
            }) else { continue };
            nodes[index].links[ap] = Some(other);
            nodes[other].links[other_ap] = Some(index);
        }
    }
    let before = reachable(&nodes, root, None);
    let after = reachable(&nodes, root, Some(hit));
    let mut removed = vec![(nodes[hit].hash, nodes[hit].guid)];
    removed.extend(before.difference(&after)
        .copied()
        .filter(|&index| index != hit)
        .map(|index| (nodes[index].hash, nodes[index].guid)));
    Ok(removed)
}
