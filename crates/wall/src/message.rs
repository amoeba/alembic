//! The window messages that clients take input from.

pub const WM_ACTIVATE: u32 = 0x006;
pub const WM_SETFOCUS: u32 = 0x007;
pub const WM_KILLFOCUS: u32 = 0x008;
pub const WM_CLOSE: u32 = 0x010;
pub const WM_KEYDOWN: u32 = 0x100;
pub const WM_KEYUP: u32 = 0x101;
pub const WM_CHAR: u32 = 0x102;
pub const WM_MOUSEMOVE: u32 = 0x200;
pub const WM_LBUTTONDOWN: u32 = 0x201;
pub const WM_LBUTTONUP: u32 = 0x202;
pub const WM_RBUTTONDOWN: u32 = 0x204;
pub const WM_RBUTTONUP: u32 = 0x205;
pub const WM_MBUTTONDOWN: u32 = 0x207;
pub const WM_MBUTTONUP: u32 = 0x208;
pub const WM_MOUSEWHEEL: u32 = 0x20a;
pub const WM_XBUTTONDOWN: u32 = 0x20b;
pub const WM_XBUTTONUP: u32 = 0x20c;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Message {
    /// The client's Windows PID.
    pub pid: u32,
    pub id: u32,
    pub wparam: u32,
    pub lparam: u32,
}
