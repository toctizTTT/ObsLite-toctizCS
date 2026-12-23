//! Global hotkeys through the system's hot keys (the global-hotkey crate, which uses Carbon's
//! RegisterEventHotKey: no Accessibility permission is needed). A key alone cannot be one.

use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use eframe::egui::{Key, Modifiers};
use global_hotkey::hotkey::{self, Code, HotKey};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use objc2::MainThreadMarker;
use objc2_core_foundation::CFData;

use crate::hotkeys::Binding;

/// Whether `key` can be part of a global hotkey.
pub fn supports(key: Key) -> bool {
    code(key).is_some()
}

/// A key alone (for push-to-talk) cannot be a hotkey on macOS.
pub fn alone(_key: Key) -> bool {
    false
}

/// Only asked about keys alone, which macOS does not have.
pub fn other_key_down() -> bool {
    false
}

/// The hotkey for a combination as Settings stores it ("Ctrl+Alt+R", "Shift+Cmd+F9"). `key_typing`
/// gives the key that types a character, with Shift or without, on the user's keyboard.
fn parse(text: &str, key_typing: impl Fn(char, bool) -> Option<Code>) -> Option<HotKey> {
    let mut parts: Vec<&str> = text.split('+').collect();
    let key = Key::from_name(parts.pop()?)?;
    let mut mods = hotkey::Modifiers::empty();
    for part in parts {
        mods |= match part {
            "Ctrl" => hotkey::Modifiers::CONTROL,
            "Alt" => hotkey::Modifiers::ALT,
            "Shift" => hotkey::Modifiers::SHIFT,
            "Cmd" => hotkey::Modifiers::META,
            _ => return None,
        };
    }
    let at_us_place = code(key)?;
    // Hotkeys are keys by their place, and with Ctrl or Command the letter or sign stored is the
    // one on the key pressed: on a French keyboard A was taken for the key where a US one has it,
    // which is Q there. With neither, or with letters of another alphabet, it was stored by its
    // place.
    let by_letter = mods.intersects(hotkey::Modifiers::CONTROL | hotkey::Modifiers::META);
    let typed = if by_letter { key_of(key, mods.contains(hotkey::Modifiers::SHIFT), key_typing) } else { None };
    Some(HotKey::new((!mods.is_empty()).then_some(mods), typed.unwrap_or(at_us_place)))
}

/// The key that types what `key` is named after.
fn key_of(key: Key, shift: bool, key_typing: impl Fn(char, bool) -> Option<Code>) -> Option<Code> {
    let c = character(key)?;
    let shifted = if shift { key_typing(c, true) } else { None };
    shifted.or_else(|| key_typing(c, false))
}

/// Whether the combination pressed cannot be stored: the character of its key has no name here, so
/// it goes by its place on a US keyboard, but another key types what that name says. On a German
/// one, Ctrl+ß would be stored as "Ctrl+Minus", which is the key with the minus.
pub fn named_after_another(modifiers: Modifiers, key: Key, physical_key: Option<Key>) -> bool {
    physical_key == Some(key) && named_after_another_on(&keyboard_layout(), modifiers, key)
}

fn named_after_another_on(layout: &[(Code, bool, char)], modifiers: Modifiers, key: Key) -> bool {
    (modifiers.ctrl || modifiers.mac_cmd) && key_of(key, modifiers.shift, |c, shift| typing_in(layout, c, shift)).is_some_and(|typed| Some(typed) != code(key))
}

/// The key that types `c` in `layout`, with Shift or without.
fn typing_in(layout: &[(Code, bool, char)], c: char, shift: bool) -> Option<Code> {
    layout.iter().find(|&&(_, s, typed)| s == shift && typed == c).map(|&(key, ..)| key)
}

/// The letter, digit or sign a key is named after.
fn character(key: Key) -> Option<char> {
    Some(match key {
        Key::Minus => '-',
        Key::Equals => '=',
        Key::Comma => ',',
        Key::Period => '.',
        Key::Slash => '/',
        Key::Backslash => '\\',
        Key::Semicolon => ';',
        Key::Quote => '\'',
        Key::OpenBracket => '[',
        Key::CloseBracket => ']',
        Key::Backtick => '`',
        _ => match key.name().as_bytes() {
            [c] if c.is_ascii_alphanumeric() => char::from(c.to_ascii_lowercase()),
            _ => return None,
        },
    })
}

