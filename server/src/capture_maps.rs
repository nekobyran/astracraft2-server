//! Capture-map pools and the private-server position table for 3v3 single-tower
//! rooms.
//!
//! Sources are the archived literal tables only:
//!
//! * `info_match.DATA[id].scene` names one preview/fallback scene.
//! * `info_match.DATA[id].rotate_scene` is the readable map pool. The
//!   custom-room row 602 rotates `[243, 244, 246, 140]` and the party row
//!   3013 rotates `[211, 213, 230, 140]`. Rows 600/604 carry no static
//!   `rotate_scene`; the user explicitly asks for multiple random maps there,
//!   so they use the same four venue groups `[211, 213, 230, 140]`. The solo
//!   rows 601/611 keep their single recovered scene 211.
//! * `info_scene.DATA[id]` supplies each scene's `entrance_pos`/`entrance_rot`
//!   and its display name.
//!
//! Tower anchors:
//!
//! * Venue 1 (211/243) uses `info_gameplay_3v3_occupy_area.CENTER_POS`
//!   `(-1596, -31, 49)`.
//! * Venue 2 (213/244) uses the matching recovered
//!   `info_gameplay_3v3_occupy_area.ROBOT_TARGET_POS` `(-2150, -29, 47)`;
//!   that X is the centre of the exported walkable floor.
//! * Venue 3 (230/246) has no recovered tower constant. Its anchor is the
//!   area-weighted centroid of the widest walkable floor in the exported
//!   `game_3v3control_03` triangles and keeps the same base offset below the
//!   deck that venue 2 shows.
//! * Venue 4 (140) uses the recovered inner-deck
//!   `robot_target_pos` planar XZ with Y 30 units below the measured deck
//!   (4261.1..4263.0). The outer hull is at y≈5990, so a `tower.y + 100`
//!   probe stays on the interior deck.
//! * Venue 5 (215) uses the area-weighted centroid of the largest connected
//!   upward-facing floor component around the `info_scene[215]` minimap centre
//!   `(-1596, 48)` in `game_3v3control_simple`. The scene entrance
//!   `(-1615, 145, -3510)` identifies the tutorial map; neither the entrance
//!   nor scene 211's tower is used as the tower coordinate.
//!
//! The remaining fields are the reviewed private-server policy values that
//! previously lived in `identity.rs`, `arena.rs`, `capture_navigation.rs` and
//! `modes/mod.rs`: three lanes at `-50/0/+50`, team halves at `Z +/- 75`,
//! repair kits at `X +/- 75`, shield doors at `lane +/- 25` and
//! `Z +/- 30`, radius 35 and vertical tolerance 75. No new gameplay
//! coordinate is introduced here; each scene row is derived from its tower
//! anchor with those constants.

use crate::arena_geometry::ArenaGeometry;
use getrandom::fill;

/// Native lane order used by all three team seats.
pub const CAPTURE_LANES: [f32; 3] = [-50.0, 0.0, 50.0];
const TEAM_HALF_Z: f32 = 75.0;
const REPAIR_KIT_X: f32 = 75.0;
const SHIELD_LANE_X: f32 = 25.0;
const SHIELD_TOWER_Z: f32 = 30.0;
const TOWER_RADIUS: f32 = 35.0;
const TOWER_VERTICAL_TOLERANCE: f32 = 75.0;
const KIT_REST_LIFT: f32 = 1.0;
const SHIELD_REST_LIFT: f32 = 1.0;
const PROBE_ABOVE_TOWER: f32 = 100.0;

/// One playable capture venue instance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptureMap {
    /// `info_scene` row / scene group id.
    pub scene: u16,
    /// Shared geometry: one bundle can be placed as several `info_scene` rows.
    pub bundle: &'static str,
    /// `info_scene.DATA[id].name`, kept for diagnostics.
    pub name: &'static str,
    pub entrance: [f32; 3],
    pub rotation: f32,
    /// Recovered tower base or the ground-derived venue 3 anchor.
    pub tower: [f32; 3],
    pub tower_radius: f32,
    pub vertical_tolerance: f32,
    pub repair_kits: [[f32; 3]; 2],
    pub blue_spawns: [[f32; 3]; 3],
    pub red_spawns: [[f32; 3]; 3],
    pub blue_shield: [f32; 3],
    pub red_shield: [f32; 3],
}

