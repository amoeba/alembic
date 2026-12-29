//! Where everyone's characters are: on a map of the land, and on floor plans of the
//! dungeons they're in. Both are drawn from the files of the game client that's set up.

mod dats;
mod image;
mod plan;

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context as _, Result, bail, ensure};
use gpui::{
    AnyElement, Bounds, Context, Corners, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    PathBuilder, Pixels, Point, RenderImage, ScrollEvent, SharedString, Task, Window, canvas, div,
    point, prelude::*, px, rgb, rgba, size,
};
use libalembic::link::{Place, Position};
use libalembic::settings::ClientConfigType;
use libalembic::validation::is_windows_path;

use crate::pages::Page;
use crate::wine::RelayStatus;
use crate::{Client, Rect, Wall, ui};
use dats::Dats;
use image::{Images, Picture};
pub use plan::{Plan, box_room};

/// How many corners the land's squares have, along each side of it.
pub const SIDE: usize = 2041;
/// How long each side of a square is, in meters.
const SQUARE: f32 = 24.0;
/// How long each side of a landblock is.
const LANDBLOCK: f32 = 192.0;
/// How many squares from the west and south the middle of the map is, where the game's
/// coordinates are 0. Each whole number of theirs is 10 squares.
const MIDDLE: f64 = 1019.5;

const LIST_WIDTH: f32 = 220.0;
/// Pixels for each meter, to start with if a character is picked.
const LAND_SCALE: f32 = 0.1;
const PLAN_SCALE: f32 = 2.5;
/// The closest you can get.
const LARGEST_LAND_SCALE: f32 = 2.0;
const LARGEST_PLAN_SCALE: f32 = 40.0;
/// Labels of characters closer than this, in pixels, go below each other.
const TOGETHER: f32 = 24.0;
const MARKER: f32 = 24.0;
/// How much of the pane's height the levels leave for the buttons below them.
const ZOOM_BUTTONS: f32 = 72.0;
/// How far the mouse has to go before it drags the map, instead of clicking.
const DRAG: f32 = 4.0;

const PICKED: u32 = 0xffd24a;
const OTHERS: u32 = 0xffffff;
const OUTLINE: u32 = 0x101216;

/// The land, by its corners from the southwest to the northeast, one row after another.
pub struct Terrain {
    /// Which kind of terrain, and whether there's a road.
    pub kinds: Vec<u16>,
    /// In meters.
    pub heights: Vec<f32>,
    /// Of each kind, as 0xRRGGBB.
    pub colors: Vec<u32>,
}

/// What maps are drawn from. Reading it is slow.
pub trait MapData: Send {
    fn terrain(&mut self) -> Result<Terrain>;
    /// The rooms of a landblock. It's empty if there are none.
    fn plan(&mut self, landblock: u16) -> Result<Plan>;
}

/// Open the files of a game client.
pub fn open(client: &ClientConfigType) -> Result<Box<dyn MapData>> {
    open_folder(folder_of(client)?)
}

fn folder_of(client: &ClientConfigType) -> Result<PathBuf> {
    let path = client.client_path();
    let path = match client.wine_prefix() {
        Some(prefix) if is_windows_path(path) => in_prefix(&prefix, path)?,
        _ => path.to_path_buf(),
    };
    let folder = path.parent().context("the client isn't in a folder")?;
    Ok(folder.into())
}

/// Where a client in a Wine prefix is, whichever drive it's on.
pub fn in_prefix(prefix: &Path, path: &Path) -> Result<PathBuf> {
    let text = path.to_string_lossy().replace('\\', "/");
    let (drive, rest) = text
        .split_once(":/")
        .context("the client isn't on a drive")?;
    let drive = match drive.to_ascii_lowercase().as_str() {
        "c" => prefix.join("drive_c"),
        drive => prefix.join("dosdevices").join(format!("{drive}:")),
    };
    Ok(rest
        .split('/')
        .fold(drive, |folder, name| in_folder(&folder, name)))
}

/// A file or folder by its name, in which capitals don't matter to Wine and Windows.
pub fn in_folder(folder: &Path, name: &str) -> PathBuf {
    let exact = folder.join(name);
    if exact.exists() {
        return exact;
    }
    let same =
        |found: &std::ffi::OsStr| found.to_string_lossy().to_lowercase() == name.to_lowercase();
    let mut entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let found = entries.find(|entry| same(&entry.file_name()));
    found.map_or(exact, |entry| entry.path())
}

pub fn open_folder(folder: PathBuf) -> Result<Box<dyn MapData>> {
    if !folder.is_dir() {
        bail!("There's no folder {}", folder.display());
    }
    Ok(Box::new(Dats::open(&folder)?))
}

/// How a slow thing is going.
enum Slow<T> {
    /// Dropping the task gives up on it.
    Loading {
        _task: Task<()>,
    },
    Ready(T),
    Failed(SharedString),
}

type Data = Arc<Mutex<Box<dyn MapData>>>;

/// The picture of a landblock's rooms, with one level standing out.
struct Floor {
    landblock: u16,
    level: usize,
    images: Images,
}

