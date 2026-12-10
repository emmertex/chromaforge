use std::collections::VecDeque;

use lcc_catalog::PhotoId;
use serde_json::{Value, json};

const KEEP: usize = 256;

pub const FAST_STEP_SECS: f64 = 0.25;

pub const SETTLE_SECS: f64 = 0.12;

pub const HOLD_STEP_SECS: f64 = 0.15;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StepTiming {
    pub photo: PhotoId,

    pub any_ms: Option<f64>,

    pub any_source: &'static str,

    pub full_ms: Option<f64>,
    pub full_source: &'static str,

    pub sharp_ms: Option<f64>,

    pub dwell_ms: f64,
}

impl StepTiming {
    fn to_json(self) -> Value {
        json!({
            "photo": self.photo.0,
            "anyMs": self.any_ms,
            "anySource": self.any_source,
            "fullMs": self.full_ms,
            "fullSource": self.full_source,
            "sharpMs": self.sharp_ms,
            "dwellMs": self.dwell_ms,
        })
    }
}

#[derive(Debug, Default)]
pub struct LoupeTiming {
    current: Option<(f64, StepTiming)>,
    done: VecDeque<StepTiming>,
}

pub fn is_full_size(source: &str) -> bool {
    full_size(source)
}

fn full_size(source: &str) -> bool {
    matches!(source, "embedded" | "cached" | "render" | "preview" | "last" | "draft")
}

impl LoupeTiming {

    pub fn observe(&mut self, photo: PhotoId, source: &'static str, now: f64) {
        if self.current.as_ref().is_none_or(|(_, t)| t.photo != photo) {
            self.finish(now);
            let t = StepTiming { photo, any_ms: None, any_source: "none", full_ms: None, full_source: "none", sharp_ms: None, dwell_ms: 0.0 };
            self.current = Some((now, t));
        }
        let Some((since, t)) = self.current.as_mut() else { return };
        let ms = ((now - *since) * 1000.0).max(0.0);
        if !ms.is_finite() {
            return;
        }
        t.dwell_ms = ms;
        if source != "none" && t.any_ms.is_none() {
            t.any_ms = Some(ms);
            t.any_source = source;
        }
        if full_size(source) && t.full_ms.is_none() {
            t.full_ms = Some(ms);
            t.full_source = source;
        }
        if matches!(source, "render" | "cached") && t.sharp_ms.is_none() {
            t.sharp_ms = Some(ms);
        }
    }

    pub fn settling(&self, photo: PhotoId, now: f64) -> bool {
        let (since, prev_dwell) = match &self.current {

            Some((since, t)) if t.photo != photo => (now, (now - since) * 1000.0),
            Some((since, _)) => (*since, self.done.back().map(|t| t.dwell_ms).unwrap_or(f64::INFINITY)),
            None => return false,
        };
        prev_dwell.is_finite() && prev_dwell < FAST_STEP_SECS * 1000.0 && now - since < SETTLE_SECS
    }

    pub fn holding(&self) -> bool {
        self.done.back().is_some_and(|t| t.dwell_ms < HOLD_STEP_SECS * 1000.0)
    }

    pub fn on_screen_secs(&self, photo: PhotoId, now: f64) -> f64 {
        match &self.current {
            Some((since, t)) if t.photo == photo => (now - since).max(0.0),
            _ => 0.0,
        }
    }

    pub fn left(&mut self, now: f64) {
        self.finish(now);
    }

    fn finish(&mut self, now: f64) {
        if let Some((since, mut t)) = self.current.take() {
            let dwell = (now - since) * 1000.0;
            if dwell.is_finite() {
                t.dwell_ms = dwell.max(t.dwell_ms);
            }
            if self.done.len() >= KEEP {
                self.done.pop_front();
            }
            self.done.push_back(t);
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "steps": self.done.iter().map(|t| t.to_json()).collect::<Vec<_>>(),
            "current": self.current.as_ref().map(|(_, t)| t.to_json()),
        })
    }

    #[cfg(test)]
    fn steps(&self) -> Vec<StepTiming> {
        self.done.iter().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_records_when_each_kind_of_picture_first_showed() {
        let mut l = LoupeTiming::default();
        l.observe(PhotoId(1), "none", 10.0);
        l.observe(PhotoId(1), "thumb", 10.016);
        l.observe(PhotoId(1), "embedded", 10.040);
        l.observe(PhotoId(1), "embedded", 10.056);
        l.observe(PhotoId(1), "render", 11.0);
        l.observe(PhotoId(2), "thumb", 12.0);
        let s = l.steps();
        assert_eq!(s.len(), 1);
        let t = s[0];
        assert_eq!(t.photo, PhotoId(1));
        assert_eq!((t.any_source, t.full_source), ("thumb", "embedded"));
        assert!((t.any_ms.unwrap() - 16.0).abs() < 0.01);
        assert!((t.full_ms.unwrap() - 40.0).abs() < 0.01);
        assert!((t.sharp_ms.unwrap() - 1000.0).abs() < 0.01);
        assert!((t.dwell_ms - 2000.0).abs() < 0.01);
        assert_eq!(l.to_json()["current"]["photo"], 2);
    }

    #[test]
    fn stepping_fast_holds_the_render_back_until_the_photo_stays() {
        let mut l = LoupeTiming::default();

        assert!(!l.settling(PhotoId(1), 0.0));
        l.observe(PhotoId(1), "embedded", 0.0);

        assert!(!l.settling(PhotoId(2), 2.0));
        l.observe(PhotoId(2), "embedded", 2.0);

        assert!(l.settling(PhotoId(3), 2.033));
        l.observe(PhotoId(3), "thumb", 2.033);
        assert!(l.settling(PhotoId(3), 2.1));

        assert!(!l.settling(PhotoId(3), 2.033 + SETTLE_SECS + 0.001));
    }

    #[test]
    fn a_photo_stepped_past_has_no_sharp_time_and_the_list_is_bounded() {
        let mut l = LoupeTiming::default();
        for i in 0..(KEEP as u64 + 10) {
            l.observe(PhotoId(i), "thumb", i as f64 * 0.033);
        }
        l.left(1000.0);
        let s = l.steps();
        assert_eq!(s.len(), KEEP);
        assert!(s.iter().all(|t| t.sharp_ms.is_none() && t.full_ms.is_none()));

        l.observe(PhotoId(9999), "render", f64::NAN);
        l.observe(PhotoId(9999), "render", f64::INFINITY);
        assert!(l.to_json().is_object());
    }
}
