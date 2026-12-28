//! Floor plans of dungeons.

use std::cmp::Reverse;

use super::image::Picture;

/// Meters east, north and up.
pub type Point3 = [f32; 3];
type Point2 = [f32; 2];

/// How far apart levels are at least. The game's are 6 m apart, with landings halfway that
/// aren't levels.
const APART: f32 = 4.5;
/// How much a floor has to go up or down to lead to another level, instead of being uneven.
const SLOPE: f32 = 3.0;
/// How far below a level something can be and still be on it.
const STEP: f32 = 1.0;
/// How many pixels a plan has for each meter, if that isn't too many.
const DETAIL: f32 = 8.0;
const LARGEST: f32 = 4096.0;
/// Further from a landblock's corner than any room is, in meters.
const FURTHEST: f32 = 10_000.0;
/// How much is left empty around a plan, in meters.
const MARGIN: f32 = 4.0;

const FLOOR: u32 = 0x4a5f80;
const WALL: u32 = 0xc3d0e2;
const OTHER_FLOOR: u32 = 0x23282f;
const OTHER_WALL: u32 = 0x333a45;

#[derive(Debug)]
pub struct Room {
    pub number: u16,
    /// Whether the outside can be seen from it, as from most rooms of buildings.
    pub sees_outside: bool,
    pub floors: Vec<Vec<Point2>>,
    walls: Vec<[Point2; 2]>,
    /// How high most of its floor is, which can be uneven, as in caves.
    height: f32,
    /// The lowest and highest points of its floor.
    low: f32,
    high: f32,
}

impl Room {
    /// From its polygons without the openings. `origin` is how high its middle is, which is
    /// usually on the floor, but can be stories away from it.
    pub fn new(
        number: u16,
        sees_outside: bool,
        origin: f32,
        polygons: impl Iterator<Item = Vec<Point3>>,
    ) -> Self {
        let mut room = Self {
            number,
            sees_outside,
            floors: Vec::new(),
            walls: Vec::new(),
            height: origin,
            low: f32::INFINITY,
            high: f32::NEG_INFINITY,
        };
        // Damaged files can have others.
        let usable = |polygon: &Vec<Point3>| {
            polygon.len() >= 3 && polygon.iter().flatten().all(|value| value.abs() < FURTHEST)
        };
        for polygon in polygons.filter(usable) {
            let flat = |at: &Point3| [at[0], at[1]];
            // How much it faces up.
            let up = facing_up(&polygon);
            if up > 0.3 {
                for at in &polygon {
                    room.low = room.low.min(at[2]);
                    room.high = room.high.max(at[2]);
                }
                room.floors.push(polygon.iter().map(flat).collect());
            } else if up.abs() < 0.3 {
                // From above, it's the line between its two corners furthest apart.
                let corners = polygon.iter().map(flat);
                let pairs = corners
                    .clone()
                    .flat_map(|a| corners.clone().map(move |b| [a, b]));
                let length = |[a, b]: &[Point2; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
                room.walls
                    .extend(pairs.max_by(|a, b| length(a).total_cmp(&length(b))));
            }
        }
        if !room.floors.is_empty() {
            room.height = origin.clamp(room.low, room.high);
        }
        room
    }

    /// Whether its floor is on more than one story, as with stairs, and not just uneven.
    fn is_sloped(&self) -> bool {
        self.high - self.low >= SLOPE
    }
}

/// 1 for a floor, 0 for a wall and -1 for a ceiling.
fn facing_up(polygon: &[Point3]) -> f32 {
    let mut normal = [0.0; 3];
    let next = polygon.iter().cycle().skip(1);
    for (a, b) in polygon.iter().zip(next) {
        for i in 0..3 {
            let (j, k) = ((i + 1) % 3, (i + 2) % 3);
            normal[i] += (a[j] - b[j]) * (a[k] + b[k]);
        }
    }
    let length = normal.iter().map(|value| value * value).sum::<f32>().sqrt();
    if length == 0.0 {
        1.0
    } else {
        normal[2] / length
    }
}

/// All rooms of a landblock.
#[derive(Debug)]
pub struct Plan {
    pub rooms: Vec<Room>,
    /// Whether there's nothing but the rooms. Otherwise, they're in or below buildings.
    pub is_dungeon: bool,
    /// How high the floor of each level is, from the lowest.
    pub levels: Vec<f32>,
    /// The southwest and northeast corners, in meters from the landblock's.
    pub corners: [Point2; 2],
}

impl Plan {
    pub fn new(rooms: Vec<Room>, is_dungeon: bool) -> Self {
        // Rooms without a floor are the upper parts of others.
        let floored = rooms.iter().filter(|room| !room.floors.is_empty());
        let mut heights: Vec<f32> = floored.map(|room| room.height).collect();
        heights.sort_by(f32::total_cmp);
        let mut alike: Vec<&[f32]> = heights.chunk_by(|a, b| b - a < 0.1).collect();
        // Levels are where most rooms are. Those between go with the level below them.
        alike.sort_by_key(|heights| Reverse(heights.len()));
        let mut levels: Vec<f32> = Vec::new();
        for height in alike.into_iter().map(|heights| heights[0]) {
            if levels.iter().all(|level| (height - level).abs() >= APART) {
                levels.push(height);
            }
        }
        levels.sort_by(f32::total_cmp);
        let points = || rooms.iter().flat_map(|room| room.floors.iter().flatten());
        let corners = [
            (f32::min as fn(f32, f32) -> f32, -MARGIN),
            (f32::max, MARGIN),
        ];
        let corners = corners.map(|(furthest, margin)| {
            [0, 1].map(|i| {
                let values = points().map(|at| at[i]);
                values.reduce(furthest).unwrap_or(0.0) + margin
            })
        });
        Self {
            rooms,
            is_dungeon,
            levels,
            corners,
        }
    }