/// The keys that type something, by the number macOS gives their place.
#[rustfmt::skip]
const TYPING_KEYS: [(u16, Code); 48] = [
    (0x00, Code::KeyA), (0x01, Code::KeyS), (0x02, Code::KeyD), (0x03, Code::KeyF), (0x04, Code::KeyH), (0x05, Code::KeyG),
    (0x06, Code::KeyZ), (0x07, Code::KeyX), (0x08, Code::KeyC), (0x09, Code::KeyV), (0x0a, Code::IntlBackslash), (0x0b, Code::KeyB),
    (0x0c, Code::KeyQ), (0x0d, Code::KeyW), (0x0e, Code::KeyE), (0x0f, Code::KeyR), (0x10, Code::KeyY), (0x11, Code::KeyT),
    (0x12, Code::Digit1), (0x13, Code::Digit2), (0x14, Code::Digit3), (0x15, Code::Digit4), (0x16, Code::Digit6), (0x17, Code::Digit5),
    (0x18, Code::Equal), (0x19, Code::Digit9), (0x1a, Code::Digit7), (0x1b, Code::Minus), (0x1c, Code::Digit8), (0x1d, Code::Digit0),
    (0x1e, Code::BracketRight), (0x1f, Code::KeyO), (0x20, Code::KeyU), (0x21, Code::BracketLeft), (0x22, Code::KeyI), (0x23, Code::KeyP),
    (0x25, Code::KeyL), (0x26, Code::KeyJ), (0x27, Code::Quote), (0x28, Code::KeyK), (0x29, Code::Semicolon), (0x2a, Code::Backslash),
    (0x2b, Code::Comma), (0x2c, Code::Slash), (0x2d, Code::KeyN), (0x2e, Code::KeyM), (0x2f, Code::Period), (0x32, Code::Backquote),
];

/// What each key types in the current keyboard layout: the key, whether with Shift, and the
/// character, in lower case. None where macOS does not tell; it only does to the main thread.
fn keyboard_layout() -> Vec<(Code, bool, char)> {
    let mut typed = Vec::new();
    if MainThreadMarker::new().is_none() {
        return typed;
    }
    let source = unsafe { TISCopyCurrentKeyboardLayoutInputSource() };
    if source.is_null() {
        return typed;
    }
    let layout = unsafe { TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData).as_ref() };
    if let Some(layout) = layout {
        for (place, key) in TYPING_KEYS {
            for shift in [false, true] {
                let (mut dead, mut length, mut text) = (0, 0, [0u16; 4]);
                // As shown on the key (kUCKeyActionDisplay), Shift being bit 1, without dead keys.
                let status = unsafe {
                    UCKeyTranslate(layout.byte_ptr().cast(), place, 3, u32::from(shift) << 1, u32::from(LMGetKbdType()), 1, &mut dead, text.len(), &mut length, text.as_mut_ptr())
                };
                if status == 0
                    && length == 1
                    && let Some(c) = char::from_u32(text[0].into())
                {
                    typed.push((key, shift, c.to_ascii_lowercase()));
                }
            }
        }
    }
    unsafe { CFRelease(source) };
    typed
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    static kTISPropertyUnicodeKeyLayoutData: *const c_void;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *const c_void;
    fn TISGetInputSourceProperty(source: *const c_void, property: *const c_void) -> *const CFData;
    fn LMGetKbdType() -> u8;
    fn UCKeyTranslate(
        layout: *const c_void,
        key: u16,
        action: u16,
        modifiers: u32,
        keyboard: u32,
        options: u32,
        dead_keys: *mut u32,
        max_length: usize,
        length: *mut usize,
        text: *mut u16,
    ) -> i32;
    fn CFRelease(object: *const c_void);
}

fn code(key: Key) -> Option<Code> {
    // Named differently in egui and in keyboard-types.
    let renamed = match key {
        Key::ArrowUp => Some(Code::ArrowUp),
        Key::ArrowDown => Some(Code::ArrowDown),
        Key::ArrowLeft => Some(Code::ArrowLeft),
        Key::ArrowRight => Some(Code::ArrowRight),
        Key::Equals => Some(Code::Equal),
        Key::OpenBracket => Some(Code::BracketLeft),
        Key::CloseBracket => Some(Code::BracketRight),
        Key::Backtick => Some(Code::Backquote),
        _ => None,
    };
    if renamed.is_some() {
        return renamed;
    }
    let name = key.name();
    let code = match name.as_bytes() {
        [c] if c.is_ascii_uppercase() => format!("Key{name}"),
        [c] if c.is_ascii_digit() => format!("Digit{name}"),
        _ => name.to_owned(),
    };
    code.parse().ok()
}

pub struct GlobalHotkeys {
    manager: GlobalHotKeyManager,
    /// Registered hotkeys and the index of their binding, shared with the event handler.
    bound: Arc<Mutex<Vec<(HotKey, usize)>>>,
}

