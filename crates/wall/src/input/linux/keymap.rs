//! What the keymap makes of a key. It's the same one that gpui uses.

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

/// Linux's code for the key that the game should get for this one. That's the key itself,
/// unless the keymap has moved Shift, Control, Alt or Escape there or away from it.
pub fn acts_as(state: &xkb::State, code: u32) -> Option<u32> {
    let modifier = |symbol| match symbol {
        Keysym::Control_L => Some(29),
        Keysym::Shift_L => Some(42),
        Keysym::Shift_R => Some(54),
        Keysym::Alt_L => Some(56),
        Keysym::Control_R => Some(97),
        Keysym::Alt_R => Some(100),
        _ => None,
    };
    let key = Keycode::from(code + X11_OFFSET);
    let symbol = state.key_get_one_sym(key);
    if symbol == Keysym::Escape {
        return Some(1);
    }
    // With another modifier held, it can have a different name, such as Meta for Alt.
    let plain = || {
        let layout = state.key_get_layout(key);
        let keymap = state.get_keymap();
        let symbols = keymap.key_get_syms_by_level(key, layout, 0);
        symbols
            .first()
            .copied()
            .filter(|_| symbol.is_modifier_key())
    };
    let moved = matches!(code, 1 | 29 | 42 | 54 | 56 | 97 | 100);
    modifier(symbol)
        .or_else(|| modifier(plain()?))
        .or((!moved).then_some(code))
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
    fn moved_modifiers_and_escape_are_what_they_act_as() {
        let on = |layout, options, code| acts_as(&keyboard(layout, options), code);
        for code in [1, 17, 29, 42, 54, 56, 58, 79, 97, 100] {
            assert_eq!(on("us", "", code), Some(code));
        }
        assert_eq!(on("us", "ctrl:nocaps", 58), Some(29));
        assert_eq!(on("us", "ctrl:nocaps", 29), Some(29));
        assert_eq!(on("us", "ctrl:swapcaps", 29), None);
        assert_eq!(on("us", "caps:swapescape", 58), Some(1));
        assert_eq!(on("us", "caps:swapescape", 1), None);
        // The key next to the space bar, and the one with a logo.
        assert_eq!(on("us", "altwin:swap_alt_win", 125), Some(56));
        assert_eq!(on("us", "altwin:swap_alt_win", 56), None);
        // AltGr isn't Alt, and other keys stay where they are.
        assert_eq!(on("de", "", 100), None);
        assert_eq!(on("de", "", 21), Some(21));
    }

    #[test]
    fn alt_is_still_alt_with_shift() {
        let mut us = keyboard("us", "altwin:meta_alt");
        us.update_mask(1, 0, 0, 0, 0, 0);
        assert_eq!(us.key_get_one_sym(Keycode::from(64u32)), Keysym::Meta_L);
        assert_eq!(acts_as(&us, 56), Some(56));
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
