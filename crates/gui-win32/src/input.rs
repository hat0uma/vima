use gui_core::{
    input::{KeyCode, escape_nvim_input, format_key_chord},
    session::UiToCoreCommand,
};
use gui_platform::{Modifiers, MouseAction, MouseButton, WindowId};
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::ScreenToClient,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

pub fn modifiers() -> Modifiers {
    let down = |vk: VIRTUAL_KEY| unsafe { GetKeyState(vk.0 as i32) < 0 };
    Modifiers {
        shift: down(VK_SHIFT),
        ctrl: down(VK_CONTROL),
        alt: down(VK_MENU),
        meta: down(VK_LWIN) || down(VK_RWIN),
    }
}

pub fn is_host_reserved_shortcut(vk: VIRTUAL_KEY, mods: Modifiers) -> bool {
    (vk == VK_F4 && mods.alt) || (vk == VK_D && mods.ctrl && mods.shift && !mods.alt && !mods.meta)
}

pub fn is_browser_close(vk: VIRTUAL_KEY, mods: Modifiers) -> bool {
    vk == VK_W && mods.ctrl && !mods.alt && !mods.shift && !mods.meta
}

/// Shortcuts intercepted only while an embedded WebView2 has focus to return
/// keyboard and IME focus back to Neovim (`Ctrl+\` on US and JIS layouts).
pub fn is_browser_focus_escape(vk: VIRTUAL_KEY, mods: Modifiers) -> bool {
    matches!(vk, VK_OEM_5 | VK_OEM_102) && mods.ctrl && !mods.alt && !mods.shift && !mods.meta
}

fn symbol(vk: VIRTUAL_KEY, mods: Modifiers) -> Option<char> {
    if (VK_A.0..=VK_Z.0).contains(&vk.0) {
        let letter = vk.0 as u8 as char;
        return Some(if mods.shift && mods.alt && !mods.ctrl {
            letter
        } else {
            letter.to_ascii_lowercase()
        });
    }
    // Use the active keyboard layout for punctuation. Flag 4 preserves the
    // keyboard's dead-key state. Remove Ctrl/Alt to obtain the base symbol.
    let mut keys = [0u8; 256];
    if mods.shift {
        keys[VK_SHIFT.0 as usize] = 0x80;
    }
    let mut chars = [0u16; 8];
    let n = unsafe {
        ToUnicode(
            vk.0.into(),
            MapVirtualKeyW(vk.0.into(), MAPVK_VK_TO_VSC),
            Some(&keys),
            &mut chars,
            4,
        )
    };
    (n > 0)
        .then(|| char::decode_utf16(chars).next()?.ok())
        .flatten()
}

pub fn key_chord(vk: VIRTUAL_KEY, mods: Modifiers, composing: bool) -> Option<String> {
    use KeyCode::*;
    if vk == VK_PROCESSKEY || composing || mods.meta {
        return None;
    }
    let key = match vk {
        VK_RETURN => Enter,
        VK_ESCAPE => Escape,
        VK_BACK => Backspace,
        VK_TAB => Tab,
        VK_DELETE => Delete,
        VK_INSERT => Insert,
        VK_UP => Up,
        VK_DOWN => Down,
        VK_LEFT => Left,
        VK_RIGHT => Right,
        VK_HOME => Home,
        VK_END => End,
        VK_PRIOR => PageUp,
        VK_NEXT => PageDown,
        k if (VK_F1.0..=VK_F24.0).contains(&k.0) => F((k.0 - VK_F1.0 + 1) as u8),
        VK_SPACE if mods.ctrl || mods.alt || mods.shift => Space,
        _ if (mods.ctrl || mods.alt)
            && !(mods.ctrl && mods.alt && unsafe { GetKeyState(VK_RMENU.0 as i32) < 0 }) =>
        {
            Char(symbol(vk, mods)?)
        }
        _ => return None,
    };
    format_key_chord(key, mods)
}

#[derive(Default)]
pub struct CharInput(Option<u16>);
impl CharInput {
    pub fn push(&mut self, unit: u16) -> Option<String> {
        if (0xd800..=0xdbff).contains(&unit) {
            self.0 = Some(unit);
            return None;
        }
        let ch = char::decode_utf16(self.0.take().into_iter().chain([unit]))
            .next()?
            .ok()?;
        (!ch.is_control()).then(|| escape_nvim_input(&ch.to_string()))
    }
}