/// Everything about the page, except for the characters.
#[derive(Default)]
pub struct MapState {
    /// Whose files the rest is from.
    client: Option<ClientConfigType>,
    /// The files, and the picture of the land.
    land: Option<Slow<(Data, Images)>>,
    /// Of every landblock with a character in a room.
    plans: BTreeMap<u16, Slow<Arc<Plan>>>,
    floor: Option<Floor>,
    /// The landblock and level of the next floor, while it's being drawn.
    drawing: Option<(u16, usize, Task<()>)>,

    /// Whose map to show, and whom to follow. None for the land.
    picked: Option<u32>,
    /// Where the picked character was when we last knew.
    last_spot: Option<LastSpot>,
    /// The landblock whose rooms are shown, or None for the land.
    shown: Option<u16>,
    /// The level to show, if it's not the picked character's.
    level: Option<usize>,
    /// What's in the middle, in meters, if it's not the picked character.
    center: Option<[f32; 2]>,
    /// Pixels for each meter, once that's been changed.
    scale: Option<f32>,
    /// Where the mouse last was, while it drags the map.
    drag: Option<Point<Pixels>>,
    /// Whether the map moved since the mouse was pressed, so that wasn't a click.
    dragged: bool,
    /// Where the map was last drawn in the window.
    pane: Rc<Cell<Bounds<Pixels>>>,
    /// How many of the screen's pixels each of the window's has, along each side.
    pixels: f32,
    /// Pictures that the window can forget.
    old: Vec<Arc<RenderImage>>,
}

/// Where a character is, on our maps.
#[derive(Clone, Debug, PartialEq)]
enum Spot {
    /// Meters from the southwest corner of the land.
    Land([f32; 2]),
    /// In a landblock's rooms, in meters from its corner, and how high the room is.
    Below(u16, [f32; 2], f32),
    /// Why we can't tell.
    Unknown(SharedString),
}

struct LastSpot {
    spot: Spot,
    /// Whether it's from a DLL that reports positions, and not only coordinates outdoors.
    exact: bool,
}

/// What part of a map is in view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// The size of the pane, in pixels.
    size: [f32; 2],
    center: [f32; 2],
    scale: f32,
}

impl Camera {
    /// Where something is in the pane. North is up.
    fn to_pane(self, at: [f32; 2]) -> [f32; 2] {
        [
            self.size[0] / 2.0 + (at[0] - self.center[0]) * self.scale,
            self.size[1] / 2.0 - (at[1] - self.center[1]) * self.scale,
        ]
    }

    fn to_map(self, at: [f32; 2]) -> [f32; 2] {
        [
            self.center[0] + (at[0] - self.size[0] / 2.0) / self.scale,
            self.center[1] - (at[1] - self.size[1] / 2.0) / self.scale,
        ]
    }

    /// Get closer or further away, without moving what's at this place in the pane.
    fn zoom(self, scale: f32, around: [f32; 2]) -> Self {
        let fixed = self.to_map(around);
        let moved = Self { scale, ..self };
        let now = moved.to_map(around);
        let center = [0, 1].map(|i| self.center[i] + fixed[i] - now[i]);
        Self { center, ..moved }
    }
}

/// The game's coordinates, in meters from the southwest corner of the land.
fn from_place(place: Place) -> [f32; 2] {
    [place.east, place.north].map(|value| ((value * 10.0 + MIDDLE) * f64::from(SQUARE)) as f32)
}

fn to_place(at: [f32; 2]) -> Place {
    let [east, north] = at.map(|value| (f64::from(value / SQUARE) - MIDDLE) / 10.0);
    Place { north, east }
}

fn on_land(position: Position) -> [f32; 2] {
    let [north, east] = position.landblock().to_le_bytes().map(f32::from);
    [
        east * LANDBLOCK + position.x,
        north * LANDBLOCK + position.y,
    ]
}

impl MapState {
    fn plan(&self, landblock: u16) -> Option<&Arc<Plan>> {
        match self.plans.get(&landblock) {
            Some(Slow::Ready(plan)) => Some(plan),
            _ => None,
        }
    }

    fn spot(&self, client: &Client) -> Spot {
        let Some(status) = &client.status else {
            return Spot::Unknown(match client.links.is_empty() {
                true => "Doesn't have Alembic's DLL".into(),
                false => "Not in the world".into(),
            });
        };
        let indoors = Spot::Unknown("Indoors".into());
        // DLLs from before positions only know this.
        let Some(position) = status.position else {
            let land = status.place.map(|place| Spot::Land(from_place(place)));
            return land.unwrap_or(indoors);
        };
        let Some(room) = position.room() else {
            return Spot::Land(on_land(position));
        };
        let landblock = position.landblock();
        match self.plans.get(&landblock) {
            Some(Slow::Ready(plan)) if plan.is_below_ground(room) => {
                let height = plan.height_of(room, position.z);
                Spot::Below(landblock, [position.x, position.y], height)
            }
            Some(Slow::Ready(_)) => Spot::Land(on_land(position)),
            Some(Slow::Failed(error)) => Spot::Unknown(error.clone()),
            Some(Slow::Loading { .. }) | None => indoors,
        }
    }

    /// The corners of the map that's shown, in meters.
    fn corners(&self) -> [[f32; 2]; 2] {
        let plan = self.shown.and_then(|landblock| self.plan(landblock));
        plan.map_or([[0.0; 2], [SIDE as f32 * SQUARE; 2]], |plan| plan.corners)
    }

