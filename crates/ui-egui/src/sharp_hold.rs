//! Zoomed in, a retouch changes a small part of the picture. The sharp pixels already on screen stay until the new
//! render of them lands, so adding, moving or deleting a spot never drops the view to the soft whole-frame render.

use lcc_catalog::PhotoId;
use lcc_develop::DevelopSettings;

/// Most looks remembered: spots clicked in faster than a slow render comes back.
const MAX_LOOKS: usize = 32;

/// One look of a zoomed view: the settings' hash (what the pane's window render is stamped with) and the key its
/// tiles are cached under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Look {
    pub settings: u64,
    pub tiles: u64,
}

/// The looks of one zoomed pane that differ only in their spots, oldest first; the last is the one asked for now.
#[derive(Debug, Default)]
pub(crate) struct SharpHold {
    /// Photo, zoomed frame, and everything in the look but the spots.
    of: Option<(PhotoId, (usize, usize), u64)>,
    looks: Vec<Look>,
    /// The last settings hashed without their spots, so that is worked out once per edit.
    base: Option<(u64, u64)>,
}

impl SharpHold {
    /// The hash of `d` without its spots (`look` is `d`'s own hash).
    pub(crate) fn base_of(&mut self, look: u64, d: &DevelopSettings) -> u64 {
        if let Some((l, base)) = self.base
            && l == look
        {
            return base;
        }
        let base = if d.spots.is_empty() {
            look
        } else {
            let mut bare = d.clone();
            bare.spots.clear();
            bare.hash64()
        };
        self.base = Some((look, base));
        base
    }

    /// Note the look asked for this frame. A change of anything but the spots starts again.
    pub(crate) fn note(&mut self, photo: PhotoId, full: (usize, usize), base: u64, look: Look) {
        if self.of != Some((photo, full, base)) {
            self.of = Some((photo, full, base));
            self.looks.clear();
        }
        if self.looks.last() == Some(&look) {
            return;
        }
        // (an undo goes back to a look already here: it is the newest again)
        self.looks.retain(|l| *l != look);
        if self.looks.len() >= MAX_LOOKS {
            self.looks.remove(0);
        }
        self.looks.push(look);
    }

    /// The looks before the one asked for now, newest first, each with its age rank (higher is newer).
    pub(crate) fn earlier(&self) -> impl Iterator<Item = (usize, Look)> + '_ {
        self.looks.iter().copied().enumerate().rev().skip(1)
    }

    /// The rank of the earlier look with these settings.
    pub(crate) fn earlier_rank(&self, settings: u64) -> Option<usize> {
        self.earlier().find(|(_, l)| l.settings == settings).map(|(rank, _)| rank)
    }

    /// Whether this hold is for `photo` in a frame of `full` pixels.
    pub(crate) fn is_for(&self, photo: PhotoId, full: (usize, usize)) -> bool {
        self.of.is_some_and(|(p, f, _)| p == photo && f == full)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(n: u64) -> Look {
        Look { settings: n, tiles: n * 10 }
    }

    #[test]
    fn earlier_looks_are_the_ones_before_newest_first() {
        let mut h = SharpHold::default();
        let id = PhotoId(1);
        for n in 1..=3 {
            h.note(id, (100, 100), 7, look(n));
            h.note(id, (100, 100), 7, look(n));
        }
        assert_eq!(h.earlier().map(|(_, l)| l.settings).collect::<Vec<_>>(), [2, 1]);
        assert!(h.earlier_rank(2) > h.earlier_rank(1));
        assert_eq!(h.earlier_rank(3), None, "the look asked for now is not an earlier one");
        // an undo
        h.note(id, (100, 100), 7, look(2));
        assert_eq!(h.earlier().map(|(_, l)| l.settings).collect::<Vec<_>>(), [3, 1]);
    }

    #[test]
    fn anything_but_a_spot_starts_again() {
        let mut h = SharpHold::default();
        h.note(PhotoId(1), (100, 100), 7, look(1));
        h.note(PhotoId(1), (100, 100), 8, look(2));
        assert_eq!(h.earlier().count(), 0, "a slider moved");
        h.note(PhotoId(2), (100, 100), 8, look(3));
        assert_eq!(h.earlier().count(), 0, "another photo");
        h.note(PhotoId(2), (200, 200), 8, look(4));
        assert_eq!(h.earlier().count(), 0, "another zoom");
    }

    #[test]
    fn it_remembers_a_bounded_number() {
        let mut h = SharpHold::default();
        for n in 0..500 {
            h.note(PhotoId(1), (100, 100), 7, look(n));
        }
        assert_eq!(h.earlier().count(), MAX_LOOKS - 1);
    }
}