impl GlobalHotkeys {
    /// Starts listening (on the main thread, whose run loop delivers the keys); `on_key` gets the
    /// index (in the last `bind`) of a hotkey and whether it was pressed (`true`) or let go.
    pub fn new(on_key: impl Fn(usize, bool) + Send + Sync + 'static) -> Result<Self, String> {
        let manager = GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
        let bound: Arc<Mutex<Vec<(HotKey, usize)>>> = Arc::default();
        let handler_bound = bound.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            let index = handler_bound.lock().unwrap().iter().find(|(hotkey, _)| hotkey.id() == event.id).map(|(_, i)| *i);
            if let Some(index) = index {
                on_key(index, event.state == HotKeyState::Pressed);
            }
        }));
        Ok(Self { manager, bound })
    }

    /// Replaces the registered hotkeys; returns the ones that could not be registered.
    pub fn bind(&mut self, bindings: &[Binding]) -> Vec<String> {
        self.unbind();
        let layout = keyboard_layout();
        let key_typing = |c: char, shift: bool| typing_in(&layout, c, shift);
        let mut bound = Vec::new();
        let mut failed = Vec::new();
        for (index, binding) in bindings.iter().enumerate() {
            match parse(&binding.text, key_typing) {
                Some(hotkey) if self.manager.register(hotkey).is_ok() => bound.push((hotkey, index)),
                _ => failed.push(binding.text.clone()),
            }
        }
        *self.bound.lock().unwrap() = bound;
        failed
    }

    /// Registration happens in `bind`, which reports failures itself.
    pub fn take_error(&self) -> Option<String> {
        None
    }

    /// Every registered hotkey has its key (see `bind`).
    pub fn take_unassigned(&self) -> Vec<usize> {
        Vec::new()
    }

    /// Releases every hotkey, so the combinations reach the focused window again.
    pub fn unbind(&mut self) {
        let bound = std::mem::take(&mut *self.bound.lock().unwrap());
        let hotkeys: Vec<HotKey> = bound.iter().map(|(hotkey, _)| *hotkey).collect();
        let _ = self.manager.unregister_all(&hotkeys);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_combinations_become_hotkeys() {
        let ctrl_alt = Some(hotkey::Modifiers::CONTROL | hotkey::Modifiers::ALT);
        let parse = |text| parse(text, |_, _| None);
        assert_eq!(parse("Ctrl+Alt+R"), Some(HotKey::new(ctrl_alt, Code::KeyR)));
        assert_eq!(parse("Cmd+Shift+5"), Some(HotKey::new(Some(hotkey::Modifiers::META | hotkey::Modifiers::SHIFT), Code::Digit5)));
        assert_eq!(parse("F9"), Some(HotKey::new(None, Code::F9)));
        assert_eq!(parse("Hyper+R"), None);
        assert!(!alone(Key::A));
    }

    #[test]
    fn a_letter_is_the_key_that_types_it_on_the_users_keyboard() {
        // Some keys of a French keyboard, and of a German one.
        let french = [(Code::KeyQ, 'a', 'a'), (Code::KeyA, 'q', 'q'), (Code::Digit6, '-', '6'), (Code::Digit1, '&', '1')];
        let german = [(Code::KeyY, 'z', 'z'), (Code::Slash, '-', '_'), (Code::Digit7, '7', '/')];
        let key = |keys: &[(Code, char, char)], text: &str| {
            let typing = |c, shift| keys.iter().find(|&&(_, plain, shifted)| c == if shift { shifted } else { plain }).map(|k| k.0);
            parse(text, typing).unwrap().key
        };
        assert_eq!(key(&french, "Ctrl+Shift+A"), Code::KeyQ);
        assert_eq!(key(&french, "Cmd+Q"), Code::KeyA);
        assert_eq!(key(&french, "Ctrl+Minus"), Code::Digit6);
        // Nothing types it without Shift: stored by its place.
        assert_eq!(key(&french, "Ctrl+1"), Code::Digit1);
        assert_eq!(key(&french, "Ctrl+Shift+1"), Code::Digit1);
        assert_eq!(key(&german, "Cmd+Z"), Code::KeyY);
        assert_eq!(key(&german, "Ctrl+Shift+Slash"), Code::Digit7);
        // With neither Ctrl nor Command, it was stored by its place.
        assert_eq!(key(&french, "Alt+A"), Code::KeyA);
        assert_eq!(key(&french, "Ctrl+F9"), Code::F9);
        // What is stored by its place while another key types that sign is not taken: ß is where a
        // US keyboard has the minus, and Shift+minus types _, where that has the slash.
        let german = [(Code::Minus, false, 'ß'), (Code::Minus, true, '?'), (Code::Slash, false, '-'), (Code::Slash, true, '_'), (Code::Digit7, true, '/'), (Code::KeyR, false, 'r')];
        let refused = |key, shift| named_after_another_on(&german, Modifiers { ctrl: true, shift, ..Default::default() }, key);
        assert!(refused(Key::Minus, false) && refused(Key::Slash, true));
        assert!(!refused(Key::R, false) && !refused(Key::Semicolon, false));
        assert!(!named_after_another_on(&german, Modifiers::ALT, Key::Minus));
        // Asked for off the main thread, macOS ends the program.
        assert!(keyboard_layout().is_empty());
    }
}
