//! Mouse and keyboard input (enigo), plus key-combination parsing.

use anyhow::{Result, anyhow, bail};
use enigo::{Axis, Button, Direction, Enigo, Keyboard, Mouse, Settings};

use crate::types::{MouseButton, ScrollDir};

/// Parse "ctrl+shift+s", "Return", "alt+Tab", "F5" into enigo keys.
/// Names follow the Claude computer-use convention (xdotool-style), case-insensitive.
pub fn parse_combo(combo: &str) -> Result<Vec<enigo::Key>> {
    let parts: Vec<&str> = combo
        .split('+')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        bail!("empty key combination");
    }
    parts.iter().map(|p| parse_key(p)).collect()
}

pub fn parse_key(name: &str) -> Result<enigo::Key> {
    use enigo::Key as K;
    let lower = name.to_ascii_lowercase();
    let k = match lower.as_str() {
        "ctrl" | "control" | "control_l" | "control_r" => K::Control,
        "alt" | "alt_l" | "alt_r" | "option" => K::Alt,
        "shift" | "shift_l" | "shift_r" => K::Shift,
        "super" | "win" | "windows" | "meta" | "cmd" | "super_l" => K::Meta,
        "return" | "enter" | "kp_enter" => K::Return,
        "tab" => K::Tab,
        "escape" | "esc" => K::Escape,
        "backspace" | "back_space" => K::Backspace,
        "delete" | "del" => K::Delete,
        "insert" => K::Insert,
        "home" => K::Home,
        "end" => K::End,
        "page_up" | "pageup" | "prior" => K::PageUp,
        "page_down" | "pagedown" | "next" => K::PageDown,
        "up" => K::UpArrow,
        "down" => K::DownArrow,
        "left" => K::LeftArrow,
        "right" => K::RightArrow,
        "space" => K::Space,
        "capslock" | "caps_lock" => K::CapsLock,
        "f1" => K::F1,
        "f2" => K::F2,
        "f3" => K::F3,
        "f4" => K::F4,
        "f5" => K::F5,
        "f6" => K::F6,
        "f7" => K::F7,
        "f8" => K::F8,
        "f9" => K::F9,
        "f10" => K::F10,
        "f11" => K::F11,
        "f12" => K::F12,
        "minus" => K::Unicode('-'),
        "plus" => K::Unicode('+'),
        "comma" => K::Unicode(','),
        "period" => K::Unicode('.'),
        "slash" => K::Unicode('/'),
        _ => {
            let mut chars = name.chars();
            match (chars.next(), chars.next()) {
                // Letters are sent lower-case so ctrl+S == ctrl+s (shift must be explicit).
                (Some(c), None) => K::Unicode(c.to_ascii_lowercase()),
                _ => return Err(anyhow!("unknown key name: {name}")),
            }
        }
    };
    Ok(k)
}

pub struct Input {
    enigo: Enigo,
}

impl Input {
    pub fn new() -> Result<Self> {
        let enigo = Enigo::new(&Settings::default()).map_err(|e| anyhow!("input init: {e}"))?;
        Ok(Self { enigo })
    }

    /// Move to physical screen coordinates.
    pub fn move_to(&mut self, x: i32, y: i32) -> Result<()> {
        #[cfg(windows)]
        {
            unsafe { windows::Win32::UI::WindowsAndMessaging::SetCursorPos(x, y) }
                .map_err(|error| anyhow!("move: {error}"))
        }
        #[cfg(not(windows))]
        self.enigo
            .move_mouse(x, y, enigo::Coordinate::Abs)
            .map_err(|e| anyhow!("move: {e}"))
    }

    pub fn cursor(&self) -> Result<(i32, i32)> {
        self.enigo.location().map_err(|e| anyhow!("cursor: {e}"))
    }

    pub fn click(
        &mut self,
        x: i32,
        y: i32,
        button: MouseButton,
        count: u8,
        modifiers: Option<&str>,
    ) -> Result<()> {
        let mods = match modifiers {
            Some(m) if !m.trim().is_empty() => parse_combo(m)?,
            _ => vec![],
        };
        self.move_to(x, y)?;
        let b = match button {
            MouseButton::Left => Button::Left,
            MouseButton::Right => Button::Right,
            MouseButton::Middle => Button::Middle,
        };
        self.with_keys_held(&mods, |me| {
            for _ in 0..count.max(1) {
                me.enigo
                    .button(b, Direction::Click)
                    .map_err(|e| anyhow!("click: {e}"))?;
            }
            Ok(())
        })
    }