    /// The scale at which the whole map just fits.
    fn fit(&self, size: [f32; 2]) -> f32 {
        let [from, to] = self.corners();
        let scale = |i: usize| size[i].max(1.0) / (to[i] - from[i]).max(1.0);
        scale(0).min(scale(1)).min(self.largest_scale())
    }

    fn largest_scale(&self) -> f32 {
        match self.shown {
            Some(_) => LARGEST_PLAN_SCALE,
            None => LARGEST_LAND_SCALE,
        }
    }

    /// `followed` is where the picked character is, if it's on this map.
    fn camera(&self, size: [f32; 2], followed: Option<[f32; 2]>) -> Camera {
        let [from, to] = self.corners();
        let fit = self.fit(size);
        let start = match (followed, self.shown) {
            (None, _) => fit,
            (Some(_), Some(_)) => fit.max(PLAN_SCALE),
            (Some(_), None) => fit.max(LAND_SCALE),
        };
        let scale = self.scale.unwrap_or(start).clamp(fit, self.largest_scale());
        let center = self.center.or(followed.filter(|_| scale > fit));
        let center = center.unwrap_or([0, 1].map(|i| (from[i] + to[i]) / 2.0));
        Camera {
            size,
            // Nothing beyond the map's edges is in view, unless all of it is.
            center: [0, 1].map(|i| {
                let half = (size[i] / scale).min(to[i] - from[i]) / 2.0;
                center[i].max(from[i] + half).min(to[i] - half)
            }),
            scale,
        }
    }

    fn reset_view(&mut self) {
        (self.center, self.scale, self.level) = (None, None, None);
    }

    /// Stop following a client that's gone. Its PID could be another's next time.
    pub fn forget(&mut self, pid: u32) {
        if self.picked == Some(pid) {
            self.pick(None);
        }
    }

    pub fn pick(&mut self, pid: Option<u32>) {
        if self.picked != pid {
            (self.last_spot, self.shown) = (None, None);
        }
        self.picked = pid;
        self.reset_view();
    }

    /// A client's character left the world, and the next one can be somewhere else.
    pub fn left_world(&mut self, pid: u32) {
        if self.picked == Some(pid) {
            self.last_spot = None;
        }
    }

    /// Forget everything from the files.
    fn forget_data(&mut self) {
        if let Some(Slow::Ready((_, images))) = self.land.take() {
            self.old.extend(images.into_all());
        }
        self.plans.clear();
        (self.last_spot, self.shown) = (None, None);
        self.reset_view();
        self.set_floor(None);
        self.drawing = None;
    }

    fn set_floor(&mut self, floor: Option<Floor>) {
        if let Some(old) = std::mem::replace(&mut self.floor, floor) {
            self.old.extend(old.images.into_all());
        }
    }

    /// The level to show, and the one that the picked character is on.
    fn levels(&self, plan: &Plan, followed: Option<f32>) -> (usize, Option<usize>) {
        let own = followed.map(|height| plan.level_of(height));
        let last = plan.levels.len().saturating_sub(1);
        (self.level.or(own).unwrap_or(0).min(last), own)
    }
}

/// Read or draw something, without holding up the window.
fn work<T: Send + 'static>(
    cx: &mut Context<Wall>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut MapState, T) + 'static,
) -> Task<()> {
    let work = cx.background_executor().spawn(async move { work() });
    cx.spawn(async move |this, cx| {
        let result = work.await;
        let _ = this.update(cx, |wall, cx| {
            done(&mut wall.map, result);
            cx.notify();
        });
    })
}

impl Wall {
    /// Where the picked character is, or was before it went through a portal or into rooms
    /// that aren't read yet, or before its DLL had to connect again.
    fn picked_spot(&self) -> Option<Spot> {
        let client = self.clients.get(&self.map.picked?)?;
        let known = match self.map.spot(client) {
            Spot::Unknown(_) => None,
            known => Some(known),
        };
        let status = client.status.as_ref();
        let position = status.and_then(|status| status.position);
        let plan = position.and_then(|position| self.map.plans.get(&position.landblock()));
        // Rooms that couldn't be read aren't about to be known.
        let unreadable = matches!(plan, Some(Slow::Failed(_)));
        // DLLs from before positions don't say if a character is in a portal or just indoors,
        // where it could stay.
        let last = self.map.last_spot.as_ref();
        let last = last.filter(|last| !unreadable && (last.exact || status.is_none()));
        known.or_else(|| last.map(|last| last.spot.clone()))
    }

    /// Remember where the picked character is. Has to come after everything its DLL reports,
    /// also while another page is open.
    pub fn track_on_map(&mut self) {
        let client = self.map.picked.and_then(|pid| self.clients.get(&pid));
        let status = client.and_then(|client| client.status.as_ref());
        let exact = status.is_some_and(|status| status.position.is_some());
        let live = client.map(|client| self.map.spot(client));
        // Rooms are only read while this page is open. Until then it's somewhere else.
        let unread = exact && self.page != Page::Map;
        match live {
            Some(Spot::Unknown(_)) if !unread && self.picked_spot().is_some() => {}
            Some(Spot::Unknown(_)) | None => self.map.last_spot = None,
            Some(spot) => self.map.last_spot = Some(LastSpot { spot, exact }),
        }
    }

