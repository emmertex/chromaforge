//! Where a raw's stored frame sits on its camera's full sensor.
//!
//! A full-frame body shooting a smaller image area (Nikon's 5:4, 1:1, 16:9 and DX crops) stores only that part of the
//! sensor. Anything defined over the whole sensor (a lens profile, a flat field) must then be placed on the stored
//! frame by where the frame sits, and scaled by the full sensor's size, not the frame's. [`sensor_window`] reads that
//! position from the file; only Nikon's maker note records it so far.

use serde::{Deserialize, Serialize};

/// Where a stored frame (a raw's active area) sits on the camera's full sensor, in sensor pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SensorWindow {
    /// The full sensor's width and height.
    pub sensor: [usize; 2],
    /// The stored frame's top-left corner on it.
    pub origin: [usize; 2],
    /// The stored frame's width and height.
    pub size: [usize; 2],
}

impl SensorWindow {
    /// Whether the window is non-empty and lies inside its sensor.
    pub fn is_valid(&self) -> bool {
        let fits = |o: usize, s: usize, full: usize| s > 0 && o.checked_add(s).is_some_and(|e| e <= full);
        fits(self.origin[0], self.size[0], self.sensor[0]) && fits(self.origin[1], self.size[1], self.sensor[1])
    }

    /// Whether the window is the whole sensor (the camera's normal image area).
    pub fn is_full(&self) -> bool {
        self.origin == [0, 0] && self.size == self.sensor
    }

    /// Whether `other` lies within this window (both on the same sensor).
    pub fn contains(&self, other: &SensorWindow) -> bool {
        let within = |a: usize, s: usize, b: usize, t: usize| b >= a && b.saturating_add(t) <= a.saturating_add(s);
        self.sensor == other.sensor
            && within(self.origin[0], self.size[0], other.origin[0], other.size[0])
            && within(self.origin[1], self.size[1], other.origin[1], other.size[1])
    }
}

/// What a raw file says about where its active area sits on its camera's full sensor ([`read_sensor_window`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowRead {
    /// The file states a window, it lies inside its sensor, and its size is the active area's.
    Window(SensorWindow),
    /// The file says nothing about it: a camera that doesn't record one (every maker but Nikon so far), an older body, a
    /// file that is not a TIFF with a maker note. What a window-less photo is matched against is the caller's rule: by size
    /// alone, as before windows were read.
    NotStated,
    /// The file states a window inside its sensor, but of another size than the active area's: the stored frame and the
    /// active area differ (a decoder that crops, a reduced copy), so the window cannot say where the active area is. The
    /// window it did state is given for the message.
    DoesNotMatchTheActiveArea(SensorWindow),
    /// The file has the tag, but it does not describe a window inside the sensor: not seven numbers, a size of 0, a frame past the
    /// sensor's edge. Where the frame sits is then unknown for a reason that is not "the camera doesn't say".
    Unparsed,
}

impl WindowRead {
    /// Whether the file states an image area smaller than the sensor, or states one that can't be read: a frame that
    /// may not be the camera's normal image area. A file that states nothing is taken as whole.
    pub fn may_be_a_smaller_area(self) -> bool {
        match self {
            WindowRead::Window(w) | WindowRead::DoesNotMatchTheActiveArea(w) => !w.is_full(),
            WindowRead::Unparsed => true,
            WindowRead::NotStated => false,
        }
    }

    /// The window, when the file states one that is the active area's.
    pub fn window(self) -> Option<SensorWindow> {
        match self {
            WindowRead::Window(w) => Some(w),
            WindowRead::NotStated | WindowRead::DoesNotMatchTheActiveArea(_) | WindowRead::Unparsed => None,
        }
    }
}

/// Where a raw file's active area sits on its camera's full sensor, read from the file (Nikon's maker note, the only
/// source so far), and what the file did say if it gives none ([`WindowRead`]). `active` is the active area's size as
/// [`crate::RawImage::normalized`] returns it (the raw's `active_area`): a window of another size is not returned as
/// the window ([`WindowRead::DoesNotMatchTheActiveArea`]), so a camera whose stored frame and active area differ never
/// gets a wrong offset.
pub fn read_sensor_window(bytes: &[u8], active: [usize; 2]) -> WindowRead {
    match crate::vendor::nef::stated_window(bytes) {
        crate::vendor::nef::Stated::Nothing => WindowRead::NotStated,
        crate::vendor::nef::Stated::Unreadable => WindowRead::Unparsed,
        crate::vendor::nef::Stated::Window(sensor, origin, size) => {
            let w = SensorWindow { sensor, origin, size };
            // (`stated_window` gives windows inside the sensor, but the check is this type's own rule, made once)
            if !w.is_valid() {
                WindowRead::Unparsed
            } else if w.size == active {
                WindowRead::Window(w)
            } else {
                WindowRead::DoesNotMatchTheActiveArea(w)
            }
        }
    }
}

/// [`read_sensor_window`] without the reason: the window when the file states the active area's, else `None`.
pub fn sensor_window(bytes: &[u8], active: [usize; 2]) -> Option<SensorWindow> {
    read_sensor_window(bytes, active).window()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_stated_part_or_an_unreadable_statement_may_be_a_smaller_area() {
        let full = SensorWindow { sensor: [8288, 5520], origin: [0, 0], size: [8288, 5520] };
        let part = SensorWindow { sensor: [8288, 5520], origin: [1440, 960], size: [5408, 3600] };
        for (read, smaller) in [
            (WindowRead::NotStated, false),
            (WindowRead::Window(full), false),
            (WindowRead::Window(part), true),
            (WindowRead::DoesNotMatchTheActiveArea(full), false),
            (WindowRead::DoesNotMatchTheActiveArea(part), true),
            (WindowRead::Unparsed, true),
        ] {
            assert_eq!(read.may_be_a_smaller_area(), smaller, "{read:?}");
        }
    }

    #[test]
    fn windows_know_whether_they_are_whole_or_inside() {
        let full = SensorWindow { sensor: [8288, 5520], origin: [0, 0], size: [8288, 5520] };
        let area = SensorWindow { sensor: [8288, 5520], origin: [688, 0], size: [6912, 5520] };
        assert!(full.is_valid() && full.is_full() && area.is_valid() && !area.is_full());
        assert!(full.contains(&area) && !area.contains(&full));
        let other_body = SensorWindow { sensor: [8280, 5520], origin: [0, 0], size: [8280, 5520] };
        assert!(!full.contains(&other_body));
        for bad in [
            SensorWindow { sensor: [8288, 5520], origin: [1400, 0], size: [6912, 5520] },
            SensorWindow { sensor: [8288, 5520], origin: [0, 0], size: [0, 5520] },
            SensorWindow { sensor: [8288, 5520], origin: [usize::MAX, 0], size: [2, 5520] },
        ] {
            assert!(!bad.is_valid(), "{bad:?}");
        }
        assert_eq!(sensor_window(b"", [1, 1]), None);
        assert_eq!(read_sensor_window(b"", [1, 1]), WindowRead::NotStated);
    }
}
