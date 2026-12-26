use enigo::{Direction, Enigo, Key, Keyboard as _, Settings};
use tracing::{error, info, warn};

use crate::config::Action;

/// Outcome of executing an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionOutcome {
    /// Action executed successfully.
    Executed,
    /// Accessibility permission not granted — caller should show error.
    PermissionDenied,
    /// Action failed (bad keystroke, key error, etc.) — already logged.
    Failed,
}

#[derive(Default)]
pub enum Input {
    #[default]
    Uninitialized,
    Unavailable,
    Ready(Box<Enigo>),
}

impl Input {
    pub fn initialize(&mut self) -> bool {
        if matches!(self, Self::Uninitialized) {
            *self = match Enigo::new(&Settings {
                release_keys_when_dropped: true,
                open_prompt_to_get_permissions: false,
                ..Settings::default()
            }) {
                Ok(enigo) => {
                    info!("input injection initialized");
                    Self::Ready(Box::new(enigo))
                }
                Err(e) => {
                    warn!("input backend not ready: {e}");
                    Self::Unavailable
                }
            };
        }
        matches!(self, Self::Ready(_))
    }

    pub fn permissions_changed(&mut self) {
        if matches!(self, Self::Unavailable) {
            *self = Self::Uninitialized;
        }
    }

    pub fn execute(&mut self, action: &Action) -> ActionOutcome {
        let shortcut = match action {
            Action::Keystroke(shortcut) => shortcut,
            Action::Command(run) => return execute_command(run),
        };
        let Self::Ready(enigo) = self else {
            return ActionOutcome::PermissionDenied;
        };
        send_shortcut(&shortcut.modifiers, shortcut.key, |key, direction| {
            enigo.key(key, direction)
        })
    }
}

#[derive(Debug, Clone)]
pub struct Shortcut {
    keys: String,
    modifiers: Vec<Key>,
    key: Key,
}

impl Shortcut {
    pub(crate) fn parse(keys: String) -> Result<Self, String> {
        let mut parts = keys.split('+').map(str::trim);
        let invalid = || format!("invalid shortcut: {keys}");
        let key = parts.next_back().and_then(parse_key).ok_or_else(invalid)?;
        let modifiers = parts
            .map(parse_key)
            .collect::<Option<Vec<_>>>()
            .ok_or_else(invalid)?;
        Ok(Self {
            keys,
            modifiers,
            key,
        })
    }

    pub(crate) fn keys(&self) -> &str {
        &self.keys
    }
}

fn send_shortcut<E: std::fmt::Display>(
    modifiers: &[Key],
    key: Key,
    mut send: impl FnMut(Key, Direction) -> Result<(), E>,
) -> ActionOutcome {
    let mut pressed = 0;
    let result = modifiers
        .iter()
        .try_for_each(|&modifier| {
            send(modifier, Direction::Press)?;
            pressed += 1;
            Ok(())
        })
        .and_then(|()| send(key, Direction::Click));
    let mut failed = false;
    if let Err(e) = result {
        error!("shortcut failed: {e}");
        failed = true;
    }
    // Unwind only successful presses, including after a partial failure.
    for &modifier in modifiers[..pressed].iter().rev() {
        if let Err(e) = send(modifier, Direction::Release) {
            error!("key release failed: {e}");
            failed = true;
        }
    }
    if failed {
        ActionOutcome::Failed
    } else {
        ActionOutcome::Executed
    }
}

/// Run a shell command in the background. Reaps the child on a separate thread.
fn execute_command(cmd: &str) -> ActionOutcome {
    #[cfg(unix)]
    let result = std::process::Command::new("sh").args(["-c", cmd]).spawn();

    #[cfg(windows)]
    let result = std::process::Command::new("cmd").args(["/C", cmd]).spawn();

    match result {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            ActionOutcome::Executed
        }
        Err(e) => {
            error!("command failed: {e}");
            ActionOutcome::Failed
        }
    }
}