pub fn point(hwnd: HWND, l: LPARAM, screen: bool) -> POINT {
    let mut p = POINT {
        x: l.0 as i16 as i32,
        y: (l.0 >> 16) as i16 as i32,
    };
    if screen {
        unsafe {
            let _ = ScreenToClient(hwnd, &mut p);
        }
    }
    p
}

#[derive(Clone, Copy)]
pub struct MouseEvent {
    pub x: f32,
    pub y: f32,
    pub action: MouseAction,
    pub button: MouseButton,
    pub mods: Modifiers,
}
impl MouseEvent {
    pub fn command(self, window_id: WindowId) -> UiToCoreCommand {
        UiToCoreCommand::MouseInput {
            window_id,
            button: self.button,
            action: self.action,
            mods: self.mods,
            x: self.x,
            y: self.y,
        }
    }
}
pub fn mouse(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<MouseEvent> {
    use MouseAction::*;
    use MouseButton::*;
    let delta = (w.0 >> 16) as i16 as f32 / 120.;
    let (action, button) = match msg {
        WM_LBUTTONDOWN => (Press, Left),
        WM_MBUTTONDOWN => (Press, Middle),
        WM_RBUTTONDOWN => (Press, Right),
        WM_LBUTTONUP => (Release, Left),
        WM_MBUTTONUP => (Release, Middle),
        WM_RBUTTONUP => (Release, Right),
        WM_MOUSEMOVE if w.0 & 1 != 0 => (Drag, Left),
        WM_MOUSEMOVE if w.0 & 2 != 0 => (Drag, Right),
        WM_MOUSEMOVE if w.0 & 16 != 0 => (Drag, Middle),
        WM_MOUSEMOVE => (Move, Left),
        WM_MOUSEWHEEL => (WheelVertical(delta), Left),
        WM_MOUSEHWHEEL => (WheelHorizontal(delta), Left),
        _ => return None,
    };
    let p = point(hwnd, l, matches!(msg, WM_MOUSEWHEEL | WM_MOUSEHWHEEL));
    Some(MouseEvent {
        x: p.x as f32,
        y: p.y as f32,
        action,
        button,
        mods: modifiers(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn key_routing() {
        let none = Modifiers::default();
        let ctrl = Modifiers { ctrl: true, ..none };
        assert!(is_browser_close(VK_W, ctrl));
        assert!(!is_browser_close(VK_W, none));
        assert!(!is_browser_close(
            VK_W,
            Modifiers {
                shift: true,
                ..ctrl
            }
        ));
        assert!(!is_host_reserved_shortcut(VK_W, ctrl));
        assert_eq!(key_chord(VK_F24, none, false).as_deref(), Some("<F24>"));
        assert_eq!(key_chord(VK_LEFT, ctrl, false).as_deref(), Some("<C-Left>"));
        assert_eq!(key_chord(VK_A, ctrl, false).as_deref(), Some("<C-a>"));
        assert_eq!(key_chord(VK_RETURN, none, false).as_deref(), Some("<CR>"));
        assert_eq!(key_chord(VK_A, none, false), None);
        assert_eq!(key_chord(VK_PROCESSKEY, ctrl, false), None);
        for vk in [
            VK_RETURN, VK_ESCAPE, VK_BACK, VK_TAB, VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT,
        ] {
            assert_eq!(key_chord(vk, none, true), None);
        }
        assert!(is_host_reserved_shortcut(
            VK_D,
            Modifiers {
                shift: true,
                ..ctrl
            }
        ));
        assert!(is_browser_focus_escape(VK_OEM_5, ctrl));
        assert!(is_browser_focus_escape(VK_OEM_102, ctrl));
        assert!(!is_browser_focus_escape(VK_OEM_5, none));
        assert!(!is_browser_focus_escape(
            VK_OEM_5,
            Modifiers {
                shift: true,
                ..ctrl
            }
        ));
    }
    #[test]
    fn literal_char_and_surrogates() {
        let mut chars = CharInput::default();
        assert_eq!(chars.push(60).as_deref(), Some("<LT>"));
        assert_eq!(chars.push(0xd83d), None);
        assert_eq!(chars.push(0xde00).as_deref(), Some("😀"));
        assert_eq!(chars.push(13), None);
    }
}
