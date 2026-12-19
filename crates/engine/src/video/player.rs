//! Playback state machine: clock-driven position within trim `[in, out]`, frame-snapped seeks.

use lcc_catalog::PhotoId;
use std::sync::Arc;

use serde::Serialize;

use super::VideoMeta;

/// Cap per-step frame delta to prevent overflow on hostile input.
pub const MAX_STEP: i64 = 1_000_000;

/// `(in, out)` with `0 <= in <= out <= duration`: the play range ([`lcc_video::trim_bounds`], the one
/// definition the grid thumbnail's poster shares).
pub fn bounds(m: &VideoMeta) -> (f64, f64) {
    lcc_video::trim_bounds(m.duration, m.trim_in, m.trim_out)
}

pub fn fps(m: &VideoMeta) -> f64 {
    if m.fps_num == 0 || m.fps_den == 0 { 0.0 } else { f64::from(m.fps_num) / f64::from(m.fps_den) }
}

/// Where a clip's frames are: what seeking, stepping and "the frame shown at `t`" snap to.
#[derive(Clone, Debug, PartialEq)]
pub enum Grid {
    /// A constant rate in frames per second, frame `n` at `n / fps` (0 or less: not known, nothing snaps).
    Rate(f64),
    /// The start of every frame, ascending (the decoder's own list, [`super::VideoBackend::frame_times`]):
    /// the grid of a variable-rate clip (phone footage, Matroska, TS), where `n / fps` skips and repeats frames.
    Times(Arc<[f64]>),
}

impl Grid {
    /// The grid from the backend's frame list when it has one, else the clip's constant rate.
    pub fn new(times: Option<Arc<[f64]>>, fps: f64) -> Grid {
        match times {
            Some(t) if !t.is_empty() => Grid::Times(t),
            _ => Grid::Rate(fps),
        }
    }

    /// Whether frames can be told apart at all.
    pub fn known(&self) -> bool {
        match self {
            Grid::Rate(fps) => fps.is_finite() && *fps > 0.0,
            Grid::Times(t) => !t.is_empty(),
        }
    }

    /// The index of the frame shown at `t`: 0 before the first, the last after the end.
    pub fn index(&self, t: f64) -> i64 {
        match self {
            Grid::Rate(fps) if fps.is_finite() && *fps > 0.0 && t.is_finite() => {
                // a hair of tolerance so a time stored as n/fps stays on frame n
                ((t * fps) + 1e-6).floor().clamp(0.0, i64::MAX as f64 / 2.0) as i64
            }
            Grid::Times(times) if t.is_finite() => {
                let shown = times.partition_point(|x| *x <= t + 1e-6);
                shown.saturating_sub(1) as i64
            }
            _ => 0,
        }
    }

    /// The start of frame `index`: counted off the rate, or looked up in the list (the last frame's for an
    /// index past the end, the first's before it).
    pub fn time_of(&self, index: i64) -> f64 {
        match self {
            Grid::Rate(fps) if fps.is_finite() && *fps > 0.0 => index.max(0) as f64 / fps,
            Grid::Times(times) => usize::try_from(index.max(0)).ok().and_then(|i| times.get(i).or(times.last())).copied().unwrap_or(0.0),
            Grid::Rate(_) => 0.0,
        }
    }

    /// Start of the frame shown at `t`; `t` itself when the grid is not known, not a number, or `t` is before
    /// the first frame of a list.
    pub fn snap(&self, t: f64) -> f64 {
        if !self.known() || !t.is_finite() {
            return t;
        }
        if let Grid::Times(times) = self
            && times.first().is_some_and(|first| t + 1e-6 < *first)
        {
            return t;
        }
        self.time_of(self.index(t))
    }
}

/// Start of the frame shown at `t` on a constant-rate clip (see [`Grid::snap`]).
pub fn snap(t: f64, fps: f64) -> f64 {
    Grid::Rate(fps).snap(t)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Player {
    pub photo: Option<PhotoId>,
    pub playing: bool,
    pub looping: bool,
    anchor_pos: f64,
    anchor_clock: f64,
}

impl Player {
    /// Resets to paused at `bounds.0` if `photo` changed.
    pub fn attach(&mut self, photo: PhotoId, bounds: (f64, f64)) {
        if self.photo != Some(photo) {
            *self = Player { photo: Some(photo), anchor_pos: bounds.0, ..Player::default() };
        }
    }

    pub fn position(&self, now: f64, (tin, out): (f64, f64)) -> f64 {
        let mut p = self.anchor_pos;
        if self.playing {
            let dt = now - self.anchor_clock;
            p += if dt.is_finite() { dt.max(0.0) } else { 0.0 };
            if p >= out && self.looping && out > tin {
                p = tin + (p - tin).rem_euclid(out - tin);
            }
        }
        if p.is_finite() { p.clamp(tin, out) } else { tin }
    }

    pub fn tick(&mut self, now: f64, b: (f64, f64)) -> f64 {
        let p = self.position(now, b);
        if self.playing && !self.looping && p >= b.1 {
            self.playing = false;
        }
        if !self.playing {
            self.anchor_pos = p;
        }
        p
    }

    pub fn play(&mut self, now: f64, b: (f64, f64)) {
        let mut p = self.tick(now, b);
        if p >= b.1 {
            p = b.0;
        }
        self.anchor_pos = p;
        self.anchor_clock = now;
        self.playing = b.1 > b.0;
    }

    pub fn pause(&mut self, now: f64, b: (f64, f64)) {
        self.anchor_pos = self.position(now, b);
        self.playing = false;
    }

    pub fn seek(&mut self, t: f64, now: f64, b: (f64, f64), grid: &Grid) -> f64 {
        let t = if t.is_finite() { t } else { b.0 };
        let p = grid.snap(t.clamp(b.0, b.1)).clamp(b.0, b.1);
        self.anchor_pos = p;
        self.anchor_clock = now;
        p
    }

    pub fn step(&mut self, delta: i64, now: f64, b: (f64, f64), grid: &Grid) -> f64 {
        let p = self.position(now, b);
        self.playing = false;
        if !grid.known() {
            self.anchor_pos = p;
            return p;
        }
        let frame = grid.index(p).saturating_add(delta.clamp(-MAX_STEP, MAX_STEP));
        let mut t = grid.time_of(frame).clamp(b.0, b.1);
        // stepping back from the trim's first partial frame lands on `in`, not before it
        if t < b.0 {
            t = b.0;
        }
        self.anchor_pos = t;
        self.anchor_clock = now;
        t
    }

    pub fn clamp_to(&mut self, now: f64, b: (f64, f64)) {
        let p = self.position(now, b);
        self.anchor_pos = p;
        self.anchor_clock = now;
    }
}