    pub fn button(&mut self, down: bool) -> Result<()> {
        let d = if down {
            Direction::Press
        } else {
            Direction::Release
        };
        self.enigo
            .button(Button::Left, d)
            .map_err(|e| anyhow!("button: {e}"))
    }

    pub fn drag(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<()> {
        self.move_to(from.0, from.1)?;
        self.button(true)?;
        // Intermediate moves so apps see a real drag.
        for i in 1..=10 {
            let x = from.0 + (to.0 - from.0) * i / 10;
            let y = from.1 + (to.1 - from.1) * i / 10;
            self.move_to(x, y)?;
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        self.button(false)
    }

    pub fn scroll(&mut self, x: i32, y: i32, dir: ScrollDir, amount: u8) -> Result<()> {
        self.move_to(x, y)?;
        let n = amount.max(1) as i32;
        let (len, axis) = match dir {
            ScrollDir::Down => (n, Axis::Vertical),
            ScrollDir::Up => (-n, Axis::Vertical),
            ScrollDir::Right => (n, Axis::Horizontal),
            ScrollDir::Left => (-n, Axis::Horizontal),
        };
        self.enigo
            .scroll(len, axis)
            .map_err(|e| anyhow!("scroll: {e}"))
    }

    pub fn text(&mut self, text: &str) -> Result<()> {
        self.enigo.text(text).map_err(|e| anyhow!("type: {e}"))
    }

    fn key_dir(&mut self, k: enigo::Key, d: Direction) -> Result<()> {
        self.enigo.key(k, d).map_err(|e| anyhow!("key: {e}"))
    }

    /// Press `keys` in order, run `f`, then release every key that was actually
    /// pressed, in reverse order, even when a press or `f` failed. Keys are never
    /// left stuck down after an error.
    fn with_keys_held(
        &mut self,
        keys: &[enigo::Key],
        f: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let mut pressed = 0;
        let mut res = Ok(());
        for k in keys {
            match self.key_dir(*k, Direction::Press) {
                Ok(()) => pressed += 1,
                Err(e) => {
                    res = Err(e);
                    break;
                }
            }
        }
        if res.is_ok() {
            res = f(self);
        }
        for k in keys[..pressed].iter().rev() {
            let released = self.key_dir(*k, Direction::Release);
            if res.is_ok() {
                res = released;
            }
        }
        res
    }

    pub fn hold(&mut self, combo: &str, dur: std::time::Duration) -> Result<()> {
        let keys = parse_combo(combo)?;
        self.with_keys_held(&keys, |_| {
            std::thread::sleep(dur);
            Ok(())
        })
    }

    pub fn combo(&mut self, combo: &str, repeat: u8) -> Result<()> {
        let keys = parse_combo(combo)?;
        for _ in 0..repeat.max(1) {
            self.with_keys_held(&keys, |_| Ok(()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use enigo::Key as K;

    #[test]
    fn parses_combos() {
        assert_eq!(
            parse_combo("ctrl+s").unwrap(),
            vec![K::Control, K::Unicode('s')]
        );
        assert_eq!(
            parse_combo("ctrl+S").unwrap(),
            vec![K::Control, K::Unicode('s')]
        );
        assert_eq!(parse_combo("alt+Tab").unwrap(), vec![K::Alt, K::Tab]);
        assert_eq!(parse_combo("Return").unwrap(), vec![K::Return]);
        assert_eq!(
            parse_combo("ctrl + shift + Escape").unwrap(),
            vec![K::Control, K::Shift, K::Escape]
        );
        assert_eq!(parse_combo("F5").unwrap(), vec![K::F5]);
        assert_eq!(parse_combo("Page_Down").unwrap(), vec![K::PageDown]);
    }

    #[test]
    fn rejects_bad_keys() {
        assert!(parse_combo("").is_err());
        assert!(parse_combo("ctrl+nosuchkey").is_err());
    }
}