/// Map a key name string to an enigo Key.
fn parse_key(name: &str) -> Option<Key> {
    let lower = name.to_lowercase();
    let key = match lower.as_str() {
        // Modifiers.
        "ctrl" | "control" => Key::Control,
        "alt" | "option" => Key::Alt,
        "shift" => Key::Shift,
        "meta" | "cmd" | "command" | "super" | "win" => Key::Meta,

        // Navigation.
        "left" | "leftarrow" => Key::LeftArrow,
        "right" | "rightarrow" => Key::RightArrow,
        "up" | "uparrow" => Key::UpArrow,
        "down" | "downarrow" => Key::DownArrow,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,

        // Editing.
        "return" | "enter" => Key::Return,
        "tab" => Key::Tab,
        "space" => Key::Space,
        "escape" | "esc" => Key::Escape,
        "backspace" => Key::Backspace,
        "delete" | "del" => Key::Delete,
        "capslock" => Key::CapsLock,

        // Function keys.
        "f1" => Key::F1,
        "f2" => Key::F2,
        "f3" => Key::F3,
        "f4" => Key::F4,
        "f5" => Key::F5,
        "f6" => Key::F6,
        "f7" => Key::F7,
        "f8" => Key::F8,
        "f9" => Key::F9,
        "f10" => Key::F10,
        "f11" => Key::F11,
        "f12" => Key::F12,
        "f13" => Key::F13,
        "f14" => Key::F14,
        "f15" => Key::F15,
        "f16" => Key::F16,
        "f17" => Key::F17,
        "f18" => Key::F18,
        "f19" => Key::F19,
        "f20" => Key::F20,

        // Media.
        "playpause" | "play" => Key::MediaPlayPause,
        "next" | "nexttrack" => Key::MediaNextTrack,
        "prev" | "prevtrack" => Key::MediaPrevTrack,
        "volumeup" | "volup" => Key::VolumeUp,
        "volumedown" | "voldown" => Key::VolumeDown,
        "mute" | "volumemute" => Key::VolumeMute,

        // Single character → Unicode key.
        s if s.len() == 1 => {
            let ch = s.chars().next()?;
            Key::Unicode(ch)
        }

        _ => return None,
    };
    Some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_shortcuts_do_not_fall_back_to_plain_keys() {
        assert!(Shortcut::parse("crtl+q".into()).is_err());
        assert!(Shortcut::parse("alt++a".into()).is_err());
        assert!(Shortcut::parse("ctrl + shift + a".into()).is_ok());
    }

    #[test]
    fn partial_press_failure_releases_prior_modifiers() {
        let mut events = Vec::new();
        let outcome = send_shortcut(&[Key::Control, Key::Alt], Key::Tab, |key, dir| {
            events.push((key, dir));
            if key == Key::Alt {
                Err("press failed")
            } else {
                Ok(())
            }
        });
        assert_eq!(outcome, ActionOutcome::Failed);
        assert_eq!(
            events,
            [
                (Key::Control, Direction::Press),
                (Key::Alt, Direction::Press),
                (Key::Control, Direction::Release)
            ]
        );
    }

    #[test]
    fn parse_modifiers() {
        assert!(matches!(parse_key("ctrl"), Some(Key::Control)));
        assert!(matches!(parse_key("Ctrl"), Some(Key::Control)));
        assert!(matches!(parse_key("CMD"), Some(Key::Meta)));
        assert!(matches!(parse_key("shift"), Some(Key::Shift)));
        assert!(matches!(parse_key("alt"), Some(Key::Alt)));
    }

    #[test]
    fn parse_arrows() {
        assert!(matches!(parse_key("left"), Some(Key::LeftArrow)));
        assert!(matches!(parse_key("Right"), Some(Key::RightArrow)));
        assert!(matches!(parse_key("UP"), Some(Key::UpArrow)));
    }

    #[test]
    fn parse_single_char() {
        assert!(matches!(parse_key("a"), Some(Key::Unicode('a'))));
        assert!(matches!(parse_key("z"), Some(Key::Unicode('z'))));
        assert!(matches!(parse_key("1"), Some(Key::Unicode('1'))));
    }

    #[test]
    fn parse_function_keys() {
        assert!(matches!(parse_key("f1"), Some(Key::F1)));
        assert!(matches!(parse_key("F12"), Some(Key::F12)));
    }

    #[test]
    fn parse_unknown() {
        assert!(parse_key("nonexistent").is_none());
    }
}
