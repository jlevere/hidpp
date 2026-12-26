use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub const SAMPLE_CONFIG: &str = r#"# hidppd config — maps diverted buttons and gestures to actions.
#
# Button CIDs for MX Master 3S:
#   82  = Middle Click
#   83  = Back
#   86  = Forward
#   195 = Gesture Button (thumb)
#   196 = Mode Shift (scroll wheel click)
#
# Keystroke format: "modifier+modifier+key"
#   Modifiers: ctrl, alt, shift, cmd (or meta/super/win)
#   Keys: a-z, 0-9, f1-f20, left/right/up/down, tab, return,
#         space, escape, home, end, pageup, pagedown, delete,
#         playpause, next, prev, volumeup, volumedown, mute
#
# Simple button → keystroke:
#   [buttons]
#   83 = "alt+left"          # Back button → browser back
#   86 = "alt+right"         # Forward → browser forward
#
# Gesture button — hold + swipe for directional actions:
#   [gestures.195]
#   up = "ctrl+up"           # Swipe up → Mission Control
#   down = "ctrl+down"       # Swipe down → App Exposé
#   left = "ctrl+left"       # Swipe left → prev desktop
#   right = "ctrl+right"     # Swipe right → next desktop
#   tap = "playpause"        # Quick tap → play/pause
#   threshold = 50           # Min displacement (default: 50)
#
# Command actions:
#   83 = { type = "command", run = "open -a Safari" }

[buttons]
83 = "alt+left"
86 = "alt+right"

[gestures.195]
up = "ctrl+up"
down = "ctrl+down"
left = "ctrl+left"
right = "ctrl+right"
"#;

/// Raw config as deserialized from TOML (string keys).
#[derive(Debug, Deserialize, Default)]
struct RawConfig {
    #[serde(default)]
    buttons: HashMap<String, Action>,
    #[serde(default)]
    gestures: HashMap<String, GestureConfig>,
}

/// Top-level daemon config with parsed CID keys.
#[derive(Debug, Default)]
pub struct Config {
    /// Map of CID → action for simple button diversion.
    pub buttons: HashMap<u16, Action>,
    /// Map of CID → gesture config for gesture buttons.
    pub gestures: HashMap<u16, GestureConfig>,
}

impl Config {
    pub(crate) fn for_controls(&self, controls: impl Iterator<Item = u16>) -> Self {
        let mut config = Self::default();
        for cid in controls {
            if let Some(action) = self.buttons.get(&cid) {
                config.buttons.insert(cid, action.clone());
            }
            if let Some(gesture) = self.gestures.get(&cid) {
                config.gestures.insert(cid, gesture.clone());
            }
        }
        config
    }

    /// All CIDs that need to be diverted (buttons + gestures).
    pub fn all_diverted_cids(&self) -> impl Iterator<Item = u16> + '_ {
        self.buttons
            .keys()
            .copied()
            .chain(self.gestures.keys().copied())
    }

    /// Whether this CID is a gesture button (needs rawXY).
    pub fn is_gesture_cid(&self, cid: u16) -> bool {
        self.gestures.contains_key(&cid)
    }
}

/// Gesture configuration for a single button.
#[derive(Debug, Deserialize, Clone)]
pub struct GestureConfig {
    pub up: Option<Action>,
    pub down: Option<Action>,
    pub left: Option<Action>,
    pub right: Option<Action>,
    pub tap: Option<Action>,
    /// Minimum accumulated displacement to trigger a directional gesture.
    #[serde(default = "default_threshold")]
    pub threshold: i32,
}

