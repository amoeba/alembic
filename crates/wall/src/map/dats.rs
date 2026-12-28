//! Reads what maps are drawn from out of the game's own files: the land and rooms in
//! `client_cell_1.dat`, and the rooms' shapes in `client_portal.dat`.
//!
//! The layouts are from ACE's `ACE.DatLoader`. asheron-rs opens the files, but doesn't read
//! these kinds yet.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Cursor};
use std::path::Path;

use anyhow::{Context as _, Result, anyhow, ensure};
use asheron_rs::dat::reader::dat_block_reader::DatBlockReader;
use asheron_rs::dat::reader::{DatDatabaseHeader, DatDirectoryHeader};

use super::plan::{Plan, Point3, Room};
use super::{MapData, SIDE, Terrain};

/// How large a directory's node is.
const NODE: u32 = 0x6b4;
/// How large blocks can be. The game's are 256 and 1024 bytes, and asheron-rs panics or never
/// ends if they're too small.
const BLOCKS: std::ops::RangeInclusive<u32> = 64..=0x1_0000;
/// Larger than any file that maps are drawn from. A damaged size could be anything.
const LARGEST: u32 = 4 << 20;
/// More than any tree in the game's files has. A broken one could go on forever.
const DEEPEST: usize = 200;
/// How many corners the squares of a landblock have, along each side.
const CORNERS: usize = 9;
/// The only region, which is Dereth.
const REGION: u32 = 0x1300_0000;
/// Terrain that's in the region first.
const FIRST_TERRAIN: &[u8] = b"BarrenRock";

fn failed(error: Box<dyn std::error::Error>) -> anyhow::Error {
    anyhow!("{error}")
}

/// One of the game's archives of numbered files.
struct Dat {
    file: BufReader<File>,
    root: u32,
    block: u32,
}

impl Dat {
    fn open(path: &Path) -> Result<Self> {
        let open = || -> Result<Self> {
            let mut file = BufReader::new(File::open(path)?);
            let header = DatDatabaseHeader::read(&mut file).map_err(failed)?;
            ensure!(
                BLOCKS.contains(&header.block_size),
                "it isn't one of the game's files, or is damaged"
            );
            Ok(Self {
                file,
                root: header.btree,
                block: header.block_size,
            })
        };
        open().with_context(|| format!("Couldn't read {}", path.display()))
    }

    fn node(&mut self, at: u32) -> Result<DatDirectoryHeader> {
        let bytes = DatBlockReader::read(&mut self.file, at, NODE, self.block).map_err(failed)?;
        DatDirectoryHeader::read(&mut Cursor::new(bytes)).map_err(failed)
    }

    /// None if there's no such file.
    fn read(&mut self, id: u32) -> Result<Option<Vec<u8>>> {
        let mut at = self.root;
        for _ in 0..DEEPEST {
            let node = self.node(at)?;
            match node
                .entries
                .binary_search_by_key(&id, |entry| entry.object_id)
            {
                Ok(i) => {
                    let (at, size) = (node.entries[i].file_offset, node.entries[i].file_size);
                    return self.contents(at, size).map(Some);
                }
                Err(i) => match node.branches.get(i) {
                    Some(branch) if node.branches[0] != 0 => at = *branch,
                    _ => return Ok(None),
                },
            }
        }
        Err(anyhow!("its directory doesn't end"))
    }

    fn contents(&mut self, at: u32, size: u32) -> Result<Vec<u8>> {
        // asheron-rs would take a long time and a lot of memory.
        ensure!(size <= LARGEST, "a file is too large");
        DatBlockReader::read(&mut self.file, at, size, self.block).map_err(failed)
    }

    fn need(&mut self, id: u32) -> Result<Vec<u8>> {
        self.read(id)?
            .with_context(|| format!("There's no file {id:#010x}"))
    }

    /// Where every file that's `wanted` is, and its size. Faster than finding many files
    /// one by one.
    fn find(&mut self, wanted: impl Fn(u32) -> bool) -> Result<Vec<(u32, u32, u32)>> {
        let mut found = Vec::new();
        let mut nodes = vec![(self.root, 0)];
        while let Some((at, depth)) = nodes.pop() {
            ensure!(depth < DEEPEST, "its directory doesn't end");
            let node = self.node(at)?;
            if node.branches[0] != 0 {
                let branches = node.branches.iter().take(node.entries.len() + 1);
                nodes.extend(branches.map(|branch| (*branch, depth + 1)));
            }
            let entries = node.entries.iter().filter(|entry| wanted(entry.object_id));
            found.extend(entries.map(|e| (e.object_id, e.file_offset, e.file_size)));
        }
        Ok(found)
    }
}

