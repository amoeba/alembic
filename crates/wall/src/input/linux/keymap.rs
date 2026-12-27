//! Which keys gpui mentions, decided from the same keymap that it uses.

use xkbcommon::xkb::{self, Keycode, Keysym};

/// X's codes for keys are this much higher than Linux's.
pub const X11_OFFSET: u32 = 8;

/// What a key types, close enough to gpui's name for it to tell which keys gpui would call
/// the same. None if it's a modifier or a lock, which gpui only says have changed.
pub fn types(state: &xkb::State, code: u32) -> Option<String> {
    let symbol = state.key_get_one_sym(Keycode::from(code + X11_OFFSET));
    if symbol.is_modifier_key() {
        return None;
    }
    // gpui doesn't tell the keypad's from the others.
    let symbol = match symbol {
        Keysym::KP_Enter => Keysym::Return,
        symbol => symbol,
    };
    let name = xkb::keysym_get_name(symbol);
    Some(name.strip_prefix("KP_").unwrap_or(&name).into())
}

/// A keyboard with this layout and these options.
#[cfg(test)]
pub fn keyboard(layout: &str, options: &str) -> xkb::State {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let options = Some(options.to_string());
    let flags = xkb::KEYMAP_COMPILE_NO_FLAGS;
    let keymap = xkb::Keymap::new_from_names(&context, "", "", layout, "", options, flags);
    xkb::State::new(&keymap.unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remapped_keys_are_what_they_type() {
        let us = keyboard("us", "");
        assert_eq!(types(&us, 58), None); // Caps Lock
        assert_eq!(types(&us, 1).unwrap(), "Escape");
        let swapped = keyboard("us", "caps:swapescape");
        assert_eq!(types(&swapped, 58).unwrap(), "Escape");
        assert_eq!(types(&swapped, 1), None);
        // Neo has more modifiers, on Caps Lock, # and the key next to Left Shift.
        let neo = keyboard("de(neo)", "");
        for code in [58, 43, 86] {
            assert_eq!(types(&neo, code), None, "{code}");
        }
    }

    #[test]
    fn the_keypad_types_the_same_as_other_keys() {
        let mut us = keyboard("us", "");
        assert_eq!(types(&us, 72), types(&us, 103)); // Up
        assert_eq!(types(&us, 96), types(&us, 28)); // Enter
        let num_lock = 1 << us.get_keymap().mod_get_index(xkb::MOD_NAME_NUM);
        us.update_mask(0, 0, num_lock, 0, 0, 0);
        assert_eq!(types(&us, 79), types(&us, 2)); // 1
    }
}