    /// Get what the page is about to show. Has to come before every `map_page`.
    pub fn prepare_map(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for image in std::mem::take(&mut self.map.old) {
            let _ = window.drop_image(image);
        }
        self.map.pixels = window.scale_factor();
        self.read_land(cx);
        self.read_plans(cx);

        self.track_on_map();
        let spot = self.picked_spot();
        let shown = match &spot {
            Some(Spot::Below(landblock, ..)) => Some(*landblock),
            _ => None,
        };
        if self.map.shown != shown {
            self.map.shown = shown;
            self.map.reset_view();
        }
        if self.map.center.is_none() && self.followed().is_none() {
            // The scale was for the character that was in the middle.
            self.map.scale = None;
        }
        self.draw_floor(spot, cx);
    }

    fn read_land(&mut self, cx: &mut Context<Self>) {
        let config = self.config.read(cx);
        let client = config.client();
        let known = self.map.client.as_ref();
        if !match (client, known) {
            (Some(client), Some(known)) => client.is_same(known),
            (None, None) => true,
            _ => false,
        } {
            let client = client.cloned();
            self.map.forget_data();
            self.map.client = client;
        }
        let (Some(client), None) = (self.map.client.clone(), &self.map.land) else {
            return;
        };
        let open = self.config.read(cx).sources.map;
        let read = move || {
            let mut data = open(&client)?;
            let images = Images::new(Picture::of_land(&data.terrain()?));
            Ok((Arc::new(Mutex::new(data)), images))
        };
        let task = work(cx, read, |map, land: Result<_>| {
            map.land = Some(match land {
                Ok(land) => Slow::Ready(land),
                Err(error) => Slow::Failed(format!("{error:#}").into()),
            });
        });
        self.map.land = Some(Slow::Loading { _task: task });
    }

    /// Read the rooms around every character that's in one, and forget the others.
    fn read_plans(&mut self, cx: &mut Context<Self>) {
        let Some(Slow::Ready((data, _))) = &self.map.land else {
            return;
        };
        let data = data.clone();
        let statuses = self
            .clients
            .values()
            .filter_map(|client| client.status.as_ref());
        let positions = statuses.filter_map(|status| status.position);
        let indoors = positions.filter(|position| position.room().is_some());
        let mut needed: BTreeSet<u16> = indoors.map(Position::landblock).collect();
        // It's still shown while its character is on the way elsewhere.
        needed.extend(self.map.shown);
        self.map
            .plans
            .retain(|landblock, _| needed.contains(landblock));
        for landblock in needed {
            if self.map.plans.contains_key(&landblock) {
                continue;
            }
            let data = data.clone();
            let read = move || {
                let mut data = data.lock().unwrap_or_else(PoisonError::into_inner);
                data.plan(landblock)
            };
            let task = work(cx, read, move |map, plan| {
                let plan = plan.and_then(|plan| {
                    ensure!(!plan.is_missing(), "the game's files don't have any");
                    Ok(plan)
                });
                let plan = match plan {
                    Ok(plan) => Slow::Ready(Arc::new(plan)),
                    Err(error) => {
                        eprintln!("Couldn't read the rooms of {landblock:04X}: {error:#}");
                        Slow::Failed("Indoors, but its rooms couldn't be read".into())
                    }
                };
                map.plans.insert(landblock, plan);
            });
            self.map
                .plans
                .insert(landblock, Slow::Loading { _task: task });
        }
    }

    fn draw_floor(&mut self, spot: Option<Spot>, cx: &mut Context<Self>) {
        let Some(landblock) = self.map.shown else {
            self.map.set_floor(None);
            self.map.drawing = None;
            return;
        };
        let Some(plan) = self.map.plan(landblock).cloned() else {
            return;
        };
        let height = match spot {
            Some(Spot::Below(_, _, height)) => Some(height),
            _ => None,
        };
        let (level, _) = self.map.levels(&plan, height);
        let floor = self.map.floor.as_ref();
        if floor.is_some_and(|floor| (floor.landblock, floor.level) == (landblock, level)) {
            // Any other isn't needed any more.
            self.map.drawing = None;
            return;
        }
        let drawing = self.map.drawing.as_ref();
        if plan.levels.is_empty()
            || drawing.is_some_and(|(of, at, _)| (*of, *at) == (landblock, level))
        {
            return;
        }
        let task = work(
            cx,
            move || Images::new(plan.draw(level)),
            move |map, images| {
                map.drawing = None;
                map.set_floor(Some(Floor {
                    landblock,
                    level,
                    images,
                }));
            },
        );
        self.map.drawing = Some((landblock, level, task));
    }

    /// Where the picked character is, if it's on the map that's shown.
    fn followed(&self) -> Option<[f32; 2]> {
        match (self.picked_spot()?, self.map.shown) {
            (Spot::Land(at), None) => Some(at),
            (Spot::Below(landblock, at, _), Some(shown)) if landblock == shown => Some(at),
            _ => None,
        }
    }

    pub fn map_camera(&self) -> Camera {
        let size = self.map.pane.get().size;
        let size = [size.width, size.height].map(f32::from);
        self.map.camera(size, self.followed())
    }