    /// Whether there's nothing to show of a dungeon, such as one that only the server has.
    pub fn is_missing(&self) -> bool {
        self.is_dungeon && self.levels.is_empty()
    }

    /// Whether a character in this room is better shown on a plan than on the land.
    pub fn is_below_ground(&self, room: u16) -> bool {
        let room = self.rooms.iter().find(|other| other.number == room);
        self.is_dungeon || room.is_some_and(|room| !room.sees_outside)
    }

    /// How high the floor is under a character in this room, who is this high.
    pub fn height_of(&self, room: u16, height: f32) -> f32 {
        let mut rooms = self.rooms.iter();
        let room = rooms.find(|other| other.number == room && !other.floors.is_empty());
        room.map_or(height, |room| match room.is_sloped() {
            true => height.clamp(room.low, room.high),
            // It could be jumping.
            false => room.height,
        })
    }

    /// The level that something this high is on.
    pub fn level_of(&self, height: f32) -> usize {
        let above = self.levels.iter().skip(1);
        above.take_while(|level| **level <= height + STEP).count()
    }

    /// Slopes and stairs are on every level that a character in them can be on.
    fn is_on(&self, room: &Room, level: usize) -> bool {
        match room.is_sloped() {
            true => (self.level_of(room.low)..=self.level_of(room.high)).contains(&level),
            false => self.level_of(room.height) == level,
        }
    }

    /// Pixels for each meter in `draw`'s picture.
    pub fn detail(&self) -> f32 {
        let [from, to] = self.corners;
        DETAIL.min(LARGEST / (to[0] - from[0]).max(to[1] - from[1]))
    }

