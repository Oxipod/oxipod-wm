use crate::error::{Result, WmError};
use oxipod_sys::{InputBackend, SysfsInputBackend, is_guide_button_press};
use std::fs::File;
use std::io::Read;
use std::sync::mpsc::Sender;
use std::thread;
use tracing::{debug, info, warn};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt as _, GrabMode, KeyButMask, ModMask};

/// Parsed X11 global keyboard shortcut (`modifiers + keysym`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutSpec {
    pub modifiers: u16,
    pub keysym: u32,
}

/// Parses a human-readable shortcut string (for example, `"Super+O"`, `"Ctrl+Alt+O"`, `"F12"`).
pub fn parse_shortcut(spec: &str) -> Result<ShortcutSpec> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(WmError::InvalidShortcut(
            spec.to_string(),
            "shortcut cannot be empty".to_string(),
        ));
    }

    let parts: Vec<&str> = trimmed
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(WmError::InvalidShortcut(
            spec.to_string(),
            "missing key name".to_string(),
        ));
    }

    let mut modifiers = 0u16;
    for modifier in &parts[..parts.len() - 1] {
        match modifier.to_ascii_lowercase().as_str() {
            "super" | "mod4" | "win" | "meta" => modifiers |= u16::from(ModMask::M4),
            "alt" | "mod1" => modifiers |= u16::from(ModMask::M1),
            "ctrl" | "control" => modifiers |= u16::from(ModMask::CONTROL),
            "shift" => modifiers |= u16::from(ModMask::SHIFT),
            other => {
                return Err(WmError::InvalidShortcut(
                    spec.to_string(),
                    format!("unknown modifier '{other}'"),
                ));
            }
        }
    }

    let key_part = parts[parts.len() - 1];
    let keysym = parse_keysym(key_part).ok_or_else(|| {
        WmError::InvalidShortcut(spec.to_string(), format!("unknown key '{key_part}'"))
    })?;

    Ok(ShortcutSpec { modifiers, keysym })
}

fn parse_keysym(name: &str) -> Option<u32> {
    if name.len() == 1 {
        let ch = name.chars().next()?;
        if ch.is_ascii_alphanumeric() {
            return Some(ch.to_ascii_lowercase() as u32);
        }
    }

    match name.to_ascii_lowercase().as_str() {
        "escape" | "esc" => Some(0xff1b),
        "return" | "enter" => Some(0xff0d),
        "space" => Some(0x0020),
        "tab" => Some(0xff09),
        "backspace" => Some(0xff08),
        "f1" => Some(0xffbe),
        "f2" => Some(0xffbf),
        "f3" => Some(0xffc0),
        "f4" => Some(0xffc1),
        "f5" => Some(0xffc2),
        "f6" => Some(0xffc3),
        "f7" => Some(0xffc4),
        "f8" => Some(0xffc5),
        "f9" => Some(0xffc6),
        "f10" => Some(0xffc7),
        "f11" => Some(0xffc8),
        "f12" => Some(0xffc9),
        _ => None,
    }
}

/// Resolves an X11 keysym to the first matching keycode from the server's keyboard mapping.
pub fn resolve_keycode<C: Connection>(conn: &C, keysym: u32) -> Result<Option<u8>> {
    let setup = conn.setup();
    let min_kc = setup.min_keycode;
    let max_kc = setup.max_keycode;
    let count = max_kc.saturating_sub(min_kc).saturating_add(1);

    let mapping = conn.get_keyboard_mapping(min_kc, count)?.reply()?;
    let syms_per_kc = usize::from(mapping.keysyms_per_keycode);
    if syms_per_kc == 0 {
        return Ok(None);
    }

    for (idx, chunk) in mapping.keysyms.chunks_exact(syms_per_kc).enumerate() {
        if chunk.contains(&keysym) {
            return Ok(Some(min_kc.saturating_add(idx as u8)));
        }
    }

    Ok(None)
}

/// Grabs `spec` on the X11 root window across common Lock modifier combinations (`CapsLock`, `NumLock`).
pub fn grab_global_shortcut<C: Connection>(
    conn: &C,
    root: u32,
    spec: ShortcutSpec,
) -> Result<Option<u8>> {
    let Some(keycode) = resolve_keycode(conn, spec.keysym)? else {
        warn!(
            "could not resolve X11 keycode for keysym 0x{:x}",
            spec.keysym
        );
        return Ok(None);
    };

    let lock_combos = [
        0u16,
        u16::from(ModMask::LOCK),
        u16::from(ModMask::M2),
        u16::from(ModMask::LOCK | ModMask::M2),
    ];

    for extra in lock_combos {
        let mask = ModMask::from(spec.modifiers | extra);
        conn.grab_key(false, root, mask, keycode, GrabMode::ASYNC, GrabMode::ASYNC)?;
    }

    conn.flush()?;
    Ok(Some(keycode))
}

/// Strips `CapsLock` and `NumLock` bits before comparing a `KeyPress` state against `ShortcutSpec`.
pub fn clean_modifiers(state: KeyButMask) -> u16 {
    let raw = u16::from(state);
    let mask = u16::from(ModMask::SHIFT | ModMask::CONTROL | ModMask::M1 | ModMask::M4);
    raw & mask
}

/// Spawns lightweight background threads reading `BTN_MODE` (Guide/Home) from available gamepads.
pub fn spawn_gamepad_guide_listeners(on_guide: impl Fn() + Send + Sync + 'static) {
    let input = SysfsInputBackend::default();
    let gamepads = match input.list_gamepads() {
        Ok(list) => list,
        Err(err) => {
            debug!("skipping gamepad Guide listener: {err}");
            return;
        }
    };

    let callback = std::sync::Arc::new(on_guide);
    for pad in gamepads {
        if !pad.has_guide_button {
            continue;
        }
        let cb = std::sync::Arc::clone(&callback);
        let path = pad.event_path.clone();
        let name = pad.name.clone();
        thread::spawn(move || {
            let Ok(mut file) = File::open(&path) else {
                debug!("cannot open {} for Guide button listening", path.display());
                return;
            };
            info!(
                "listening for Guide/Home button on {} ({})",
                name,
                path.display()
            );
            let mut buf = [0u8; 24];
            loop {
                match file.read_exact(&mut buf) {
                    Ok(()) => {
                        if is_guide_button_press(&buf) {
                            cb();
                        }
                    }
                    Err(err) => {
                        debug!("gamepad reader {} stopped: {err}", path.display());
                        break;
                    }
                }
            }
        });
    }
}

/// Helper used by tests or callers that push toggle events through an `mpsc::Sender`.
pub fn send_toggle_signal(tx: &Sender<()>) {
    let _ = tx.send(());
}
