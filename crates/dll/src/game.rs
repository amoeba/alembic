//! Calls into the client. Only use these on its main thread: see `hooks::frame`.
//!
//! The addresses are for the final (2016) acclient.exe. Names and signatures are from
//! the symbols of the 2013 build.

use std::ffi::c_void;
use std::mem::transmute;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use libalembic::link::{Part, Place, Position, Shown, Status, Vital, is_command};

use crate::hooks::world;

/// `bool SceneTool::m_RenderUIObjects`. The game looks at it before it draws the UI in each
/// frame, and never changes it.
const RENDER_UI: usize = 0x0081_8C0C;

/// `CPlayerSystem *`
const PLAYER_SYSTEM: usize = 0x0087_119C;
/// `CPlayerSystem::player_initialized`
const PLAYER_INITIALIZED: usize = 0x215;

/// `SmartBox *SmartBox::smartbox`
const SMART_BOX: usize = 0x0083_DA58;
/// `SmartBox::player`, a `CPhysicsObj *`
const PLAYER: usize = 0xF8;
/// `CPhysicsObj::m_position`: `objcell_id`, and `frame.m_fOrigin`
const CELL_ID: usize = 0x4C;
const ORIGIN: usize = 0x84;
/// `CPhysicsObj::cell`, which is null while it's nowhere, such as in a portal.
const CELL: usize = 0x90;

/// `Turbine_GUID`s of the player description's class and interface.
const PLAYER_DESC_CLASS: usize = 0x007B_5AD0;
const PLAYER_DESC_INTERFACE: usize = 0x007A_4988;

/// `static InterfaceSystem *InterfaceSystem::GetInstance()`
type GetInstance = extern "cdecl" fn() -> *mut c_void;
/// `TResult InterfaceSystem::GetClass(Turbine_GUID const &, Interface **)`
type GetClass = extern "thiscall" fn(
    This: *mut c_void,
    result: *mut i32,
    class: usize,
    interface: *mut *mut Interface,
) -> *mut i32;
/// `int CACQualities::InqAttribute2nd(unsigned long, unsigned long &, int) const`
type InqAttribute2nd =
    extern "thiscall" fn(This: *mut Interface, kind: u32, value: *mut u32, raw: i32) -> i32;
/// `bool CPlayerSystem::InqPlayerCoords(double &, double &)`
type InqPlayerCoords =
    extern "thiscall" fn(This: *mut c_void, east: *mut f64, north: *mut f64) -> bool;
/// `bool CPlayerSystem::IsOutside()`
type IsOutside = extern "thiscall" fn(This: *mut c_void) -> bool;
/// `float CPhysicsObj::get_heading() const`
type GetHeading = extern "thiscall" fn(This: *mut c_void) -> f32;

/// `static ClientCommunicationSystem *ClientCommunicationSystem::GetCommunicationSystem()`
type GetCommunicationSystem = extern "cdecl" fn() -> *mut c_void;
/// `bool ClientCommunicationSystem::OnChatCommand(PStringBase<unsigned short> const &,
/// unsigned long)`. The number is of the chat window to answer in.
type OnChatCommand =
    extern "thiscall" fn(This: *mut c_void, line: *const Text, window: u32) -> bool;
/// `PStringBase<unsigned short>::PStringBase(unsigned short const *)`
type NewText = extern "thiscall" fn(This: *mut Text, text: *const u16) -> *mut Text;

/// An answer for any other window doesn't show in this one.
const MAIN_CHAT_WINDOW: u32 = 0;

/// The client's `PStringBase<unsigned short>`: points at the text in a counted buffer.
#[repr(transparent)]
struct Text(*mut u16);

/// What comes before the text, a `PSRefBuffer`.
#[repr(C)]
struct TextBuffer {
    methods: *const extern "thiscall" fn(This: *mut TextBuffer, free: u32) -> *mut c_void,
    references: AtomicI32,
    _sizes: [u32; 3],
}

impl Text {
    unsafe fn new(text: &str) -> Self {
        let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let mut new = Self(null_mut());
        unsafe { transmute::<usize, NewText>(0x0040_2730)(&mut new, text.as_ptr()) };
        new
    }
}

impl Drop for Text {
    /// As the client does everywhere it drops one.
    fn drop(&mut self) {
        unsafe {
            let buffer = self.0.cast::<TextBuffer>().sub(1);
            if (*buffer).references.fetch_sub(1, Ordering::SeqCst) == 1 {
                (*(*buffer).methods)(buffer, 1);
            }
        }
    }
}

#[repr(C)]
struct Interface {
    methods: *const InterfaceMethods,
}

#[repr(C)]
struct InterfaceMethods {
    _unused: [usize; 3],
    query_interface: extern "thiscall" fn(
        This: *mut Interface,
        result: *mut i32,
        interface: usize,
        found: *mut *mut Interface,
    ) -> *mut i32,
    _add_ref: usize,
    release: extern "thiscall" fn(This: *mut Interface) -> u32,
}

/// A counted reference to one of the client's objects.
struct Reference(*mut Interface);