/// Reads numbers one after another. The files are little-endian.
struct Bytes<'a> {
    all: &'a [u8],
    at: usize,
}

impl<'a> Bytes<'a> {
    fn new(all: &'a [u8]) -> Self {
        Self { all, at: 0 }
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        let rest = self.all.get(self.at..).unwrap_or_default();
        let bytes = rest.first_chunk().context("a file ends too early")?;
        self.at += N;
        Ok(*bytes)
    }

    fn skip(&mut self, count: usize) {
        self.at = self.at.saturating_add(count);
    }

    /// Go on at the next multiple of 4.
    fn align(&mut self) {
        self.at = self.at.next_multiple_of(4);
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take::<1>()?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take()?))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take()?))
    }

    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.take()?))
    }

    fn point(&mut self) -> Result<Point3> {
        Ok([self.f32()?, self.f32()?, self.f32()?])
    }
}

/// The height in meters of each step that landblocks can have, and the color of each kind
/// of terrain, as 0xRRGGBB.
fn read_region(bytes: &[u8]) -> Result<(Vec<f32>, Vec<u32>)> {
    let mut region = Bytes::new(bytes);
    // Its ID, number and version, its name, and the size of the land.
    region.skip(12);
    let name = region.u16()?;
    region.skip(name.into());
    region.align();
    region.skip(32);
    let heights = (0..256).map(|_| region.f32()).collect::<Result<_>>()?;

    // The sky, sounds and scenery come before the terrain, and have no fixed size.
    let first = bytes
        .windows(FIRST_TERRAIN.len())
        .position(|bytes| bytes == FIRST_TERRAIN);
    let first = first.context("the region has no terrain")?;
    // It starts with how many kinds there are, and the length of the name.
    region.at = first.checked_sub(6).context("the region has no terrain")?;
    let count = region.u32()?;
    let color = |_| {
        let name = region.u16()?;
        region.skip(name.into());
        region.align();
        let color = region.u32()?;
        let scenes = region.u32()?;
        region.skip(scenes as usize * 4);
        Ok(color & 0xff_ffff)
    };
    let colors = (0..count).map(color).collect::<Result<_>>()?;
    Ok((heights, colors))
}

/// The shape of a room.
struct Shape {
    /// The numbers of the polygons that are openings.
    openings: Vec<u16>,
    polygons: Vec<(u16, Vec<Point3>)>,
}

/// What a tree of polygons is for, which decides what's in it.
#[derive(Clone, Copy, PartialEq)]
enum Tree {
    Cell,
    Physics,
    Drawing,
}

fn read_polygons(
    bytes: &mut Bytes,
    count: u32,
    corners: &HashMap<u16, Point3>,
) -> Result<Vec<(u16, Vec<Point3>)>> {
    const NO_FRONT: u8 = 4;
    const NO_BACK: u8 = 8;
    const TWO_SIDES: u32 = 2;
    let read = |_| {
        let number = bytes.u16()?;
        let count = bytes.u8()?;
        let stippling = bytes.u8()?;
        let sides = bytes.u32()?;
        // The surfaces of both sides.
        bytes.skip(4);
        let corner = |_| {
            let corner = bytes.u16()?;
            let corner = corners.get(&corner);
            corner.copied().context("a polygon has an unknown corner")
        };
        let polygon = (0..count).map(corner).collect::<Result<_>>()?;
        // Where the corners are on the surfaces.
        if stippling & NO_FRONT == 0 {
            bytes.skip(count.into());
        }
        if sides == TWO_SIDES && stippling & NO_BACK == 0 {
            bytes.skip(count.into());
        }
        Ok((number, polygon))
    };
    (0..count).map(read).collect()
}

