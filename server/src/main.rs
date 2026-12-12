//! Local three-channel server for the original game protocol.
//!
//! Commands:
//!   server serve <config.json>
//!   server serve-embedded <config.json> <local-profile.json>
//!   server create-player <config.json> <name> <pairing-output.json>
//!   server seed-accounts <config.json> <protected-input.json>
//!   server export-account-profile <config.json> <protected-input.json> <new-output.json>
//!
//! `serve` runs the auth, login and game listeners from one shared identity
//! core. Each socket performs the clear `c_encrypt_start(seed)` handshake and
//! then exchanges RC4 body-encrypted frames. `create-player` persists one local
//! player in SQLite and writes its pairing credential to a new file.
//!
//! `admin` serves the separately built management frontend and authenticated
//! player/configuration APIs. `create-admin` writes a new local access profile.
//! Seeds, payloads, keys, credentials and tickets are never printed.

use std::path::Path;
use std::process::ExitCode;

use astracraft_original_server::capture_navigation::{CaptureGoal, CaptureNavigation};
use astracraft_original_server::scene_triangles::SceneTriangleIndex;
use astracraft_original_server::{admin, runtime};

const USAGE: &str = "\
usage:
  server serve <config.json>
  server serve-embedded <config.json> <local-profile.json>
  server create-player <config.json> <name> <pairing-output.json>
  server seed-accounts <config.json> <protected-input.json>
  server export-account-profile <config.json> <protected-input.json> <new-output.json>
  server create-admin <access-profile.json> <port>
  server admin <config.json> <access-profile.json> <web-root>
  server bake-capture-navigation <collision-index.json> <output.nav> <scene-group>
  server probe-capture-routes <collision-index.json> <navigation.nav> <scene-group>";

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(command) = args.next() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };

    match command.as_str() {
        "create-admin" => {
            let (Some(output), Some(port)) = (args.next(), args.next()) else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            let Some(port) = port.parse::<u16>().ok().filter(|port| *port > 0) else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            if args.next().is_some() {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
            run(admin::create_access_profile(Path::new(&output), port))
        }
        "admin" => {
            let (Some(config), Some(profile), Some(web_root)) =
                (args.next(), args.next(), args.next())
            else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            if args.next().is_some() {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
            run(admin::serve(
                Path::new(&config),
                Path::new(&profile),
                Path::new(&web_root),
            ))
        }
        "bake-capture-navigation" => {
            let (Some(index), Some(output), Some(scene)) = (args.next(), args.next(), args.next())
            else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            let Some(scene) = scene.parse::<u16>().ok() else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            if args.next().is_some() {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
            run(bake_capture_navigation(
                Path::new(&index),
                Path::new(&output),
                scene,
            ))
        }
        "probe-capture-routes" => {
            let (Some(index), Some(navigation), Some(scene)) =
                (args.next(), args.next(), args.next())
            else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            let Some(scene) = scene.parse::<u16>().ok() else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            if args.next().is_some() {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
            run(probe_capture_routes(
                Path::new(&index),
                Path::new(&navigation),
                scene,
            ))
        }
        "serve" => {
            let Some(config) = args.next() else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            if args.next().is_some() {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
            run(runtime::serve(Path::new(&config)))
        }
        "serve-embedded" => {
            let (Some(config), Some(profile)) = (args.next(), args.next()) else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            if args.next().is_some() {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
            run(runtime::serve_embedded(
                Path::new(&config),
                Path::new(&profile),
            ))
        }
        "create-player" => {
            let (Some(config), Some(name), Some(output)) = (args.next(), args.next(), args.next())
            else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            if args.next().is_some() {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
            run(runtime::create_player(
                Path::new(&config),
                &name,
                Path::new(&output),
            ))
        }
        "seed-accounts" => {
            let (Some(config), Some(input)) = (args.next(), args.next()) else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            if args.next().is_some() {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
            run(runtime::seed_accounts(
                Path::new(&config),
                Path::new(&input),
            ))
        }
        "export-account-profile" => {
            let (Some(config), Some(input), Some(output)) = (args.next(), args.next(), args.next())
            else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            if args.next().is_some() {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
            run(runtime::export_account_profile(
                Path::new(&config),
                Path::new(&input),
                Path::new(&output),
            ))
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn run(result: Result<(), impl std::fmt::Display>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// Bake one capture venue's collision mesh into the compact shared route
/// field. This command reads only the local collision index and scene bundle.
fn bake_capture_navigation(
    index_path: &Path,
    output: &Path,
    scene: u16,
) -> Result<(), Box<dyn std::error::Error>> {
    let map = astracraft_original_server::capture_maps::map(scene)
        .ok_or_else(|| format!("scene {scene} is not a recovered capture venue"))?;
    let index = SceneTriangleIndex::from_json(&std::fs::read(index_path)?)?;
    let root = index_path.parent().unwrap_or_else(|| Path::new("."));
    let group = if index.scene_of(scene).is_some() {
        scene
    } else {
        index
            .groups()
            .find(|group| index.scene_of(*group) == Some(map.bundle))
            .ok_or_else(|| format!("{} scene is missing from the collision index", map.bundle))?
    };
    let geometry = index
        .load(root, group)?
        .ok_or_else(|| format!("{} collision bundle is missing", map.bundle))?;
    let navigation = CaptureNavigation::bake(map, &geometry)?;
    std::fs::write(output, navigation.to_bytes())?;
    println!(
        "baked capture navigation: scene={} bundle={} cells={} nodes={} tower_reachable={} kit0_reachable={} kit1_reachable={}",
        map.scene,
        map.bundle,
        navigation.cell_count(),
        navigation.node_count(),
        navigation.reachable_nodes(CaptureGoal::Tower),
        navigation.reachable_nodes(CaptureGoal::RepairKit(0)),
        navigation.reachable_nodes(CaptureGoal::RepairKit(1)),
    );
    Ok(())
}

/// Walk every baked capture route from the six real spawn pads.
///
/// The collision index is only used to sample each pad's ground height; the
/// route itself comes from the baked asset. Each goal's `next` chain is
/// followed to its end (or a repeated waypoint / step cap), reporting the
/// remaining distance, the number of direction changes and the outcome.
fn probe_capture_routes(
    index_path: &Path,
    navigation_path: &Path,
    scene: u16,
) -> Result<(), Box<dyn std::error::Error>> {
    let map = astracraft_original_server::capture_maps::map(scene)
        .ok_or_else(|| format!("scene {scene} is not a recovered capture venue"))?;
    let index = SceneTriangleIndex::from_json(&std::fs::read(index_path)?)?;
    let root = index_path.parent().unwrap_or_else(|| Path::new("."));
    let group = if index.scene_of(scene).is_some() {
        scene
    } else {
        index
            .groups()
            .find(|group| index.scene_of(*group) == Some(map.bundle))
            .ok_or_else(|| format!("{} scene is missing from the collision index", map.bundle))?
    };
    let geometry = index
        .load(root, group)?
        .ok_or_else(|| format!("{} collision bundle is missing", map.bundle))?;
    let navigation = CaptureNavigation::read(&std::fs::read(navigation_path)?)?;
    let tower = map.tower;
    println!(
        "capture route probe: scene={} bundle={} cells={} nodes={}",
        map.scene,
        map.bundle,
        navigation.cell_count(),
        navigation.node_count()
    );
    let clearance = astracraft_original_server::world::TANK_REST_CLEARANCE;
    let mut missing = 0u32;
    let mut cycles = 0u32;
    for side in [-1.0f32, 1.0] {
        for lane in [-50.0f32, 0.0, 50.0] {
            let x = tower[0] + lane;
            let z = tower[2] + 75.0 * side;
            let Some(ground) = geometry.ground_under([x, tower[1] + 100.0, z]) else {
                println!("spawn ({x:.0},{z:.0}) -> no collision surface");
                missing += 3;
                continue;
            };
            // Same pose the room's capture_ground_spawn builds.
            let from = [x, ground + clearance, z];
            for (name, goal) in [
                ("tower", CaptureGoal::Tower),
                ("kit-left", CaptureGoal::RepairKit(0)),
                ("kit-right", CaptureGoal::RepairKit(1)),
            ] {
                let mut position = from;
                let mut distance: Option<f32> = None;
                let mut turns = 0u32;
                let mut visited = std::collections::BTreeSet::new();
                let mut previous = [0.0f32; 2];
                let mut has_previous = false;
                let mut outcome = "no-route";
                for _ in 0..2048 {
                    let Some(step) = navigation.step(position, goal) else {
                        break;
                    };
                    if distance.is_none() {
                        distance = Some(step.distance);
                    }
                    let [wx, wy, wz] = step.waypoint;
                    let dx = wx - position[0];
                    let dz = wz - position[2];
                    let length = (dx * dx + dz * dz).sqrt();
                    if length > 0.05 {
                        if has_previous && (previous[0] * dx + previous[1] * dz) / length < 0.866 {
                            turns += 1;
                        }
                        previous = [dx / length, dz / length];
                        has_previous = true;
                    }
                    position = step.waypoint;
                    if step.arrived {
                        outcome = "arrived";
                        break;
                    }
                    // Terminal waypoints are never inserted: the goal cell is
                    // returned as `arrived` on the next step, and inserting it
                    // first would look like a repeated node.
                    let key = (
                        (wx * 4.0).round() as i64,
                        (wy * 4.0).round() as i64,
                        (wz * 4.0).round() as i64,
                    );
                    if !visited.insert(key) {
                        outcome = "cycle";
                        cycles += 1;
                        break;
                    }
                    outcome = "truncated";
                }
                let distance = distance.map_or_else(|| "-".to_string(), |d| format!("{d:.1}"));
                println!(
                    "spawn ({x:.0},{z:.0}) ground={ground:.1} {name} -> distance={distance} turns={turns} {outcome}"
                );
                if outcome != "arrived" && outcome != "cycle" {
                    missing += 1;
                }
            }
        }
    }
    println!("routes: missing={missing} cycles={cycles}");
    if missing != 0 || cycles != 0 {
        return Err(format!("{missing} routes missing, {cycles} cycles").into());
    }
    Ok(())
}
