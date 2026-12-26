use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
};

use hidpp::{feature_id, types::ControlId};
use hidpp_device::Device;

use crate::config::{Config, Profile};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Native,
    Button,
    Gesture,
}

impl Mode {
    fn flags(self, previous: Option<Self>) -> u8 {
        // SetCtrlIdReporting uses a validity bit beside each state bit.
        // Clear raw XY when retiring a gesture without changing remaps.
        let divert = match self {
            Self::Native => 0x02,
            Self::Button => 0x03,
            Self::Gesture => return 0x33,
        };
        if previous == Some(Self::Gesture) {
            divert | 0x20
        } else {
            divert
        }
    }
}

// Track only confirmed diversions, across reconnects within this daemon.
// A receiver slot can be reused by a different device.
#[derive(Default)]
pub(crate) struct History(RefCell<HashMap<u32, BTreeMap<u16, Mode>>>);

impl History {
    fn previous(&self, unit: Option<u32>) -> BTreeMap<u16, Mode> {
        unit.and_then(|id| self.0.borrow().get(&id).cloned())
            .unwrap_or_default()
    }

    fn record(&self, unit: Option<u32>, cid: u16, mode: Mode) {
        let Some(unit) = unit else { return };
        let mut history = self.0.borrow_mut();
        let controls = history.entry(unit).or_default();
        if mode == Mode::Native {
            controls.remove(&cid);
            if controls.is_empty() {
                history.remove(&unit);
            }
        } else {
            controls.insert(cid, mode);
        }
    }
}

pub(crate) struct Mappings<'a> {
    pub config: Config,
    profile: &'a Profile,
    history: &'a History,
    unit: Option<u32>,
    controls: Vec<u16>,
    error: Option<String>,
}

impl<'a> Mappings<'a> {
    pub async fn resolve(
        device: &Device,
        profile: &'a Profile,
        history: &'a History,
        unit: Option<u32>,
    ) -> Self {
        let mut controls = Vec::new();
        let mut error = None;
        if device.supports(feature_id::SPECIAL_KEYS_V4)
            && (profile.mappings.all_diverted_cids().next().is_some()
                || !history.previous(unit).is_empty())
        {
            match device.special_keys_list().await {
                Ok(list) => controls.extend(list.into_iter().map(|c| c.cid.0)),
                Err(e) => error = Some(format!("could not enumerate controls: {e}")),
            }
        }
        let config = profile.mappings.for_controls(controls.iter().copied());
        Self {
            config,
            profile,
            history,
            unit,
            controls,
            error,
        }
    }

    fn changes(&self) -> Vec<(u16, Mode, u8)> {
        let previous = self.history.previous(self.unit);
        self.controls
            .iter()
            .filter_map(|&cid| {
                let old = previous.get(&cid).copied();
                let mode = if self.config.is_gesture_cid(cid) {
                    Mode::Gesture
                } else if self.config.buttons.contains_key(&cid) {
                    Mode::Button
                } else if old.is_some() {
                    Mode::Native
                } else {
                    return None;
                };
                Some((cid, mode, mode.flags(old)))
            })
            .collect()
    }

    pub async fn apply(&self, device: &Device) -> (Option<u16>, Option<String>) {
        let mut dpi = None;
        let mut errors: Vec<_> = self.error.iter().cloned().collect();
        if let Err(error) = crate::settings::apply(device, self.profile, &mut dpi).await {
            errors.push(error.to_string());
        }
        for (cid, mode, flags) in self.changes() {
            match device
                .special_key_set_reporting(ControlId(cid), flags, ControlId(0), 0)
                .await
            {
                Ok(r)
                    if r.cid == ControlId(cid)
                        && r.is_diverted() == (mode != Mode::Native)
                        && (mode != Mode::Gesture || r.raw_xy_enabled()) =>
                {
                    self.history.record(self.unit, cid, mode);
                }
                Ok(_) => errors.push(format!("device rejected reporting change for CID {cid}")),
                Err(e) => errors.push(format!("CID {cid}: {e}")),
            }
        }
        let error = (!errors.is_empty()).then(|| errors.join(", "));
        if let Some(error) = &error {
            tracing::warn!(%error, name = device.name(), "could not apply all settings");
        }
        (dpi, error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Action;

    #[test]
    fn releases_only_removed_controls_on_the_same_unit() {
        let history = History::default();
        let profile = Profile::default();
        history.record(Some(1), 83, Mode::Button);
        history.record(Some(1), 195, Mode::Gesture);
        history.record(Some(2), 86, Mode::Button);
        history.record(None, 82, Mode::Button);
        let mut mappings = Mappings {
            config: Config::default(),
            profile: &profile,
            history: &history,
            unit: Some(1),
            controls: vec![82, 83, 86, 195],
            error: None,
        };
        assert_eq!(
            mappings.changes(),
            [(83, Mode::Native, 0x02), (195, Mode::Native, 0x22)]
        );
        mappings
            .config
            .buttons
            .insert(195, Action::Command("test".into()));
        history.record(Some(1), 83, Mode::Native);
        assert_eq!(mappings.changes(), [(195, Mode::Button, 0x23)]);
        mappings.config = Config::default();
        mappings.unit = Some(2);
        assert_eq!(mappings.changes(), [(86, Mode::Native, 0x02)]);
        mappings.unit = None;
        assert!(mappings.changes().is_empty());
    }
}