const VENUE_1: [f32; 3] = [-1596.0, -31.0, 49.0];
const VENUE_2: [f32; 3] = [-2150.0, -29.0, 47.0];
/// Ground evidence: area-weighted centroid of the walkable
/// `game_3v3control_03` floor (`-979.1, 2.4, -1156.8`) shifted by the same
/// 30-unit base offset venue 2 shows.
const VENUE_3: [f32; 3] = [-979.0, -28.0, -1157.0];
/// Recovered `robot_target_pos` XZ; the measured inner deck is 4261.1..4263.0
/// and the tower base sits 30 units below it.
const VENUE_4: [f32; 3] = [-340.28, 4231.1, -1199.45];
/// Area-weighted centroid of the largest connected upward-facing floor
/// component around `info_scene[215].minimap.center_pos` in
/// `game_3v3control_simple` (`-1600.0, -24.617, -0.578`). The Y is only the
/// geometry fallback; live consumers sample the surface below this XZ.
const VENUE_5: [f32; 3] = [-1600.0, -24.617, -0.578];

const fn point(tower: [f32; 3], x: f32, z: f32) -> [f32; 3] {
    [tower[0] + x, tower[1], tower[2] + z]
}

const fn spawns(tower: [f32; 3], red: bool) -> [[f32; 3]; 3] {
    let z = if red { TEAM_HALF_Z } else { -TEAM_HALF_Z };
    [
        point(tower, CAPTURE_LANES[0], z),
        point(tower, CAPTURE_LANES[1], z),
        point(tower, CAPTURE_LANES[2], z),
    ]
}

const fn repair_kits(tower: [f32; 3]) -> [[f32; 3]; 2] {
    [
        point(tower, -REPAIR_KIT_X, 0.0),
        point(tower, REPAIR_KIT_X, 0.0),
    ]
}