    /// Get closer by this factor, around a place in the pane.
    fn zoom_map(&mut self, factor: f32, around: Option<[f32; 2]>) {
        let camera = self.map_camera();
        let fit = self.map.fit(camera.size);
        let scale = (camera.scale * factor).clamp(fit, self.map.largest_scale());
        self.map.scale = Some(scale);
        // Following a character keeps it in the middle.
        if self.map.center.is_some() || self.followed().is_none() {
            let middle = camera.size.map(|size| size / 2.0);
            self.map.center = Some(camera.zoom(scale, around.unwrap_or(middle)).center);
        }
    }

    fn drag_map(&mut self, event: &MouseMoveEvent) -> bool {
        if event.pressed_button != Some(MouseButton::Left) {
            self.map.drag = None;
        }
        let Some(from) = self.map.drag else {
            return false;
        };
        let moved = event.position - from;
        if !self.map.dragged && f32::from(moved.x).hypot(f32::from(moved.y)) < DRAG {
            return false;
        }
        self.map.dragged = true;
        let camera = self.map_camera();
        self.map.center = Some([
            camera.center[0] - f32::from(moved.x) / camera.scale,
            camera.center[1] + f32::from(moved.y) / camera.scale,
        ]);
        // It would otherwise change with whether the picked character's place is known.
        self.map.scale = Some(camera.scale);
        self.map.drag = Some(event.position);
        true
    }

    pub fn map_page(&self, area: Rect, cx: &mut Context<Self>) -> AnyElement {
        let list = LIST_WIDTH.min(area.w / 2.0);
        div()
            .size_full()
            .flex()
            .child(self.map_list(list, cx))
            .child(self.map_pane([area.w - list, area.h], cx))
            .into_any_element()
    }

    /// Everyone, and where they are. Click one to see it on its map.
    fn map_list(&self, width: f32, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let row = |id: u32, chosen: bool, name: String, about: SharedString| {
            div()
                .id(("on-map", id as usize))
                .debug_selector(move || format!("on-map-{id}"))
                .flex_none()
                .px_2()
                .py(px(6.0))
                .rounded_md()
                .cursor_pointer()
                .when(chosen, |row| row.bg(rgb(ui::CHOSEN)))
                .when(!chosen, |row| row.hover(|row| row.bg(rgb(ui::HOVER))))
                .child(div().text_sm().truncate().child(name))
                .child(div().text_xs().text_color(rgb(ui::MUTED)).child(about))
        };
        let land = row(
            0,
            self.map.picked.is_none(),
            "Dereth".into(),
            "The whole land".into(),
        );
        let land = land.on_click(cx.listener(|wall, _, _, cx| {
            wall.map.pick(None);
            cx.notify();
        }));
        let rows = self.open_clients().map(|pid| {
            let client = &self.clients[&pid];
            let about = match self.map.spot(client) {
                Spot::Land(at) => to_place(at).to_string().into(),
                Spot::Below(landblock, _, height) => self.describe_level(landblock, height),
                Spot::Unknown(why) => why,
            };
            let chosen = self.map.picked == Some(pid);
            let can_inject = client.links.is_empty() && self.relay.0 == RelayStatus::Connected;
            row(pid, chosen, self.numbered_name(pid), about)
                .on_click(cx.listener(move |wall, _, _, cx| {
                    wall.map.pick(Some(pid));
                    cx.notify();
                }))
                .when(can_inject, |row| {
                    row.child(div().flex().pt_1().child(self.dll_button(pid, client, cx)))
                })
        });
        div()
            .id("map-list")
            .flex_none()
            .w(px(width))
            .h_full()
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .border_r_1()
            .border_color(rgb(ui::BORDER))
            .child(land)
            .children(rows.collect::<Vec<_>>())
    }

    fn describe_level(&self, landblock: u16, height: f32) -> SharedString {
        let plan = self.map.plan(landblock);
        let kind = match plan.is_some_and(|plan| plan.is_dungeon) {
            true => "Dungeon",
            // Or below one.
            false => "In a building at",
        };
        let name = format!("{kind} {landblock:04X}");
        match plan {
            Some(plan) if plan.levels.len() > 1 => {
                let level = plan.level_of(height) + 1;
                format!("{name}, level {level} of {}", plan.levels.len()).into()
            }
            _ => name.into(),
        }
    }

