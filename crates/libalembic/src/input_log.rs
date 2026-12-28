//! Describes the window messages that clients take input from, for logs. The gpui launcher
//! logs what it sends and the test client what it gets, in the same words, so that they
//! can be compared.

use crate::link::MOUSE_MOVED;

/// A line for the log about a message to the client with this Windows PID, or `None` if it
/// isn't input.
pub fn line(pid: u32, message: u32, wparam: u32, lparam: u32) -> Option<String> {
    Some(format!(
        "input {pid} {}",
        describe(message, wparam, lparam)?
    ))
}

/// What a message says, such as `left down 400,300`. Positions are in the client's own
/// pixels.
pub fn describe(message: u32, wparam: u32, lparam: u32) -> Option<String> {
    let low = |value: u32| value as u16 as i16;
    let high = |value: u32| low(value >> 16);
    let at = format!("{},{}", low(lparam), high(lparam));
    // The key's position on the keyboard, with 0x100 for an extended key.
    let key = format!("0x{wparam:02x} scan 0x{:02x}", lparam >> 16 & 0x1ff);
    let side = match wparam >> 16 {
        1 => "back",
        2 => "forward",
        _ => "unknown side button",
    };
    Some(match message {
        // Windows says more than whether it's active, but launchers don't.
        0x006 if wparam & 0xffff == 0 => "inactive".into(),
        0x006 => "active".into(),
        0x007 => "focus".into(),
        0x008 => "lost focus".into(),
        0x010 => "close".into(),
        0x100 => format!("key down {key}"),
        0x101 => format!("key up {key}"),
        0x102 => match char::from_u32(wparam) {
            Some(typed) => format!("typed {typed:?}"),
            // Half of one that takes two messages.
            None => format!("typed 0x{wparam:04x}"),
        },
        0x200 => format!("move {at}"),
        0x201 => format!("left down {at}"),
        0x202 => format!("left up {at}"),
        0x204 => format!("right down {at}"),
        0x205 => format!("right up {at}"),
        0x207 => format!("middle down {at}"),
        0x208 => format!("middle up {at}"),
        0x20a => format!("wheel {} {at}", high(wparam)),
        0x20b => format!("{side} down {at}"),
        0x20c => format!("{side} up {at}"),
        MOUSE_MOVED => format!("turn {at}"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_input() {
        let at = 300 << 16 | 400;
        let cases = [
            (0x201, 1, at, "left down 400,300"),
            (0x205, 0, at, "right up 400,300"),
            (0x20b, 2 << 16 | 0x40, at, "forward down 400,300"),
            // Dragged off the top left.
            (0x200, 1, 0xffff_fffe, "move -2,-1"),
            (0x20a, (-120i32 as u32) << 16, at, "wheel -120 400,300"),
            (0x100, 0x26, 0x0148_0001, "key down 0x26 scan 0x148"),
            (0x101, 0x57, 0xc011_0001, "key up 0x57 scan 0x11"),
            (0x102, 'w' as u32, 1, "typed 'w'"),
            (0x102, 0x0d, 1, "typed '\\r'"),
            (0x102, 0xd83d, 1, "typed 0xd83d"),
            (0x006, 1, 0, "active"),
            (0x006, 0, 0, "inactive"),
            (MOUSE_MOVED, 0, 0xfffd_0001, "turn 1,-3"),
        ];
        for (message, wparam, lparam, expected) in cases {
            assert_eq!(describe(message, wparam, lparam).as_deref(), Some(expected));
        }
        assert_eq!(describe(0x00f, 0, 0), None);
        assert_eq!(
            line(32, 0x201, 1, at).unwrap(),
            "input 32 left down 400,300"
        );
    }
}