/// We have no use for trees, but what comes after them does.
fn skip_tree(bytes: &mut Bytes, tree: Tree, depth: usize) -> Result<()> {
    const PLANE: usize = 16;
    const SPHERE: usize = 16;
    ensure!(depth < DEEPEST, "a tree doesn't end");
    // Backwards in the file.
    let mut kind = bytes.take::<4>()?;
    kind.reverse();
    if &kind == b"LEAF" {
        bytes.skip(4);
        if tree == Tree::Physics {
            bytes.skip(4 + SPHERE);
            let polygons = bytes.u32()?;
            bytes.skip(polygons as usize * 2);
        }
        return Ok(());
    }
    bytes.skip(PLANE);
    let branches = match &kind {
        b"BPnn" | b"BPIn" | b"BpIN" | b"BpnN" => 1,
        b"BPIN" | b"BPnN" | b"PORT" => 2,
        _ => 0,
    };
    for _ in 0..branches {
        skip_tree(bytes, tree, depth + 1)?;
    }
    if &kind == b"PORT" {
        if tree == Tree::Drawing {
            bytes.skip(SPHERE);
            let (polygons, openings) = (bytes.u32()?, bytes.u32()?);
            bytes.skip(polygons as usize * 2 + openings as usize * 4);
        }
        return Ok(());
    }
    if tree != Tree::Cell {
        bytes.skip(SPHERE);
    }
    if tree == Tree::Drawing {
        let polygons = bytes.u32()?;
        bytes.skip(polygons as usize * 2);
    }
    Ok(())
}

/// A set of shapes, by number.
fn read_environment(bytes: &[u8]) -> Result<HashMap<u32, Shape>> {
    let mut bytes = Bytes::new(bytes);
    bytes.skip(4);
    let count = bytes.u32()?;
    let mut shapes = HashMap::new();
    for _ in 0..count {
        let number = bytes.u32()?;
        let (drawn, solid, openings) = (bytes.u32()?, bytes.u32()?, bytes.u32()?);
        ensure!(bytes.u32()? == 1, "a room has unknown corners");
        let mut corners = HashMap::new();
        for _ in 0..bytes.u32()? {
            let corner = bytes.u16()?;
            let surfaces = bytes.u16()?;
            corners.insert(corner, bytes.point()?);
            // Its normal, and where it is on each surface.
            bytes.skip(12 + 8 * usize::from(surfaces));
        }
        let polygons = read_polygons(&mut bytes, drawn, &corners)?;
        let openings = (0..openings).map(|_| bytes.u16()).collect::<Result<_>>()?;
        bytes.align();
        skip_tree(&mut bytes, Tree::Cell, 0)?;
        read_polygons(&mut bytes, solid, &corners)?;
        skip_tree(&mut bytes, Tree::Physics, 0)?;
        if bytes.u32()? != 0 {
            skip_tree(&mut bytes, Tree::Drawing, 0)?;
        }
        bytes.align();
        shapes.insert(number, Shape { openings, polygons });
    }
    Ok(shapes)
}

/// Where a room is, and which shape it has.
struct Cell {
    sees_outside: bool,
    environment: u32,
    shape: u32,
    origin: Point3,
    /// W, X, Y and Z.
    turn: [f32; 4],
}

fn read_cell(bytes: &[u8]) -> Result<Cell> {
    const SEES_OUTSIDE: u32 = 1;
    let mut bytes = Bytes::new(bytes);
    bytes.skip(4);
    let flags = bytes.u32()?;
    bytes.skip(4);
    let (surfaces, _openings) = (bytes.u8()?, bytes.u8()?);
    bytes.skip(2 + 2 * usize::from(surfaces));
    Ok(Cell {
        sees_outside: flags & SEES_OUTSIDE != 0,
        environment: 0x0d00_0000 | u32::from(bytes.u16()?),
        shape: bytes.u16()?.into(),
        origin: bytes.point()?,
        turn: [bytes.f32()?, bytes.f32()?, bytes.f32()?, bytes.f32()?],
    })
}

impl Cell {
    /// Where a corner of the room's shape is in its landblock.
    fn place(&self, corner: Point3) -> Point3 {
        let [w, axis @ ..] = self.turn;
        let cross = |a: Point3, b: Point3| {
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ]
        };
        let once = cross(axis, corner).map(|value| value * 2.0);
        let twice = cross(axis, once);
        std::array::from_fn(|i| corner[i] + w * once[i] + twice[i] + self.origin[i])
    }
}

