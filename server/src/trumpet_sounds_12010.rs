//! Public-distribution sound-setting registry.
//!
//! The setting keys keep the wire-facing lookup shape, while every sound
//! id belongs to an independent 900000-range pool. No game audio is bundled.
//! A public client needs its own asset mapping for these ids; unknown ids
//! remain rejected.

const SOUNDS: &[(u32, u32, u32)] = &[
    (12010, 900100, 1),
    (300001, 900001, 1),
    (300002, 900002, 1),
    (300003, 900003, 1),
    (300004, 900004, 1),
    (301001, 900005, 2),
    (301002, 900006, 2),
    (301003, 900007, 2),
    (301004, 900008, 2),
    (302001, 900009, 1),
    (302002, 900010, 1),
    (302003, 900011, 1),
    (302004, 900012, 1),
    (310001, 900013, 2),
    (310002, 900014, 2),
    (310003, 900015, 2),
    (310004, 900016, 2),
    (380001, 900017, 2),
    (380002, 900018, 2),
    (380003, 900019, 2),
    (380004, 900020, 2),
];

pub(super) fn resolve(setting: u32) -> Option<(u32, u32)> {
    let index = SOUNDS
        .binary_search_by_key(&setting, |entry| entry.0)
        .ok()?;
    let (_, sound_id, sound_type) = SOUNDS[index];
    Some((sound_id, sound_type))
}
