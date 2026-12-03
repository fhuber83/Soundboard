//! Physical keys → the accelerator strings stored in the config
//! (`Modifiers+Code` with DOM `KeyboardEvent.code` names).

use winit::keyboard::{KeyCode, ModifiersState};

/// The DOM code name of a key; `None` for modifiers. winit's `KeyCode`
/// variants follow the same spec (UI Events `code`), so their names match.
pub fn code_name(code: KeyCode) -> Option<String> {
    use KeyCode::*;
    match code {
        ShiftLeft | ShiftRight | ControlLeft | ControlRight | AltLeft | AltRight | SuperLeft
        | SuperRight | Meta | Hyper | Fn | FnLock | CapsLock | NumLock => None,
        _ => Some(format!("{code:?}")),
    }
}

/// `Ctrl+Alt+Shift+Super+Code`, like the web UI built it.
pub fn accelerator(mods: ModifiersState, code: &str) -> String {
    let mut parts = Vec::new();
    if mods.control_key() {
        parts.push("Ctrl");
    }
    if mods.alt_key() {
        parts.push("Alt");
    }
    if mods.shift_key() {
        parts.push("Shift");
    }
    if mods.super_key() {
        parts.push("Super");
    }
    parts.push(code);
    parts.join("+")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_dom_codes() {
        assert_eq!(code_name(KeyCode::KeyA).as_deref(), Some("KeyA"));
        assert_eq!(code_name(KeyCode::Digit1).as_deref(), Some("Digit1"));
        assert_eq!(code_name(KeyCode::Numpad7).as_deref(), Some("Numpad7"));
        assert_eq!(code_name(KeyCode::F13).as_deref(), Some("F13"));
        assert_eq!(code_name(KeyCode::ArrowUp).as_deref(), Some("ArrowUp"));
        assert_eq!(code_name(KeyCode::BracketLeft).as_deref(), Some("BracketLeft"));
        assert_eq!(code_name(KeyCode::ShiftLeft), None);
        let accel = accelerator(ModifiersState::CONTROL | ModifiersState::ALT, "Digit1");
        assert_eq!(accel, "Ctrl+Alt+Digit1");
        // The global-hotkey backend must accept what we store.
        assert!(accel.parse::<global_hotkey::hotkey::HotKey>().is_ok());
        assert!("Shift+Numpad7".parse::<global_hotkey::hotkey::HotKey>().is_ok());
    }
}