/// How many rooms a landblock has, and whether it has buildings.
fn read_landblock_info(bytes: &[u8]) -> Result<(u16, bool)> {
    let mut bytes = Bytes::new(bytes);
    bytes.skip(4);
    let rooms = bytes.u32()?;
    let objects = bytes.u32()?;
    bytes.skip(objects as usize * 32);
    let rooms = rooms.try_into().context("a landblock has too many rooms")?;
    Ok((rooms, bytes.u16()? != 0))
}

pub struct Dats {
    cell: Dat,
    portal: Dat,
    /// Dungeons are built from few of them.
    environments: HashMap<u32, HashMap<u32, Shape>>,
}

impl Dats {
    /// Open the files in this folder. They're only ever read.
    pub fn open(folder: &Path) -> Result<Self> {
        Ok(Self {
            cell: Dat::open(&super::in_folder(folder, "client_cell_1.dat"))?,
            portal: Dat::open(&super::in_folder(folder, "client_portal.dat"))?,
            environments: HashMap::new(),
        })
    }

    fn room(&mut self, id: u32) -> Result<Option<Room>> {
        // Numbers can be left out.
        let Some(bytes) = self.cell.read(id)? else {
            return Ok(None);
        };
        let cell = read_cell(&bytes)?;
        if !self.environments.contains_key(&cell.environment) {
            let shapes = read_environment(&self.portal.need(cell.environment)?)?;
            self.environments.insert(cell.environment, shapes);
        }
        let shape = self.environments[&cell.environment].get(&cell.shape);
        let shape = shape.context("a room has an unknown shape")?;
        let polygons = shape.polygons.iter();
        let solid = polygons.filter(|(number, _)| !shape.openings.contains(number));
        let placed = solid.map(|(_, polygon)| polygon.iter().map(|at| cell.place(*at)).collect());
        Ok(Some(Room::new(
            id as u16,
            cell.sees_outside,
            cell.origin[2],
            placed,
        )))
    }
}

/// The kinds of terrain at a landblock's corners, and the numbers of their heights.
fn read_land(bytes: &[u8]) -> Result<(Vec<u16>, Vec<u8>)> {
    let mut bytes = Bytes::new(bytes);
    bytes.skip(8);
    let corners = 0..CORNERS * CORNERS;
    let kinds = corners
        .clone()
        .map(|_| bytes.u16())
        .collect::<Result<_>>()?;
    let heights = corners.map(|_| bytes.u8()).collect::<Result<_>>()?;
    Ok((kinds, heights))
}

impl MapData for Dats {
    fn terrain(&mut self) -> Result<Terrain> {
        let (steps, colors) = read_region(&self.portal.need(REGION)?)?;
        let mut terrain = Terrain {
            kinds: vec![0; SIDE * SIDE],
            heights: vec![0.0; SIDE * SIDE],
            colors,
        };
        let mut landblocks = self.cell.find(|id| id & 0xffff == 0xffff)?;
        // In the order they're in the file, to not jump around in it.
        landblocks.sort_by_key(|(_, at, _)| *at);
        let (count, mut damaged) = (landblocks.len(), 0);
        for (id, at, size) in landblocks {
            let (east, north) = ((id >> 24) as usize, (id >> 16 & 0xff) as usize);
            if east == 0xff || north == 0xff {
                continue;
            }
            let bytes = self
                .cell
                .contents(at, size)
                .and_then(|bytes| read_land(&bytes));
            let Ok((kinds, heights)) = bytes else {
                damaged += 1;
                continue;
            };
            // Each shares its edges with the next.
            for i in 0..CORNERS * CORNERS {
                let (x, y) = (i / CORNERS, i % CORNERS);
                let corner = (north * (CORNERS - 1) + y) * SIDE + east * (CORNERS - 1) + x;
                terrain.kinds[corner] = kinds[i];
                terrain.heights[corner] = steps[usize::from(heights[i])];
            }
        }
        // The rest is still worth showing.
        if damaged > 0 {
            eprintln!("Couldn't read {damaged} of the map's {count} landblocks");
        }
        ensure!(damaged < count, "none of the land could be read");
        Ok(terrain)
    }

