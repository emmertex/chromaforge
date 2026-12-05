//! Pickup (soft takeover) for faders and knobs with ends.
//!
//! A fader sits wherever it was left; the photo's value may be elsewhere (another photo, an
//! undo, a mouse drag). Moving the fader takes over the value once it reaches it, so the value
//! moves on smoothly from where it is. Until then the readout shows where the fader is beside the
//! value. A fader that moves past the value in one step (a quick move skips messages) takes over
//! too. A fader in use keeps the value while it keeps moving; after a rest it takes over again at
//! once when it is still at the value.
//!
//! Behaviour follows MIDI2LR's pickup mode (<https://github.com/rsjaffe/MIDI2LR>, GPL-3.0, read
//! as a reference for behaviour): within 3 % of the range takes over, and a control moved within
//! the last half second keeps the value.

use std::collections::BTreeMap;

/// How close (share of the range) a control must come to the value to take it over.
pub const NEAR: f64 = 0.03;
/// A control moved within this long (ms) keeps the value it took over.
pub const HOLD_MS: f64 = 500.0;
/// The most controls remembered (input ids come from the device: hostile).
const MAX_CONTROLS: usize = 512;

/// What a control's move does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Take {
    /// The control has the value: set it to the control's position.
    Set,
    /// The control is away from the value: leave the value, show where the control is.
    Wait,
}

#[derive(Clone, Debug)]
struct Held {
    target: String,
    last: f64,
    taken: bool,
    at_ms: f64,
}

/// The controls' pickup state, per control id.
#[derive(Clone, Debug, Default)]
pub struct Pickup {
    held: BTreeMap<String, Held>,
}

impl Pickup {
    /// `control` moved to `position` (0…1) while bound to `target`, whose value sits at
    /// `current` (0…1) in its range, at `now_ms`.
    pub fn take(&mut self, control: &str, target: &str, position: f64, current: f64, now_ms: f64) -> Take {
        if !position.is_finite() || !current.is_finite() {
            return Take::Wait;
        }
        let near = (position - current).abs() <= NEAR;
        let taken = match self.held.get(control).filter(|h| h.target == target) {
            Some(h) if h.taken && (now_ms - h.at_ms) <= HOLD_MS => true,
            // moved from one side of the value to the other in one step
            Some(h) => near || (h.last - current) * (position - current) < 0.0,
            None => near,
        };
        if self.held.len() >= MAX_CONTROLS && !self.held.contains_key(control) {
            self.held.clear();
        }
        self.held.insert(control.to_string(), Held { target: target.to_string(), last: position, taken, at_ms: now_ms });
        if taken { Take::Set } else { Take::Wait }
    }

    /// Forget every control (the controls must reach the values again).
    pub fn clear(&mut self) {
        self.held.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fader_away_from_the_value_waits_until_it_reaches_it() {
        let mut p = Pickup::default();
        assert_eq!(p.take("f", "light.exposure", 0.9, 0.5, 0.0), Take::Wait);
        assert_eq!(p.take("f", "light.exposure", 0.7, 0.5, 10.0), Take::Wait);
        assert_eq!(p.take("f", "light.exposure", 0.52, 0.5, 20.0), Take::Set, "within 3 %");
        // in use: it keeps the value, however far it then moves
        assert_eq!(p.take("f", "light.exposure", 0.1, 0.52, 30.0), Take::Set);
    }

    #[test]
    fn a_quick_move_past_the_value_takes_it_over() {
        let mut p = Pickup::default();
        assert_eq!(p.take("f", "t", 0.2, 0.5, 0.0), Take::Wait);
        assert_eq!(p.take("f", "t", 0.8, 0.5, 10.0), Take::Set, "crossed the value");
    }

    #[test]
    fn after_a_rest_the_fader_takes_over_again_only_at_the_value() {
        let mut p = Pickup::default();
        assert_eq!(p.take("f", "t", 0.5, 0.5, 0.0), Take::Set);
        // the value moved elsewhere meanwhile (another photo): the fader waits again
        assert_eq!(p.take("f", "t", 0.55, 0.2, 2000.0), Take::Wait);
        // still at the value after a rest: it takes over at once
        assert_eq!(p.take("f", "t", 0.21, 0.2, 5000.0), Take::Set);
    }

    #[test]
    fn a_control_bound_to_another_value_starts_again() {
        let mut p = Pickup::default();
        assert_eq!(p.take("f", "a", 0.5, 0.5, 0.0), Take::Set);
        assert_eq!(p.take("f", "b", 0.6, 0.1, 10.0), Take::Wait, "another page's value");
    }

    #[test]
    fn hostile_numbers_and_many_controls_are_safe() {
        let mut p = Pickup::default();
        assert_eq!(p.take("f", "t", f64::NAN, 0.5, 0.0), Take::Wait);
        assert_eq!(p.take("f", "t", 0.5, f64::INFINITY, 0.0), Take::Wait);
        for i in 0..2000 {
            p.take(&format!("c{i}"), "t", 0.5, 0.5, 0.0);
        }
        assert!(p.held.len() <= MAX_CONTROLS);
        p.clear();
        assert!(p.held.is_empty());
    }
}
