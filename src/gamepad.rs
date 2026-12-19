//! Desktop gamepad input mapped to launcher actions rather than synthetic key presses.

use gilrs::{Axis, Button, EventType, GamepadId, Gilrs};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

const MAX_EVENTS_PER_POLL: usize = 128;
const OWNER_GRACE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PadAction {
    PreviousTab,
    NextTab,
    PreviousAction,
    NextAction,
    ScrollPrevious,
    ScrollNext,
    Confirm,
    Back,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PadStatus {
    Unavailable,
    Disconnected,
    Connected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PadFamily { Neutral, Xbox, PlayStation }

pub fn pad_family(vendor: Option<u16>, name: &str) -> PadFamily {
    let contains = |word: &str| name.as_bytes().windows(word.len())
        .any(|part| part.eq_ignore_ascii_case(word.as_bytes()));
    if vendor == Some(0x054c) || contains("playstation")
        || contains("dualshock") || contains("dualsense") {
        PadFamily::PlayStation
    } else if vendor == Some(0x045e) || contains("xbox") || contains("x-box") {
        PadFamily::Xbox
    } else {
        PadFamily::Neutral
    }
}

impl PadFamily {
    pub fn hint(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::PlayStation => ("×", "○", "L1/R1"),
            Self::Xbox => ("A", "B", "LB/RB"),
            Self::Neutral => ("↵", "↩", "Abas"),
        }
    }
}

pub struct GamepadInput {
    backend: Option<Gilrs>,
    held: HashSet<(GamepadId, Button)>,
    stick: HashMap<GamepadId, i8>,
    owner: Option<(GamepadId, Instant)>,
    family_cache: Option<(GamepadId, PadFamily)>,
    active_last_poll: bool,
    discarding_backlog: bool,
}

impl GamepadInput {
    /// A missing input backend leaves the mouse and keyboard working normally.
    pub fn new() -> Self {
        Self {
            backend: Gilrs::new().ok(),
            held: HashSet::new(),
            stick: HashMap::new(),
            owner: None,
            family_cache: None,
            active_last_poll: false,
            discarding_backlog: false,
        }
    }

    pub fn status(&self) -> PadStatus {
        match &self.backend {
            None => PadStatus::Unavailable,
            Some(backend) if backend.gamepads().next().is_some() => PadStatus::Connected,
            Some(_) => PadStatus::Disconnected,
        }
    }

    pub fn family(&mut self) -> PadFamily {
        let Some(backend) = &self.backend else { return PadFamily::Neutral; };
        let owner = self.owner.and_then(|(id, _)| backend.connected_gamepad(id).map(|pad| (id, pad)));
        let (id, gamepad) = if let Some(owner) = owner { owner } else {
            let mut devices = backend.gamepads();
            let Some(first) = devices.next() else { return PadFamily::Neutral; };
            if devices.next().is_some() { return PadFamily::Neutral; }
            first
        };
        if let Some((cached_id, family)) = self.family_cache && id == cached_id { return family; }
        let family = pad_family(gamepad.vendor_id(), gamepad.name());
        self.family_cache = Some((id, family));
        family
    }

    /// Pass false while the launcher is unfocused. This still drains connection and
    /// release events, but never dispatches old input when focus returns.
    pub fn poll(&mut self, active: bool) -> Vec<PadAction> {
        let Some(backend) = self.backend.as_mut() else {
            return Vec::new();
        };
        let dispatch = active && self.active_last_poll && !self.discarding_backlog;
        self.active_last_poll = active;
        if !dispatch {
            self.owner = None;
        }

        let mut actions = Vec::new();
        for _ in 0..MAX_EVENTS_PER_POLL {
            let Some(event) = backend.next_event() else {
                self.discarding_backlog = false;
                return actions;
            };
            match event.event {
                EventType::Connected | EventType::Disconnected => {
                    self.family_cache = None;
                    self.held.retain(|(id, _)| *id != event.id);
                    self.stick.remove(&event.id);
                    if self.owner.is_some_and(|(id, _)| id == event.id) {
                        self.owner = None;
                    }
                }
                EventType::ButtonReleased(button, _) => {
                    self.held.remove(&(event.id, button));
                }
                EventType::ButtonPressed(button, _) => {
                    let Some(action) = map_button(button) else {
                        continue;
                    };
                    let first_edge = self.held.insert((event.id, button));
                    if !dispatch || !first_edge || backend.connected_gamepad(event.id).is_none() {
                        continue;
                    }
                    let now = Instant::now();
                    if self.owner.is_some_and(|(owner, last)| {
                        owner != event.id && now.duration_since(last) < OWNER_GRACE
                    }) {
                        continue;
                    }
                    self.owner = Some((event.id, now));
                    actions.push(action);
                }
                EventType::AxisChanged(Axis::LeftStickY, value, _) => {
                    let state = self.stick.entry(event.id).or_default();
                    let next = stick_step(*state, value);
                    let crossed = *state == 0 && next != 0;
                    *state = next;
                    if !dispatch || !crossed || backend.connected_gamepad(event.id).is_none() {
                        continue;
                    }
                    let now = Instant::now();
                    if self.owner.is_some_and(|(owner, last)| {
                        owner != event.id && now.duration_since(last) < OWNER_GRACE
                    }) {
                        continue;
                    }
                    self.owner = Some((event.id, now));
                    actions.push(if next > 0 {
                        PadAction::PreviousAction
                    } else {
                        PadAction::NextAction
                    });
                }
                // Ignore repeats and other axes. Gilrs also normalizes D-pad hats.
                _ => {}
            }
        }
        // If we hit the cap, drop queued actions until a later poll has drained the
        // queue. This protects UI responsiveness and stale actions after sleep.
        self.discarding_backlog = true;
        actions
    }
}

impl Default for GamepadInput {
    fn default() -> Self {
        Self::new()
    }
}

fn stick_step(old: i8, value: f32) -> i8 {
    if !value.is_finite() || value.abs() <= 0.34 {
        0
    } else if old != 0 {
        old
    } else if value >= 0.62 {
        1
    } else if value <= -0.62 {
        -1
    } else {
        0
    }
}

fn map_button(button: Button) -> Option<PadAction> {
    Some(match button {
        Button::LeftTrigger => PadAction::PreviousTab,
        Button::RightTrigger => PadAction::NextTab,
        Button::DPadUp => PadAction::PreviousAction,
        Button::DPadLeft => PadAction::ScrollPrevious,
        Button::DPadDown => PadAction::NextAction,
        Button::DPadRight => PadAction::ScrollNext,
        Button::South => PadAction::Confirm,
        Button::East => PadAction::Back,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyphs_follow_recognized_devices_and_unknown_is_neutral() {
        assert_eq!(pad_family(Some(0x045e), "Controller").hint(), ("A", "B", "LB/RB"));
        assert_eq!(pad_family(Some(0x054c), "Wireless Controller").hint(), ("×", "○", "L1/R1"));
        assert_eq!(pad_family(None, "DualSense Edge"), PadFamily::PlayStation);
        assert_eq!(pad_family(None, "Generic Bluetooth Controller"), PadFamily::Neutral);
        assert_eq!(pad_family(None, "Xbox 360 Controller"), PadFamily::Xbox);
        assert_eq!(pad_family(None, "Controle X-bOx 🎮"), PadFamily::Xbox);
    }

    #[test]
    fn stick_requires_a_fresh_move_past_the_dead_zone() {
        assert_eq!(stick_step(0, 0.50), 0);
        assert_eq!(stick_step(0, 0.70), 1);
        assert_eq!(stick_step(1, -0.81), 1);
        assert_eq!(stick_step(1, 0.36), 1);
        assert_eq!(stick_step(1, 0.34), 0);
        assert_eq!(stick_step(0, -0.71), -1);
    }

    #[test]
    fn bumpers_change_tabs_without_binding_analog_triggers() {
        assert_eq!(
            map_button(Button::LeftTrigger),
            Some(PadAction::PreviousTab)
        );
        assert_eq!(map_button(Button::RightTrigger), Some(PadAction::NextTab));
        assert_eq!(map_button(Button::LeftTrigger2), None);
        assert_eq!(map_button(Button::RightTrigger2), None);
    }

    #[test]
    fn dpad_and_face_buttons_use_stable_physical_layout() {
        assert_eq!(map_button(Button::DPadUp), Some(PadAction::PreviousAction));
        assert_eq!(map_button(Button::DPadDown), Some(PadAction::NextAction));
        assert_eq!(
            map_button(Button::DPadLeft),
            Some(PadAction::ScrollPrevious)
        );
        assert_eq!(map_button(Button::DPadRight), Some(PadAction::ScrollNext));
        assert_eq!(map_button(Button::South), Some(PadAction::Confirm));
        assert_eq!(map_button(Button::East), Some(PadAction::Back));
        assert_eq!(map_button(Button::Unknown), None);
    }
}