    fn plan(&mut self, landblock: u16) -> Result<Plan> {
        let landblock = u32::from(landblock) << 16;
        let info = self.cell.read(landblock | 0xfffe)?;
        let (count, buildings) = match info {
            Some(info) => read_landblock_info(&info)?,
            None => (0, false),
        };
        let mut rooms = Vec::new();
        for number in 0..u32::from(count) {
            let id = landblock | (0x100 + number);
            match self.room(id) {
                Ok(room) => rooms.extend(room),
                // The others are still worth showing.
                Err(error) => eprintln!("Couldn't read the room {id:08X}: {error:#}"),
            }
        }
        Ok(Plan::new(rooms, !buildings))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rooms_are_turned_into_place() {
        // A quarter turn to the left.
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let cell = Cell {
            sees_outside: false,
            environment: 0,
            shape: 0,
            origin: [10.0, 20.0, 30.0],
            turn: [half, 0.0, 0.0, half],
        };
        let placed = cell.place([1.0, 0.0, 2.0]);
        for (value, expected) in placed.into_iter().zip([10.0, 21.0, 32.0]) {
            assert!((value - expected).abs() < 1e-5, "{placed:?}");
        }
    }

    #[test]
    fn short_files_are_errors() {
        assert!(read_cell(&[0; 20]).is_err());
        assert!(read_land(&[0; 8 + 81 * 3 - 1]).is_err());
        assert!(read_land(&[0; 8 + 81 * 3]).is_ok());
        assert!(read_environment(&[0, 0, 0, 0, 1, 0, 0, 0]).is_err());
        assert!(read_region(&[0; 2000]).is_err());
        assert!(read_landblock_info(&[0; 6]).is_err());
    }

    #[test]
    fn files_without_contents_are_errors() {
        // As an interrupted download leaves them.
        let path = std::env::temp_dir().join(format!("wall-empty-{}.dat", std::process::id()));
        std::fs::write(&path, [0; 4096]).unwrap();
        let opened = Dat::open(&path);
        std::fs::remove_file(&path).unwrap();
        assert!(opened.is_err());
    }

    #[test]
    fn files_with_damaged_sizes_are_errors() {
        let path = std::env::temp_dir().join(format!("wall-large-{}.dat", std::process::id()));
        std::fs::write(&path, [0; 4096]).unwrap();
        let file = BufReader::new(File::open(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
        let (root, block) = (0, 256);
        let mut dat = Dat { file, root, block };
        assert!(dat.contents(0, u32::MAX).is_err());
        assert!(dat.contents(0, 100).is_ok());
    }

    /// ```sh
    /// WALL_MAP_DATA="/path/to/Asheron's Call" cargo test real_files -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "needs the game's files, in the folder that WALL_MAP_DATA says"]
    fn real_files() {
        let folder = std::env::var_os("WALL_MAP_DATA").expect("WALL_MAP_DATA isn't set");
        let start = std::time::Instant::now();
        let mut dats = Dats::open(Path::new(&folder)).unwrap();
        let terrain = dats.terrain().unwrap();
        println!("land in {:?}", start.elapsed());
        assert!(terrain.colors.len() >= 32);
        assert!(terrain.heights.iter().any(|height| *height > 500.0));

        let start = std::time::Instant::now();
        let landblocks = dats.cell.find(|id| id & 0xffff == 0xfffe).unwrap();
        let (mut dungeons, mut rooms, mut slowest) = (0, 0, Default::default());
        let (mut inside, mut closed) = (0, 0);
        let mut levels = Vec::new();
        for (id, ..) in &landblocks {
            let start = std::time::Instant::now();
            let plan = dats.plan((id >> 16) as u16).unwrap();
            slowest = start.elapsed().max(slowest);
            rooms += plan.rooms.len();
            if plan.rooms.is_empty() {
                continue;
            }
            if plan.is_dungeon {
                dungeons += 1;
                levels.push(plan.levels.len());
                if id >> 16 == 0x01e3 || id >> 16 == 0x0379 {
                    println!("levels of {:04X}: {:?}", id >> 16, plan.levels);
                }
                assert!(!plan.levels.is_empty() || plan.rooms.iter().all(|r| r.floors.is_empty()));
            } else {
                inside += plan.rooms.len();
                closed += plan.rooms.iter().filter(|room| !room.sees_outside).count();
            }
        }
        println!(
            "{dungeons} dungeons, {rooms} rooms in {:?}, at most {slowest:?} each",
            start.elapsed()
        );
        levels.sort();
        let middle = levels[levels.len() / 2];
        println!(
            "levels: {middle} in the middle, at most {:?}",
            levels.last()
        );
        println!("{inside} rooms among buildings, {closed} of them without a view");
        assert!(dungeons > 0);
    }
}
