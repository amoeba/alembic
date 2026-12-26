//! Calls into the client. Only use these on its main thread: see `hooks::frame`.
//!
//! The addresses are for the final (2016) acclient.exe. Names and signatures are from
//! the symbols of the 2013 build.

use std::ffi::c_void;
use std::mem::transmute;
use std::ptr::null_mut;

use libalembic::link::{Place, Status, Vital};

/// `CPlayerSystem *`
const PLAYER_SYSTEM: usize = 0x0087_119C;
/// `CPlayerSystem::player_initialized`
const PLAYER_INITIALIZED: usize = 0x215;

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

/// None when no character is in the world.
pub unsafe fn status() -> Option<Status> {
    unsafe {
        let system = *(PLAYER_SYSTEM as *const *mut c_void);
        if system.is_null() || *system.byte_add(PLAYER_INITIALIZED).cast::<u8>() == 0 {
            return None;
        }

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
        })
    }
}