const MAPS: &[CaptureMap] = &[
    CaptureMap {
        scene: 211,
        bundle: "game_3v3control",
        name: "正式_占点模式_1号场景",
        entrance: [-1616.0, 84.0, 1016.0],
        rotation: 0.0,
        tower: VENUE_1,
        tower_radius: TOWER_RADIUS,
        vertical_tolerance: TOWER_VERTICAL_TOLERANCE,
        repair_kits: repair_kits(VENUE_1),
        blue_spawns: spawns(VENUE_1, false),
        red_spawns: spawns(VENUE_1, true),
        blue_shield: point(VENUE_1, -SHIELD_LANE_X, SHIELD_TOWER_Z),
        red_shield: point(VENUE_1, SHIELD_LANE_X, -SHIELD_TOWER_Z),
    },
    CaptureMap {
        scene: 243,
        bundle: "game_3v3control",
        name: "正式_自定义房间_占点模式场景",
        entrance: [-1619.0, 84.0, -3404.0],
        rotation: 0.0,
        tower: VENUE_1,
        tower_radius: TOWER_RADIUS,
        vertical_tolerance: TOWER_VERTICAL_TOLERANCE,
        repair_kits: repair_kits(VENUE_1),
        blue_spawns: spawns(VENUE_1, false),
        red_spawns: spawns(VENUE_1, true),
        blue_shield: point(VENUE_1, -SHIELD_LANE_X, SHIELD_TOWER_Z),
        red_shield: point(VENUE_1, SHIELD_LANE_X, -SHIELD_TOWER_Z),
    },
    CaptureMap {
        scene: 213,
        bundle: "game_3v3control_02",
        name: "正式_占点模式_2号场景",
        entrance: [-2220.0, 10.0, -1066.0],
        rotation: 0.0,
        tower: VENUE_2,
        tower_radius: TOWER_RADIUS,
        vertical_tolerance: TOWER_VERTICAL_TOLERANCE,
        repair_kits: repair_kits(VENUE_2),
        blue_spawns: spawns(VENUE_2, false),
        red_spawns: spawns(VENUE_2, true),
        blue_shield: point(VENUE_2, -SHIELD_LANE_X, SHIELD_TOWER_Z),
        red_shield: point(VENUE_2, SHIELD_LANE_X, -SHIELD_TOWER_Z),
    },
    CaptureMap {
        scene: 244,
        bundle: "game_3v3control_02",
        name: "正式_自定义房间_占点模式02场景",
        entrance: [3183.0, 50.0, 1314.0],
        rotation: 0.0,
        tower: VENUE_2,
        tower_radius: TOWER_RADIUS,
        vertical_tolerance: TOWER_VERTICAL_TOLERANCE,
        repair_kits: repair_kits(VENUE_2),
        blue_spawns: spawns(VENUE_2, false),
        red_spawns: spawns(VENUE_2, true),
        blue_shield: point(VENUE_2, -SHIELD_LANE_X, SHIELD_TOWER_Z),
        red_shield: point(VENUE_2, SHIELD_LANE_X, -SHIELD_TOWER_Z),
    },
    CaptureMap {
        scene: 215,
        bundle: "game_3v3control_simple",
        name: "正式_占点模式_教学",
        // info_scene stores y=145; the observed 603 playable tank centre is
        // y=85.343 above the y=66 ground.
        entrance: [-1615.0, 85.343, -3510.0],
        rotation: 0.0,
        tower: VENUE_5,
        tower_radius: TOWER_RADIUS,
        vertical_tolerance: TOWER_VERTICAL_TOLERANCE,
        repair_kits: repair_kits(VENUE_5),
        blue_spawns: spawns(VENUE_5, false),
        red_spawns: spawns(VENUE_5, true),
        blue_shield: point(VENUE_5, -SHIELD_LANE_X, SHIELD_TOWER_Z),
        red_shield: point(VENUE_5, SHIELD_LANE_X, -SHIELD_TOWER_Z),
    },
    CaptureMap {
        scene: 230,
        bundle: "game_3v3control_03",
        name: "正式_占点模式_3号场景",
        entrance: [-763.0, 150.0, -3200.0],
        rotation: 0.0,
        tower: VENUE_3,
        tower_radius: TOWER_RADIUS,
        vertical_tolerance: TOWER_VERTICAL_TOLERANCE,
        repair_kits: repair_kits(VENUE_3),
        blue_spawns: spawns(VENUE_3, false),
        red_spawns: spawns(VENUE_3, true),
        blue_shield: point(VENUE_3, -SHIELD_LANE_X, SHIELD_TOWER_Z),
        red_shield: point(VENUE_3, SHIELD_LANE_X, -SHIELD_TOWER_Z),
    },
    CaptureMap {
        scene: 246,
        bundle: "game_3v3control_03",
        name: "正式_自定义房间_占点3号场景",
        entrance: [-1426.0, 150.0, -4124.0],
        rotation: 0.0,
        tower: VENUE_3,
        tower_radius: TOWER_RADIUS,
        vertical_tolerance: TOWER_VERTICAL_TOLERANCE,
        repair_kits: repair_kits(VENUE_3),
        blue_spawns: spawns(VENUE_3, false),
        red_spawns: spawns(VENUE_3, true),
        blue_shield: point(VENUE_3, -SHIELD_LANE_X, SHIELD_TOWER_Z),
        red_shield: point(VENUE_3, SHIELD_LANE_X, -SHIELD_TOWER_Z),
    },
    CaptureMap {
        scene: 140,
        bundle: "airship_black",
        name: "正式_3v3占点战舰图",
        entrance: [-242.0, 4264.0, 448.0],
        rotation: 0.0,
        tower: VENUE_4,
        tower_radius: TOWER_RADIUS,
        vertical_tolerance: TOWER_VERTICAL_TOLERANCE,
        repair_kits: repair_kits(VENUE_4),
        blue_spawns: spawns(VENUE_4, false),
        red_spawns: spawns(VENUE_4, true),
        blue_shield: point(VENUE_4, -SHIELD_LANE_X, SHIELD_TOWER_Z),
        red_shield: point(VENUE_4, SHIELD_LANE_X, -SHIELD_TOWER_Z),
    },
];

impl CaptureMap {
    pub fn team_spawns(&self, red: bool) -> &[[f32; 3]; 3] {
        if red {
            &self.red_spawns
        } else {
            &self.blue_spawns
        }
    }