    fn map_pane(&self, size: [f32; 2], cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let camera = self.map.camera(size, self.followed());
        let message = |text: SharedString| {
            div()
                .size_full()
                .p_4()
                .flex()
                .flex_col()
                .gap_4()
                .items_center()
                .justify_center()
                .text_color(rgb(ui::MUTED))
                .child(text)
        };
        let pane = div()
            .id("map")
            .debug_selector(|| "map".into())
            .relative()
            .w(px(size[0]))
            .h_full()
            .overflow_hidden();
        let land = match &self.map.land {
            None => {
                let text = "Maps are drawn from the game's files, but no game client is set up.";
                return pane.child(message(text.into()));
            }
            Some(Slow::Loading { .. }) => {
                return pane.child(message("Reading the map from the game's files…".into()));
            }
            Some(Slow::Failed(error)) => {
                let again = ui::button("map-again", "Try Again").text_color(rgb(ui::TEXT));
                let again = again.on_click(cx.listener(|wall, _, _, cx| {
                    wall.map.forget_data();
                    cx.notify();
                }));
                return pane
                    .child(message(format!("Couldn't read the map. {error}").into()).child(again));
            }
            Some(Slow::Ready((_, land))) => land,
        };

        // The picture, its northwest corner and how many meters each pixel is.
        let picture = match self.map.shown {
            // Each pixel is around its corner of the land's squares.
            None => {
                let north = (SIDE as f32 - 0.5) * SQUARE;
                Some((land, [-SQUARE / 2.0, north], SQUARE))
            }
            Some(landblock) => {
                let floor = self.map.floor.as_ref();
                let floor = floor.filter(|floor| floor.landblock == landblock);
                floor.zip(self.map.plan(landblock)).map(|(floor, plan)| {
                    let [from, to] = plan.corners;
                    (&floor.images, [from[0], to[1]], 1.0 / plan.detail())
                })
            }
        };
        let picture = picture.map(|(images, corner, meters)| {
            // How many of the window's pixels each of the picture's gets.
            let zoom = meters * camera.scale;
            let whole = images.at_scale(1.0).size(0);
            let whole = [whole.width.0, whole.height.0].map(|side| side as f32 * zoom);
            (
                images.at_scale(zoom * self.map.pixels),
                camera.to_pane(corner),
                whole,
            )
        });
        let bounds = self.map.pane.clone();
        let drawing = canvas(
            move |at, _, _| bounds.set(at),
            move |at, _, window, _| {
                let Some((image, [x, y], [width, height])) = picture else {
                    return;
                };
                let corner = at.origin + point(px(x), px(y));
                let whole = Bounds::new(corner, size_of(width, height));
                let _ = window.paint_image(whole, whole, Corners::default(), image, 0, false);
            },
        );

        pane.cursor_grab()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|wall, event: &MouseDownEvent, _, _| {
                    wall.map.drag = Some(event.position);
                    wall.map.dragged = false;
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|wall, _, _, _| wall.map.drag = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|wall, _, _, _| wall.map.drag = None),
            )
            .on_mouse_move(cx.listener(|wall, event: &MouseMoveEvent, _, cx| {
                if wall.drag_map(event) {
                    cx.notify();
                }
            }))
            .on_scroll(cx.listener(|wall, event: &ScrollEvent, _, cx| {
                let up = f32::from(event.delta.pixel_delta(px(40.0)).y);
                let at = event.position - wall.map.pane.get().origin;
                let at = [at.x, at.y].map(f32::from);
                wall.zoom_map((up * 0.005).clamp(-1.0, 1.0).exp(), Some(at));
                cx.notify();
            }))
            .child(drawing.absolute().size_full())
            .children(self.map_markers(camera, cx))
            .children(self.level_buttons(size[1], cx))
            .child(self.zoom_buttons(cx))
    }

    /// An arrow for each character on this map, and their names.
    fn map_markers(&self, camera: Camera, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let plan = self
            .map
            .shown
            .and_then(|landblock| self.map.plan(landblock));
        let level = self.map.floor.as_ref().map(|floor| floor.level);
        let mut arrows = Vec::new();
        // The places of labels, and whose they are.
        let mut labels: Vec<([f32; 2], Vec<u32>)> = Vec::new();
        let mut pids: Vec<u32> = self.open_clients().collect();
        // The picked one goes over the others.
        pids.sort_by_key(|pid| self.map.picked == Some(*pid));
        for pid in pids {
            let client = &self.clients[&pid];
            let (at, elsewhere) = match (self.map.spot(client), plan) {
                (Spot::Land(at), None) if self.map.shown.is_none() => (at, false),
                (Spot::Below(landblock, at, height), Some(plan))
                    if self.map.shown == Some(landblock) =>
                {
                    (
                        at,
                        level.is_some_and(|level| level != plan.level_of(height)),
                    )
                }
                _ => continue,
            };
            let at = camera.to_pane(at);
            if (0..2).any(|i| at[i] < 0.0 || at[i] > camera.size[i]) {
                continue;
            }
            let position = client.status.as_ref().and_then(|status| status.position);
            let color = match self.map.picked == Some(pid) {
                true => PICKED,
                false => OTHERS,
            };
            arrows.push(
                div()
                    .id(("marker", pid as usize))
                    .debug_selector(move || format!("marker-{pid}"))
                    .absolute()
                    .left(px(at[0] - MARKER / 2.0))
                    .top(px(at[1] - MARKER / 2.0))
                    .size(px(MARKER))
                    .cursor_pointer()
                    // On another level.
                    .when(elsewhere, |marker| marker.opacity(0.45))
                    .on_click(cx.listener(move |wall, _, _, cx| {
                        // Not also whoever is behind it.
                        cx.stop_propagation();
                        if !wall.map.dragged {
                            wall.play(Some(pid));
                            cx.notify();
                        }
                    }))
                    .child(arrow(position.map(|position| position.heading), color))
                    .into_any_element(),
            );
            let close = |to: &[f32; 2]| (0..2).all(|i| (to[i] - at[i]).abs() < TOGETHER);
            match labels.iter_mut().find(|(to, _)| close(to)) {
                Some((_, pids)) => pids.push(pid),
                None => labels.push((at, vec![pid])),
            }
        }
        let labels = labels.into_iter().map(|(at, pids)| {
            let names = pids.into_iter().map(|pid| {
                div()
                    .id(("marker-name", pid as usize))
                    .debug_selector(move || format!("marker-name-{pid}"))
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded_sm()
                    .bg(rgba(0x101216cc))
                    .hover(|name| name.bg(rgb(ui::BORDER)))
                    .text_xs()
                    .whitespace_nowrap()
                    .text_color(rgb(match self.map.picked == Some(pid) {
                        true => PICKED,
                        false => ui::TEXT,
                    }))
                    .cursor_pointer()
                    .on_click(cx.listener(move |wall, _, _, cx| {
                        // Not also whoever is behind it.
                        cx.stop_propagation();
                        if !wall.map.dragged {
                            wall.play(Some(pid));
                            cx.notify();
                        }
                    }))
                    .child(self.numbered_name(pid))
            });
            div()
                .absolute()
                .left(px(at[0] + MARKER / 2.0))
                .top(px(at[1] - 9.0))
                .flex()
                .flex_col()
                .items_start()
                .gap(px(1.0))
                .children(names)
                .into_any_element()
        });
        arrows.extend(labels.collect::<Vec<_>>());
        arrows
    }

    /// The levels of a dungeon, as they are above each other.
    fn level_buttons(
        &self,
        height_of_pane: f32,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let landblock = self.map.shown?;
        let plan = self
            .map
            .plan(landblock)
            .filter(|plan| plan.levels.len() > 1)?;
        let height = match self.picked_spot()? {
            Spot::Below(_, _, height) => Some(height),
            _ => None,
        };
        let (shown, own) = self.map.levels(plan, height);
        let buttons = (0..plan.levels.len()).rev().map(|level| {
            let label = match own == Some(level) {
                true => format!("● Level {}", level + 1),
                false => format!("Level {}", level + 1),
            };
            ui::pill(("map-level", level), level == shown)
                .flex_none()
                .text_right()
                .child(label)
                .on_click(cx.listener(move |wall, _, _, cx| {
                    // Its own level can change.
                    wall.map.level = (own != Some(level)).then_some(level);
                    cx.notify();
                }))
        });
        Some(
            panel()
                .debug_selector(|| "map-levels".into())
                .top_2()
                .right_2()
                // This doesn't also zoom the map.
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(
                    // Some dungeons have more levels than fit.
                    div()
                        .id("map-level-list")
                        .max_h(px((height_of_pane - ZOOM_BUTTONS).max(0.0)))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(buttons.collect::<Vec<_>>()),
                ),
        )
    }

    fn zoom_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let zoom = |id, label, factor| {
            ui::pill(("map-zoom", id), false)
                .child(label)
                .on_click(cx.listener(move |wall, _, _, cx| {
                    wall.zoom_map(factor, None);
                    cx.notify();
                }))
        };
        let map = &self.map;
        let moved = map.center.is_some() || map.scale.is_some() || map.level.is_some();
        panel()
            .bottom_2()
            .right_2()
            .when(moved, |panel| {
                panel.child(
                    ui::pill(("map-reset", 0), false)
                        .child("Reset")
                        .on_click(cx.listener(|wall, _, _, cx| {
                            wall.map.reset_view();
                            cx.notify();
                        })),
                )
            })
            .child(zoom(0, "−", 1.0 / 1.5))
            .child(zoom(1, "+", 1.5))
    }
}