impl Drop for Reference {
    fn drop(&mut self) {
        unsafe { ((*(*self.0).methods).release)(self.0) };
    }
}

/// The player's `CACQualities`, found the way `gmVitalsUI::Update` does.
unsafe fn player_qualities() -> Option<Reference> {
    unsafe {
        let system = transmute::<usize, GetInstance>(0x0040_6D10)();
        if system.is_null() {
            return None;
        }
        let mut result = 0;
        let mut class = null_mut();
        let get_class: GetClass = transmute(0x0040_6570_usize);
        get_class(system, &mut result, PLAYER_DESC_CLASS, &mut class);
        if class.is_null() {
            return None;
        }
        let class = Reference(class);

        let mut qualities = null_mut();
        ((*(*class.0).methods).query_interface)(
            class.0,
            &mut result,
            PLAYER_DESC_INTERFACE,
            &mut qualities,
        );
        (result >= 0 && !qualities.is_null()).then_some(Reference(qualities))
    }
}

/// The `CPlayerSystem`, if a character is in the world.
unsafe fn player_system() -> Option<*mut c_void> {
    unsafe {
        let system = *(PLAYER_SYSTEM as *const *mut c_void);
        let ready = !system.is_null() && *system.byte_add(PLAYER_INITIALIZED).cast::<u8>() != 0;
        ready.then_some(system)
    }
}

/// Do what typing a command into the chat window does. Does nothing if it isn't one, or if
/// no character is in the world.
pub unsafe fn type_line(line: &str) {
    unsafe {
        if !is_command(line) || player_system().is_none() {
            return;
        }
        let system = transmute::<usize, GetCommunicationSystem>(0x0056_F230)();
        if system.is_null() {
            return;
        }
        let line = Text::new(line);
        transmute::<usize, OnChatCommand>(0x0058_21A0)(system, &line, MAIN_CHAT_WINDOW);
    }
}

/// Round to a tenth, so that a character who's standing still has nothing new to report.
fn tenth(value: f32) -> f32 {
    (value * 10.0).round() / 10.0
}

/// Where the player's character is. None while it's in a portal.
unsafe fn position() -> Option<Position> {
    unsafe {
        let smart_box = *(SMART_BOX as *const *mut c_void);
        if smart_box.is_null() {
            return None;
        }
        let player = *smart_box.byte_add(PLAYER).cast::<*mut c_void>();
        if player.is_null() || (*player.byte_add(CELL).cast::<*mut c_void>()).is_null() {
            return None;
        }
        let [x, y, z] = *player.byte_add(ORIGIN).cast::<[f32; 3]>();
        let heading = transmute::<usize, GetHeading>(0x0051_2010)(player);
        // JSON has no way to write others, and then nothing would be sent.
        if ![x, y, z, heading].iter().all(|value| value.is_finite()) {
            return None;
        }
        Some(Position {
            cell: *player.byte_add(CELL_ID).cast::<u32>(),
            x: tenth(x),
            y: tenth(y),
            z: tenth(z),
            heading: heading.round(),
        })
    }
}

/// None when no character is in the world.
pub unsafe fn status() -> Option<Status> {
    unsafe {
        let system = player_system()?;
        let qualities = player_qualities()?;
        let inquire: InqAttribute2nd = transmute(0x0059_2D20_usize);
        let vital = |max_kind| {
            let mut vital = Vital::default();
            inquire(qualities.0, max_kind, &mut vital.max, 0);
            inquire(qualities.0, max_kind + 1, &mut vital.now, 0);
            vital
        };

        let is_outside: IsOutside = transmute(0x0055_E5C0_usize);
        let coordinates: InqPlayerCoords = transmute(0x0056_0E00_usize);
        let (mut north, mut east) = (0.0, 0.0);
        let found = is_outside(system) && coordinates(system, &mut east, &mut north);

        Some(Status {
            health: vital(1),
            stamina: vital(3),
            mana: vital(5),
            place: found.then_some(Place { north, east }),
            position: position(),
        })
    }
}

/// Whether to draw the UI while a character is in the world.
static UI_SHOWN: AtomicBool = AtomicBool::new(true);

/// Which parts of the game to draw. Safe on any thread.
pub fn shown() -> Shown {
    Shown {
        ui: UI_SHOWN.load(Ordering::Relaxed),
        world: world::SHOWN.load(Ordering::Relaxed),
    }
}

/// Draw a part of the game, or leave it out. For the UI, that's from the next `update_ui`.
pub fn show(part: Part, on: bool) {
    let shown = match part {
        Part::Ui => &UI_SHOWN,
        Part::World => &world::SHOWN,
    };
    shown.store(on, Ordering::Relaxed);
}

/// Draw the UI, or not, depending on whether a character is in the world. Elsewhere it's all
/// there is to see, with buttons as serious as the one to delete a character.
pub unsafe fn update_ui() {
    let in_world = unsafe { player_system() }.is_some();
    let on = !in_world || UI_SHOWN.load(Ordering::Relaxed);
    unsafe { (RENDER_UI as *mut u8).write_volatile(on.into()) };
}