    pub fn spawn_pose(
        &self,
        red: bool,
        lane: usize,
        geometry: Option<&ArenaGeometry>,
    ) -> Option<([f32; 3], [f32; 4])> {
        let authored = *self.team_spawns(red).get(lane)?;
        let position = self.settled(authored, crate::world::TANK_REST_CLEARANCE, geometry);
        let rotation = if red {
            [0.0, 1.0, 0.0, 0.0]
        } else {
            [0.0, 0.0, 0.0, 1.0]
        };
        Some((position, rotation))
    }

    /// Tower model base at this scene's XZ. Exported scene triangles are the
    /// authority; without them the authored table value is the explicit
    /// fallback and the caller must report that the tower was not landed.
    pub fn tower_position(&self, geometry: Option<&ArenaGeometry>) -> [f32; 3] {
        self.settled(self.tower, 0.0, geometry)
    }

    /// Repair-kit entity centre on the sampled ground. `KIT_REST_LIFT` is the
    /// existing one-unit model rest offset, not an authored ground height.
    pub fn repair_kit_position(
        &self,
        index: usize,
        geometry: Option<&ArenaGeometry>,
    ) -> Option<[f32; 3]> {
        self.repair_kits
            .get(index)
            .copied()
            .map(|authored| self.settled(authored, KIT_REST_LIFT, geometry))
    }

    pub fn shield_pose(&self, red: bool, geometry: Option<&ArenaGeometry>) -> ([f32; 3], [f32; 4]) {
        let authored = if red {
            self.red_shield
        } else {
            self.blue_shield
        };
        let rotation = if red {
            [0.0, 1.0, 0.0, 0.0]
        } else {
            [0.0, 0.0, 0.0, 1.0]
        };
        (self.settled(authored, SHIELD_REST_LIFT, geometry), rotation)
    }

    fn settled(&self, authored: [f32; 3], lift: f32, geometry: Option<&ArenaGeometry>) -> [f32; 3] {
        let ground = geometry.and_then(|geometry| {
            geometry.ground_under([authored[0], self.tower[1] + PROBE_ABOVE_TOWER, authored[2]])
        });
        ground.map_or(authored, |ground| [authored[0], ground + lift, authored[2]])
    }
}

/// Recovered `rotate_scene` pool for one match type. An empty slice means the
/// row has no readable pool and keeps `info_match.scene`.
pub fn pool(match_type: u16) -> &'static [u16] {
    match match_type {
        // No static rotate_scene on these rows; the user asks for the full
        // four-venue rotation, using the group aliases 211/213/230 plus the
        // original airship map 140.
        600 | 604 => &[211, 213, 230, 140],
        // Single-control solo rows keep their recovered scene 211.
        601 | 611 => &[211],
        // info_match rotate_scene = [243, 244, 246, 140].
        602 => &[243, 244, 246, 140],
        // Tutorial capture row; info_match[603].scene = 215.
        603 => &[215],
        // info_match rotate_scene = [211, 213, 230, 140].
        3013 => &[211, 213, 230, 140],
        _ => &[],
    }
}

pub fn map(scene: u16) -> Option<&'static CaptureMap> {
    MAPS.iter().find(|map| map.scene == scene)
}

/// Pick one pool entry for a brand-new room. `identity`/`arena` call this once
/// during room creation, so every member of the room shares the choice.
pub fn select(match_type: u16) -> Option<&'static CaptureMap> {
    let pool = pool(match_type);
    if pool.is_empty() {
        return None;
    }
    map(pool[random_index(pool.len())])
}

/// Tower anchor for a room whose settled spawn pose is `origin`.
///
/// The room's initial pose is the chosen scene's entrance, so a planar match
/// against the recovered entrances resolves which venue this room is on
/// without threading a new parameter through `identity.rs`.
pub fn tower_for_origin(origin: [f32; 3]) -> Option<[f32; 3]> {
    MAPS.iter()
        .find(|map| {
            (map.entrance[0] - origin[0]).abs() < 3.0 && (map.entrance[2] - origin[2]).abs() < 3.0
        })
        .map(|map| map.tower)
}

/// Per-round pool selection from the existing `getrandom` dependency.
fn random_index(len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let mut bytes = [0u8; 4];
    if fill(&mut bytes).is_err() {
        // A platform without an entropy source still has to choose a map;
        // the pool index only needs to be in range.
        return 0;
    }
    (u32::from_le_bytes(bytes) as usize) % len
}