fn size_of(width: f32, height: f32) -> gpui::Size<Pixels> {
    size(px(width), px(height))
}

/// Buttons on top of the map, which don't drag it.
fn panel() -> gpui::Div {
    div()
        .absolute()
        .flex()
        .gap_1()
        .p_1()
        .rounded_md()
        .bg(rgba(0x16181ce6))
        .cursor_default()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// Points where a character faces, in degrees clockwise from north, or is a square on its
/// corner if we don't know.
fn arrow(heading: Option<f32>, color: u32) -> impl IntoElement {
    const POINTED: [[f32; 2]; 4] = [[0.0, -8.0], [5.5, 6.5], [0.0, 3.5], [-5.5, 6.5]];
    const SQUARE: [[f32; 2]; 4] = [[0.0, -5.5], [5.5, 0.0], [0.0, 5.5], [-5.5, 0.0]];
    canvas(
        |_, _, _| {},
        move |at, _, window, _| {
            let shape = if heading.is_some() { POINTED } else { SQUARE };
            let (sin, cos) = heading.unwrap_or(0.0).to_radians().sin_cos();
            let corners = shape
                .map(|[x, y]| at.center() + point(px(x * cos - y * sin), px(x * sin + y * cos)));
            let outline = PathBuilder::stroke(px(3.0));
            for (mut path, color) in [(outline, OUTLINE), (PathBuilder::fill(), color)] {
                path.add_polygon(&corners, true);
                if let Ok(path) = path.build() {
                    window.paint_path(path, rgb(color));
                }
            }
        },
    )
    .size_full()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use libalembic::client_config::WindowsClientConfig;
    use libalembic::link::Status;

    use super::*;

    fn close(a: [f32; 2], b: [f32; 2]) -> bool {
        (0..2).all(|i| (a[i] - b[i]).abs() < 0.1)
    }

    #[test]
    fn cells_and_coordinates_agree() {
        // Next to Holtburg, as the game shows it.
        let position = Position {
            cell: 0xa9b4_0019,
            x: 84.0,
            y: 7.1,
            ..Position::default()
        };
        assert_eq!(to_place(on_land(position)).to_string(), "42.1N, 33.6E");
        let place = Place {
            north: -101.95,
            east: 0.05,
        };
        assert!(close(from_place(place), [1020.0 * SQUARE, 0.0]));
    }

    #[test]
    fn clients_without_wine_are_where_they_say() {
        // With a drive and backslashes on Windows.
        let folder = std::env::temp_dir().join("Asheron's Call");
        let client = ClientConfigType::Windows(WindowsClientConfig {
            name: "Test".into(),
            client_path: folder.join("acclient.exe"),
            dlls: Vec::new(),
            selected_dll: None,
        });
        assert_eq!(folder_of(&client).unwrap(), folder);
    }

    // There's no Wine on Windows, where `Z:` isn't the name of a folder.
    #[cfg(not(windows))]
    #[test]
    fn clients_can_be_on_any_drive() {
        let find = |path: &str| in_prefix(Path::new("/wine"), Path::new(path)).unwrap();
        let c = find(r"C:\AC\acclient.exe");
        assert_eq!(c, Path::new("/wine/drive_c/AC/acclient.exe"));
        assert_eq!(find("c:/AC/acclient.exe"), c);
        let z = find(r"Z:\home\me\acclient.exe");
        assert_eq!(z, Path::new("/wine/dosdevices/z:/home/me/acclient.exe"));
    }

    #[test]
    fn capitals_in_paths_do_not_matter() {
        let prefix = std::env::temp_dir().join(format!("wall-capitals-{}", std::process::id()));
        let folder = prefix.join("drive_c/Turbine/Asheron's Call");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("Client_Portal.dat"), []).unwrap();
        let client = in_prefix(
            &prefix,
            Path::new(r"c:\turbine\asheron's call\acclient.exe"),
        );
        let portal = in_folder(&folder, "client_portal.dat");
        let there = portal.is_file();
        std::fs::remove_dir_all(&prefix).unwrap();
        // As paths, since Windows also takes either kind of slash.
        let lowercase = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
        let client = client.unwrap();
        assert_eq!(lowercase(client.parent().unwrap()), lowercase(&folder));
        assert!(there);
    }

    #[test]
    fn zooming_keeps_what_is_under_the_mouse() {
        let camera = Camera {
            size: [800.0, 600.0],
            center: [100.0, 50.0],
            scale: 2.0,
        };
        assert_eq!(camera.to_pane([110.0, 60.0]), [420.0, 280.0]);
        let mouse = [100.0, 500.0];
        let closer = camera.zoom(5.0, mouse);
        assert!(close(camera.to_map(mouse), closer.to_map(mouse)));
        assert_eq!(closer.scale, 5.0);
    }

    #[test]
    fn the_whole_map_is_in_the_middle() {
        let size = [800.0, 600.0];
        let mut map = MapState::default();
        let whole = map.camera(size, None);
        map.center = Some([1000.0, 40_000.0]);
        assert_eq!(map.camera(size, None), whole);
        // Closer, it only goes as far as the edges.
        map.scale = Some(whole.scale * 4.0);
        let camera = map.camera(size, None);
        assert!(camera.to_map([0.0; 2])[0].abs() < 1.0);
    }

    #[test]
    fn shows_what_is_known_about_each_client() {
        let mut map = MapState::default();
        let mut client = Client::default();
        let unknown = |text: &str| Spot::Unknown(text.to_string().into());
        assert_eq!(map.spot(&client), unknown("Doesn't have Alembic's DLL"));
        client.links = HashSet::from([0]);
        assert_eq!(map.spot(&client), unknown("Not in the world"));

        // From an old DLL.
        client.status = Some(Status::default());
        assert_eq!(map.spot(&client), unknown("Indoors"));
        let place = Place {
            north: 0.0,
            east: 0.0,
        };
        client.status.as_mut().unwrap().place = Some(place);
        assert_eq!(map.spot(&client), Spot::Land(from_place(place)));

        let position = Position {
            cell: 0x01e3_0100,
            x: 5.0,
            y: -5.0,
            z: 6.0,
            heading: 0.0,
        };
        client.status.as_mut().unwrap().position = Some(position);
        assert_eq!(map.spot(&client), unknown("Indoors"));
        let mut read = |is_dungeon| {
            let mut room = box_room(0x100, [[0.0, -10.0], [10.0, 0.0]], 6.0, 6.0);
            room.sees_outside = true;
            let plan = Slow::Ready(Arc::new(Plan::new(vec![room], is_dungeon)));
            map.plans.insert(0x01e3, plan);
            map.spot(&client)
        };
        assert_eq!(read(true), Spot::Below(0x01e3, [5.0, -5.0], 6.0));
        // A house isn't worth leaving the land for.
        assert_eq!(read(false), Spot::Land(on_land(position)));
    }
}