fn default_threshold() -> i32 {
    50
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawAction {
    Shorthand(String),
    Explicit(ExplicitAction),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum ExplicitAction {
    Keystroke { keys: String },
    Command { run: String },
}

#[derive(Debug, Deserialize, Clone)]
#[serde(try_from = "RawAction")]
pub enum Action {
    Keystroke(crate::action::Shortcut),
    Command(String),
}

impl TryFrom<RawAction> for Action {
    type Error = String;

    fn try_from(raw: RawAction) -> Result<Self, Self::Error> {
        match raw {
            RawAction::Shorthand(keys)
            | RawAction::Explicit(ExplicitAction::Keystroke { keys }) => {
                crate::action::Shortcut::parse(keys).map(Self::Keystroke)
            }
            RawAction::Explicit(ExplicitAction::Command { run }) if run.trim().is_empty() => {
                Err("empty command".into())
            }
            RawAction::Explicit(ExplicitAction::Command { run }) => Ok(Self::Command(run)),
        }
    }
}

impl Action {
    pub(crate) fn description(&self) -> &str {
        match self {
            Self::Keystroke(shortcut) => shortcut.keys(),
            Self::Command(command) => command,
        }
    }
}

/// Default config file path: `~/.config/hidpp/config.toml`.
pub fn default_config_path() -> PathBuf {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    Path::new(&home)
        .join(".config")
        .join("hidpp")
        .join("config.toml")
}

/// Parse a TOML string into a Config.
fn parse(content: &str) -> anyhow::Result<Config> {
    let raw: RawConfig = toml::from_str(content)?;

    fn parse_cids<T>(entries: HashMap<String, T>) -> anyhow::Result<HashMap<u16, T>> {
        let mut result = HashMap::with_capacity(entries.len());
        for (key, value) in entries {
            let cid: u16 = key
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid CID: {key}"))?;
            anyhow::ensure!(cid != 0, "zero terminates the button list");
            anyhow::ensure!(result.insert(cid, value).is_none(), "duplicate CID: {cid}");
        }
        Ok(result)
    }

    let buttons = parse_cids(raw.buttons)?;
    let gestures = parse_cids(raw.gestures)?;
    for (cid, gesture) in &gestures {
        anyhow::ensure!(
            gesture.threshold > 0,
            "gesture {cid} needs a positive threshold"
        );
    }

    // Validate: no CID in both buttons and gestures.
    for cid in buttons.keys() {
        if gestures.contains_key(cid) {
            anyhow::bail!(
                "CID {cid} appears in both [buttons] and [gestures] — use one or the other"
            );
        }
    }

    Ok(Config { buttons, gestures })
}

pub fn create_default(path: &Path) -> std::io::Result<bool> {
    use std::io::{ErrorKind, Write};
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::File::create_new(path) {
        Ok(mut file) => {
            file.write_all(SAMPLE_CONFIG.as_bytes())?;
            Ok(true)
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// Load config from a TOML file. Returns default config if file doesn't exist.
pub fn load(path: &Path) -> anyhow::Result<Config> {
    if !path.exists() {
        tracing::info!("no config at {}, using defaults", path.display());
        return Ok(Config::default());
    }

    let content = std::fs::read_to_string(path)?;
    let config = parse(&content)?;

    tracing::debug!(
        "loaded config from {} ({} buttons, {} gestures)",
        path.display(),
        config.buttons.len(),
        config.gestures.len(),
    );
    Ok(config)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn validates_actions_before_diverting_buttons() -> anyhow::Result<()> {
        for input in [
            "[buttons]\n83='crtl+q'",
            "[gestures.195]\ntap={ type='keystroke', keys='ctrl++a' }",
            "[buttons]\n83={ type='command', run=' ' }",
        ] {
            assert!(parse(input).is_err(), "{input}");
        }
        let cfg = parse(
            "[buttons]\n83={ type='keystroke', keys='ctrl+q' }\n86={ type='command', run='echo ok' }",
        )?;
        assert_eq!(cfg.buttons[&83].description(), "ctrl+q");
        assert_eq!(cfg.buttons[&86].description(), "echo ok");
        parse(SAMPLE_CONFIG)?;
        Ok(())
    }

    #[test]
    fn rejects_ambiguous_controls_and_invalid_thresholds() {
        for input in [
            "[buttons]\n0='a'",
            "[buttons]\n83='a'\n083='b'",
            "[gestures.195]\nthreshold=0",
            "[buttons]\n83='a'\n[gestures.83]\ntap='b'",
        ] {
            assert!(parse(input).is_err(), "{input}");
        }
    }

    #[test]
    fn mappings_follow_each_devices_advertised_controls() -> anyhow::Result<()> {
        let config = parse(SAMPLE_CONFIG)?;
        let mouse = config.for_controls([83, 195, 1000].into_iter());
        let keyboard = config.for_controls([1000].into_iter());
        assert!(mouse.buttons.contains_key(&83));
        assert!(!mouse.buttons.contains_key(&86));
        assert!(mouse.is_gesture_cid(195));
        assert_eq!(keyboard.all_diverted_cids().count(), 0);
        assert!(config.buttons.contains_key(&86));
        Ok(())
    }

    #[test]
    fn parse_buttons_and_gestures() {
        let config = parse(
            r#"
[buttons]
83 = "alt+left"
86 = "alt+right"

[gestures.195]
up = "ctrl+up"
down = "ctrl+down"
left = "ctrl+left"
right = "ctrl+right"
tap = "playpause"
threshold = 75
"#,
        )
        .unwrap();
        assert_eq!(config.buttons.len(), 2);
        assert_eq!(config.gestures.len(), 1);
        assert!(config.is_gesture_cid(195));
        assert!(!config.is_gesture_cid(83));

        let g = &config.gestures[&195];
        assert_eq!(g.threshold, 75);
        assert!(g.up.is_some());
        assert!(g.tap.is_some());
    }

    #[test]
    fn default_threshold() {
        let config = parse(
            r#"
[gestures.195]
up = "ctrl+up"
"#,
        )
        .unwrap();
        assert_eq!(config.gestures[&195].threshold, 50);
    }

    #[test]
    fn all_diverted_cids_combines() {
        let config = parse(
            r#"
[buttons]
83 = "alt+left"

[gestures.195]
up = "ctrl+up"
"#,
        )
        .unwrap();
        let cids: Vec<u16> = config.all_diverted_cids().collect();
        assert!(cids.contains(&83));
        assert!(cids.contains(&195));
    }
}