    /// Every level, with one of them standing out.
    pub fn draw(&self, level: usize) -> Picture {
        let [from, to] = self.corners;
        let detail = self.detail();
        let size = [0, 1].map(|i| ((to[i] - from[i]) * detail).ceil() as usize);
        let mut picture = Picture::new(size[0], size[1]);
        let pixel = |at: Point2| [(at[0] - from[0]) * detail, (to[1] - at[1]) * detail];
        for (current, floor, wall) in [(false, OTHER_FLOOR, OTHER_WALL), (true, FLOOR, WALL)] {
            let rooms = self.rooms.iter().filter(|room| !room.floors.is_empty());
            let rooms = rooms.filter(|room| self.is_on(room, level) == current);
            for polygon in rooms.clone().flat_map(|room| &room.floors) {
                let corners: Vec<Point2> = polygon.iter().map(|at| pixel(*at)).collect();
                picture.fill(&corners, floor);
            }
            // After all floors, which would cover the walls of the rooms next to them.
            for [a, b] in rooms.flat_map(|room| &room.walls) {
                picture.line(pixel(*a), pixel(*b), wall);
            }
        }
        picture
    }
}

/// A room that's a box, for tests and pretend dungeons. Its floor goes up to `end` in the
/// north.
pub fn box_room(number: u16, corners: [Point2; 2], start: f32, end: f32) -> Room {
    let [[west, south], [east, north]] = corners;
    let floor = vec![
        [west, south, start],
        [east, south, start],
        [east, north, end],
        [west, north, end],
    ];
    let wall = |a: Point2, b: Point2| {
        let at = |[x, y]: Point2, z| [x, y, z];
        vec![
            at(a, start),
            at(b, start),
            at(b, end + 5.0),
            at(a, end + 5.0),
        ]
    };
    let polygons = [
        floor,
        wall([west, south], [east, south]),
        wall([east, south], [east, north]),
        wall([east, north], [west, north]),
        wall([west, north], [west, south]),
    ];
    Room::new(number, false, start.min(end), polygons.into_iter())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Plan {
        let rooms = vec![
            box_room(0x100, [[0.0, 0.0], [10.0, 10.0]], 0.0, 0.0),
            // A slope up to the next level.
            box_room(0x101, [[0.0, 10.0], [10.0, 20.0]], 0.0, 6.0),
            box_room(0x102, [[0.0, 20.0], [10.0, 30.0]], 6.0, 6.0),
        ];
        Plan::new(rooms, true)
    }

    #[test]
    fn knows_levels() {
        let plan = plan();
        assert_eq!(plan.levels, [0.0, 6.0]);
        for (height, level) in [(-3.0, 0), (0.1, 0), (3.0, 0), (5.9, 1), (6.1, 1), (40.0, 1)] {
            assert_eq!(plan.level_of(height), level, "{height}");
        }
        assert_eq!(Plan::new(Vec::new(), true).level_of(3.0), 0);
        // Jumping, and near the top of the slope or jumping there.
        assert_eq!(plan.height_of(0x100, 5.5), 0.0);
        assert_eq!(plan.height_of(0x101, 5.5), 5.5);
        assert_eq!(plan.height_of(0x101, 9.0), 6.0);
        assert_eq!(plan.height_of(0x200, 5.5), 5.5);
    }

    #[test]
    fn rooms_are_on_the_levels_of_who_is_in_them() {
        // Ends just below the next level.
        let stairs = box_room(0x100, [[0.0; 2], [10.0; 2]], 0.0, 5.5);
        let next = box_room(0x101, [[0.0; 2], [10.0; 2]], 6.0, 6.0);
        let plan = Plan::new(vec![stairs, next], true);
        let level = plan.level_of(plan.height_of(0x100, 5.2));
        assert_eq!(level, 1);
        assert!(plan.is_on(&plan.rooms[0], level) && plan.is_on(&plan.rooms[0], 0));
    }

    #[test]
    fn landings_are_not_levels() {
        let room = |height| box_room(0x100, [[0.0; 2], [10.0; 2]], height, height);
        let plan = Plan::new([-3.0, 0.0, 0.0, 3.0, 6.0, 6.0].map(room).into(), true);
        assert_eq!(plan.levels, [0.0, 6.0]);
        assert_eq!(
            [-3.0, 0.0, 3.0, 6.0].map(|h| plan.level_of(h)),
            [0, 0, 0, 1]
        );
        // Everything is on one of them.
        assert!(
            plan.rooms
                .iter()
                .all(|room| (0..2).any(|i| plan.is_on(room, i)))
        );
    }

    #[test]
    fn rooms_are_as_high_as_their_floors() {
        let height = |origin, floor: [f32; 3]| {
            let [a, b, c] = floor;
            let floor = vec![[0.0, 0.0, a], [9.0, 0.0, b], [0.0, 9.0, c]];
            Room::new(0x100, false, origin, [floor].into_iter()).height
        };
        assert_eq!(height(0.0, [-6.0; 3]), -6.0);
        assert_eq!(height(0.0, [3.0; 3]), 3.0);
        // From damaged files.
        let polygons = [vec![], vec![[f32::NAN; 3]; 3], vec![[1e20, 0.0, 0.0]; 3]];
        let room = Room::new(0x100, false, 0.0, polygons.into_iter());
        assert!(room.floors.is_empty() && room.walls.is_empty());
        // As in caves.
        assert_eq!(height(0.0, [-0.5, 0.2, 0.4]), 0.0);
    }

    #[test]
    fn draws_a_level_over_the_others() {
        let plan = plan();
        let detail = plan.detail();
        let color = |picture: &Picture, north: f32| {
            let [from, to] = plan.corners;
            let (x, y) = ((5.0 - from[0]) * detail, (to[1] - north) * detail);
            picture.at(x as usize, y as usize)
        };
        for (level, colors) in [
            (0, [Some(FLOOR), Some(FLOOR), Some(OTHER_FLOOR)]),
            (1, [Some(OTHER_FLOOR), Some(FLOOR), Some(FLOOR)]),
        ] {
            let picture = plan.draw(level);
            assert_eq!(
                [5.0, 15.0, 25.0].map(|north| color(&picture, north)),
                colors
            );
            assert_eq!(color(&picture, -2.0), None);
        }
    }

    #[test]
    fn basements_are_below_ground() {
        let room = |sees_outside| Room {
            sees_outside,
            ..box_room(0x100, [[0.0, 0.0], [10.0, 10.0]], 0.0, 0.0)
        };
        assert!(!Plan::new(vec![room(true)], false).is_below_ground(0x100));
        assert!(Plan::new(vec![room(false)], false).is_below_ground(0x100));
        assert!(Plan::new(vec![room(true)], true).is_below_ground(0x100));
        assert!(!Plan::new(vec![room(false)], false).is_below_ground(0x101));
    }
}
