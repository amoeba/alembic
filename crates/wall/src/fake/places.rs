//! Pretend places for the map: where the clients are, an island, and a dungeon.
//!
//! To see the real ones instead, set `WALL_MAP_DATA` to the folder of a game client. The
//! clients are in places that make sense there too.

use anyhow::Result;
use libalembic::link::{Place, Position, Status};
use libalembic::settings::ClientConfigType;

use crate::map::{self, MapData, Plan, SIDE, Terrain, box_room};

const DUNGEON: u16 = 0x01e3;
/// Has more levels than fit in a window, as some real ones do.
#[cfg(test)]
const TOWER: u16 = 0x8804;

pub fn open(_: &ClientConfigType) -> Result<Box<dyn MapData>> {
    match std::env::var_os("WALL_MAP_DATA") {
        Some(folder) => map::open_folder(folder.into()),
        None => Ok(Box::new(Pretend)),
    }
}

/// Say where a client is, after walking this many meters east and north. The heading is in
/// degrees.
pub fn put(status: &mut Status, pid: u32, walked: (f64, f64), heading: f64) {
    let round = |value: f64| (value * 10.0).round() / 10.0;
    let land = |north: f64, east: f64| Place {
        north: round(north + walked.1 / 240.0),
        east: round(east + walked.0 / 240.0),
    };
    let position = |cell, x: f64, y: f64, z| Position {
        cell,
        x: round(x + walked.0) as f32,
        y: round(y + walked.1) as f32,
        z,
        heading: heading.rem_euclid(360.0).round() as f32,
    };
    let room = |room: u32| u32::from(DUNGEON) << 16 | room;
    (status.place, status.position) = match pid / 40 % 6 {
        // Two who are together.
        1 => (
            Some(land(42.1, 33.6)),
            Some(position(0xa9b4_0019, 84.0, 7.0, 94.0)),
        ),
        2 => (
            Some(land(42.1, 33.6)),
            Some(position(0xa9b4_0019, 90.0, 12.0, 94.0)),
        ),
        3 => (None, Some(position(room(0x256), 70.0, -40.0, 0.0))),
        4 => (None, Some(position(room(0x36a), 40.0, -100.0, 6.0))),
        // From a DLL that doesn't report positions yet, out and indoors.
        5 => (Some(land(-20.5, 12.3)), None),
        _ => (None, None),
    };
}

#[cfg(test)]
pub fn put_in_tower(status: &mut Status) {
    status.position = Some(Position {
        cell: u32::from(TOWER) << 16 | 0x100,
        x: 5.0,
        y: 5.0,
        ..Position::default()
    });
}

struct Pretend;

impl MapData for Pretend {
    fn terrain(&mut self) -> Result<Terrain> {
        const WATER: u16 = 16;
        const GRASS: u16 = 1;
        // As in the game's files, where the lowest bits are for roads.
        let at = |i: usize| {
            let middle = SIDE as f32 / 2.0;
            let [x, y] = [i % SIDE, i / SIDE].map(|side| (side as f32 - middle) / middle);
            let hills = (x * 40.0).sin() * (y * 33.0).cos() * 40.0;
            let coast = 0.8 + 0.08 * (y.atan2(x) * 7.0).sin();
            let height = (coast - x.hypot(y)) * 400.0;
            if height < 0.0 {
                (0.0, WATER << 2)
            } else {
                (height + hills, GRASS << 2)
            }
        };
        let mut colors = vec![0x64dc64; 32];
        colors[usize::from(WATER)] = 0x0a4664;
        let (heights, kinds) = (0..SIDE * SIDE).map(at).unzip();
        Ok(Terrain {
            kinds,
            heights,
            colors,
        })
    }

    fn plan(&mut self, landblock: u16) -> Result<Plan> {
        #[cfg(test)]
        if landblock == TOWER {
            let room = |i: u16| {
                let height = f32::from(i) * 6.0;
                box_room(0x100 + i, [[0.0; 2], [10.0; 2]], height, height)
            };
            return Ok(Plan::new((0..56).map(room).collect(), true));
        }
        if landblock != DUNGEON {
            return Ok(Plan::new(Vec::new(), false));
        }
        let rooms = vec![
            box_room(0x256, [[50.0, -60.0], [90.0, -20.0]], 0.0, 0.0),
            box_room(0x257, [[35.0, -45.0], [50.0, -35.0]], 0.0, 0.0),
            box_room(0x258, [[35.0, -80.0], [45.0, -45.0]], 6.0, 0.0),
            box_room(0x36a, [[20.0, -120.0], [60.0, -80.0]], 6.0, 6.0),
            box_room(0x36b, [[60.0, -105.0], [110.0, -95.0]], 6.0, 6.0),
        ];
        Ok(Plan::new(rooms, true))
    }
}
