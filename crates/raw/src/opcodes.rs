//! DNG opcode lists (`OpcodeList1/2/3`, DNG 1.7 chapter 7). Opcode lists are always big-endian.
//!
//! Parsed: every opcode (unknown ones are kept as [`Opcode::Unknown`]). Applied: `WarpRectilinear`,
//! `WarpRectilinear2` (opcode 14, DNG 1.6; see [`Opcode::WarpRectilinear2`]), `FixVignetteRadial`,
//! `FixBadPixelsConstant`, `FixBadPixelsList`, `MapTable`, `MapPolynomial`, `GainMap`, `DeltaPerRow/Column`,
//! `ScalePerRow/Column`. `TrimBounds` and `WarpFisheye` are recorded but not applied.
//!
//! An opcode takes effect only if it is [`Opcode::is_well_formed`]: the one rule for what a file may carry (shapes,
//! finite numbers, bounded magnitudes), which [`parse_list`] reads by, [`Opcode::cropped`] must produce and the appliers
//! check before they touch a buffer. Others are left out; [`Opcode::disposition`] says which.
//!
//! Every opcode keeps the header the list gave it, besides its id: the DNG version word and the flag bits
//! ([`OpcodeHeader`], one field on every [`Opcode`]). [`write_list`] writes them back as they were, so a rewritten file
//! has the optional opcodes optional and a newer specification's opcode with its own version; an opcode the app builds
//! has the version of its id and no flags. Opcodes the app re-expresses ([`Opcode::cropped`], [`Opcode::binned`]) keep
//! theirs.
//!
//! Opcodes run in list order, except for the DNG 1.6 skip rule ([`applied_ops`]): a `WarpRectilinear` or
//! `WarpFisheye` that immediately follows an *optional* `WarpRectilinear2` is skipped (the older opcode is the
//! fallback for readers that don't know opcode 14).
//!
//! Value convention: list 1 runs on the stored sample values, before the file's `LinearizationTable` (so the DNG reader
//! applies it to the stored samples and then maps them through the table, and marks it [`OpcodeLists::list1_applied`]);
//! lists 2 and 3 run on values normalised to [0, 1], list 2 after the black level and white level are applied.
//! Table, polynomial and delta opcodes are defined on the normalised range and are rescaled to the buffer's own `scale`,
//! the value of 1.0 in it ([`apply_list`]). For list 1 that is [`LIST1_INTEGER_SCALE`] (65535) on integer samples, at
//! whatever bit depth they are stored: a 12-bit DNG (white 4095) is not rescaled to 16 bits first, so a delta of `d` adds
//! `d * 65535` stored counts, a `MapPolynomial` is evaluated at `count / 65535`, a `MapTable` is indexed by the count
//! itself and a `FixBadPixelsConstant` compares against its constant as given. On float samples (0 to 1) it is 1.
//! The DNG specification (1.7.1.0, chapter 7) clips a list-1 result to 0 to 2^16 - 1 after each opcode on images of up
//! to 16 bits (0 to 2^32 - 1 above that) and does not scale by `65535 / WhiteLevel`, so holding integer samples at their
//! stored counts at any bit depth agrees with it. What the specification text leaves open is the unit of a FLOAT
//! parameter (a delta or scale) on those counts: `65535 = 1.0` is this module's reading of it.

use crate::{Cfa, Rgb32f};
use lcc_geom::Real;
use lcc_raster::AllocError;
use serde::{Deserialize, Serialize};

/// Rectangular area + plane selection + pitch shared by the "area" opcodes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Area {
    pub top: u32,
    pub left: u32,
    pub bottom: u32,
    pub right: u32,
    pub plane: u32,
    pub planes: u32,
    pub row_pitch: u32,
    pub col_pitch: u32,
}

impl Area {
    /// The row and column pitch as step sizes: at least 1. The reader never makes a pitch of 0 ([`Rd::area`]), but
    /// `Area` is `Default` and `Deserialize`, so a list built another way can hold one; it steps like a pitch of 1.
    /// Every site that steps or divides by a pitch asks here.
    pub(crate) fn pitches(&self) -> (usize, usize) {
        (self.row_pitch.max(1) as usize, self.col_pitch.max(1) as usize)
    }

    /// The planes of a `cpp`-plane buffer this area covers (`planes` of 0 covers one): `plane ..` up to `cpp`, empty
    /// when `plane` is past it. Sums saturate, so no `plane` / `planes` pair overflows.
    pub(crate) fn plane_range(&self, cpp: usize) -> std::ops::Range<usize> {
        let p0 = self.plane as usize;
        p0..(p0.saturating_add(self.planes.max(1) as usize)).min(cpp).max(p0)
    }
}

/// The opcode ids of the DNG opcode list (DNG 1.7 chapter 7) and the specification version that introduced each:
/// the one place the numbers are written. [`Opcode::id`] names the id of every variant, the reader and the writer
/// ([`write_list`]) match on these.
pub mod id {
    pub const WARP_RECTILINEAR: u32 = 1;
    pub const WARP_FISHEYE: u32 = 2;
    pub const FIX_VIGNETTE_RADIAL: u32 = 3;
    pub const FIX_BAD_PIXELS_CONSTANT: u32 = 4;
    pub const FIX_BAD_PIXELS_LIST: u32 = 5;
    pub const TRIM_BOUNDS: u32 = 6;
    pub const MAP_TABLE: u32 = 7;
    pub const MAP_POLYNOMIAL: u32 = 8;
    pub const GAIN_MAP: u32 = 9;
    pub const DELTA_PER_ROW: u32 = 10;
    pub const DELTA_PER_COLUMN: u32 = 11;
    pub const SCALE_PER_ROW: u32 = 12;
    pub const SCALE_PER_COLUMN: u32 = 13;
    pub const WARP_RECTILINEAR2: u32 = 14;

    /// Whether `id` is one of the opcodes above (they are numbered 1 to 14 without a gap): the ids this reader has a
    /// variant for. An [`super::Opcode::Unknown`] with such an id is a known opcode whose parameters were refused.
    pub const fn is_known(id: u32) -> bool {
        id >= WARP_RECTILINEAR && id <= WARP_RECTILINEAR2
    }

    /// Opcode header version of the DNG 1.3 opcode set (every opcode but `WarpRectilinear2`).
    pub(super) const VERSION_1_3: u32 = 0x0103_0000;
    /// Opcode header version of DNG 1.6, which added `WarpRectilinear2`.
    pub(super) const VERSION_1_6: u32 = 0x0106_0000;

    /// The DNG specification version that defined opcode `op_id`, as an opcode header states it (major, minor, patch,
    /// build, one byte each): 1.6 for `WarpRectilinear2` (14), 1.3 for the rest of the set this reader has variants for.
    /// An id this reader does not know is given the 1.3 of the set it was first listed with: the version a header
    /// carries beyond that is the file's statement ([`super::OpcodeHeader`]), which is never replaced by this.
    pub const fn native_version(op_id: u32) -> u32 {
        if op_id == WARP_RECTILINEAR2 { VERSION_1_6 } else { VERSION_1_3 }
    }
}

/// The two header words of an opcode in a list besides its id and parameter size (DNG 1.7.1.0, chapter 7, "Opcode List
/// Processing"): the DNG specification version in which the opcode id was defined ("a DNG reader should never attempt to
/// process an opcode with a version higher than [the] DNG specification it was written to support"), and the flag bits
/// (bit 0: the opcode is optional, a reader may skip it or an id it does not understand; bit 1: it can be skipped at
/// preview quality; the other bits are carried as they are). Every [`Opcode`] carries one, the same field on every
/// variant, so that what a file states survives a read and a rewrite ([`write_list`]) and every opcode the app builds
/// itself has the header of an opcode the app writes (the version of its id, mandatory). [`Opcode::header`] and
/// [`Opcode::header_mut`] are the only readers and writers of it; [`Opcode::version_word`] and
/// [`Opcode::is_optional`] the only places it is interpreted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpcodeHeader {
    /// The version word of the file when it is not the one the opcode's id was defined in ([`id::native_version`]);
    /// `None` for that, so an opcode read from a file and the same opcode built here are equal.
    #[serde(default)]
    version: Option<u32>,
    #[serde(default)]
    flags: u32,
}

impl OpcodeHeader {
    /// Flag bit 0: a reader may skip the opcode.
    pub const FLAG_OPTIONAL: u32 = 1;
    /// Flag bit 1: the opcode needs applying only at full quality, not for a preview.
    pub const FLAG_PREVIEW_SKIPPABLE: u32 = 2;
    /// The header of an opcode this app makes: the version of its id, no flags (a required opcode).
    pub const REQUIRED: OpcodeHeader = OpcodeHeader { version: None, flags: 0 };
    /// [`Self::REQUIRED`] with flag bit 0 set.
    pub const OPTIONAL: OpcodeHeader = OpcodeHeader { version: None, flags: Self::FLAG_OPTIONAL };

    /// The header a file states for opcode `op_id`: `version` and `flags` as read, whatever they hold (the version of the
    /// id's own definition is not stored, see the field).
    pub fn read(op_id: u32, version: u32, flags: u32) -> OpcodeHeader {
        OpcodeHeader { version: (version != id::native_version(op_id)).then_some(version), flags }
    }

    /// The header of an opcode this app makes with the given flag bits (the version of its id).
    pub const fn with_flags(flags: u32) -> OpcodeHeader {
        OpcodeHeader { version: None, flags }
    }

    /// This header without the flag bits of `mask` (its version word and the other bits as they are).
    pub const fn without_flags(self, mask: u32) -> OpcodeHeader {
        OpcodeHeader { version: self.version, flags: self.flags & !mask }
    }

    /// The flag word, all 32 bits as the file has them.
    pub const fn flags(&self) -> u32 {
        self.flags
    }
}

/// What a reader does with one opcode of a list ([`Opcode::disposition`]): the one classification the appliers
/// ([`apply_list`], [`apply_list3`]), their cost accounting and the report on a list ([`OpcodeLists::summary`])
/// all consume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    /// Implemented by [`apply_list`] / [`apply_list3`].
    Applied,
    /// A known opcode this reader records but does not implement (`WarpFisheye`, `TrimBounds`).
    NotImplemented,
    /// An id this reader has no variant for ([`Opcode::Unknown`]).
    Unrecognised,
    /// A known opcode whose parameters were refused: it was read as [`Opcode::Unknown`] with a known id.
    Malformed,
}

/// Values per coefficient set of `WarpRectilinear2`: 15 radial (`kr0..kr14`), 2 tangential (`kt0`, `kt1`),
/// `min_valid_radius`, `max_valid_radius`.
pub const WR2_LEN: usize = 19;
/// Most coefficient sets (planes) a warp opcode (`WarpRectilinear`, `WarpFisheye`, `WarpRectilinear2`) may carry.
const MAX_WARP_PLANES: usize = 4;
/// Most entries a `MapTable` may carry (one per 16-bit input value).
const MAX_TABLE_LEN: usize = 65536;
/// Highest degree a `MapPolynomial` may have (its coefficient count is one more).
const MAX_POLY_DEGREE: usize = 8;

/// Whether `n` sets is a coefficient-set count a warp opcode accepts.
fn warp_planes_ok(n: usize) -> bool {
    (1..=MAX_WARP_PLANES).contains(&n)
}
/// Largest magnitude accepted for an opcode's `f64` parameter: a warp, vignette or polynomial coefficient, a gain map's
/// spacing or origin (a real lens fit or calibration is far below this; it keeps the polynomials finite for any radius up
/// to 1 and any sample value near the white level).
const MAX_COEF: f64 = 1e9;
/// Largest magnitude accepted for an `f32` parameter: a gain, a per-row or per-column delta or scale (real ones are
/// about 1: a gain map's gains from 0.2 to 20, deltas below 1). Many opcodes multiply, so the bound keeps one of them
/// finite, and [`sanitize_non_finite`] the product of many.
const MAX_F32_PARAM: f32 = 1e6;
/// Magnitude samples are held to after the opcodes that multiply have run (white is 1.0, or 65535 for list 1): far
/// above any real sample and far below `f32::MAX`, so the next multiplication or sum stays finite.
const SAMPLE_CEILING: f32 = 1e18;
/// Largest magnitude of an optical centre (`WarpRectilinear`, `WarpFisheye`, `WarpRectilinear2`, `FixVignetteRadial`), in
/// image sizes from the first pixel (a real lens centre sits within a few percent of the middle of the image).
const MAX_CENTRE: f64 = 4.0;

/// Whether one `WarpRectilinear2` coefficient set is one the reader accepts: finite coefficients within
/// [`MAX_COEF`] and the valid radii in order, `0 <= min_valid_radius < max_valid_radius <= 1` (the specification's own
/// inequality, DNG 1.7.1.0 chapter 7, WarpRectilinear2; the evaluators do not need the bound).
fn wr2_set_ok(k: &[f64; WR2_LEN]) -> bool {
    coefficients_ok(k) && k[17] >= 0.0 && k[17] < k[18] && k[18] <= 1.0
}

/// Whether every value is finite and within [`MAX_COEF`].
fn coefficients_ok(v: &[f64]) -> bool {
    v.iter().all(|x| x.is_finite() && x.abs() <= MAX_COEF)
}

/// Whether every value is finite and within [`MAX_F32_PARAM`].
fn f32_params_ok(v: &[f32]) -> bool {
    v.iter().all(|x| x.is_finite() && x.abs() <= MAX_F32_PARAM)
}

/// Whether an optical centre is finite and within [`MAX_CENTRE`].
fn centre_ok(c: &[f64; 2]) -> bool {
    c.iter().all(|v| v.is_finite() && v.abs() <= MAX_CENTRE)
}

/// Entries of a gain map's grid: `points_v × points_h × map_planes`, `None` when one of them is 0 or the product
/// overflows. Both the reader and [`GainGrid`] hold a map to this.
fn gain_grid_len(points_v: u32, points_h: u32, map_planes: u32) -> Option<usize> {
    let n = (points_v as usize).checked_mul(points_h as usize)?.checked_mul(map_planes as usize)?;
    (n != 0).then_some(n)
}

/// One opcode of a list. Every variant carries its [`OpcodeHeader`] (`header`: the version word and the flags the list states,
/// kept whole through a read and a write), then its own parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Opcode {
    /// Per-plane radial (kr0..kr3) + tangential (kt0, kt1) coefficients and the relative optical centre.
    WarpRectilinear {
        planes: Vec<[f64; 6]>,
        center: [f64; 2],
        #[serde(default)]
        header: OpcodeHeader,
    },
    WarpFisheye {
        planes: Vec<[f64; 4]>,
        center: [f64; 2],
        #[serde(default)]
        header: OpcodeHeader,
    },
    /// DNG 1.6 `WarpRectilinear2` (opcode 14; DNG specification 1.6.0.0, chapter 7, "WarpRectilinear2"). Per plane
    /// `[kr0 .. kr14, kt0, kt1, min_valid_radius, max_valid_radius]` ([`WR2_LEN`] values, see [`wr2_factor`]),
    /// the relative optical centre, and `reciprocalRadial`. Its header's optional flag (bit 0, [`Opcode::is_optional`])
    /// turns on the skip rule for the next warp opcode.
    WarpRectilinear2 {
        planes: Vec<[f64; WR2_LEN]>,
        center: [f64; 2],
        reciprocal: bool,
        #[serde(default)]
        header: OpcodeHeader,
    },
    FixVignetteRadial {
        k: [f64; 5],
        center: [f64; 2],
        #[serde(default)]
        header: OpcodeHeader,
    },
    FixBadPixelsConstant {
        constant: u32,
        bayer_phase: u32,
        #[serde(default)]
        header: OpcodeHeader,
    },
    FixBadPixelsList {
        bayer_phase: u32,
        points: Vec<(u32, u32)>,
        rects: Vec<[u32; 4]>,
        #[serde(default)]
        header: OpcodeHeader,
    },
    TrimBounds {
        top: u32,
        left: u32,
        bottom: u32,
        right: u32,
        #[serde(default)]
        header: OpcodeHeader,
    },
    MapTable {
        area: Area,
        table: Vec<u16>,
        #[serde(default)]
        header: OpcodeHeader,
    },
    MapPolynomial {
        area: Area,
        coefficients: Vec<f64>,
        #[serde(default)]
        header: OpcodeHeader,
    },
    GainMap {
        area: Area,
        points_v: u32,
        points_h: u32,
        spacing: [f64; 2],
        origin: [f64; 2],
        map_planes: u32,
        gains: Vec<f32>,
        #[serde(default)]
        header: OpcodeHeader,
    },
    DeltaPerRow {
        area: Area,
        deltas: Vec<f32>,
        #[serde(default)]
        header: OpcodeHeader,
    },
    DeltaPerColumn {
        area: Area,
        deltas: Vec<f32>,
        #[serde(default)]
        header: OpcodeHeader,
    },
    ScalePerRow {
        area: Area,
        scales: Vec<f32>,
        #[serde(default)]
        header: OpcodeHeader,
    },
    ScalePerColumn {
        area: Area,
        scales: Vec<f32>,
        #[serde(default)]
        header: OpcodeHeader,
    },
    /// An opcode this reader has no variant for, or a known one whose parameters were refused: its id, header and parameter
    /// bytes as the file has them.
    Unknown {
        id: u32,
        params: Vec<u8>,
        #[serde(default)]
        header: OpcodeHeader,
    },
}

impl Opcode {
    /// The opcode id of the DNG opcode list ([`id`]); an [`Opcode::Unknown`] keeps the one it was read with.
    pub fn id(&self) -> u32 {
        match self {
            Opcode::WarpRectilinear { .. } => id::WARP_RECTILINEAR,
            Opcode::WarpFisheye { .. } => id::WARP_FISHEYE,
            Opcode::WarpRectilinear2 { .. } => id::WARP_RECTILINEAR2,
            Opcode::FixVignetteRadial { .. } => id::FIX_VIGNETTE_RADIAL,
            Opcode::FixBadPixelsConstant { .. } => id::FIX_BAD_PIXELS_CONSTANT,
            Opcode::FixBadPixelsList { .. } => id::FIX_BAD_PIXELS_LIST,
            Opcode::TrimBounds { .. } => id::TRIM_BOUNDS,
            Opcode::MapTable { .. } => id::MAP_TABLE,
            Opcode::MapPolynomial { .. } => id::MAP_POLYNOMIAL,
            Opcode::GainMap { .. } => id::GAIN_MAP,
            Opcode::DeltaPerRow { .. } => id::DELTA_PER_ROW,
            Opcode::DeltaPerColumn { .. } => id::DELTA_PER_COLUMN,
            Opcode::ScalePerRow { .. } => id::SCALE_PER_ROW,
            Opcode::ScalePerColumn { .. } => id::SCALE_PER_COLUMN,
            Opcode::Unknown { id, .. } => *id,
        }
    }

    /// What a reader does with this opcode: the single classifier behind [`Self::is_applied`], the appliers' skips,
    /// their cost accounting and [`OpcodeLists::summary`]. No other site decides which opcodes are implemented.
    pub fn disposition(&self) -> Disposition {
        match self {
            Opcode::WarpFisheye { .. } | Opcode::TrimBounds { .. } => Disposition::NotImplemented,
            Opcode::Unknown { id, .. } if id::is_known(*id) => Disposition::Malformed,
            Opcode::Unknown { .. } => Disposition::Unrecognised,
            _ if !self.is_well_formed() => Disposition::Malformed,
            Opcode::WarpRectilinear { .. }
            | Opcode::WarpRectilinear2 { .. }
            | Opcode::FixVignetteRadial { .. }
            | Opcode::FixBadPixelsConstant { .. }
            | Opcode::FixBadPixelsList { .. }
            | Opcode::MapTable { .. }
            | Opcode::MapPolynomial { .. }
            | Opcode::GainMap { .. }
            | Opcode::DeltaPerRow { .. }
            | Opcode::DeltaPerColumn { .. }
            | Opcode::ScalePerRow { .. }
            | Opcode::ScalePerColumn { .. } => Disposition::Applied,
        }
    }

    /// Whether the parameters are ones this reader works with: what [`parse_list`] accepts from a file and
    /// [`write_list`] writes back, what [`Self::cropped`] must produce, and what [`apply_list`] / [`apply_list3`]
    /// require before they touch a buffer (so a list built or deserialised another way cannot index outside its data
    /// or divide by zero). The checks are the structure of each opcode here and the value rules of its parameters.
    pub fn is_well_formed(&self) -> bool {
        match self {
            Opcode::WarpRectilinear { planes, center, .. } => {
                warp_planes_ok(planes.len()) && planes.iter().all(|k| coefficients_ok(k)) && centre_ok(center)
            }
            Opcode::WarpFisheye { planes, center, .. } => {
                warp_planes_ok(planes.len()) && planes.iter().all(|k| coefficients_ok(k)) && centre_ok(center)
            }
            Opcode::WarpRectilinear2 { planes, center, .. } => warp_planes_ok(planes.len()) && planes.iter().all(wr2_set_ok) && centre_ok(center),
            Opcode::FixVignetteRadial { k, center, .. } => coefficients_ok(k) && centre_ok(center),
            Opcode::MapTable { table, .. } => !table.is_empty() && table.len() <= MAX_TABLE_LEN,
            Opcode::MapPolynomial { coefficients, .. } => (1..=MAX_POLY_DEGREE + 1).contains(&coefficients.len()) && coefficients_ok(coefficients),
            Opcode::GainMap { points_v, points_h, spacing, origin, map_planes, gains, .. } => {
                GainGrid::new(*points_v, *points_h, *spacing, *origin, *map_planes, gains).is_some()
                    && coefficients_ok(spacing)
                    && coefficients_ok(origin)
                    && f32_params_ok(gains)
            }
            Opcode::DeltaPerRow { deltas: v, .. }
            | Opcode::DeltaPerColumn { deltas: v, .. }
            | Opcode::ScalePerRow { scales: v, .. }
            | Opcode::ScalePerColumn { scales: v, .. } => f32_params_ok(v),
            Opcode::FixBadPixelsConstant { .. } | Opcode::FixBadPixelsList { .. } | Opcode::TrimBounds { .. } | Opcode::Unknown { .. } => true,
        }
    }

    /// The header this opcode carries ([`OpcodeHeader`]). The one place that names it on every variant.
    pub fn header(&self) -> &OpcodeHeader {
        match self {
            Opcode::WarpRectilinear { header, .. }
            | Opcode::WarpFisheye { header, .. }
            | Opcode::WarpRectilinear2 { header, .. }
            | Opcode::FixVignetteRadial { header, .. }
            | Opcode::FixBadPixelsConstant { header, .. }
            | Opcode::FixBadPixelsList { header, .. }
            | Opcode::TrimBounds { header, .. }
            | Opcode::MapTable { header, .. }
            | Opcode::MapPolynomial { header, .. }
            | Opcode::GainMap { header, .. }
            | Opcode::DeltaPerRow { header, .. }
            | Opcode::DeltaPerColumn { header, .. }
            | Opcode::ScalePerRow { header, .. }
            | Opcode::ScalePerColumn { header, .. }
            | Opcode::Unknown { header, .. } => header,
        }
    }

    /// [`Self::header`] to replace (a different set of flags on the same opcode).
    fn header_mut(&mut self) -> &mut OpcodeHeader {
        match self {
            Opcode::WarpRectilinear { header, .. }
            | Opcode::WarpFisheye { header, .. }
            | Opcode::WarpRectilinear2 { header, .. }
            | Opcode::FixVignetteRadial { header, .. }
            | Opcode::FixBadPixelsConstant { header, .. }
            | Opcode::FixBadPixelsList { header, .. }
            | Opcode::TrimBounds { header, .. }
            | Opcode::MapTable { header, .. }
            | Opcode::MapPolynomial { header, .. }
            | Opcode::GainMap { header, .. }
            | Opcode::DeltaPerRow { header, .. }
            | Opcode::DeltaPerColumn { header, .. }
            | Opcode::ScalePerRow { header, .. }
            | Opcode::ScalePerColumn { header, .. }
            | Opcode::Unknown { header, .. } => header,
        }
    }

    /// This opcode with `header` in place of its own (a header read from a file, or [`OpcodeHeader::OPTIONAL`]).
    pub fn with_header(mut self, header: OpcodeHeader) -> Opcode {
        *self.header_mut() = header;
        self
    }

    /// The version word [`write_list`] writes for this opcode: the header's, or the version its id was defined in.
    pub fn version_word(&self) -> u32 {
        self.header().version.unwrap_or_else(|| id::native_version(self.id()))
    }

    /// Opcode flag bit 0: the file allows a reader to ignore this opcode ([`OpcodeHeader::FLAG_OPTIONAL`]). Every opcode keeps
    /// the flags it was read with.
    pub fn is_optional(&self) -> bool {
        self.header().flags & OpcodeHeader::FLAG_OPTIONAL != 0
    }

    /// Whether [`apply_list`] / [`apply_list3`] implement this opcode ([`Self::disposition`] is `Applied`).
    pub fn is_applied(&self) -> bool {
        self.disposition() == Disposition::Applied
    }

    /// Whether this is a lens correction (`WarpRectilinear`, `WarpRectilinear2`, `FixVignetteRadial`): from a DNG, or
    /// the equivalent of a camera's own correction recorded in its raw (Panasonic RW2). Developers that apply these
    /// through the "profile corrections" of the develop settings remove them before demosaicing.
    pub fn is_lens_correction(&self) -> bool {
        matches!(self, Opcode::WarpRectilinear { .. } | Opcode::WarpRectilinear2 { .. } | Opcode::FixVignetteRadial { .. })
    }

    /// This `OpcodeList3` operation for the `width × height` image binned by `k`: each pixel of the binned image the mean
    /// of a `k × k` block, from the corner, `width / k` by `height / k` of them (the last `width % k` columns and
    /// `height % k` rows are not in it). `None` for what has to run at full size (per-row / per-column tables, bad
    /// pixels, areas that skip rows or columns, a lens correction or gain map that cannot be re-expressed): the caller
    /// develops at full size instead. An opcode [`apply_list3`] leaves out stays as it is.
    ///
    /// The binned pixel `i` stands where the middle of its block is in the full-size image, index `i·k + (k - 1)/2`
    /// (both axes), and each operation is re-expressed so that it gives that position the value the full-size image has
    /// there:
    /// - `GainMap`: its relative grid (`origin`, `spacing`: fractions of the image, the pixel's own `index / size`)
    ///   is mapped onto the binned image's own fractions (`i / (size / k)`), exactly: a gain read at a binned pixel is
    ///   the gain at the middle of its block, whatever the size is a multiple of.
    /// - `WarpRectilinear`, `WarpRectilinear2` and `FixVignetteRadial`: the optical centre and the radius move into the
    ///   binned image's frame ([`OpticalFrame::binned`]) and the coefficients are rescaled to that radius (as
    ///   [`Self::cropped`] does for a crop), exactly: the binned frame's normalised position of a pixel is the full-size
    ///   frame's of the middle of its block, so the correction is the same function of it.
    /// - `MapTable`, `MapPolynomial`: pointwise on the value, so the same at every pixel; only the area moves, its
    ///   edges to the block edges outside them (`top / k`, `bottom.div_ceil(k)`, so a pixel of the binned image is in it
    ///   when any pixel of its block is).
    ///
    /// What is kept is what the opcode does to the *block mean* where the full-size image does it to each pixel of the
    /// block and then takes the mean. For a gain, a warp that samples bilinearly, and a vignette that is smooth over a
    /// block these differ by the second-order term only (the curvature of the correction over `k` pixels); a table or a
    /// polynomial that is not affine differs by the same kind of term, and by the whole step at an area's edge when it is
    /// not on a block edge (at most one block wide). The binned image's own edge pixels are block means, so a warp that
    /// reads past it reads the edge block where the full-size picture has `(k - 1)/2` more pixels.
    pub fn binned(&self, k: usize, width: usize, height: usize) -> Option<Opcode> {
        let k = u32::try_from(k).ok().filter(|&k| k >= 1)? as usize;
        let (bw, bh) = (width / k, height / k);
        if bw == 0 || bh == 0 {
            return None;
        }
        if !self.is_applied() {
            return Some(self.clone());
        }
        let area = |a: &Area| {
            let k = k as u32;
            (a.pitches() == (1, 1)).then(|| Area { top: a.top / k, left: a.left / k, bottom: a.bottom.div_ceil(k), right: a.right.div_ceil(k), ..*a })
        };
        let binned = match self {
            Opcode::WarpRectilinear { .. } | Opcode::WarpRectilinear2 { .. } | Opcode::FixVignetteRadial { .. } => self.reframed(|c| {
                let (frame, s) = OpticalFrame::new(width, height, c).binned(k, bw, bh)?;
                Some((frame.relative_centre(), s))
            })?,
            Opcode::GainMap { area: a, points_v, points_h, spacing, origin, map_planes, gains, header } => {
                let (v, h) = (binned_grid_axis(spacing[0], origin[0], height, bh, k), binned_grid_axis(spacing[1], origin[1], width, bw, k));
                Opcode::GainMap {
                    area: area(a)?,
                    points_v: *points_v,
                    points_h: *points_h,
                    spacing: [v.0, h.0],
                    origin: [v.1, h.1],
                    map_planes: *map_planes,
                    gains: gains.clone(),
                    header: *header,
                }
            }
            Opcode::MapTable { area: a, table, header } => Opcode::MapTable { area: area(a)?, table: table.clone(), header: *header },
            Opcode::MapPolynomial { area: a, coefficients, header } => {
                Opcode::MapPolynomial { area: area(a)?, coefficients: coefficients.clone(), header: *header }
            }
            Opcode::FixBadPixelsConstant { .. }
            | Opcode::FixBadPixelsList { .. }
            | Opcode::DeltaPerRow { .. }
            | Opcode::DeltaPerColumn { .. }
            | Opcode::ScalePerRow { .. }
            | Opcode::ScalePerColumn { .. } => return None,
            // (not applied: returned above)
            Opcode::WarpFisheye { .. } | Opcode::TrimBounds { .. } | Opcode::Unknown { .. } => return Some(self.clone()),
        };
        // (a result a file could not carry is one the appliers would leave out: full size instead)
        binned.is_well_formed().then_some(binned)
    }

    /// This lens correction re-expressed for the part `crop` of the `width × height` image it was written for: applied
    /// to the cropped image it gives the crop of the corrected whole. The centre moves into the crop and the
    /// coefficients are rescaled for the crop's farthest corner, the radius every coordinate is normalised by. Centres
    /// use the warps' convention (0 and 1 at the first and last pixel), also for `FixVignetteRadial`, as the develop
    /// pipeline reads them. `None` for other opcodes, an image or crop under 2 × 2, a crop outside the image, and a
    /// crop so small and far from the optical centre that the re-framed centre lies outside what a file may carry
    /// ([`Opcode::is_well_formed`]): whatever this returns is an opcode [`write_list`] writes and [`parse_list`]
    /// reads back unchanged, never one the reader would turn into [`Opcode::Unknown`].
    pub fn cropped(&self, width: usize, height: usize, crop: crate::Rect) -> Option<Opcode> {
        self.cropped_unchecked(width, height, crop).filter(Opcode::is_well_formed)
    }

    fn cropped_unchecked(&self, width: usize, height: usize, crop: crate::Rect) -> Option<Opcode> {
        let fits = crop.x.checked_add(crop.width).is_some_and(|r| r <= width) && crop.y.checked_add(crop.height).is_some_and(|b| b <= height);
        if width < 2 || height < 2 || crop.width < 2 || crop.height < 2 || !fits {
            return None;
        }
        // the optical centre in the crop, and the ratio of the crop's radius to the image's
        self.reframed(|c| {
            let (frame, s) = OpticalFrame::new(width, height, c).within(crop)?;
            Some((frame.relative_centre(), s))
        })
    }

    /// This lens correction for another image that holds the same optical scene (a crop, a binned copy): `reframe` gives,
    /// for the opcode's relative centre, the centre in that image (relative to it, as an opcode carries it) and the ratio
    /// `s` of its radius to the original's ([`OpticalFrame::within`], [`OpticalFrame::binned`]). The centre moves and
    /// the coefficients are rescaled by `s`. `None` for other opcodes and when `reframe` has no answer. The one
    /// re-expression of the lens opcodes, whatever the other image is.
    fn reframed(&self, reframe: impl Fn([f64; 2]) -> Option<([f64; 2], f64)>) -> Option<Opcode> {
        match self {
            // source radius r·(kr0 + kr1 r² + kr2 r⁴ + kr3 r⁶) and tangential terms quadratic in r: with r = r'·s,
            // kr_i scales by s^2i and kt by s
            Opcode::WarpRectilinear { planes, center, header } => {
                let (center, s) = reframe(*center)?;
                let planes = planes
                    .iter()
                    .map(|k| {
                        let mut k = *k;
                        rescale_rectilinear(&mut k, s);
                        k
                    })
                    .collect();
                Some(Opcode::WarpRectilinear { planes, center, header: *header })
            }
            // radial factor Σ kr_i r^i between the valid radii: kr_i scales by s^i, the radii by 1/s. A file's valid radii
            // end at 1 ([`wr2_set_ok`]) but 1/s is above it for every crop that does not keep the farthest corner. Every
            // pixel of the crop has a radius of at most 1 (that is what `s` normalises by), so a range that ends at 1 is
            // the same range for all of them: the upper radius is clamped to 1. A lower radius at or past 1 means the
            // factor is the same constant over the whole crop, its value at that radius, and is written as such
            Opcode::WarpRectilinear2 { planes, center, reciprocal, header } => {
                let (center, s) = reframe(*center)?;
                let planes = planes
                    .iter()
                    .map(|k| {
                        let mut k = *k;
                        rescale_rectilinear2(&mut k, s);
                        let (lo, hi) = (k[17], k[18]);
                        if lo >= 1.0 {
                            let constant = k[..15].iter().rev().fold(0.0, |acc, &c| acc * lo + c);
                            k[..15].fill(0.0);
                            (k[0], k[17], k[18]) = (constant, 0.0, 1.0);
                        } else {
                            (k[17], k[18]) = (lo, hi.min(1.0));
                        }
                        k
                    })
                    .collect();
                Some(Opcode::WarpRectilinear2 { planes, center, reciprocal: *reciprocal, header: *header })
            }
            // gain 1 + Σ k_i r^(2i+2)
            Opcode::FixVignetteRadial { k, center, header } => {
                let (center, s) = reframe(*center)?;
                let mut k = *k;
                rescale_vignette(&mut k, s);
                Some(Opcode::FixVignetteRadial { k, center, header: *header })
            }
            _ => None,
        }
    }
}

/// The opcodes of a list that a reader applies, in order: all of them, minus the DNG 1.6 skip rule (specification
/// 1.6.0.0, chapter 7) — a `WarpRectilinear` or `WarpFisheye` immediately after a `WarpRectilinear2` that is marked
/// optional is not applied. A `WarpRectilinear2` that could not be parsed ([`Opcode::Unknown`]) triggers no skip.
pub fn applied_ops(list: &[Opcode]) -> impl Iterator<Item = &Opcode> {
    let mut skip = false;
    list.iter().filter(move |op| {
        let skipped = skip && matches!(op, Opcode::WarpRectilinear { .. } | Opcode::WarpFisheye { .. });
        skip = matches!(op, Opcode::WarpRectilinear2 { .. }) && op.is_optional();
        !skipped
    })
}

/// `WarpRectilinear2` radial factor `r_real / r_ideal` for one coefficient set `k` at ideal radius `r`
/// (specification 1.6.0.0, "WarpRectilinear2"): `f(r) = Σ kr_p · r^p` (p = 0..14) evaluated at `r` clamped to
/// `[min_valid_radius, max_valid_radius]`, so `r_real = r · f` — or `r / f` when `reciprocalRadial` is non-zero.
/// `None` when the factor is not finite (a degenerate set, or `f = 0` with `reciprocalRadial`).
/// [`wr2_factor_real`] for `f64`.
pub fn wr2_factor(k: &[f64; WR2_LEN], reciprocal: bool, r: f64) -> Option<f64> {
    wr2_factor_real(k, reciprocal, r)
}

/// [`wr2_factor`] for any [`Real`]: the one definition, which this crate's appliers evaluate with `f64` and the develop
/// pipeline's lens with `f64` and with `Interval`s (bounds over a block of pixels), so the two cannot disagree on a
/// degenerate set. `None` for NaN valid radii (a lone NaN one is skipped by `min`/`max` and leaves a range of the other
/// alone) and for a factor that is certainly not finite ([`Real::finite`]: a NaN or infinite one, a denormal `f` whose
/// reciprocal overflows, `f = 0` with `reciprocalRadial`); the radii are taken in either order.
pub fn wr2_factor_real<T: Real>(k: &[f64; WR2_LEN], reciprocal: bool, r: T) -> Option<T> {
    // (`f64::clamp` panics on NaN bounds or min > max: two NaN radii leave NaN here, as `min`/`max` skip a lone NaN)
    let (lo, hi) = (k[17].min(k[18]), k[17].max(k[18]));
    if lo.is_nan() || hi.is_nan() {
        return None;
    }
    let rc = r.clamp_range(lo, hi);
    let f = k[..15].iter().rev().fold(T::from(0.0), |acc, &c| acc * rc + c);
    let f = if reciprocal { T::from(1.0) / f } else { f };
    f.finite()
}

/// The three opcode lists of a DNG raw IFD.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpcodeLists {
    pub list1: Vec<Opcode>,
    pub list2: Vec<Opcode>,
    pub list3: Vec<Opcode>,
    /// Opcodes the file's three lists declare that were not read into them, all three together: past the 4096 a list
    /// reads ([`MAX_LIST_OPCODES`]) or past the end of its data (a truncated list). 0 for a list made another way.
    /// Their bytes are not kept, so these lists are not the file's: a DNG cannot be written from them without losing the
    /// opcodes silently, and [`crate::write_dng`] refuses with [`crate::RawError::OpcodesUnread`] when this is not 0 (the
    /// one check, [`Self::require_all_read`]). The exception is the lossy compression
    /// ([`crate::DngCompression::LossyJpeg`]), which carries no opcode list: it bakes the opcodes that were read into its
    /// pixels and writes none. A caller that builds these lists from a file's (a merge's reference frame) carries the count
    /// along. `unread` of an image read back from a file this crate wrote is 0.
    #[serde(default)]
    pub unread: usize,
    /// The part of `list1` still to run on [`crate::RawImage::data`] once the DNG reader has run the rest on the stored
    /// samples before the file's `LinearizationTable` ([`Self::mark_list1_run`]), in the file's order: the opcodes
    /// [`list_runs`] does not run (unrecognised or refused ones, `TrimBounds`, `WarpFisheye`, the warps, those past the
    /// cost budget). `None`: the reader ran none of it, all of `list1` is still to run. Read it through
    /// [`Self::pending_list1`] and [`Self::list1_applied`]. `list1` itself stays as the file has it, for the summary.
    #[serde(default)]
    pub list1_left: Option<Vec<Opcode>>,
}

impl OpcodeLists {
    /// `Err` when the file these lists came from declared opcodes that were not read ([`Self::unread`]): the check that
    /// every DNG written from the lists holds the file's opcodes, the one place that decides it ([`crate::write_dng`] calls it;
    /// a job that would only find out at the end can ask first).
    pub fn require_all_read(&self) -> crate::Result<()> {
        if self.unread > 0 { Err(crate::RawError::OpcodesUnread { unread: self.unread }) } else { Ok(()) }
    }

    /// The part of list 1 that is still to be applied to [`crate::RawImage::data`]: all of it, or what the DNG reader
    /// left after running the rest before the linearization table ([`Self::list1_left`]) — never an opcode already run,
    /// so nothing is applied twice, and never one dropped unrun, so a rewritten file keeps it. The one place that
    /// decides: `normalized`, the binned path's "is there a list" test and the DNG writer all read list 1 through here.
    pub fn pending_list1(&self) -> &[Opcode] {
        self.list1_left.as_deref().unwrap_or(&self.list1)
    }

    /// Whether the DNG reader has run part of `list1` on the stored samples already ([`Self::mark_list1_run`]).
    pub fn list1_applied(&self) -> bool {
        self.list1_left.is_some()
    }

    /// Record that the reader ran the opcodes of `list1` that `runs` marks ([`list_runs`], the same list and image size
    /// the list was applied with) on the stored samples: the rest stays pending. With none marked, nothing was run and all
    /// of `list1` stays pending. The one place that records it.
    pub(crate) fn mark_list1_run(&mut self, runs: &[bool]) {
        let any = runs.iter().any(|&r| r);
        self.list1_left = any.then(|| {
            self.list1.iter().zip(runs.iter().chain(std::iter::repeat(&false))).filter(|(_, run)| !**run).map(|(op, _)| op.clone()).collect()
        });
    }

    /// These lists as a file declares them, with nothing recorded about a read: what [`crate::RawInfo`] holds, so that a
    /// decoded image's description is its header probe's ([`crate::RawImage::info`], [`crate::probe_info`]) and a
    /// consumer that attaches a file's opcodes to samples from another decoder (which never ran list 1) has all of list 1
    /// still to run.
    pub fn declared(mut self) -> OpcodeLists {
        self.list1_left = None;
        self
    }

    /// What the three lists hold, by what a reader does with each opcode ([`summarize`]), and how many the file
    /// declares that are not here ([`Self::unread`]).
    pub fn summary(&self) -> OpcodeSummary {
        let mut total = [&self.list1, &self.list2, &self.list3].into_iter().map(|l| summarize(l)).fold(OpcodeSummary::default(), OpcodeSummary::plus);
        total.unread += self.unread;
        total
    }
}

/// What a list holds, counted by what a reader does with each opcode ([`Opcode::disposition`]): the typed report on
/// opcodes that were in the file but are not in the picture, which nothing else says. "Optional" is opcode flag bit 0
/// (DNG 1.7.1.0 chapter 7: a reader may skip an optional opcode, or one it does not understand; that a mandatory
/// opcode left out means the rendering is not faithful is this report's reading, not the specification's wording).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpcodeSummary {
    /// Opcodes [`apply_list`] / [`apply_list3`] run.
    pub applied: usize,
    /// `WarpRectilinear` / `WarpFisheye` opcodes the DNG 1.6 skip rule leaves out ([`applied_ops`]): by design.
    pub skipped_by_rule: usize,
    /// Known opcodes this reader does not implement (`WarpFisheye`, `TrimBounds`), whatever their flags (they keep them, but the
    /// report does not split them by the optional bit).
    pub not_implemented: usize,
    /// Opcodes with an id this reader has no variant for, flagged optional.
    pub unrecognised_optional: usize,
    /// The same, not flagged optional (a newer specification's opcode a faithful reading needs).
    pub unrecognised_mandatory: usize,
    /// Known opcodes whose parameters were refused ([`Disposition::Malformed`]), flagged optional.
    pub malformed_optional: usize,
    /// The same, not flagged optional.
    pub malformed_mandatory: usize,
    /// Opcodes the file declares that were not read ([`OpcodeLists::unread`]); 0 from [`summarize`] of one list.
    pub unread: usize,
}

impl OpcodeSummary {
    fn plus(self, o: OpcodeSummary) -> OpcodeSummary {
        OpcodeSummary {
            applied: self.applied + o.applied,
            skipped_by_rule: self.skipped_by_rule + o.skipped_by_rule,
            not_implemented: self.not_implemented + o.not_implemented,
            unrecognised_optional: self.unrecognised_optional + o.unrecognised_optional,
            unrecognised_mandatory: self.unrecognised_mandatory + o.unrecognised_mandatory,
            malformed_optional: self.malformed_optional + o.malformed_optional,
            malformed_mandatory: self.malformed_mandatory + o.malformed_mandatory,
            unread: self.unread + o.unread,
        }
    }

    /// Opcodes the file marks as needed (not optional) that are not in the picture: unrecognised or refused ones, and
    /// any not read. Not `not_implemented` (not split by the optional bit) or `skipped_by_rule`.
    pub fn mandatory_left_out(&self) -> usize {
        self.unrecognised_mandatory + self.malformed_mandatory + self.unread
    }

    /// Known opcodes whose parameters were refused ([`Disposition::Malformed`]), optional or not.
    pub fn refused(&self) -> usize {
        self.malformed_optional + self.malformed_mandatory
    }

    /// Everything the file declares that is not applied, except what the skip rule drops by design.
    pub fn left_out(&self) -> usize {
        self.not_implemented + self.unrecognised_optional + self.unrecognised_mandatory + self.refused() + self.unread
    }
}

/// Count the opcodes of one list by [`Opcode::disposition`], with the DNG 1.6 skip rule's drops apart.
pub fn summarize(list: &[Opcode]) -> OpcodeSummary {
    let mut sum = OpcodeSummary::default();
    let kept = applied_ops(list).count();
    sum.skipped_by_rule = list.len() - kept;
    for op in applied_ops(list) {
        let optional = op.is_optional();
        let count = match op.disposition() {
            Disposition::Applied => &mut sum.applied,
            Disposition::NotImplemented => &mut sum.not_implemented,
            Disposition::Unrecognised if optional => &mut sum.unrecognised_optional,
            Disposition::Unrecognised => &mut sum.unrecognised_mandatory,
            Disposition::Malformed if optional => &mut sum.malformed_optional,
            Disposition::Malformed => &mut sum.malformed_mandatory,
        };
        *count += 1;
    }
    sum
}

struct Rd<'a> {
    d: &'a [u8],
    p: usize,
}

impl Rd<'_> {
    fn u32(&mut self) -> Option<u32> {
        let v = u32::from_be_bytes(self.d.get(self.p..self.p + 4)?.try_into().ok()?);
        self.p += 4;
        Some(v)
    }
    fn u16(&mut self) -> Option<u16> {
        let v = u16::from_be_bytes(self.d.get(self.p..self.p + 2)?.try_into().ok()?);
        self.p += 2;
        Some(v)
    }
    fn f64(&mut self) -> Option<f64> {
        let v = f64::from_be_bytes(self.d.get(self.p..self.p + 8)?.try_into().ok()?);
        self.p += 8;
        Some(v)
    }
    fn f32(&mut self) -> Option<f32> {
        let v = f32::from_be_bytes(self.d.get(self.p..self.p + 4)?.try_into().ok()?);
        self.p += 4;
        Some(v)
    }
    fn area(&mut self) -> Option<Area> {
        Some(Area {
            top: self.u32()?,
            left: self.u32()?,
            bottom: self.u32()?,
            right: self.u32()?,
            plane: self.u32()?,
            planes: self.u32()?,
            row_pitch: self.u32()?.max(1),
            col_pitch: self.u32()?.max(1),
        })
    }
    fn remaining(&self) -> usize {
        self.d.len().saturating_sub(self.p)
    }
}

fn parse_one(id: u32, header: OpcodeHeader, params: &[u8]) -> Option<Opcode> {
    let mut r = Rd { d: params, p: 0 };
    let f = |r: &mut Rd| r.f64().filter(|v| v.is_finite());
    let op = match id {
        id::WARP_RECTILINEAR => {
            let n = r.u32()? as usize;
            if !warp_planes_ok(n) {
                return None;
            }
            let mut planes = Vec::with_capacity(n);
            for _ in 0..n {
                planes.push([f(&mut r)?, f(&mut r)?, f(&mut r)?, f(&mut r)?, f(&mut r)?, f(&mut r)?]);
            }
            Opcode::WarpRectilinear { planes, center: [f(&mut r)?, f(&mut r)?], header }
        }
        id::WARP_FISHEYE => {
            let n = r.u32()? as usize;
            if !warp_planes_ok(n) {
                return None;
            }
            let mut planes = Vec::with_capacity(n);
            for _ in 0..n {
                planes.push([f(&mut r)?, f(&mut r)?, f(&mut r)?, f(&mut r)?]);
            }
            Opcode::WarpFisheye { planes, center: [f(&mut r)?, f(&mut r)?], header }
        }
        id::WARP_RECTILINEAR2 => {
            let n = r.u32()? as usize;
            // N sets of 19 doubles, then the centre (2 doubles) and reciprocalRadial (LONG); nothing else
            if !warp_planes_ok(n) || params.len() != 4 + n * WR2_LEN * 8 + 16 + 4 {
                return None;
            }
            let mut planes = Vec::with_capacity(n);
            for _ in 0..n {
                let mut k = [0.0; WR2_LEN];
                for v in k.iter_mut() {
                    *v = f(&mut r)?;
                }
                planes.push(k);
            }
            let center = [f(&mut r)?, f(&mut r)?];
            Opcode::WarpRectilinear2 { planes, center, reciprocal: r.u32()? != 0, header }
        }
        id::FIX_VIGNETTE_RADIAL => {
            Opcode::FixVignetteRadial { k: [f(&mut r)?, f(&mut r)?, f(&mut r)?, f(&mut r)?, f(&mut r)?], center: [f(&mut r)?, f(&mut r)?], header }
        }
        id::FIX_BAD_PIXELS_CONSTANT => Opcode::FixBadPixelsConstant { constant: r.u32()?, bayer_phase: r.u32()?, header },
        id::FIX_BAD_PIXELS_LIST => {
            let bayer_phase = r.u32()?;
            let (np, nr) = (r.u32()? as usize, r.u32()? as usize);
            if np.saturating_mul(8).saturating_add(nr.saturating_mul(16)) > r.remaining() {
                return None;
            }
            let points = (0..np).map(|_| Some((r.u32()?, r.u32()?))).collect::<Option<_>>()?;
            let rects = (0..nr).map(|_| Some([r.u32()?, r.u32()?, r.u32()?, r.u32()?])).collect::<Option<_>>()?;
            Opcode::FixBadPixelsList { bayer_phase, points, rects, header }
        }
        id::TRIM_BOUNDS => Opcode::TrimBounds { top: r.u32()?, left: r.u32()?, bottom: r.u32()?, right: r.u32()?, header },
        id::MAP_TABLE => {
            let area = r.area()?;
            let n = r.u32()? as usize;
            if n == 0 || n > MAX_TABLE_LEN || n * 2 > r.remaining() {
                return None;
            }
            Opcode::MapTable { area, table: (0..n).map(|_| r.u16()).collect::<Option<_>>()?, header }
        }
        id::MAP_POLYNOMIAL => {
            let area = r.area()?;
            let deg = r.u32()? as usize;
            if deg > MAX_POLY_DEGREE {
                return None;
            }
            Opcode::MapPolynomial { area, coefficients: (0..=deg).map(|_| f(&mut r)).collect::<Option<_>>()?, header }
        }
        id::GAIN_MAP => {
            let area = r.area()?;
            let (pv, ph) = (r.u32()?, r.u32()?);
            let spacing = [f(&mut r)?, f(&mut r)?];
            let origin = [f(&mut r)?, f(&mut r)?];
            let mp = r.u32()?;
            let n = gain_grid_len(pv, ph, mp)?;
            if n > r.remaining() / 4 {
                return None;
            }
            let gains = (0..n).map(|_| r.f32()).collect::<Option<_>>()?;
            Opcode::GainMap { area, points_v: pv, points_h: ph, spacing, origin, map_planes: mp, gains, header }
        }
        id::DELTA_PER_ROW..=id::SCALE_PER_COLUMN => {
            let area = r.area()?;
            let n = r.u32()? as usize;
            if n > r.remaining() / 4 {
                return None;
            }
            let v: Vec<f32> = (0..n).map(|_| r.f32()).collect::<Option<_>>()?;
            match id {
                id::DELTA_PER_ROW => Opcode::DeltaPerRow { area, deltas: v, header },
                id::DELTA_PER_COLUMN => Opcode::DeltaPerColumn { area, deltas: v, header },
                id::SCALE_PER_ROW => Opcode::ScalePerRow { area, scales: v, header },
                _ => Opcode::ScalePerColumn { area, scales: v, header },
            }
        }
        _ => Opcode::Unknown { id, params: params.to_vec(), header },
    };
    // the one rule for what a file may carry: the structure and values `is_well_formed` states
    op.is_well_formed().then_some(op)
}

fn put_area(o: &mut Vec<u8>, a: &Area) {
    for v in [a.top, a.left, a.bottom, a.right, a.plane, a.planes, a.row_pitch, a.col_pitch] {
        o.extend_from_slice(&v.to_be_bytes());
    }
}

/// The parameter bytes of `op` (its id is [`Opcode::id`], its header words [`Opcode::header`]).
fn params(op: &Opcode) -> Vec<u8> {
    let mut o = Vec::new();
    let f64s = |o: &mut Vec<u8>, v: &[f64]| v.iter().for_each(|x| o.extend_from_slice(&x.to_be_bytes()));
    let u32s = |o: &mut Vec<u8>, v: &[u32]| v.iter().for_each(|x| o.extend_from_slice(&x.to_be_bytes()));
    let f32s = |o: &mut Vec<u8>, v: &[f32]| v.iter().for_each(|x| o.extend_from_slice(&x.to_be_bytes()));
    match op {
        Opcode::WarpRectilinear { planes, center, .. } => {
            u32s(&mut o, &[planes.len() as u32]);
            planes.iter().for_each(|p| f64s(&mut o, p));
            f64s(&mut o, center);
        }
        Opcode::WarpFisheye { planes, center, .. } => {
            u32s(&mut o, &[planes.len() as u32]);
            planes.iter().for_each(|p| f64s(&mut o, p));
            f64s(&mut o, center);
        }
        Opcode::WarpRectilinear2 { planes, center, reciprocal, .. } => {
            u32s(&mut o, &[planes.len() as u32]);
            planes.iter().for_each(|p| f64s(&mut o, p));
            f64s(&mut o, center);
            u32s(&mut o, &[*reciprocal as u32]);
        }
        Opcode::FixVignetteRadial { k, center, .. } => {
            f64s(&mut o, k);
            f64s(&mut o, center);
        }
        Opcode::FixBadPixelsConstant { constant, bayer_phase, .. } => {
            u32s(&mut o, &[*constant, *bayer_phase]);
        }
        Opcode::FixBadPixelsList { bayer_phase, points, rects, .. } => {
            u32s(&mut o, &[*bayer_phase, points.len() as u32, rects.len() as u32]);
            points.iter().for_each(|&(r, c)| u32s(&mut o, &[r, c]));
            rects.iter().for_each(|r| u32s(&mut o, r));
        }
        Opcode::TrimBounds { top, left, bottom, right, .. } => {
            u32s(&mut o, &[*top, *left, *bottom, *right]);
        }
        Opcode::MapTable { area, table, .. } => {
            put_area(&mut o, area);
            u32s(&mut o, &[table.len() as u32]);
            table.iter().for_each(|v| o.extend_from_slice(&v.to_be_bytes()));
        }
        Opcode::MapPolynomial { area, coefficients, .. } => {
            put_area(&mut o, area);
            u32s(&mut o, &[coefficients.len().saturating_sub(1) as u32]);
            f64s(&mut o, coefficients);
        }
        Opcode::GainMap { area, points_v, points_h, spacing, origin, map_planes, gains, .. } => {
            put_area(&mut o, area);
            u32s(&mut o, &[*points_v, *points_h]);
            f64s(&mut o, spacing);
            f64s(&mut o, origin);
            u32s(&mut o, &[*map_planes]);
            f32s(&mut o, gains);
        }
        Opcode::DeltaPerRow { area, deltas: v, .. }
        | Opcode::DeltaPerColumn { area, deltas: v, .. }
        | Opcode::ScalePerRow { area, scales: v, .. }
        | Opcode::ScalePerColumn { area, scales: v, .. } => {
            put_area(&mut o, area);
            u32s(&mut o, &[v.len() as u32]);
            f32s(&mut o, v);
        }
        Opcode::Unknown { params, .. } => o.extend_from_slice(params),
    }
    o
}

/// The oldest DNG specification (major, minor) a reader must implement to read `list` as the file means it (DNG 1.7.1.0,
/// Compatibility Issue 7, "writers should not set the DNGBackwardVersion to a version less than the DNG version for any
/// opcode that is not marked optional"; Issue 16 for a required `WarpRectilinear2`): the highest version word of the
/// opcodes whose optional flag is clear, but never below the version their id was defined in ([`id::native_version`]: a
/// file's `WarpRectilinear2` that says 1.3 is still a 1.6 opcode). An optional opcode asks nothing of a reader, which may
/// skip it. `None` when the list holds no required opcode. The version word may be any number: the result is only held to
/// what fits the two bytes of a backward version, and the caller holds it to what it can read.
pub(crate) fn required_dng_version(list: &[Opcode]) -> Option<(u8, u8)> {
    list.iter()
        .filter(|op| !op.is_optional())
        .map(|op| op.version_word().max(id::native_version(op.id())))
        .max()
        .map(|v| ((v >> 24) as u8, (v >> 16) as u8))
}

/// Serialise an opcode list (inverse of [`parse_list`]): each opcode's id, its header's version word (the version its id
/// was defined in unless the opcode carries another, [`Opcode::version_word`]) and flags, and its parameters.
pub fn write_list(list: &[Opcode]) -> Vec<u8> {
    let mut out = (list.len() as u32).to_be_bytes().to_vec();
    for op in list {
        let p = params(op);
        for v in [op.id(), op.version_word(), op.header().flags(), p.len() as u32] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        out.extend_from_slice(&p);
    }
    out
}

/// The most opcodes one list is read to hold; a list that declares more is cut there (and the rest counted as unread).
pub const MAX_LIST_OPCODES: usize = 4096;

/// What a person is told when a DNG cannot be written because `unread` opcodes of its lists were not read
/// ([`crate::RawError::OpcodesUnread`]): what is wrong with the file, what would have happened, and that nothing was done
/// to it. One text, whoever shows it.
pub fn unread_message(unread: usize) -> String {
    format!(
        "this file's opcode lists (the correction steps a DNG carries) are damaged or longer than the {MAX_LIST_OPCODES} an opcode list is read to hold: \
         {unread} of its opcodes could not be read, so a copy would silently lose them. The original file is untouched and no copy was written"
    )
}

/// Parse an opcode list blob into its opcodes, and the number of opcodes the blob declares that are not among them
/// (cut at [`MAX_LIST_OPCODES`], or the data ends first). Every opcode keeps the version word and flags of its header
/// ([`OpcodeHeader`]), and malformed ones become [`Opcode::Unknown`] with their id, header and parameter bytes as read (so
/// [`write_list`] writes them back unchanged); the reason is
/// [`Opcode::disposition`]. A blob without a count reads as empty with nothing unread.
pub fn parse_list_report(d: &[u8]) -> (Vec<Opcode>, usize) {
    let mut r = Rd { d, p: 0 };
    let Some(count) = r.u32() else { return (vec![], 0) };
    let mut out = Vec::new();
    for _ in 0..(count as usize).min(MAX_LIST_OPCODES) {
        let (Some(id), Some(version), Some(flags), Some(size)) = (r.u32(), r.u32(), r.u32(), r.u32()) else { break };
        let Some(params) = d.get(r.p..r.p.saturating_add(size as usize)) else { break };
        r.p += size as usize;
        let header = OpcodeHeader::read(id, version, flags);
        out.push(parse_one(id, header, params).unwrap_or(Opcode::Unknown { id, params: params.to_vec(), header }));
    }
    let unread = (count as usize).saturating_sub(out.len());
    (out, unread)
}

/// [`parse_list_report`]'s opcodes alone (what tests read; the reader keeps the unread count).
#[cfg(test)]
pub fn parse_list(d: &[u8]) -> Vec<Opcode> {
    parse_list_report(d).0
}

fn area_iter(a: &Area, w: usize, h: usize, cpp: usize) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
    let (t, l) = (a.top as usize, a.left as usize);
    let (b, r) = ((a.bottom as usize).min(h), (a.right as usize).min(w));
    let (row_pitch, col_pitch) = a.pitches();
    let planes = a.plane_range(cpp);
    (t..b.max(t)).step_by(row_pitch).flat_map(move |y| {
        (l..r.max(l)).step_by(col_pitch).flat_map({
            let planes = planes.clone();
            move |x| planes.clone().map(move |p| (x, y, p))
        })
    })
}

/// One axis of a gain map's relative grid (`spacing` and `origin`, fractions of the image's `size`: a pixel's `index /
/// size`) for the image binned into `blocks` blocks of `k`, where the binned pixel `i` reads the grid at `i / blocks`
/// and stands at the index `i·k + (k - 1)/2` of the original. The binned fraction `f` is the original's
/// `(f · blocks · k + (k - 1)/2) / size`, so the grid is `origin' = (origin - (k - 1)/(2 size)) / q` and
/// `spacing' = spacing / q` with `q = blocks · k / size`. Exact (`q` is 1 when `size` is a multiple of `k`, and the
/// shift stays). A spacing of 0 or less reads the first point whatever the position ([`GainGrid::at`]) and is kept.
fn binned_grid_axis(spacing: f64, origin: f64, size: usize, blocks: usize, k: usize) -> (f64, f64) {
    if spacing.is_nan() || spacing <= 0.0 || size == 0 {
        return (spacing, origin);
    }
    let q = (blocks * k) as f64 / size as f64;
    let shift = (k as f64 - 1.0) / (2.0 * size as f64);
    (spacing / q, (origin - shift) / q)
}

/// A gain map's grid, checked: `points_v × points_h × map_planes` gains, none of the three 0. `at` is then the bilinear
/// gain at a relative position with edge replication, and cannot index outside `gains`.
struct GainGrid<'a> {
    points_v: usize,
    points_h: usize,
    map_planes: usize,
    spacing: [f64; 2],
    origin: [f64; 2],
    gains: &'a [f32],
}

impl<'a> GainGrid<'a> {
    /// `None` for a grid whose sizes are 0 or do not match `gains` (what [`Opcode::is_well_formed`] refuses).
    fn new(points_v: u32, points_h: u32, spacing: [f64; 2], origin: [f64; 2], map_planes: u32, gains: &'a [f32]) -> Option<Self> {
        (gain_grid_len(points_v, points_h, map_planes)? == gains.len()).then_some(Self {
            points_v: points_v as usize,
            points_h: points_h as usize,
            map_planes: map_planes as usize,
            spacing,
            origin,
            gains,
        })
    }

    /// The gain at relative position (`rv`, `rh`) for map plane `plane` (the last plane serves the planes past it).
    fn at(&self, rv: f64, rh: f64, plane: usize) -> f32 {
        let (pv, ph, mp) = (self.points_v, self.points_h, self.map_planes);
        let p = plane.min(mp - 1);
        let fy = if self.spacing[0] > 0.0 { ((rv - self.origin[0]) / self.spacing[0]).clamp(0.0, (pv - 1) as f64) } else { 0.0 };
        let fx = if self.spacing[1] > 0.0 { ((rh - self.origin[1]) / self.spacing[1]).clamp(0.0, (ph - 1) as f64) } else { 0.0 };
        let (y0, x0) = (fy.floor() as usize, fx.floor() as usize);
        let (y1, x1) = ((y0 + 1).min(pv - 1), (x0 + 1).min(ph - 1));
        let (ty, tx) = ((fy - y0 as f64) as f32, (fx - x0 as f64) as f32);
        let g = |y: usize, x: usize| self.gains.get((y * ph + x) * mp + p).copied().unwrap_or(1.0);
        let top = g(y0, x0) + (g(y0, x1) - g(y0, x0)) * tx;
        let bot = g(y1, x0) + (g(y1, x1) - g(y1, x0)) * tx;
        top + (bot - top) * ty
    }
}

/// Distance from the point `(cx, cy)` to the farthest corner of the `w × h` box at the origin (at least `1e-9`, so it can divide).
fn max_radius(cx: f64, cy: f64, w: f64, h: f64) -> f64 {
    [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)].iter().map(|&(x, y)| (x - cx).hypot(y - cy)).fold(0.0, f64::max).max(1e-9)
}

/// The frame the optical-centre opcodes (`WarpRectilinear`, `WarpRectilinear2`, `FixVignetteRadial`) work in, for one
/// image: the one definition of where their centre is and what their radius is measured in, which this crate's
/// appliers, [`Opcode::cropped`] / [`Opcode::binned`], the raw readers that write these opcodes (the Sony, Nikon,
/// Panasonic and Fujifilm lens modules: the farthest active-area corner they normalise their coefficients by, and the
/// relative centre they write) and the develop pipeline's embedded lens (through [`Self::in_edge_units`]) all read, so
/// they cannot disagree. Two kinds of number stay outside it on purpose, and are named where they occur:
///
/// - a reader's *table scale*, the unit a camera's own table is written in (a crop's or the recorded image's half
///   diagonal: `nef_lens`'s stored radius, the Sony tables' knot spacing, `raf_lens`'s `half`, which is `hypot(w, h) / 2`
///   of the pixel-edge box, not this frame's `(w - 1) × (h - 1)` one), which converts the camera's numbers to a
///   polynomial and is not a property of the opcode;
/// - the lens database's own convention in `lcc_pipeline::optics::reframe_lens`: it re-expresses a profile for another
///   sensor area in pixel-edge units (a centre as a fraction of the size) with the database's half-diagonal radius.
///   Any radius gives the same corrections once the coefficients are rescaled, which is all it takes from here (the
///   shared `rescale_*` helpers), so it keeps its own radius rather than this farthest-corner one.
///
/// Positions are pixel indices (the first pixel is 0, the last `width - 1`; a pixel's centre is its index). The
/// relative centre `c` of an opcode is a fraction of that span, `c · (width - 1)`, and radius 1 is the distance from
/// the centre to the farthest corner of the `(width - 1) × (height - 1)` box. (The span convention is the one the
/// warps and the pipeline always had, and the specification's own: DNG 1.7.1.0 chapter 7 puts `FixVignetteRadial`'s
/// centre at `x0 + c (x1 - x0)` between the first and last pixel and measures `r` against the farthest pixel, and gives
/// the warps' centre as a fraction of the same span, "(1, 0) is the top-right pixel". `GainMap` and
/// `ProfileGainTableMap` positions are another convention, fractions of the image or of the active area.)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OpticalFrame {
    /// The optical centre, pixel indices.
    centre: [f64; 2],
    /// `[width - 1, height - 1]`.
    span: [f64; 2],
    /// Radius 1, in pixels (never 0).
    radius: f64,
}

impl OpticalFrame {
    /// The frame of a `width × height` image for an opcode's relative `centre`.
    pub fn new(width: usize, height: usize, centre: [f64; 2]) -> Self {
        let span = [width.saturating_sub(1) as f64, height.saturating_sub(1) as f64];
        Self::from_index_centre(span, [centre[0] * span[0], centre[1] * span[1]])
    }

    /// The frame for a centre given in pixel indices (a reader that knows where its lens is in pixels), `span` being
    /// `[width - 1, height - 1]` of the image the opcode is written for.
    pub fn from_index_centre(span: [f64; 2], centre: [f64; 2]) -> Self {
        Self { centre, span, radius: max_radius(centre[0], centre[1], span[0], span[1]) }
    }

    /// The optical centre, pixel indices.
    pub fn centre(&self) -> [f64; 2] {
        self.centre
    }

    /// Radius 1, in pixels.
    pub fn radius(&self) -> f64 {
        self.radius
    }

    /// The centre as an opcode carries it: a fraction of the span (0.5 on a zero span).
    pub fn relative_centre(&self) -> [f64; 2] {
        let rel = |c: f64, span: f64| if span > 0.0 { c / span } else { 0.5 };
        [rel(self.centre[0], self.span[0]), rel(self.centre[1], self.span[1])]
    }

    /// Pixel index `(x, y)` as offsets from the centre in units of the radius.
    pub fn normalised(&self, x: f64, y: f64) -> (f64, f64) {
        ((x - self.centre[0]) / self.radius, (y - self.centre[1]) / self.radius)
    }

    /// The inverse of [`Self::normalised`]: offsets in units of the radius back to a pixel index.
    pub fn to_index(&self, dx: f64, dy: f64) -> (f64, f64) {
        (self.centre[0] + self.radius * dx, self.centre[1] + self.radius * dy)
    }

    /// The same optical centre in the image `crop` (a part of this one, at least 2 × 2): its frame, and the ratio `s`
    /// of the crop's radius to this one's (what the coefficients are rescaled by, [`rescale_rectilinear`] and its
    /// siblings). `None` when the crop is smaller than 2 × 2, or the centre or the ratio is not finite and positive.
    pub fn within(&self, crop: crate::Rect) -> Option<(OpticalFrame, f64)> {
        if crop.width < 2 || crop.height < 2 {
            return None;
        }
        let span = [crop.width as f64 - 1.0, crop.height as f64 - 1.0];
        let centre = [self.centre[0] - crop.x as f64, self.centre[1] - crop.y as f64];
        let frame = Self::from_index_centre(span, centre);
        let s = frame.radius / self.radius;
        (s.is_finite() && s > 0.0 && centre.iter().all(|c| c.is_finite())).then_some((frame, s))
    }

    /// The same optical centre in this image binned by `k` into `bw × bh` blocks from its corner (each pixel the mean of
    /// a `k × k` block, the binned pixel `i` standing at the index `i·k + (k - 1)/2` of this image): the binned image's
    /// frame (the centre at the binned index of this one, the radius that of its own `(bw - 1) × (bh - 1)` box, as every
    /// frame has) and the ratio `s` of that radius to this one's seen from the binned image (this radius over `k`), what
    /// the coefficients are rescaled by ([`Self::within`]'s `s` for a crop). The normalised position of a binned pixel in
    /// the returned frame is then that of the middle of its block in this one, so a correction that is a function of it
    /// is the same. `None` when the binned image is under 2 × 2 (its frame has no span to put a relative centre in),
    /// `k` is 0, or the centre or the ratio is not finite and positive.
    pub fn binned(&self, k: usize, bw: usize, bh: usize) -> Option<(OpticalFrame, f64)> {
        if k == 0 || bw < 2 || bh < 2 {
            return None;
        }
        let (kf, half) = (k as f64, (k as f64 - 1.0) / 2.0);
        let centre = [(self.centre[0] - half) / kf, (self.centre[1] - half) / kf];
        let frame = Self::from_index_centre([bw as f64 - 1.0, bh as f64 - 1.0], centre);
        let s = frame.radius / (self.radius / kf);
        (s.is_finite() && s > 0.0 && centre.iter().all(|c| c.is_finite())).then_some((frame, s))
    }

    /// This centre and radius in the pixel-edge units of an image part of `size` pixels whose first pixel is at
    /// `origin` in this frame's image (a pixel's centre is its index plus 0.5 there): the centre as a fraction of
    /// `size`, and the radius as a fraction of the long edge. How the develop pipeline's lens stores them.
    pub fn in_edge_units(&self, origin: [f64; 2], size: [f64; 2]) -> ([f64; 2], f64) {
        let centre = [(self.centre[0] + 0.5 - origin[0]) / size[0], (self.centre[1] + 0.5 - origin[1]) / size[1]];
        (centre, self.radius / size[0].max(size[1]))
    }
}

/// Largest radius a `WarpRectilinear` set converted by [`rectilinear_as_rectilinear2`] is valid to: the opcode has no
/// radius limit, and no real radius (a multiple of the farthest corner's) comes near it.
const UNLIMITED_RADIUS: f64 = 1e6;

/// A `WarpRectilinear` coefficient set (`kr0..kr3`, `kt0`, `kt1`) as the `WarpRectilinear2` set with the same source
/// positions: its even-power radial terms in slots 0, 2, 4, 6, the tangential terms, and valid radii from 0 to
/// [`UNLIMITED_RADIUS`]. How a warp chain that has a `WarpRectilinear2` holds its `WarpRectilinear` steps.
pub fn rectilinear_as_rectilinear2(k: &[f64; 6]) -> [f64; WR2_LEN] {
    let mut s = [0.0; WR2_LEN];
    (s[0], s[2], s[4], s[6]) = (k[0], k[1], k[2], k[3]);
    (s[15], s[16], s[17], s[18]) = (k[4], k[5], 0.0, UNLIMITED_RADIUS);
    s
}

/// `FixVignetteRadial`'s gain at squared normalised radius `r2`: `1 + k0 r2 + k1 r2² + … + k4 r2⁵`.
pub fn vignette_gain(k: &[f64; 5], r2: f64) -> f64 {
    1.0 + r2 * (k[0] + r2 * (k[1] + r2 * (k[2] + r2 * (k[3] + r2 * k[4]))))
}

/// `WarpRectilinear` coefficients (`kr0..kr3`, `kt0`, `kt1`) for an image whose radius is `s` times the one they were
/// written for: the source radius `r · Σ kr_i r^(2i)` and the tangential terms (quadratic in r) keep their meaning
/// with `r = r' · s`, so `kr_i` scales by `s^(2i)` and `kt` by `s`. The one rescale [`Opcode::cropped`] and the
/// pipeline's lens re-framing share.
pub fn rescale_rectilinear(k: &mut [f64; 6], s: f64) {
    for (i, v) in k[..4].iter_mut().enumerate() {
        *v *= s.powi(2 * i as i32);
    }
    k[4] *= s;
    k[5] *= s;
}

/// [`rescale_rectilinear`] for a `WarpRectilinear2` set: `kr_i` by `s^i`, `kt` by `s` and both valid radii divided
/// by `s` (not limited to 1: [`Opcode::cropped`] does that, the pipeline's lens has no such limit).
pub fn rescale_rectilinear2(k: &mut [f64; WR2_LEN], s: f64) {
    for (i, v) in k[..15].iter_mut().enumerate() {
        *v *= s.powi(i as i32);
    }
    k[15] *= s;
    k[16] *= s;
    k[17] /= s;
    k[18] /= s;
}

/// [`rescale_rectilinear`] for `FixVignetteRadial`: gain `1 + Σ k_i r^(2i+2)`, so `k_i` scales by `s^(2i+2)`.
pub fn rescale_vignette(k: &mut [f64; 5], s: f64) {
    for (i, v) in k.iter_mut().enumerate() {
        *v *= s.powi(2 * i as i32 + 2);
    }
}

/// Most pixels one bad-pixel opcode repairs (the list is 64 MB, `fix_pixels`' set about twice that). Uncapped, a
/// mosaic equal to `FixBadPixelsConstant`'s constant, or one `FixBadPixelsList` rectangle over the image, lists
/// every pixel: tens of GB at [`crate::MAX_SAMPLES`]. Pixels past the cap, in list order, are left as they are.
const MAX_BAD_PIXELS: usize = 1 << 22;

/// Whole-image passes one opcode list may cost, all its ops together (a real DNG's list is a handful of gain maps
/// and tables). Ops past it, in list order, are left out: a list repeating a full-image polynomial thousands of
/// times was billions of evaluations on an ordinary raw (upstream #3679).
const MAX_LIST_PASSES: usize = 32;

/// Sample visits `op` costs on a `w × h × cpp` buffer (coefficient evaluations for a polynomial).
fn op_cost(op: &Opcode, w: usize, h: usize, cpp: usize) -> usize {
    let visits = |a: &Area| {
        let (row_pitch, col_pitch) = a.pitches();
        let rows = (a.bottom as usize).min(h).saturating_sub(a.top as usize).div_ceil(row_pitch);
        let cols = (a.right as usize).min(w).saturating_sub(a.left as usize).div_ceil(col_pitch);
        rows.saturating_mul(cols).saturating_mul(a.plane_range(cpp).len())
    };
    if !op.is_applied() {
        return 0;
    }
    match op {
        Opcode::MapPolynomial { area, coefficients, .. } => visits(area).saturating_mul(coefficients.len().max(1)),
        Opcode::MapTable { area, .. }
        | Opcode::GainMap { area, .. }
        | Opcode::DeltaPerRow { area, .. }
        | Opcode::DeltaPerColumn { area, .. }
        | Opcode::ScalePerRow { area, .. }
        | Opcode::ScalePerColumn { area, .. } => visits(area),
        // `apply_list` does nothing for the warps (`apply_list3` runs them), so they spend none of the budget
        Opcode::WarpRectilinear { .. } | Opcode::WarpRectilinear2 { .. } => 0,
        Opcode::FixVignetteRadial { .. } | Opcode::FixBadPixelsConstant { .. } | Opcode::FixBadPixelsList { .. } => {
            w.saturating_mul(h).saturating_mul(cpp)
        }
        // not applied: cost nothing (the guard above)
        Opcode::WarpFisheye { .. } | Opcode::TrimBounds { .. } | Opcode::Unknown { .. } => 0,
    }
}

/// The value `OpcodeList1` treats as 1.0 on integer samples ([`apply_list`]'s `scale`): 65535, whatever the bit depth of
/// the samples (they are held at their stored counts, not rescaled to 16 bits). Read by `normalized` and by the DNG reader
/// (which runs list 1 before a linearization table).
pub const LIST1_INTEGER_SCALE: f32 = 65535.0;

/// Which opcodes of `list` [`apply_list`] runs on a `w × h × cpp` buffer, one flag per opcode: the one decision of what a
/// list does to samples, read by [`apply_list`] / [`apply_list_planned`] and by the DNG reader (which records what it
/// ran before a linearization table, [`OpcodeLists::mark_list1_run`]). An opcode is run when [`Opcode::is_applied`], not a
/// warp (those are `apply_list3`'s, on the demosaiced image) and within the list's cost budget ([`MAX_LIST_PASSES`]
/// passes over the buffer, spent in order: an opcode that does not fit is left out and the later, cheaper ones still
/// run). All `false` for an empty buffer or a size that overflows.
pub fn list_runs(list: &[Opcode], w: usize, h: usize, cpp: usize) -> Vec<bool> {
    let mut runs = vec![false; list.len()];
    let Some(samples) = w.checked_mul(h).and_then(|n| n.checked_mul(cpp)).filter(|&n| n > 0) else { return runs };
    let mut budget = samples.saturating_mul(MAX_LIST_PASSES);
    for (op, run) in list.iter().zip(&mut runs) {
        if !op.is_applied() || matches!(op, Opcode::WarpRectilinear { .. } | Opcode::WarpRectilinear2 { .. }) {
            continue;
        }
        let cost = op_cost(op, w, h, cpp);
        if cost > budget {
            continue;
        }
        budget -= cost;
        *run = true;
    }
    runs
}

/// Apply a list to an interleaved `w × h × cpp` buffer. `cfa` (when the data is a mosaic) is used by the
/// bad-pixel opcodes. `scale` is the value of 1.0 in the buffer: for list 1 that of the samples
/// ([`crate::RawData::opcode_scale`]: 65535 for integers at their stored counts, 1 for floats), 1 for lists 2 and 3
/// (normalised values). An opcode that is not [`Opcode::is_well_formed`] (a list built or deserialised
/// other than by [`parse_list`]) is left out, and so is the whole list when `buf` is shorter than `w × h × cpp`
/// (or that overflows): nothing here indexes outside the buffer or divides by a zero pitch.
pub fn apply_list(list: &[Opcode], buf: &mut [f32], w: usize, h: usize, cpp: usize, cfa: Option<&Cfa>, scale: f32) {
    apply_list_planned(list, &list_runs(list, w, h, cpp), buf, w, h, cpp, cfa, scale);
}

/// [`apply_list`] with the decision of which opcodes run already made (`runs`, [`list_runs`] of the same list and size): the
/// reader that has to record what ran takes the decision once and passes it here. An opcode past the end of `runs` is not run.
#[allow(clippy::too_many_arguments)]
pub fn apply_list_planned(list: &[Opcode], runs: &[bool], buf: &mut [f32], w: usize, h: usize, cpp: usize, cfa: Option<&Cfa>, scale: f32) {
    let Some(samples) = w.checked_mul(h).and_then(|n| n.checked_mul(cpp)) else { return };
    if samples == 0 || buf.len() < samples {
        return;
    }
    // whether an opcode that multiplies or adds ran: the one case a sample can leave finite
    let mut arithmetic = false;
    for (op, _) in list.iter().zip(runs).filter(|(_, run)| **run) {
        arithmetic |= matches!(
            op,
            Opcode::MapPolynomial { .. }
                | Opcode::GainMap { .. }
                | Opcode::DeltaPerRow { .. }
                | Opcode::DeltaPerColumn { .. }
                | Opcode::ScalePerRow { .. }
                | Opcode::ScalePerColumn { .. }
                | Opcode::FixVignetteRadial { .. }
        );
        match op {
            Opcode::MapTable { area, table, .. } => {
                let Some(last) = table.len().checked_sub(1) else { continue };
                for (x, y, p) in area_iter(area, w, h, cpp) {
                    let Some(v) = buf.get_mut((y * w + x) * cpp + p) else { continue };
                    let idx = ((*v / scale * 65535.0).round().max(0.0) as usize).min(last);
                    *v = table.get(idx).copied().map_or(*v, |t| t as f32 / 65535.0 * scale);
                }
            }
            Opcode::MapPolynomial { area, coefficients, .. } => {
                for (x, y, p) in area_iter(area, w, h, cpp) {
                    let Some(v) = buf.get_mut((y * w + x) * cpp + p) else { continue };
                    let t = (*v / scale) as f64;
                    let r = coefficients.iter().rev().fold(0.0, |acc, &c| acc * t + c);
                    *v = r as f32 * scale;
                }
            }
            Opcode::GainMap { area, points_v, points_h, spacing, origin, map_planes, gains, .. } => {
                let Some(grid) = GainGrid::new(*points_v, *points_h, *spacing, *origin, *map_planes, gains) else { continue };
                // the rows of `area_iter`, each on its own (a phone's DNG carries four over 50 MP)
                use rayon::prelude::*;
                let (t, l) = (area.top as usize, area.left as usize);
                let (b, r) = ((area.bottom as usize).min(h), (area.right as usize).min(w));
                let planes = area.plane_range(cpp);
                let (row_pitch, col_pitch) = area.pitches();
                buf.par_chunks_mut(w * cpp).take(h).enumerate().filter(|&(y, _)| (t..b).contains(&y) && (y - t).is_multiple_of(row_pitch)).for_each(
                    |(y, row)| {
                        let rv = y as f64 / h as f64;
                        for x in (l..r.max(l)).step_by(col_pitch) {
                            let rh = x as f64 / w as f64;
                            for p in planes.clone() {
                                let g = grid.at(rv, rh, p - area.plane as usize);
                                if let Some(v) = row.get_mut(x * cpp + p) {
                                    *v *= g;
                                }
                            }
                        }
                    },
                );
            }
            Opcode::DeltaPerRow { area, deltas, .. } | Opcode::DeltaPerColumn { area, deltas, .. } => {
                let per_row = matches!(op, Opcode::DeltaPerRow { .. });
                let (row_pitch, col_pitch) = area.pitches();
                for (x, y, p) in area_iter(area, w, h, cpp) {
                    let i = if per_row { (y - area.top as usize) / row_pitch } else { (x - area.left as usize) / col_pitch };
                    if let (Some(d), Some(v)) = (deltas.get(i), buf.get_mut((y * w + x) * cpp + p)) {
                        *v += d * scale;
                    }
                }
            }
            Opcode::ScalePerRow { area, scales, .. } | Opcode::ScalePerColumn { area, scales, .. } => {
                let per_row = matches!(op, Opcode::ScalePerRow { .. });
                let (row_pitch, col_pitch) = area.pitches();
                for (x, y, p) in area_iter(area, w, h, cpp) {
                    let i = if per_row { (y - area.top as usize) / row_pitch } else { (x - area.left as usize) / col_pitch };
                    if let (Some(s), Some(v)) = (scales.get(i), buf.get_mut((y * w + x) * cpp + p)) {
                        *v *= s;
                    }
                }
            }
            // the gain at each pixel's index, in the opcode's [`OpticalFrame`] (the one `cropped`, the warps and the develop
            // pipeline use; the specification's own convention, see that type)
            Opcode::FixVignetteRadial { k, center, .. } => {
                let frame = OpticalFrame::new(w, h, *center);
                for y in 0..h {
                    for x in 0..w {
                        let (dx, dy) = frame.normalised(x as f64, y as f64);
                        let g = vignette_gain(k, dx * dx + dy * dy) as f32;
                        for p in 0..cpp {
                            if let Some(v) = buf.get_mut((y * w + x) * cpp + p) {
                                *v *= g;
                            }
                        }
                    }
                }
            }
            Opcode::FixBadPixelsConstant { constant, .. } => {
                let c = (*constant as f64 / 65535.0 * scale as f64) as f32;
                let bad: Vec<(usize, usize)> = (0..h)
                    .flat_map(|y| (0..w).map(move |x| (x, y)))
                    .filter(|&(x, y)| cpp == 1 && buf.get(y * w + x) == Some(&c))
                    .take(MAX_BAD_PIXELS)
                    .collect();
                fix_pixels(buf, w, h, cpp, cfa, &bad);
            }
            Opcode::FixBadPixelsList { points, rects, .. } => {
                let mut bad: Vec<(usize, usize)> =
                    points.iter().map(|&(r, c)| (c as usize, r as usize)).filter(|&(x, y)| x < w && y < h).take(MAX_BAD_PIXELS).collect();
                'rects: for r in rects {
                    let [t, l, b, rr] = r.map(|v| v as usize);
                    // a rectangle without columns (or rows) in the image marks nothing: not one pass over its rows
                    // per such rectangle, which the list can hold as many of as its bytes allow (issue #2140)
                    if l >= rr.min(w) || t >= b.min(h) {
                        continue;
                    }
                    for y in t..b.min(h) {
                        for x in l..rr.min(w) {
                            if bad.len() >= MAX_BAD_PIXELS {
                                break 'rects;
                            }
                            bad.push((x, y));
                        }
                    }
                }
                fix_pixels(buf, w, h, cpp, cfa, &bad);
            }
            // the warps are `apply_list3`'s, on the demosaiced image; the rest are not applied (the guard above)
            Opcode::WarpRectilinear { .. }
            | Opcode::WarpRectilinear2 { .. }
            | Opcode::WarpFisheye { .. }
            | Opcode::TrimBounds { .. }
            | Opcode::Unknown { .. } => {}
        }
    }
    if arithmetic && let Some(samples) = buf.get_mut(..samples) {
        sanitize_non_finite(samples);
    }
}

/// Hold every sample to a finite value within [`SAMPLE_CEILING`]: NaN reads as 0 (black, as the DNG reader reads a NaN
/// float sample) and a larger magnitude, infinity included, as the ceiling with its sign. Samples already in range are
/// not touched. One opcode's parameters are bounded ([`Opcode::is_well_formed`]) so its result is finite; this is for
/// the product of the many a list may hold, which no bound on one of them can keep finite.
fn sanitize_non_finite(buf: &mut [f32]) {
    use rayon::prelude::*;
    buf.par_chunks_mut(1 << 16).for_each(|chunk| {
        for v in chunk {
            if v.is_nan() {
                *v = 0.0;
            } else if v.abs() > SAMPLE_CEILING {
                *v = SAMPLE_CEILING.copysign(*v);
            }
        }
    });
}

/// Replace each listed pixel, plane by plane, with the mean of that plane's samples at the eight offsets `(±step, 0)`,
/// `(0, ±step)` and `(±step, ±step)` from it, leaving out the offsets that fall outside the image and the pixels that
/// are themselves listed (a pixel with none left is not changed). `step` comes from the pattern alone: 2 for a 2 × 2
/// CFA (Bayer or not: the sites two apart repeat the pixel's own colour), the longer side of any other pattern (6 for
/// X-Trans: a whole period, so the same colour as the pixel but not its nearest site of that colour, which can be
/// one or two away), 1 with no pattern (every sample is its plane's own). Neither the pixel's colour nor the
/// opcode's `bayer_phase` is consulted (the phase is parsed and written back, and not used).
fn fix_pixels(buf: &mut [f32], w: usize, h: usize, cpp: usize, cfa: Option<&Cfa>, bad: &[(usize, usize)]) {
    if bad.is_empty() {
        return;
    }
    let mut is_bad = std::collections::HashSet::with_capacity(bad.len());
    for &b in bad {
        is_bad.insert(b);
    }
    let step: isize = match cfa {
        Some(c) if c.width == 2 && c.height == 2 => 2,
        Some(c) => c.width.max(c.height) as isize,
        None => 1,
    };
    for &(x, y) in bad {
        for p in 0..cpp {
            let mut sum = 0.0;
            let mut n = 0;
            for (dx, dy) in [(-step, 0), (step, 0), (0, -step), (0, step), (-step, -step), (step, step), (-step, step), (step, -step)] {
                let (nx, ny) = (x as isize + dx, y as isize + dy);
                if nx < 0 || ny < 0 || nx >= w as isize || ny >= h as isize || is_bad.contains(&(nx as usize, ny as usize)) {
                    continue;
                }
                let Some(v) = buf.get((ny as usize * w + nx as usize) * cpp + p) else { continue };
                sum += v;
                n += 1;
            }
            if n > 0
                && let Some(v) = buf.get_mut((y * w + x) * cpp + p)
            {
                *v = sum / n as f32;
            }
        }
    }
}

/// Most full-image passes of one `OpcodeList3`: every warp record is a full-image allocation and resample
/// pass and every bad-pixel record a full flatten-and-rebuild, and a hostile record may repeat either
/// thousands of times. Real DNGs carry at most a couple; passes past the cap are skipped.
const MAX_LIST3_PASSES: usize = 8;

/// Apply `OpcodeList3` (on the demosaiced RGB image, values normalised to [0, 1]). Every warp and vignette runs in list order, each on the
/// picture the one before made (up to [`MAX_LIST3_PASSES`] in all); the develop pipeline's lens (`embedded_lens`) keeps fewer and reads a
/// vignette at the source position whatever its order, see `engine/src/tests_lens_parity.rs`. A warp makes a second picture-sized
/// buffer next to the image; it is reserved fallibly ([`Rgb32f::try_new`], as [`crate::RawImage::develop`] reserves
/// its own), and when the machine cannot hold it the error is returned with `img` as the opcodes before it left it.
/// The other opcodes work on `img` in place.
pub fn apply_list3(list: &[Opcode], img: &mut Rgb32f) -> Result<(), AllocError> {
    if list.is_empty() {
        return Ok(());
    }
    let (w, h) = (img.width, img.height);
    let mut passes = 0usize;
    for op in applied_ops(list) {
        if !op.is_applied() {
            continue;
        }
        match op {
            Opcode::WarpRectilinear { planes, center, .. } => {
                if passes < MAX_LIST3_PASSES {
                    passes += 1;
                    *img = warp_rectilinear(img, planes, *center)?;
                }
            }
            Opcode::WarpRectilinear2 { planes, center, reciprocal, .. } => {
                if passes < MAX_LIST3_PASSES {
                    passes += 1;
                    *img = warp_rectilinear2(img, planes, *center, *reciprocal)?;
                }
            }
            // not applied (the guard above)
            Opcode::WarpFisheye { .. } | Opcode::TrimBounds { .. } | Opcode::Unknown { .. } => {}
            other => {
                if passes >= MAX_LIST3_PASSES {
                    continue;
                }
                passes += 1;
                // the image's own samples, as `apply_list` takes them: three per pixel, no copy
                apply_list(std::slice::from_ref(other), img.data.as_flattened_mut(), w, h, 3, None, 1.0);
            }
        }
    }
    Ok(())
}

/// A copy of `img` with its buffer reserved fallibly.
fn try_copy(img: &Rgb32f) -> Result<Rgb32f, AllocError> {
    let mut out = Rgb32f::try_new(img.width, img.height)?;
    out.data.copy_from_slice(&img.data);
    Ok(out)
}

/// DNG `WarpRectilinear` source position, in pixel indices, of output pixel `(x, y)` for one coefficient set `k`
/// (`kr0..kr3`, `kt0`, `kt1`) in `frame`: the radial + tangential model around the optical centre, offsets normalised
/// by the frame's radius ([`rectilinear_offsets`]).
pub fn rectilinear_source(frame: &OpticalFrame, k: &[f64; 6], x: f64, y: f64) -> (f64, f64) {
    let (dx, dy) = frame.normalised(x, y);
    let (sx, sy) = rectilinear_offsets(k, dx, dy);
    frame.to_index(sx, sy)
}

/// The `WarpRectilinear` model itself, in units of the radius: the source offsets from the optical centre of the output
/// offsets `(dx, dy)`, for one coefficient set `k`. The one definition, for any [`Real`]: this crate's appliers
/// ([`rectilinear_source`]) use it with `f64`, the develop pipeline's lens with `f64` and with `Interval`s.
pub fn rectilinear_offsets<T: Real>(k: &[f64; 6], dx: T, dy: T) -> (T, T) {
    let [kr0, kr1, kr2, kr3, kt0, kt1] = *k;
    let r2 = dx * dx + dy * dy;
    let f = (((r2 * kr3 + kr2) * r2 + kr1) * r2) + kr0;
    (dx * f + dx * (kt0 * 2.0) * dy + (r2 + dx * 2.0 * dx) * kt1, dy * f + dx * (kt1 * 2.0) * dy + (r2 + dy * 2.0 * dy) * kt0)
}

/// DNG 1.6 `WarpRectilinear2` source position, in pixel indices, of output pixel `(x, y)` for one coefficient set `k`
/// in `frame`: [`rectilinear_source`]'s geometry with the radial factor of [`wr2_factor`] in place of the even
/// polynomial in `r²` ([`rectilinear2_offsets`]). A pixel whose factor is not finite (`f = 0` with `reciprocalRadial`,
/// or a degenerate set) stays where it is: the pixel's own position, with the tangential terms left out.
pub fn rectilinear2_source(frame: &OpticalFrame, k: &[f64; WR2_LEN], reciprocal: bool, x: f64, y: f64) -> (f64, f64) {
    let (dx, dy) = frame.normalised(x, y);
    let (sx, sy) = rectilinear2_offsets(k, reciprocal, dx, dy);
    frame.to_index(sx, sy)
}

/// The `WarpRectilinear2` model itself, in units of the radius, for any [`Real`] (as [`rectilinear_offsets`]): the radial
/// factor of [`wr2_factor_real`] at the output radius, the tangential terms of `WarpRectilinear` with the unclamped
/// radius. Where the factor is not finite the offsets stay as they are, the tangential terms left out.
pub fn rectilinear2_offsets<T: Real>(k: &[f64; WR2_LEN], reciprocal: bool, dx: T, dy: T) -> (T, T) {
    let r2 = dx * dx + dy * dy;
    match wr2_factor_real(k, reciprocal, r2.sqrt_nonneg()) {
        Some(f) => (dx * f + dx * (k[15] * 2.0) * dy + (r2 + dx * 2.0 * dx) * k[16], dy * f + dx * (k[16] * 2.0) * dy + (r2 + dy * 2.0 * dy) * k[15]),
        None => (dx, dy),
    }
}

/// DNG `WarpRectilinear`: for each output pixel, the source position is the radial + tangential model around the
/// optical centre ([`rectilinear_source`]), with coordinates normalised by the distance to the farthest corner.
pub fn warp_rectilinear(img: &Rgb32f, planes: &[[f64; 6]], center: [f64; 2]) -> Result<Rgb32f, AllocError> {
    let (w, h) = (img.width, img.height);
    let frame = OpticalFrame::new(w, h, center);
    // `parse_one` refuses a warp without coefficient sets; one built otherwise leaves the image as it is
    let Some(last) = planes.len().checked_sub(1) else { return try_copy(img) };
    let mut out = Rgb32f::try_new(w, h)?;
    let coef = |p: usize| planes.get(p.min(last)).copied().unwrap_or([1.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    lcc_raster::par_rows(&mut out.data, w, |y, row| {
        for (x, px) in row.iter_mut().enumerate() {
            for (c, v) in px.iter_mut().enumerate() {
                let (fx, fy) = rectilinear_source(&frame, &coef(c), x as f64, y as f64);
                *v = img.sample_bilinear(fx as f32 + 0.5, fy as f32 + 0.5)[c];
            }
        }
    });
    Ok(out)
}

/// DNG 1.6 `WarpRectilinear2` ([`rectilinear2_source`]): the `WarpRectilinear` geometry (centre and normalisation as
/// there), with the radial factor of [`wr2_factor`]. A pixel whose factor is not finite stays put.
pub fn warp_rectilinear2(img: &Rgb32f, planes: &[[f64; WR2_LEN]], center: [f64; 2], reciprocal: bool) -> Result<Rgb32f, AllocError> {
    let (w, h) = (img.width, img.height);
    let Some(last) = planes.len().checked_sub(1) else { return try_copy(img) };
    let mut out = Rgb32f::try_new(w, h)?;
    let frame = OpticalFrame::new(w, h, center);
    lcc_raster::par_rows(&mut out.data, w, |y, row| {
        for (x, px) in row.iter_mut().enumerate() {
            for (c, v) in px.iter_mut().enumerate() {
                let Some(k) = planes.get(c.min(last)) else { continue };
                let (fx, fy) = rectilinear2_source(&frame, k, reciprocal, x as f64, y as f64);
                *v = img.sample_bilinear(fx as f32 + 0.5, fy as f32 + 0.5)[c];
            }
        }
    });
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Opcode lists that `parse_one` would refuse, built directly (as a deserialised list could be),
    /// leave the image as it is instead of panicking; rectangles with no columns cost nothing
    /// (issue #2140).
    #[test]
    fn degenerate_opcode_lists_are_harmless() {
        let area = Area { top: 0, left: 0, bottom: 4, right: 4, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 };
        let mut buf = vec![0.5f32; 16];
        apply_list(&[Opcode::MapTable { area, table: vec![], header: Default::default() }], &mut buf, 4, 4, 1, None, 1.0);
        assert!(buf.iter().all(|&v| v == 0.5));
        let img = Rgb32f::filled(3, 3, [0.25; 3]);
        assert_eq!(warp_rectilinear(&img, &[], [0.5, 0.5]).unwrap().data, img.data);
        // a million rectangles whose column range is empty, on a tall image: nothing marked, quickly
        // (done with a generous deadline, not a stopwatch: a rectangle that walked its rows would be 10^11 steps, and
        // finishing at all is the proof)
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (w, h) = (4, 100_000);
            let mut tall = vec![0.5f32; w * h];
            let rects = vec![[0, 3, 100_000, 3]; 1_000_000];
            apply_list(
                &[Opcode::FixBadPixelsList { bayer_phase: 0, points: vec![], rects, header: Default::default() }],
                &mut tall,
                w,
                h,
                1,
                None,
                1.0,
            );
            let _ = tx.send(tall.iter().all(|&v| v == 0.5));
        });
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(120)), Ok(true), "empty rectangles mark nothing, without walking their rows");
    }

    /// The area of the whole 4 × 4 test image, one plane.
    fn whole_4x4() -> Area {
        Area { top: 0, left: 0, bottom: 4, right: 4, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 }
    }

    /// `op` applied to a 4 × 4 buffer of 0.5 by `apply_list` (one sample per pixel) and by `apply_list3` (its first
    /// colour plane): both results, so a test can compare the two entry points.
    fn run_both(op: &Opcode) -> (Vec<f32>, Vec<f32>) {
        let mut mosaic = vec![0.5f32; 16];
        apply_list(std::slice::from_ref(op), &mut mosaic, 4, 4, 1, None, 1.0);
        let mut rgb = Rgb32f::filled(4, 4, [0.5; 3]);
        apply_list3(std::slice::from_ref(op), &mut rgb).unwrap();
        (mosaic, rgb.data.iter().map(|p| p[0]).collect())
    }

    /// The nine hand-built lists that panicked (review pass 20261207-99c6, phase 3 part D4), as values `serde` can
    /// also make from a document: a gain map with no planes, no rows, no columns, fewer gains than its grid or none,
    /// and the four per-row / per-column opcodes with a pitch of 0.
    fn hand_built_gain_maps() -> Vec<(&'static str, Opcode)> {
        let map = |points_v, points_h, map_planes, gains: Vec<f32>| Opcode::GainMap {
            area: whole_4x4(),
            points_v,
            points_h,
            spacing: [1.0, 1.0],
            origin: [0.0, 0.0],
            map_planes,
            gains,
            header: Default::default(),
        };
        vec![
            ("map_planes 0", map(2, 2, 0, vec![2.0; 4])),
            ("points_v 0", map(0, 2, 1, vec![2.0; 4])),
            ("points_h 0", map(2, 0, 1, vec![2.0; 4])),
            ("one gain of four", map(2, 2, 1, vec![2.0])),
            ("no gains", map(2, 2, 1, vec![])),
            ("more gains than the grid", map(2, 2, 1, vec![2.0; 9])),
            ("a grid whose size overflows", map(u32::MAX, u32::MAX, u32::MAX, vec![2.0; 4])),
            ("a NaN gain", map(2, 2, 1, vec![2.0, f32::NAN, 2.0, 2.0])),
            ("an infinite gain", map(2, 2, 1, vec![2.0, f32::INFINITY, 2.0, 2.0])),
            ("a gain past the limit", map(2, 2, 1, vec![2.0, 2.0e6, 2.0, 2.0])),
        ]
    }

    fn zero_pitch_ops() -> Vec<(&'static str, Opcode, Opcode)> {
        let mut a0 = whole_4x4();
        (a0.row_pitch, a0.col_pitch) = (0, 0);
        let (v4, v1) = (vec![0.25f32, 0.5, 0.75, 1.0], vec![0.25f32; 4]);
        let ops = |area| {
            [
                ("DeltaPerRow", Opcode::DeltaPerRow { area, deltas: v4.clone(), header: Default::default() }),
                ("DeltaPerColumn", Opcode::DeltaPerColumn { area, deltas: v4.clone(), header: Default::default() }),
                ("ScalePerRow", Opcode::ScalePerRow { area, scales: v4.clone(), header: Default::default() }),
                ("ScalePerColumn", Opcode::ScalePerColumn { area, scales: v1.clone(), header: Default::default() }),
            ]
        };
        ops(a0).into_iter().zip(ops(whole_4x4())).map(|((name, zero), (_, one))| (name, zero, one)).collect()
    }

    /// A list that `parse_one` would never make must not panic in `apply_list` or `apply_list3`, in a build that
    /// checks overflow (the unsigned subtraction in a gain map's clamp) or not (the division by a zero pitch):
    /// the malformed gain maps leave the data as it is, a pitch of 0 steps like a pitch of 1.
    #[test]
    fn hand_built_lists_with_impossible_sizes_are_left_out_not_a_panic() {
        for (what, op) in hand_built_gain_maps() {
            assert!(!op.is_well_formed() && !op.is_applied() && op.disposition() == Disposition::Malformed, "{what}");
            let (mosaic, plane) = run_both(&op);
            assert!(mosaic.iter().chain(&plane).all(|&v| v == 0.5), "{what}: the data was changed");
        }
        for (what, zero, one) in zero_pitch_ops() {
            assert!(zero.is_well_formed() && zero.is_applied(), "{what}");
            let (a, b) = (run_both(&zero), run_both(&one));
            assert_eq!(a, b, "{what}: a pitch of 0 steps like 1");
            assert!(a.0.iter().any(|&v| v != 0.5), "{what}: the opcode did something");
        }
    }

    /// A warp that cannot get its second picture-sized buffer is an error with the image as it was (it was an abort in the
    /// allocator, or for a size that overflows a silent empty image): sizes no machine can hold, in an image that holds no
    /// data (hand built).
    #[test]
    fn a_warp_that_cannot_get_its_buffer_is_an_error_not_an_abort() {
        let huge = || Rgb32f { width: 1 << 31, height: 1 << 31, data: Vec::new() };
        let wr = Opcode::WarpRectilinear { planes: vec![[1.0, 0.0, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() };
        let mut set = [0.0; WR2_LEN];
        (set[0], set[18]) = (1.0, 1.0);
        let wr2 = Opcode::WarpRectilinear2 { planes: vec![set], center: [0.5, 0.5], reciprocal: false, header: Default::default() };
        let scale = Opcode::ScalePerRow { area: whole_4x4(), scales: vec![2.0; 4], header: Default::default() };
        for op in [wr, wr2] {
            let mut img = huge();
            let e = apply_list3(&[scale.clone(), op.clone(), scale.clone()], &mut img).unwrap_err();
            assert!(e.is_size(), "{op:?}: {e}");
            assert_eq!((img.width, img.height, img.data.len()), (1 << 31, 1 << 31, 0), "{op:?}: the image was replaced");
            assert!(warp_rectilinear(&img, &[[1.0; 6]], [0.5, 0.5]).is_err() && warp_rectilinear2(&img, &[], [0.5, 0.5], false).is_err());
        }
    }

    /// The summary counts each opcode once, by [`Opcode::disposition`] and the flags it was read with.
    #[test]
    fn the_summary_counts_every_opcode_by_what_the_reader_does_with_it() {
        let nan_gain = gain_map_bytes(&[1.0, f32::NAN, 1.0, 1.0]);
        let mut wr2 = [0.0; WR2_LEN];
        wr2[18] = 1.0;
        let wr2 = wr2_params(&[wr2], [0.5, 0.5], 0);
        let mut one = 1u32.to_be_bytes().to_vec();
        one.extend(be(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5]));
        let mut fish = 1u32.to_be_bytes().to_vec();
        fish.extend(be(&[1.0, 0.0, 0.0, 0.0, 0.5, 0.5]));
        let mut w = ListWriter::new();
        // applied; fisheye and trim bounds: known, not implemented; two ids nobody knows (one optional); a gain map with a
        // NaN, flagged both ways; an optional WarpRectilinear2 and the WarpRectilinear its skip rule drops
        let nan_delta = per_line_bytes(&[f32::NAN]);
        let ops: [(u32, u32, &[u8]); 11] = [
            (id::WARP_RECTILINEAR, 0, &one),
            (id::WARP_FISHEYE, 0, &fish),
            (id::TRIM_BOUNDS, 0, &[0; 16]),
            (500, 0, &[1]),
            (501, 1, &[]),
            (502, 0, &[]),
            (id::DELTA_PER_ROW, 0, &nan_delta),
            (id::GAIN_MAP, 0, &nan_gain),
            (id::GAIN_MAP, 1, &nan_gain),
            (id::WARP_RECTILINEAR2, 1, &wr2),
            (id::WARP_RECTILINEAR, 0, &one),
        ];
        for (op, flags, params) in ops {
            w.op_flagged(op, flags, params);
        }
        let list = parse_list(&w.finish());
        let s = summarize(&list);
        assert_eq!(
            s,
            OpcodeSummary {
                applied: 2,
                skipped_by_rule: 1,
                not_implemented: 2,
                unrecognised_optional: 1,
                unrecognised_mandatory: 2,
                malformed_optional: 1,
                malformed_mandatory: 2,
                unread: 0
            }
        );
        assert_eq!((s.mandatory_left_out(), s.left_out()), (4, 8));
        // the lists add up, with what the file declared and not read
        let lists = OpcodeLists { list1: list.clone(), list2: list[..1].to_vec(), list3: vec![], unread: 7, ..Default::default() };
        let all = lists.summary();
        assert_eq!((all.applied, all.skipped_by_rule, all.unread, all.mandatory_left_out()), (3, 1, 7, 11));
        assert_eq!(OpcodeLists::default().summary(), OpcodeSummary::default());
        // an opcode that was not understood, or refused, is written back as it was read: id, version word, flags and
        // parameters (the version word of an id from a newer specification is the file's statement, never rewritten)
        for (op, version, flags, params) in [
            (500u32, 0x0103_0000u32, 0u32, &[1u8][..]),
            (501, 0x0103_0000, 1, &[]),
            (502, 0x0108_0000, 0, &[7]),
            (503, 0x0200_0001, 3, &[]),
            (id::GAIN_MAP, 0x0103_0000, 1, &nan_gain),
            (id::GAIN_MAP, 0x0109_0000, 2, &nan_gain),
        ] {
            let again = write_list(&parse_list(&ListWriter::new().op_headed(op, version, flags, params).finish()));
            assert_eq!(
                [again.get(4..8), again.get(8..12), again.get(12..16), again.get(20..)],
                [Some(&op.to_be_bytes()[..]), Some(&version.to_be_bytes()[..]), Some(&flags.to_be_bytes()[..]), Some(params)],
                "id {op}, version {version:#x}, flags {flags:#x}"
            );
        }
    }

    /// Opcodes a blob declares and the list does not hold are counted, not lost without a trace: those past the data (a
    /// truncated list) and those past the cap.
    #[test]
    fn declared_opcodes_that_were_not_read_are_counted() {
        let mut blob = ListWriter::new().op(99, &[1, 2]).op(98, &[]).finish();
        blob[..4].copy_from_slice(&5000u32.to_be_bytes());
        let (list, unread) = parse_list_report(&blob);
        assert_eq!((list.len(), unread), (2, 4998), "the data ends after two");
        let (list, unread) = parse_list_report(&blob[..blob.len() - 1]);
        assert_eq!((list.len(), unread), (1, 4999), "the second is cut");
        assert_eq!(parse_list_report(&[]), (vec![], 0));
        assert_eq!(parse_list_report(&[0, 0, 0]), (vec![], 0), "no whole count");
        let (list, unread) = parse_list_report(&ListWriter::new().finish());
        assert_eq!((list.len(), unread), (0, 0));
    }

    /// A 4 × 4 gain map (a 2 × 2 grid, one plane) over the whole of a 4 × 4 image, as an opcode's parameter bytes.
    fn gain_map_bytes(gains: &[f32]) -> Vec<u8> {
        let mut p = area([0, 0, 4, 4, 0, 1, 1, 1]);
        for v in [2u32, 2] {
            p.extend_from_slice(&v.to_be_bytes());
        }
        p.extend(be(&[1.0, 1.0, 0.0, 0.0]));
        p.extend_from_slice(&1u32.to_be_bytes());
        p.extend(gains.iter().flat_map(|g| g.to_be_bytes()));
        p
    }

    /// The parameter bytes of a per-row / per-column opcode (ids 10 to 13) over a 4 × 4 image.
    fn per_line_bytes(values: &[f32]) -> Vec<u8> {
        let mut p = area([0, 0, 4, 4, 0, 1, 1, 1]);
        p.extend_from_slice(&(values.len() as u32).to_be_bytes());
        p.extend(values.iter().flat_map(|g| g.to_be_bytes()));
        p
    }

    /// The one opcode `parse_list` makes of `params` under `id`.
    fn parsed(id: u32, params: &[u8]) -> Opcode {
        let mut list = parse_list(&ListWriter::new().op(id, params).finish());
        assert_eq!(list.len(), 1);
        list.remove(0)
    }

    fn is_refused(id: u32, params: &[u8]) -> bool {
        matches!(parsed(id, params), Opcode::Unknown { id: got, params: kept, .. } if got == id && kept == params)
    }

    /// Non-finite or absurd numbers in an opcode's parameters are refused where the file is read (read as `Unknown`,
    /// the bytes kept), in every opcode that has them: `f32` gains, deltas and scales (only the `f64` ones were
    /// checked), and the magnitudes of `f64` coefficients and centres of ids 1, 2, 3, 8 and 9 (only id 14 was).
    #[test]
    fn non_finite_and_absurd_parameters_are_refused_by_the_reader() {
        // f32: a gain map's gains, the deltas and scales
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0e7, -1.0e7, f32::MAX] {
            assert!(is_refused(id::GAIN_MAP, &gain_map_bytes(&[1.0, 1.0, bad, 1.0])), "gain {bad}");
            for i in id::DELTA_PER_ROW..=id::SCALE_PER_COLUMN {
                assert!(is_refused(i, &per_line_bytes(&[0.5, bad])), "id {i}: {bad}");
            }
        }
        assert!(parsed(id::GAIN_MAP, &gain_map_bytes(&[1.0, 2.0, 0.5, 1.0])).is_applied());
        // f64: warp coefficients, vignette coefficients and centres, polynomial coefficients, gain map spacing
        let warp = |v: f64, at: usize| {
            let mut p = 1u32.to_be_bytes().to_vec();
            let mut vals = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5];
            vals[at] = v;
            p.extend(be(&vals));
            p
        };
        for bad in [f64::NAN, 1.7e308, -1.7e308, 1e10] {
            for at in [0, 3, 5, 6, 7] {
                assert!(is_refused(id::WARP_RECTILINEAR, &warp(bad, at)), "WarpRectilinear value {at}: {bad}");
            }
            let mut fish = 1u32.to_be_bytes().to_vec();
            fish.extend(be(&[1.0, 0.0, 0.0, bad, 0.5, 0.5]));
            assert!(is_refused(id::WARP_FISHEYE, &fish), "WarpFisheye {bad}");
            for at in [0usize, 4, 5, 6] {
                let mut vals = [0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5];
                vals[at] = bad;
                assert!(is_refused(id::FIX_VIGNETTE_RADIAL, &be(&vals[..7])), "FixVignetteRadial value {at}: {bad}");
            }
            let mut poly = area([0, 0, 4, 4, 0, 1, 1, 1]);
            poly.extend_from_slice(&1u32.to_be_bytes());
            poly.extend(be(&[0.0, bad]));
            assert!(is_refused(id::MAP_POLYNOMIAL, &poly), "MapPolynomial {bad}");
        }
        let mut gm = gain_map_bytes(&[1.0; 4]);
        gm[40..48].copy_from_slice(&1.7e308f64.to_be_bytes());
        assert!(parsed(id::GAIN_MAP, &gain_map_bytes(&[1.0; 4])).is_applied(), "the same map with the spacing it had");
        assert!(is_refused(id::GAIN_MAP, &gm), "a spacing of 1.7e308");
        // an optical centre within the limit, and beyond it
        assert!(parsed(id::WARP_RECTILINEAR, &warp(-4.0, 7)).is_applied());
        assert!(is_refused(id::WARP_RECTILINEAR, &warp(4.5, 7)));
        assert!(is_refused(id::FIX_VIGNETTE_RADIAL, &be(&[0.0, 0.0, 0.0, 0.0, 0.0, 1e308, 0.5])));
    }

    /// Lists a reader accepts still never make a NaN or an infinity: one opcode's bounded parameters keep its result
    /// finite, and the product of the 32 a list may spend (each at its largest allowed gain) is held to the sample
    /// ceiling. Before, one NaN gain filled the image with NaN and a centre of 1e308 gave a NaN vignette.
    #[test]
    fn accepted_lists_never_leave_a_non_finite_sample() {
        let finite = |v: &[f32]| v.iter().all(|x| x.is_finite() && x.abs() <= SAMPLE_CEILING);
        let big = f32::MAX.min(MAX_F32_PARAM);
        let gain = parsed(id::GAIN_MAP, &gain_map_bytes(&[big; 4]));
        let scale = parsed(id::SCALE_PER_ROW, &per_line_bytes(&[big; 4]));
        let delta = parsed(id::DELTA_PER_COLUMN, &per_line_bytes(&[big; 4]));
        let vignette = Opcode::FixVignetteRadial { k: [MAX_COEF; 5], center: [-MAX_CENTRE, MAX_CENTRE], header: Default::default() };
        let mut polynomial = area([0, 0, 4, 4, 0, 1, 1, 1]);
        polynomial.extend_from_slice(&8u32.to_be_bytes());
        polynomial.extend(be(&[MAX_COEF; 9]));
        let polynomial = parsed(id::MAP_POLYNOMIAL, &polynomial);
        for op in [&gain, &scale, &delta, &vignette, &polynomial] {
            assert!(op.is_applied(), "{op:?}");
            let list = vec![op.clone(); 40];
            // a mosaic on the raw scale, with a NaN already in it, and the RGB image of list 3
            let mut buf = vec![0.5f32; 16];
            buf[5] = f32::NAN;
            apply_list(&list, &mut buf, 4, 4, 1, None, 65535.0);
            assert!(finite(&buf), "{op:?}: {buf:?}");
            let mut rgb = Rgb32f::filled(4, 4, [0.5; 3]);
            apply_list3(&list, &mut rgb).unwrap();
            assert!(finite(rgb.data.as_flattened()), "{op:?}");
        }
    }

    /// The same bad numbers in a list built by hand (as a deserialised one could be): left out, the data as it is.
    #[test]
    fn hand_built_non_finite_parameters_are_left_out() {
        let a = whole_4x4();
        let warp =
            |kr0: f64, center: [f64; 2]| Opcode::WarpRectilinear { planes: vec![[kr0, 0.0, 0.0, 0.0, 0.0, 0.0]], center, header: Default::default() };
        let ops = [
            warp(1.7e308, [0.5, 0.5]),
            warp(f64::NAN, [0.5, 0.5]),
            warp(1.0, [1e308, 0.5]),
            Opcode::FixVignetteRadial { k: [1.0; 5], center: [1e308, 0.5], header: Default::default() },
            Opcode::FixVignetteRadial { k: [f64::INFINITY, 0.0, 0.0, 0.0, 0.0], center: [0.5, 0.5], header: Default::default() },
            Opcode::MapPolynomial { area: a, coefficients: vec![0.0, f64::MAX], header: Default::default() },
            Opcode::DeltaPerRow { area: a, deltas: vec![f32::NAN; 4], header: Default::default() },
            Opcode::DeltaPerColumn { area: a, deltas: vec![f32::INFINITY; 4], header: Default::default() },
            Opcode::ScalePerRow { area: a, scales: vec![f32::NAN; 4], header: Default::default() },
            Opcode::ScalePerColumn { area: a, scales: vec![f32::MAX; 4], header: Default::default() },
        ];
        for op in &ops {
            assert!(!op.is_well_formed() && op.disposition() == Disposition::Malformed, "{op:?}");
            let (mosaic, plane) = run_both(op);
            assert!(mosaic.iter().chain(&plane).all(|&v| v == 0.5), "{op:?}: the data was changed");
        }
    }

    /// The same lists as a document would carry them (`Opcode` is `Deserialize`): the values are the files' to choose,
    /// and the one place that reads them is the same.
    #[test]
    fn deserialised_lists_with_impossible_sizes_are_left_out_not_a_panic() {
        let patched = |op: &Opcode, field: &str, value: serde_json::Value| -> Opcode {
            let mut v = serde_json::to_value(op).unwrap();
            let body = v.as_object_mut().unwrap().values_mut().next().unwrap();
            body[field] = value;
            serde_json::from_value(v).unwrap()
        };
        let good = Opcode::GainMap {
            area: whole_4x4(),
            points_v: 2,
            points_h: 2,
            spacing: [1.0, 1.0],
            origin: [0.0, 0.0],
            map_planes: 1,
            gains: vec![2.0; 4],
            header: Default::default(),
        };
        assert!(run_both(&good).0.iter().all(|&v| v == 1.0), "the unpatched map doubles the data");
        for (field, value) in [
            ("points_v", 0.into()),
            ("points_h", 0.into()),
            ("map_planes", 0.into()),
            ("gains", serde_json::json!([])),
            ("gains", serde_json::json!([2.0])),
        ] {
            let op = patched(&good, field, value);
            let (mosaic, plane) = run_both(&op);
            assert!(mosaic.iter().chain(&plane).all(|&v| v == 0.5), "{field}: {op:?}");
        }
        // an area that is all zeros (as `Area::default()` deserialised from `{}` fields would be): empty, nothing to do
        let empty = patched(
            &Opcode::DeltaPerRow { area: whole_4x4(), deltas: vec![1.0], header: Default::default() },
            "area",
            serde_json::to_value(Area::default()).unwrap(),
        );
        assert!(run_both(&empty).0.iter().all(|&v| v == 0.5));
        // a pitch of 0 as the document says it
        let area0 = serde_json::json!({"top": 0, "left": 0, "bottom": 4, "right": 4, "plane": 0, "planes": 1, "row_pitch": 0, "col_pitch": 0});
        for op in [
            Opcode::DeltaPerRow { area: whole_4x4(), deltas: vec![0.25, 0.5, 0.75, 1.0], header: Default::default() },
            Opcode::ScalePerColumn { area: whole_4x4(), scales: vec![0.25; 4], header: Default::default() },
        ] {
            let zero = patched(&op, "area", area0.clone());
            assert_eq!(run_both(&zero), run_both(&op), "{op:?}");
        }
    }

    /// `apply_list` takes whatever buffer the caller has: one shorter than `w × h × cpp`, or sizes whose product
    /// overflows, leave it as it is.
    #[test]
    fn a_buffer_shorter_than_its_dimensions_is_left_alone() {
        let ops = [
            Opcode::ScalePerRow { area: whole_4x4(), scales: vec![2.0; 4], header: Default::default() },
            Opcode::FixVignetteRadial { k: [1.0; 5], center: [0.5, 0.5], header: Default::default() },
            Opcode::GainMap {
                area: whole_4x4(),
                points_v: 1,
                points_h: 1,
                spacing: [1.0, 1.0],
                origin: [0.0, 0.0],
                map_planes: 1,
                gains: vec![2.0],
                header: Default::default(),
            },
            Opcode::FixBadPixelsConstant { constant: 0, bayer_phase: 0, header: Default::default() },
        ];
        for op in &ops {
            for len in [0usize, 1, 15] {
                let mut buf = vec![1.0f32; len];
                apply_list(std::slice::from_ref(op), &mut buf, 4, 4, 1, None, 1.0);
                assert!(buf.iter().all(|&v| v == 1.0), "{op:?} on {len} samples");
            }
            let mut buf = vec![0.5f32; 16];
            apply_list(std::slice::from_ref(op), &mut buf, usize::MAX, 4, 1, None, 1.0);
            apply_list(std::slice::from_ref(op), &mut buf, 4, 4, usize::MAX, None, 1.0);
            apply_list(std::slice::from_ref(op), &mut buf, 4, 4, 0, None, 1.0);
            assert!(buf.iter().all(|&v| v == 0.5), "{op:?}");
        }
        // an area whose plane range cannot overflow however it is set
        let wild = Area { plane: u32::MAX, planes: u32::MAX, ..whole_4x4() };
        assert!(wild.plane_range(3).is_empty() && Area { plane: 1, planes: u32::MAX, ..whole_4x4() }.plane_range(3) == (1..3));
        assert_eq!(Area { planes: 0, ..whole_4x4() }.plane_range(3), 0..1, "planes of 0 covers one");
    }

    /// `f64::clamp` panics on NaN bounds: a `WarpRectilinear2` set with NaN valid radii (built by hand, `parse_one`
    /// refuses it) gives no factor instead.
    #[test]
    fn wr2_factor_with_nan_valid_radii_is_none_not_a_panic() {
        let mut k = wr2_set(&[(0, 1.0)]);
        (k[17], k[18]) = (f64::NAN, f64::NAN);
        assert_eq!(wr2_factor(&k, false, 0.5), None);
        // one NaN bound: `min`/`max` skip it, the other bound serves for both (no panic)
        k[17] = 0.25;
        assert_eq!(wr2_factor(&k, false, 0.5), Some(1.0));
        let img = Rgb32f::filled(5, 5, [0.5; 3]);
        k[18] = f64::NAN;
        assert!(!Opcode::WarpRectilinear2 { planes: vec![k], center: [0.5, 0.5], reciprocal: false, header: Default::default() }.is_well_formed());
        assert_eq!(warp_rectilinear2(&img, &[k], [0.5, 0.5], false).unwrap().data.len(), 25);
    }

    /// The one definition of the source maths is generic over `Real`: with an `f64` it is the raw appliers' result (a
    /// degenerate set leaves the offsets alone: a zero or denormal factor with `reciprocalRadial`, a NaN coefficient, radii
    /// given in the wrong order are taken in either order), with an `Interval` it bounds the `f64` results over a block
    /// and never decides a stay for the block: a factor that cannot be told finite flows on as undecided.
    #[test]
    fn the_source_offsets_are_one_definition_for_f64_and_for_intervals() {
        use lcc_geom::Interval;
        let (dx, dy) = (0.31, -0.27);
        let mut stays = wr2_set(&[]);
        (stays[15], stays[16]) = (0.001, -0.0005);
        let mut denormal = wr2_set(&[(0, f64::MIN_POSITIVE / 4.0)]);
        denormal[15] = 0.002;
        let mut nan_coefficient = wr2_set(&[(0, 1.0), (1, f64::NAN)]);
        nan_coefficient[16] = 0.003;
        let mut ordinary = wr2_set(&[(0, 0.98), (1, 0.01), (2, 0.04)]);
        (ordinary[15], ordinary[16]) = (0.0007, -0.0004);
        // reversed valid radii give the same factor as the same radii in order
        let mut reversed = ordinary;
        (reversed[17], reversed[18]) = (ordinary[18], ordinary[17]);
        for r in [0.5, 1.5] {
            assert_eq!(wr2_factor(&reversed, false, r), wr2_factor(&ordinary, false, r), "r = {r}");
        }
        assert_ne!(wr2_factor(&ordinary, false, 1.5), wr2_factor(&ordinary, false, 1.0 - 0.3), "the upper radius clamps");
        for (name, k, reciprocal, stays_put) in [
            ("zero factor, reciprocal", stays, true, true),
            ("denormal factor, reciprocal", denormal, true, true),
            ("NaN coefficient", nan_coefficient, false, true),
            ("NaN coefficient, reciprocal", nan_coefficient, true, true),
            ("denormal factor, forward", denormal, false, false),
            ("ordinary", ordinary, false, false),
            ("ordinary, reciprocal", ordinary, true, false),
        ] {
            let at = rectilinear2_offsets(&k, reciprocal, dx, dy);
            assert_eq!(at == (dx, dy), stays_put, "{name}: {at:?}");
            assert!(at.0.is_finite() && at.1.is_finite(), "{name}: {at:?}");
            // a block around the point: the interval result is undecided or bounds the f64 result at every point in it
            let (ix, iy) = (Interval::new(dx - 0.01, dx + 0.01), Interval::new(dy - 0.01, dy + 0.01));
            let (bx, by) = rectilinear2_offsets(&k, reciprocal, ix, iy);
            if bx.is_decided() && by.is_decided() {
                for (qx, qy) in [(dx, dy), (dx - 0.01, dy + 0.01), (dx + 0.01, dy - 0.01)] {
                    let q = rectilinear2_offsets(&k, reciprocal, qx, qy);
                    assert!(bx.lo() <= q.0 && q.0 <= bx.hi() && by.lo() <= q.1 && q.1 <= by.hi(), "{name}: {q:?} outside {bx:?} {by:?}");
                }
            }
        }
        // the block of a set whose factor is exactly 0 is not decided to stay (some of its points may not): it is undecided
        let (bx, _) = rectilinear2_offsets(&stays, true, Interval::new(0.2, 0.4), Interval::new(0.1, 0.3));
        assert!(!bx.is_decided());
        // and the model of `WarpRectilinear` is the f64 one at a point
        let k6 = [0.97, 0.05, -0.012, 0.002, 0.001, -0.0005];
        let (fx, fy) = rectilinear_offsets(&k6, dx, dy);
        let (ix, iy) = rectilinear_offsets(&k6, Interval::new(dx, dx), Interval::new(dy, dy));
        assert!(ix.lo() <= fx && fx <= ix.hi() && iy.lo() <= fy && fy <= iy.hi());
    }

    /// Opcode counts whose byte size overflows `usize` (32-bit targets) or exceeds the data are refused.
    #[test]
    fn opcode_counts_beyond_the_remaining_bytes_are_refused() {
        let mut gain_map = area([0, 0, 1, 1, 0, 1, 1, 1]);
        for value in [u32::MAX, 1] {
            gain_map.extend_from_slice(&value.to_be_bytes());
        }
        gain_map.extend(be(&[1.0, 1.0, 0.0, 0.0]));
        gain_map.extend_from_slice(&1u32.to_be_bytes());
        assert!(parse_one(9, OpcodeHeader::REQUIRED, &gain_map).is_none());
        let mut delta = area([0, 0, 1, 1, 0, 1, 1, 1]);
        delta.extend_from_slice(&u32::MAX.to_be_bytes());
        assert!(parse_one(10, OpcodeHeader::REQUIRED, &delta).is_none());
    }

    pub(crate) struct ListWriter(pub Vec<u8>, pub u32);

    impl ListWriter {
        pub fn new() -> Self {
            ListWriter(Vec::new(), 0)
        }
        pub fn op(&mut self, id: u32, params: &[u8]) -> &mut Self {
            self.op_flagged(id, 0, params)
        }
        pub fn op_flagged(&mut self, id: u32, flags: u32, params: &[u8]) -> &mut Self {
            self.op_headed(id, id::native_version(id), flags, params)
        }
        /// An opcode with the header words given (any version word, any flags).
        pub fn op_headed(&mut self, id: u32, version: u32, flags: u32, params: &[u8]) -> &mut Self {
            for v in [id, version, flags, params.len() as u32] {
                self.0.extend_from_slice(&v.to_be_bytes());
            }
            self.0.extend_from_slice(params);
            self.1 += 1;
            self
        }
        pub fn finish(&self) -> Vec<u8> {
            let mut v = self.1.to_be_bytes().to_vec();
            v.extend_from_slice(&self.0);
            v
        }
    }

    pub(crate) fn be(vals: &[f64]) -> Vec<u8> {
        vals.iter().flat_map(|v| v.to_be_bytes()).collect()
    }
    pub(crate) fn area(a: [u32; 8]) -> Vec<u8> {
        a.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    /// `n` copies of `op`.
    fn repeated(op: &Opcode, n: usize) -> Vec<Opcode> {
        vec![op.clone(); n]
    }

    /// The one-plane `ScalePerRow` of the whole `w × h` image by `s`: a whole-image pass whose every application is
    /// seen in the result (a sample is multiplied by `s` once per pass).
    fn whole_pass(w: usize, h: usize, s: f32) -> Opcode {
        Opcode::ScalePerRow {
            area: Area { top: 0, left: 0, bottom: h as u32, right: w as u32, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 },
            scales: vec![s; h],
            header: Default::default(),
        }
    }

    /// What `v` becomes under `n` multiplications by `s`, one after the other as the applier does them.
    fn times(mut v: f32, s: f32, n: usize) -> f32 {
        for _ in 0..n {
            v *= s;
        }
        v
    }

    /// The most whole-image passes one `OpcodeList1`/`2` may cost, as a contract: the number it is, so a change of
    /// [`MAX_LIST_PASSES`] is a change of this test. A list repeating a full-image op thousands of times was billions of
    /// visits on an ordinary raw.
    const LIST_PASS_BUDGET: usize = 32;

    /// A list costs at most 32 whole-image passes, counted in sample visits: of 31, 32, 33 and 200 whole-image ops the
    /// first 31, 32, 32 and 32 run (the one that spends the last of the budget runs, the next is left out), whatever
    /// else the list holds.
    #[test]
    fn a_list_costs_at_most_32_whole_image_passes() {
        let (w, h) = (8usize, 4usize);
        let op = whole_pass(w, h, 1.01);
        for (n, ran) in [(1, 1), (31, 31), (32, 32), (33, 32), (200, 32)] {
            let mut buf = vec![0.5f32; w * h];
            apply_list(&repeated(&op, n), &mut buf, w, h, 1, None, 1.0);
            let want = times(0.5, 1.01, ran);
            assert!(buf.iter().all(|&v| near(v, want)), "{n} ops: {} vs {want} ({ran} passes)", buf[0]);
            assert!(!near(times(0.5, 1.01, ran), times(0.5, 1.01, ran + 1)), "{n} ops: one pass more is another number");
        }
    }

    /// `list_runs` is the decision `apply_list` acts on and the DNG reader records: the opcodes it names are the ones that
    /// change the buffer, in a list that also holds an opcode nobody knows, a warp (`apply_list3`'s) and more passes than
    /// the budget; with no samples, or a size that overflows, none run.
    #[test]
    fn list_runs_names_the_opcodes_apply_list_runs() {
        let (w, h) = (8usize, 4usize);
        let pass = whole_pass(w, h, 1.01);
        let unknown = Opcode::Unknown { id: 0x7f01, params: vec![], header: Default::default() };
        let warp = Opcode::WarpRectilinear { planes: vec![[1.0, 0.0, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() };
        let mut list = repeated(&pass, 33);
        list.insert(1, unknown);
        list.insert(2, warp);
        let runs = list_runs(&list, w, h, 1);
        assert_eq!(runs.len(), list.len());
        assert_eq!(runs.iter().filter(|r| **r).count(), 32, "the budget's 32 passes");
        assert!(runs[0] && runs[33], "the first pass and the 32nd run");
        assert!(!runs[1] && !runs[2], "an unknown opcode and a warp do not");
        assert!(!runs[34], "the 33rd pass is past the budget");
        // what `apply_list` does is what the decision says, with the decision made once or again
        let (mut again, mut planned) = (vec![0.5f32; w * h], vec![0.5f32; w * h]);
        apply_list(&list, &mut again, w, h, 1, None, 1.0);
        apply_list_planned(&list, &runs, &mut planned, w, h, 1, None, 1.0);
        assert_eq!(again, planned);
        assert!(again.iter().all(|&v| near(v, times(0.5, 1.01, 32))));
        // an opcode past the end of the decision is not run
        let mut short = vec![0.5f32; w * h];
        apply_list_planned(&list, &runs[..1], &mut short, w, h, 1, None, 1.0);
        assert!(short.iter().all(|&v| near(v, times(0.5, 1.01, 1))));
        for (w, h, cpp) in [(0, 4, 1), (8, 0, 1), (8, 4, 0), (usize::MAX, 2, 1), (usize::MAX, usize::MAX, usize::MAX)] {
            assert_eq!(list_runs(&list, w, h, cpp), vec![false; list.len()], "{w} x {h} x {cpp}");
        }
        assert!(list_runs(&[], w, h, 1).is_empty());
    }

    /// What the reader records of a list 1 it ran part of: the opcodes not run stay pending in order, none run records
    /// nothing, and everything run leaves an empty (but recorded) remainder.
    #[test]
    fn marking_what_ran_leaves_the_rest_pending_in_order() {
        let ops: Vec<Opcode> = (0..4).map(|i| Opcode::Unknown { id: 0x7f00 + i, params: vec![], header: Default::default() }).collect();
        let mut lists = OpcodeLists { list1: ops.clone(), ..Default::default() };
        assert!(!lists.list1_applied() && lists.pending_list1() == &ops[..]);
        lists.mark_list1_run(&[false; 4]);
        assert!(!lists.list1_applied() && lists.pending_list1() == &ops[..], "none run: nothing recorded");
        lists.mark_list1_run(&[true, false, true, false]);
        assert!(lists.list1_applied());
        assert_eq!(lists.pending_list1(), &[ops[1].clone(), ops[3].clone()]);
        assert_eq!(lists.list1, ops, "the list stays as the file has it");
        lists.mark_list1_run(&[true; 4]);
        assert!(lists.list1_applied() && lists.pending_list1().is_empty());
        lists.mark_list1_run(&[false, true]);
        assert_eq!(
            lists.pending_list1(),
            &[ops[0].clone(), ops[2].clone(), ops[3].clone()],
            "a decision shorter than the list: the rest was not run"
        );
        // described as a file declares it: nothing recorded
        let declared = lists.clone().declared();
        assert!(!declared.list1_applied() && declared.pending_list1() == &ops[..] && declared.list1 == lists.list1);
    }

    /// The budget is the visits of the buffer's samples, not a count of ops: ops over one plane of three cost a third
    /// of a pass each (96 of them fit), a list of passes over every plane costs the 32 of any other, and an op over
    /// only half the rows costs half of a pass (64 fit).
    #[test]
    fn the_pass_budget_counts_sample_visits() {
        let (w, h, cpp) = (8usize, 4usize, 3usize);
        let one_plane = whole_pass(w, h, 1.01);
        let mut buf = vec![0.5f32; w * h * cpp];
        apply_list(&repeated(&one_plane, 3 * LIST_PASS_BUDGET + 5), &mut buf, w, h, cpp, None, 1.0);
        let pass = |i: usize| buf[i];
        assert!(near(pass(0), times(0.5, 1.01, 3 * LIST_PASS_BUDGET)), "one plane of three: {} passes' worth", 3 * LIST_PASS_BUDGET);
        assert_eq!(pass(1), 0.5, "the other planes are not in the area");

        let rows = Area { top: 0, left: 0, bottom: h as u32 / 2, right: w as u32, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 };
        let half = Opcode::ScalePerRow { area: rows, scales: vec![1.01; h], header: Default::default() };
        let mut buf = vec![0.5f32; w * h];
        apply_list(&repeated(&half, 2 * LIST_PASS_BUDGET + 5), &mut buf, w, h, 1, None, 1.0);
        assert!(near(buf[0], times(0.5, 1.01, 2 * LIST_PASS_BUDGET)), "half the rows: {}", buf[0]);
        assert_eq!(buf[(h - 1) * w], 0.5, "the rows outside the area");
    }

    /// A pass that does not fit is left out, and the list goes on: after 31 whole-image passes one pass of budget is
    /// left; a polynomial of two coefficients costs two passes and is left out, and the whole-image pass after it (which
    /// costs exactly what is left) runs. The budget is spent to its last visit, not stopped at the first op that
    /// does not fit.
    #[test]
    fn an_op_that_does_not_fit_the_budget_is_left_out_and_the_list_goes_on() {
        let (w, h) = (8usize, 4usize);
        let pass = whole_pass(w, h, 1.01);
        let area = Area { top: 0, left: 0, bottom: h as u32, right: w as u32, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 };
        let double = Opcode::MapPolynomial { area, coefficients: vec![0.0, 2.0], header: Default::default() };
        let mut list = repeated(&pass, LIST_PASS_BUDGET - 1);
        list.push(double);
        list.push(pass);
        let mut buf = vec![0.5f32; w * h];
        apply_list(&list, &mut buf, w, h, 1, None, 1.0);
        assert!(buf.iter().all(|&v| near(v, times(0.5, 1.01, LIST_PASS_BUDGET))), "{} vs the 32 passes and no polynomial", buf[0]);
    }

    /// Whole-image passes of `OpcodeList3` that [`apply_list3`] runs: the most is 8, as a contract (the number it is; a
    /// real file has a couple). Warps and every other op count alike.
    const LIST3_PASS_LIMIT: usize = 8;

    /// A picture with something in every pixel that a warp moves: a different value in each sample.
    fn busy_picture() -> Rgb32f {
        Rgb32f::from_fn(12, 9, |x, y| [0.1 + 0.05 * x as f32, 0.2 + 0.07 * y as f32, 0.3 + 0.01 * (x * y) as f32])
    }

    fn zoom_warp(kr0: f64) -> Opcode {
        Opcode::WarpRectilinear { planes: vec![[kr0, 0.0, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() }
    }

    fn zoom_warp2(kr0: f64) -> Opcode {
        Opcode::WarpRectilinear2 { planes: vec![wr2_set(&[(0, kr0)])], center: [0.5, 0.5], reciprocal: false, header: Default::default() }
    }

    /// `img` after `n` of the list3 warps `op` (a `WarpRectilinear` or `WarpRectilinear2`), by the warp functions
    /// themselves: what the first `n` records of a list of them must give.
    fn warped(img: &Rgb32f, op: &Opcode, n: usize) -> Rgb32f {
        let mut out = img.clone();
        for _ in 0..n {
            out = match op {
                Opcode::WarpRectilinear { planes, center, .. } => warp_rectilinear(&out, planes, *center).unwrap(),
                Opcode::WarpRectilinear2 { planes, center, reciprocal, .. } => warp_rectilinear2(&out, planes, *center, *reciprocal).unwrap(),
                other => panic!("not a warp: {other:?}"),
            };
        }
        out
    }

    /// `img` with every sample multiplied by `s`, `n` times (what `n` of [`list3_pass`] do).
    fn scaled(img: &Rgb32f, s: f32, n: usize) -> Rgb32f {
        let mut out = img.clone();
        out.data.iter_mut().flatten().for_each(|v| *v = times(*v, s, n));
        out
    }

    /// A list3 op that is not a warp and changes every sample of the picture by a visible factor.
    fn list3_pass(img: &Rgb32f, s: f32) -> Opcode {
        let a = Area { top: 0, left: 0, bottom: img.height as u32, right: img.width as u32, plane: 0, planes: 3, row_pitch: 1, col_pitch: 1 };
        Opcode::ScalePerRow { area: a, scales: vec![s; img.height], header: Default::default() }
    }

    fn same_picture(a: &Rgb32f, b: &Rgb32f) -> bool {
        (a.width, a.height) == (b.width, b.height) && a.data.iter().flatten().zip(b.data.iter().flatten()).all(|(&x, &y)| near(x, y))
    }

    /// `OpcodeList3` runs at most 8 passes: with 7, 8, 9 and 40 records of a real (not identity) warp, the first 7, 8, 8
    /// and 8 are applied, for `WarpRectilinear` and `WarpRectilinear2` alike (before the cap was only seen with
    /// identity warps, which a skipped pass cannot tell from an applied one).
    #[test]
    fn list3_applies_at_most_8_warp_passes() {
        let img = busy_picture();
        for op in [zoom_warp(1.08), zoom_warp2(1.08)] {
            assert!(!same_picture(&warped(&img, &op, LIST3_PASS_LIMIT), &warped(&img, &op, LIST3_PASS_LIMIT + 1)), "{op:?}: a ninth pass is visible");
            assert!(!same_picture(&warped(&img, &op, 1), &img), "{op:?}: one pass is visible");
            for (n, ran) in [(1, 1), (7, 7), (8, 8), (9, 8), (40, 8)] {
                let mut got = img.clone();
                apply_list3(&repeated(&op, n), &mut got).unwrap();
                assert!(same_picture(&got, &warped(&img, &op, ran)), "{n} x {op:?}: not the first {ran} passes");
            }
        }
    }

    /// The same for the ops that are not warps (a pass over the picture each): the first 8 of 7, 8, 9 and 40 run.
    #[test]
    fn list3_applies_at_most_8_other_passes() {
        let img = busy_picture();
        let op = list3_pass(&img, 1.05);
        for (n, ran) in [(1, 1), (7, 7), (8, 8), (9, 8), (40, 8)] {
            let mut got = img.clone();
            apply_list3(&repeated(&op, n), &mut got).unwrap();
            assert!(same_picture(&got, &scaled(&img, 1.05, ran)), "{n} passes: not the first {ran}");
        }
        assert!(!same_picture(&scaled(&img, 1.05, 8), &scaled(&img, 1.05, 9)));
    }

    /// The 8 passes are shared by every kind of record, in list order: three warps, one of the second kind and ten
    /// other passes give the three warps, the second kind and four of the passes; a warp that comes after the passes have
    /// spent the 8 is left out. Records that are not applied (a fish-eye warp, an unknown id) are no pass.
    #[test]
    fn list3_passes_are_counted_across_the_kinds_in_list_order() {
        let img = busy_picture();
        let (warp, warp2, pass) = (zoom_warp(1.08), zoom_warp2(0.95), list3_pass(&img, 1.05));
        let skipped = [
            Opcode::WarpFisheye { planes: vec![[1.0; 4]], center: [0.5, 0.5], header: Default::default() },
            Opcode::Unknown { id: 99, params: vec![1, 2, 3], header: Default::default() },
            Opcode::TrimBounds { top: 0, left: 0, bottom: 4, right: 4, header: Default::default() },
        ];
        let mut list = repeated(&warp, 3);
        list.push(warp2.clone());
        list.extend(repeated(&pass, 10));
        let mut got = img.clone();
        apply_list3(&list, &mut got).unwrap();
        let want = scaled(&warped(&warped(&img, &warp, 3), &warp2, 1), 1.05, 4);
        assert!(same_picture(&got, &want), "3 + 1 + 4 passes of the 14 records");

        // passes first, then a warp: the 8 are spent
        let mut list = repeated(&pass, LIST3_PASS_LIMIT);
        list.push(warp.clone());
        let mut got = img.clone();
        apply_list3(&list, &mut got).unwrap();
        assert!(same_picture(&got, &scaled(&img, 1.05, LIST3_PASS_LIMIT)), "a warp after the 8th pass is left out");

        // records that are not applied between the passes cost none: 8 passes still run of 8 + 24 skipped
        let mut list = Vec::new();
        for _ in 0..LIST3_PASS_LIMIT + 1 {
            list.extend(skipped.iter().cloned());
            list.push(pass.clone());
        }
        let mut got = img.clone();
        apply_list3(&list, &mut got).unwrap();
        assert!(same_picture(&got, &scaled(&img, 1.05, LIST3_PASS_LIMIT)), "skipped records are no pass");
    }

    #[test]
    fn parse_and_apply_area_ops() {
        let (w, h) = (4usize, 3usize);
        let mut gm = area([0, 0, 3, 4, 0, 1, 1, 1]);
        for v in [2u32, 2] {
            gm.extend_from_slice(&v.to_be_bytes());
        }
        gm.extend(be(&[1.0, 1.0, 0.0, 0.0]));
        gm.extend_from_slice(&1u32.to_be_bytes());
        for g in [1.0f32, 2.0, 1.0, 2.0] {
            gm.extend_from_slice(&g.to_be_bytes());
        }
        let mut dpr = area([0, 0, 3, 4, 0, 1, 1, 1]);
        dpr.extend_from_slice(&3u32.to_be_bytes());
        for d in [0.0f32, 0.1, 0.2] {
            dpr.extend_from_slice(&d.to_be_bytes());
        }
        let mut poly = area([0, 0, 3, 4, 0, 1, 1, 2]);
        poly.extend_from_slice(&1u32.to_be_bytes());
        poly.extend(be(&[0.0, 2.0]));
        let blob = ListWriter::new().op(9, &gm).op(10, &dpr).op(8, &poly).op(99, &[1, 2, 3]).finish();
        let list = parse_list(&blob);
        assert_eq!(list.len(), 4);
        assert!(matches!(list[3], Opcode::Unknown { id: 99, .. }));
        assert!(list[..3].iter().all(|o| o.is_applied()));
        let mut buf = vec![0.25f32; w * h];
        apply_list(&list, &mut buf, w, h, 1, None, 1.0);
        // gain map: horizontal ramp 1 → 2 across relative x 0..1 (x / w)
        let expect = |x: usize, y: usize| {
            let g = 1.0 + x as f32 / w as f32;
            let v = 0.25 * g + [0.0, 0.1, 0.2][y];
            if x.is_multiple_of(2) { v * 2.0 } else { v }
        };
        for y in 0..h {
            for x in 0..w {
                assert!((buf[y * w + x] - expect(x, y)).abs() < 1e-6, "{x},{y}: {} vs {}", buf[y * w + x], expect(x, y));
            }
        }
    }

    /// The gains of a 2 × 3 grid with two map planes, `G(iy, ix, p) = a + b·iy + c·ix + d·iy·ix` (per plane `p`), as
    /// `gains[(iy · 3 + ix) · 2 + p]`. Bilinear interpolation reproduces such a function exactly between the points, so
    /// [`edge_grid_expected`] is the value at any continuous grid position, and the cross term `d` and the different
    /// slopes of the two planes make every neighbour, every axis and the plane matter.
    const EDGE_GRID: [[f32; 4]; 2] = [[1.0, 0.5, 0.25, 0.125], [2.0, -0.25, 0.125, -0.0625]];

    fn edge_grid_gains() -> Vec<f32> {
        (0..2)
            .flat_map(|iy| (0..3).flat_map(move |ix| (0..2).map(move |p| (iy, ix, p))))
            .map(|(iy, ix, p)| {
                let [a, b, c, d] = EDGE_GRID[p];
                a + b * iy as f32 + c * ix as f32 + d * (iy * ix) as f32
            })
            .collect()
    }

    /// The gain map of [`edge_grid_gains`] over `area`: origin 0.25 and spacing 0.25 on both axes, so its points are at
    /// relative rows 0.25 and 0.5 and relative columns 0.25, 0.5 and 0.75: none on the edge of the image.
    fn edge_grid_op(area: Area) -> Opcode {
        Opcode::GainMap {
            area,
            points_v: 2,
            points_h: 3,
            spacing: [0.25, 0.25],
            origin: [0.25, 0.25],
            map_planes: 2,
            gains: edge_grid_gains(),
            header: Default::default(),
        }
    }

    /// What the grid gives at relative position (`rv`, `rh`) for map plane `p`, by the rule the DNG gives for the ends of
    /// a map (edge replication): the position is held to the span of the points, then read off the bilinear function.
    /// Written without the grid code's own clamps and indices.
    fn edge_grid_expected(rv: f64, rh: f64, p: usize) -> f64 {
        let fy = (rv.clamp(0.25, 0.5) - 0.25) / 0.25;
        let fx = (rh.clamp(0.25, 0.75) - 0.25) / 0.25;
        let [a, b, c, d] = EDGE_GRID[p].map(f64::from);
        a + b * fy + c * fx + d * fy * fx
    }

    /// A gain map's ends: before its origin and past its last point the gain is that of the nearest point (edge
    /// replication), never an extrapolation and never the 1.0 of a missing neighbour. Positions before the first point,
    /// exactly on points, between them, on the last point and past it, on both axes and on both map planes.
    #[test]
    fn a_gain_map_holds_its_edge_gain_outside_its_points() {
        let gains = edge_grid_gains();
        let grid = GainGrid::new(2, 3, [0.25, 0.25], [0.25, 0.25], 2, &gains).unwrap();
        let positions = [
            (0.0, 0.0),     // before the origin on both axes
            (-5.0, -5.0),   // far before it
            (0.1, 0.9),     // before the first row, past the last column
            (0.25, 0.25),   // the first point
            (0.375, 0.375), // between four points
            (0.3, 0.6),
            (0.5, 0.5),   // the last row, the middle column
            (0.5, 0.75),  // the last point
            (0.75, 0.75), // below the last row, on the last column
            (0.9, 1.5),   // past the last point on both axes
            (9.0, 9.0),   // far past it
            (0.4, 0.75),  // between the rows, on the last column
            (0.5, 0.3),   // on the last row, between the columns
            (0.0, 0.5),   // before the first row, on a column
            (1.0, 0.4),
        ];
        for (rv, rh) in positions {
            for p in 0..2 {
                let (got, want) = (f64::from(grid.at(rv, rh, p)), edge_grid_expected(rv, rh, p));
                assert!((got - want).abs() < 1e-5, "({rv}, {rh}) plane {p}: {got} vs {want}");
            }
            // a plane past the map's last reads the last (the planes of an image that has more than the map)
            assert_eq!(grid.at(rv, rh, 5), grid.at(rv, rh, 1), "({rv}, {rh}): plane 5");
        }
        // the corners of the grid are its own corner gains, before and past them alike
        assert_eq!(grid.at(0.25, 0.25, 0), grid.at(-1.0, -1.0, 0));
        assert_eq!(grid.at(0.5, 0.75, 1), grid.at(2.0, 2.0, 1));
        assert_ne!(grid.at(0.25, 0.25, 0), grid.at(0.5, 0.75, 0), "the corners differ, so the test above tells replication from extrapolation");
    }

    /// The same through the applier: `apply_list` multiplies a flat buffer by the gain at each pixel's own `y / h`,
    /// `x / w`, which on an 8 × 4 image cover the rows 0, 0.25, 0.5, 0.75 and the columns 0, 0.125, … 0.875: before the
    /// first point, on points and past the last. The map's two planes land on the image's planes 1 and 2 (the area's
    /// `plane` and `planes`), plane 0 is not touched.
    #[test]
    fn a_gain_map_over_an_image_holds_its_edge_gain() {
        let (w, h, cpp) = (8usize, 4usize, 3usize);
        let area = Area { top: 0, left: 0, bottom: h as u32, right: w as u32, plane: 1, planes: 2, row_pitch: 1, col_pitch: 1 };
        let mut buf = vec![1.0f32; w * h * cpp];
        apply_list(&[edge_grid_op(area)], &mut buf, w, h, cpp, None, 1.0);
        for y in 0..h {
            for x in 0..w {
                assert_eq!(buf[(y * w + x) * cpp], 1.0, "plane 0 at {x},{y} is outside the area");
                for p in 0..2 {
                    let want = edge_grid_expected(y as f64 / h as f64, x as f64 / w as f64, p);
                    let got = f64::from(buf[(y * w + x) * cpp + 1 + p]);
                    assert!((got - want).abs() < 1e-5, "{x},{y} map plane {p}: {got} vs {want}");
                }
            }
        }
    }

    /// A spacing of 0 or less puts every position on the first point (the grid cannot be walked): what the code does
    /// today, pinned so a change of it is seen.
    #[test]
    fn a_gain_map_without_a_spacing_reads_its_first_point() {
        let gains = edge_grid_gains();
        for spacing in [[0.0, 0.0], [-0.25, -0.25]] {
            let grid = GainGrid::new(2, 3, spacing, [0.25, 0.25], 2, &gains).unwrap();
            for (rv, rh) in [(0.0, 0.0), (0.4, 0.6), (3.0, 3.0)] {
                assert_eq!(grid.at(rv, rh, 0), gains[0], "spacing {spacing:?} at ({rv}, {rh})");
                assert_eq!(grid.at(rv, rh, 1), gains[1], "spacing {spacing:?} at ({rv}, {rh})");
            }
        }
    }

    /// A `w × h` buffer of `cpp` interleaved planes whose sample is `100 + x² + 3y² + 1000·plane`: no two neighbours
    /// alike, and (being quadratic) no neighbourhood's mean equals its centre, so the mean of a different set of
    /// neighbours is a different number.
    fn bad_pixel_image(w: usize, h: usize, cpp: usize) -> Vec<f32> {
        (0..w * h * cpp).map(|i| bad_pixel_value(i / cpp % w, i / cpp / w, i % cpp)).collect()
    }

    fn bad_pixel_value(x: usize, y: usize, plane: usize) -> f32 {
        (100 + x * x + 3 * y * y + 1000 * plane) as f32
    }

    /// The mean of the plane's samples at `at` (pixel `(x, y)` pairs): what a repair from exactly those neighbours gives.
    fn mean_of(at: &[(usize, usize)], plane: usize) -> f32 {
        at.iter().map(|&(x, y)| bad_pixel_value(x, y, plane)).sum::<f32>() / at.len() as f32
    }

    /// The pixels of `buf` that differ from the untouched `bad_pixel_image`, as `(x, y, plane)`.
    fn changed_samples(buf: &[f32], w: usize, h: usize, cpp: usize) -> Vec<(usize, usize, usize)> {
        let was = bad_pixel_image(w, h, cpp);
        (0..w * h * cpp).filter(|&i| buf[i] != was[i]).map(|i| (i / cpp % w, i / cpp / w, i % cpp)).collect()
    }

    fn near(got: f32, want: f32) -> bool {
        (got - want).abs() <= want.abs() * 1e-6 + 1e-6
    }

    /// A point of `FixBadPixelsList` is `(row, column)`; on a 2 × 2 CFA its repair reads the same-colour sites two
    /// away, not the adjacent ones. An image that is not square and a point whose row and column differ, so a swapped
    /// pair is another pixel (and `(3, 4)` is not `(4, 3)`); neighbours on every side, all inside the image.
    #[test]
    fn a_bad_pixel_point_is_row_then_column_and_a_bayer_repair_reads_two_away() {
        let (w, h) = (10usize, 8usize);
        let cfa = Cfa::bayer("RGGB").unwrap();
        let mut buf = bad_pixel_image(w, h, 1);
        let op = Opcode::FixBadPixelsList { bayer_phase: 0, points: vec![(3, 4)], rects: vec![], header: Default::default() };
        apply_list(&[op], &mut buf, w, h, 1, Some(&cfa), 1.0);
        // row 3, column 4: the pixel at x = 4, y = 3, from the eight sites two away
        let two_away = [(2, 3), (6, 3), (4, 1), (4, 5), (2, 1), (6, 5), (2, 5), (6, 1)];
        let adjacent = [(3, 3), (5, 3), (4, 2), (4, 4), (3, 2), (5, 4), (3, 4), (5, 2)];
        assert_ne!(mean_of(&two_away, 0), mean_of(&adjacent, 0), "the two readings are different numbers");
        assert!(near(buf[3 * w + 4], mean_of(&two_away, 0)), "{} vs {}", buf[3 * w + 4], mean_of(&two_away, 0));
        assert_eq!(changed_samples(&buf, w, h, 1), vec![(4, 3, 0)], "that pixel and no other (not x = 3, y = 4)");
    }

    /// A repair reads only what is inside the image and not itself listed: at a corner, three neighbours; with the
    /// neighbour two columns away also listed, it is left out (and that one is repaired from its own others); a pixel
    /// whose every neighbour is outside the image or listed is not changed.
    #[test]
    fn a_bad_pixel_repair_skips_neighbours_outside_the_image_and_those_listed() {
        let (w, h) = (10usize, 8usize);
        let cfa = Cfa::bayer("RGGB").unwrap();
        let list = |points: Vec<(u32, u32)>| Opcode::FixBadPixelsList { bayer_phase: 0, points, rects: vec![], header: Default::default() };
        let run = |points: Vec<(u32, u32)>| {
            let mut buf = bad_pixel_image(w, h, 1);
            apply_list(&[list(points)], &mut buf, w, h, 1, Some(&cfa), 1.0);
            buf
        };
        // the top-left and the bottom-right corner (row, column) = (0, 0) and (7, 9)
        let buf = run(vec![(0, 0), (7, 9)]);
        assert!(near(buf[0], mean_of(&[(2, 0), (0, 2), (2, 2)], 0)), "top-left corner: {}", buf[0]);
        assert!(near(buf[7 * w + 9], mean_of(&[(7, 7), (9, 5), (7, 5)], 0)), "bottom-right corner: {}", buf[7 * w + 9]);
        assert_eq!(changed_samples(&buf, w, h, 1), vec![(0, 0, 0), (9, 7, 0)]);
        // (row 0, column 0) and (row 0, column 2) both listed: neither reads the other
        let buf = run(vec![(0, 0), (0, 2)]);
        assert!(near(buf[0], mean_of(&[(0, 2), (2, 2)], 0)), "(0, 0) without the listed (2, 0): {}", buf[0]);
        assert!(near(buf[2], mean_of(&[(4, 0), (2, 2), (4, 2), (0, 2)], 0)), "(2, 0) without the listed (0, 0): {}", buf[2]);
        assert_eq!(changed_samples(&buf, w, h, 1), vec![(0, 0, 0), (2, 0, 0)]);
        // a 2 × 2 image: every neighbour two away is outside it: nothing to repair from
        let mut tiny = bad_pixel_image(2, 2, 1);
        apply_list(&[list(vec![(0, 0)])], &mut tiny, 2, 2, 1, Some(&cfa), 1.0);
        assert_eq!(tiny, bad_pixel_image(2, 2, 1), "no neighbour in the image: the pixel keeps its value");
    }

    /// The step is the longer side of a pattern that is not 2 × 2: 6 on X-Trans, and 4 on a 4 × 2 one (not the 2 of its
    /// shorter side, not the 1 of no pattern). Images that are not square, a point with every neighbour inside.
    #[test]
    fn a_bad_pixel_repair_on_other_patterns_steps_by_the_longer_side_of_the_pattern() {
        let list = |row, col| Opcode::FixBadPixelsList { bayer_phase: 0, points: vec![(row, col)], rects: vec![], header: Default::default() };
        let (w, h) = (15usize, 14usize);
        let mut buf = bad_pixel_image(w, h, 1);
        apply_list(&[list(7, 6)], &mut buf, w, h, 1, Some(&Cfa::xtrans()), 1.0);
        let six = [(0, 1), (6, 1), (12, 1), (0, 7), (12, 7), (0, 13), (6, 13), (12, 13)];
        assert!(near(buf[7 * w + 6], mean_of(&six, 0)), "X-Trans: {} vs {}", buf[7 * w + 6], mean_of(&six, 0));
        assert_eq!(changed_samples(&buf, w, h, 1), vec![(6, 7, 0)]);

        let wide = Cfa { width: 4, height: 2, pattern: vec![0, 1, 1, 2, 1, 0, 2, 1] };
        let (w, h) = (14usize, 10usize);
        let mut buf = bad_pixel_image(w, h, 1);
        apply_list(&[list(4, 5)], &mut buf, w, h, 1, Some(&wide), 1.0);
        let four = [(1, 0), (5, 0), (9, 0), (1, 4), (9, 4), (1, 8), (5, 8), (9, 8)];
        assert!(near(buf[4 * w + 5], mean_of(&four, 0)), "4 x 2 pattern: {} vs {}", buf[4 * w + 5], mean_of(&four, 0));
        assert_eq!(changed_samples(&buf, w, h, 1), vec![(5, 4, 0)]);
    }

    /// With no pattern (a three-plane image: list 3) the step is 1 and each plane is repaired from its own samples.
    #[test]
    fn a_bad_pixel_repair_without_a_pattern_reads_the_adjacent_samples_of_each_plane() {
        let (w, h, cpp) = (7usize, 5usize, 3usize);
        let mut buf = bad_pixel_image(w, h, cpp);
        let op = Opcode::FixBadPixelsList { bayer_phase: 0, points: vec![(2, 3)], rects: vec![], header: Default::default() };
        apply_list(&[op], &mut buf, w, h, cpp, None, 1.0);
        // row 2, column 3: the pixel at x = 3, y = 2 and its eight neighbours
        let adjacent = [(2, 1), (3, 1), (4, 1), (2, 2), (4, 2), (2, 3), (3, 3), (4, 3)];
        let (cx, cy) = (3, 2);
        for p in 0..cpp {
            let got = buf[(cy * w + cx) * cpp + p];
            assert!(near(got, mean_of(&adjacent, p)), "plane {p}: {got} vs {}", mean_of(&adjacent, p));
        }
        assert_eq!(changed_samples(&buf, w, h, cpp), (0..cpp).map(|p| (cx, cy, p)).collect::<Vec<_>>());
    }

    /// `bayer_phase` of the two bad-pixel opcodes is read, kept and written back but not used: the repair is the same
    /// whatever it says. The specification (chapter 7) defines the phase as the CFA colour of the image's top-left pixel,
    /// which the image's own CFA already says and the repair reads: if the phase starts to matter, this fails.
    #[test]
    fn the_bayer_phase_of_a_bad_pixel_opcode_is_not_used_today() {
        let (w, h) = (10usize, 8usize);
        let cfa = Cfa::bayer("RGGB").unwrap();
        let run = |op: Opcode| {
            let mut buf = bad_pixel_image(w, h, 1);
            // the constant opcode finds its pixel by value: plant it (scale 65535: the constant as given)
            buf[3 * w + 4] = 6000.0;
            apply_list(&[op], &mut buf, w, h, 1, Some(&cfa), LIST1_INTEGER_SCALE);
            buf
        };
        let two_away = [(2, 3), (6, 3), (4, 1), (4, 5), (2, 1), (6, 5), (2, 5), (6, 1)];
        for phase in 0..4 {
            let by_list = run(Opcode::FixBadPixelsList { bayer_phase: phase, points: vec![(3, 4)], rects: vec![], header: Default::default() });
            assert!(near(by_list[3 * w + 4], mean_of(&two_away, 0)), "list, phase {phase}: {}", by_list[3 * w + 4]);
            let by_constant = run(Opcode::FixBadPixelsConstant { constant: 6000, bayer_phase: phase, header: Default::default() });
            assert!(near(by_constant[3 * w + 4], mean_of(&two_away, 0)), "constant, phase {phase}: {}", by_constant[3 * w + 4]);
        }
    }

    /// `scale` is the value of 1.0 in the buffer: an op that works on the normalised range gives, at any scale, the
    /// scale-1 result times the scale, with its input divided by it. Checked at the list 1 integer scale and at others (the
    /// float scale 1 hides a missing `* scale` or `/ scale`, so most of these are non-1).
    const SCALES: [f32; 4] = [1.0, 2.0, 255.0, LIST1_INTEGER_SCALE];

    #[test]
    fn map_table_follows_the_scale_of_the_buffer() {
        // a table whose entry i is 3 i / 2 (rounded down): every index in the buffer's range is a different entry
        let table: Vec<u16> = (0..=65535u32).map(|i| (i * 3 / 2).min(65535) as u16).collect();
        let op = Opcode::MapTable { area: whole_4x4(), table: table.clone(), header: Default::default() };
        for scale in SCALES {
            // samples at table indices 0, 1, 2, 100, 20000 and 43690 (3 i / 2 = 65535)
            let indices = [0usize, 1, 2, 100, 20000, 43690, 50000];
            let mut buf = vec![0.0f32; 16];
            for (b, &i) in buf.iter_mut().zip(&indices) {
                *b = i as f32 / 65535.0 * scale;
            }
            apply_list(std::slice::from_ref(&op), &mut buf, 4, 4, 1, None, scale);
            for (b, &i) in buf.iter().zip(&indices) {
                let want = f32::from(table[i]) / 65535.0 * scale;
                assert!((b - want).abs() <= want.abs() * 1e-5 + 1e-7, "scale {scale}, index {i}: {b} vs {want}");
            }
        }
    }

    #[test]
    fn map_polynomial_follows_the_scale_of_the_buffer() {
        // y = 0.1 + 0.5 x + x^2 on the normalised range
        let op = Opcode::MapPolynomial { area: whole_4x4(), coefficients: vec![0.1, 0.5, 1.0], header: Default::default() };
        for scale in SCALES {
            let inputs = [0.0f32, 0.1, 0.25, 0.5];
            let mut buf = vec![0.0f32; 16];
            for (b, &x) in buf.iter_mut().zip(&inputs) {
                *b = x * scale;
            }
            apply_list(std::slice::from_ref(&op), &mut buf, 4, 4, 1, None, scale);
            for (b, &x) in buf.iter().zip(&inputs) {
                let want = (0.1 + 0.5 * x as f64 + (x as f64).powi(2)) as f32 * scale;
                assert!((b - want).abs() <= want.abs() * 1e-5 + 1e-6, "scale {scale}, x {x}: {b} vs {want}");
            }
        }
    }

    /// A delta is in normalised units: `d` adds `d * scale` to the buffer. The multipliers (scales, gains) do not depend
    /// on the scale at all.
    #[test]
    fn deltas_follow_the_scale_of_the_buffer_and_multipliers_do_not() {
        let a = whole_4x4();
        let deltas = vec![0.0, 0.01, -0.02, 0.5];
        let scales = vec![1.0, 2.0, 0.5, 0.25];
        for scale in SCALES {
            let start = 0.25 * scale;
            for (op, per_row) in [
                (Opcode::DeltaPerRow { area: a, deltas: deltas.clone(), header: Default::default() }, true),
                (Opcode::DeltaPerColumn { area: a, deltas: deltas.clone(), header: Default::default() }, false),
            ] {
                let mut buf = vec![start; 16];
                apply_list(&[op], &mut buf, 4, 4, 1, None, scale);
                for (i, v) in buf.iter().enumerate() {
                    let (x, y) = (i % 4, i / 4);
                    let want = start + deltas[if per_row { y } else { x }] * scale;
                    assert!((v - want).abs() <= want.abs() * 1e-5 + 1e-6, "scale {scale} at {x},{y}: {v} vs {want}");
                }
            }
            for (op, per_row) in [
                (Opcode::ScalePerRow { area: a, scales: scales.clone(), header: Default::default() }, true),
                (Opcode::ScalePerColumn { area: a, scales: scales.clone(), header: Default::default() }, false),
            ] {
                let mut buf = vec![start; 16];
                apply_list(&[op], &mut buf, 4, 4, 1, None, scale);
                for (i, v) in buf.iter().enumerate() {
                    let (x, y) = (i % 4, i / 4);
                    let want = start * scales[if per_row { y } else { x }];
                    assert!((v - want).abs() <= want.abs() * 1e-5 + 1e-6, "scale {scale} at {x},{y}: {v} vs {want}");
                }
            }
            let gain = Opcode::GainMap {
                area: a,
                points_v: 1,
                points_h: 1,
                spacing: [1.0, 1.0],
                origin: [0.0, 0.0],
                map_planes: 1,
                gains: vec![1.5],
                header: Default::default(),
            };
            let mut buf = vec![start; 16];
            apply_list(&[gain], &mut buf, 4, 4, 1, None, scale);
            assert!(buf.iter().all(|v| (v - start * 1.5).abs() <= start * 1e-5), "scale {scale}: {buf:?}");
        }
    }

    /// The bad-pixel constant is in 16-bit counts whatever the scale: a sample equal to `constant / 65535 * scale` is
    /// the bad one (at scale 1, 65535 is a clipped 1.0; at 65535 it is the count itself).
    #[test]
    fn the_bad_pixel_constant_is_in_counts_of_65535_at_every_scale() {
        let cfa = Cfa::bayer("RGGB").unwrap();
        let op = Opcode::FixBadPixelsConstant { constant: 6000, bayer_phase: 0, header: Default::default() };
        for scale in SCALES {
            let good = 0.5 * scale;
            let bad = 6000.0 / 65535.0 * scale;
            let mut buf = vec![good; 36];
            buf[2 * 6 + 2] = bad;
            apply_list(std::slice::from_ref(&op), &mut buf, 6, 6, 1, Some(&cfa), scale);
            assert!((buf[2 * 6 + 2] - good).abs() <= good * 1e-5, "scale {scale}: the pixel at the constant is repaired: {}", buf[2 * 6 + 2]);
            // a sample at the constant read as a count of 65535 itself is not the constant, unless the scale is 65535
            if scale != LIST1_INTEGER_SCALE {
                let mut buf = vec![good; 36];
                buf[2 * 6 + 2] = 6000.0;
                apply_list(std::slice::from_ref(&op), &mut buf, 6, 6, 1, Some(&cfa), scale);
                assert_eq!(buf[2 * 6 + 2], 6000.0, "scale {scale}: not the constant");
            }
        }
    }

    #[test]
    fn map_table_raw_scale_and_bad_pixels() {
        let mut t = area([0, 0, 2, 2, 0, 1, 1, 1]);
        t.extend_from_slice(&3u32.to_be_bytes());
        for v in [0u16, 30000, 65535] {
            t.extend_from_slice(&v.to_be_bytes());
        }
        let list = parse_list(&ListWriter::new().op(7, &t).finish());
        let mut buf = vec![0.0, 1.0 / 65535.0, 2.0 / 65535.0, 0.5];
        apply_list(&list, &mut buf, 2, 2, 1, None, 1.0);
        assert_eq!(buf[0], 0.0);
        assert!((buf[1] - 30000.0 / 65535.0).abs() < 1e-7);
        assert_eq!(buf[3], 1.0);

        let mut p = vec![];
        for v in [7u32, 0] {
            p.extend_from_slice(&v.to_be_bytes());
        }
        let list = parse_list(&ListWriter::new().op(4, &p).finish());
        let cfa = Cfa::bayer("RGGB").unwrap();
        let mut img: Vec<f32> = (0..36).map(|i| 100.0 + (i % 6) as f32).collect();
        img[2 * 6 + 2] = 7.0;
        apply_list(&list, &mut img, 6, 6, 1, Some(&cfa), 65535.0);
        assert_eq!(img[2 * 6 + 2], 102.0);
    }

    /// The width of the images of the bad-pixel cap tests, and the whole rows of it that [`MAX_BAD_PIXELS`] holds (the
    /// sizes follow the constant: what is pinned is that exactly that many pixels are listed, not its value).
    const CAP_WIDTH: usize = 2048;
    const CAP_ROWS: usize = MAX_BAD_PIXELS / CAP_WIDTH;
    const _: () = assert!(CAP_ROWS * CAP_WIDTH == MAX_BAD_PIXELS && CAP_ROWS >= 3, "the cap tests need a cap of whole rows, and some of them");

    /// A mosaic equal to the bad-pixel constant, or one rectangle over the whole image, used to list every pixel as
    /// bad: w × h entries (plus a set of them), tens of GB at the decoder's size limit. The cap is [`MAX_BAD_PIXELS`]
    /// pixels, `k` whole rows of [`CAP_WIDTH`]. The image: row 0 good (500); rows 1 to `k` and 2 more rows past them bad (0), the
    /// first of them (row `k + 1`) holding 700; the last row good (900). A pixel is repaired from its neighbours that
    /// are not listed, so what each row becomes says exactly how many pixels were listed:
    /// - row 1 (listed) takes row 0's 500; rows 2 to `k - 1` (listed, every neighbour listed) are left as they are;
    /// - row `k`, the last listed row, takes the 700 of row `k + 1`, which is not listed: one pixel too few listed and the
    ///   row stays 0, one pixel too many (a pixel of row `k + 1`) and its 700 is not there to take, or changes itself;
    /// - row `k + 1` and the rows past it are not listed and are as they were.
    fn assert_bad_pixels_capped(make: impl Fn(usize, usize) -> Opcode) {
        let w = CAP_WIDTH;
        let k = CAP_ROWS;
        let h = k + 5;
        let mut buf = vec![0.0f32; w * h];
        buf[..w].fill(500.0);
        buf[(k + 1) * w..(k + 2) * w].fill(700.0);
        buf[(h - 1) * w..].fill(900.0);
        apply_list(&[make(w, h)], &mut buf, w, h, 1, None, 65535.0);
        let row = |y: usize| &buf[y * w..(y + 1) * w];
        assert!(row(0).iter().all(|&v| v == 500.0));
        assert!(row(1).iter().all(|&v| v == 500.0), "row 1 (within the cap) not repaired: {:?}", &row(1)[..4]);
        assert!((2..k).all(|y| row(y).iter().all(|&v| v == 0.0)), "a row with only listed neighbours changed");
        assert!(row(k).iter().all(|&v| v == 700.0), "the last row within the cap ({k}) not repaired from the first row past it: {:?}", &row(k)[..4]);
        assert!(row(k + 1).iter().all(|&v| v == 700.0), "the first row past the cap was rewritten: {:?}", &row(k + 1)[..4]);
        assert!((k + 2..h - 1).all(|y| row(y).iter().all(|&v| v == 0.0)), "a row past the cap was rewritten");
        assert!(row(h - 1).iter().all(|&v| v == 900.0));
    }

    #[test]
    fn bad_pixels_constant_is_capped() {
        assert_bad_pixels_capped(|_, _| Opcode::FixBadPixelsConstant { constant: 0, bayer_phase: 0, header: Default::default() });
    }

    #[test]
    fn bad_pixels_list_is_capped_inside_a_rectangle() {
        // top, left, bottom, right: every row but the first and the last
        assert_bad_pixels_capped(|w, h| Opcode::FixBadPixelsList {
            bayer_phase: 0,
            points: vec![],
            rects: vec![[1, 0, h as u32 - 1, w as u32]],
            header: Default::default(),
        });
    }

    /// The points of a list are capped too: the first [`MAX_BAD_PIXELS`] of them, in list order; a row of points past them
    /// (which would be repaired from row `k + 1`) is left as it is.
    #[test]
    fn bad_pixels_list_is_capped_in_its_points() {
        assert_bad_pixels_capped(|w, h| {
            let k = CAP_ROWS;
            let mut points: Vec<(u32, u32)> = (1..=k as u32).flat_map(|r| (0..w as u32).map(move |c| (r, c))).collect();
            points.extend((k as u32 + 2..h as u32 - 1).flat_map(|r| (0..w as u32).map(move |c| (r, c))));
            Opcode::FixBadPixelsList { bayer_phase: 0, points, rects: vec![], header: Default::default() }
        });
    }

    /// The cap is shared by the points and the rectangles of one list: the points use it first.
    #[test]
    fn bad_pixels_points_and_rectangles_share_the_cap() {
        assert_bad_pixels_capped(|w, h| {
            let k = CAP_ROWS;
            let points: Vec<(u32, u32)> = (1..=k as u32 - 1).flat_map(|r| (0..w as u32).map(move |c| (r, c))).collect();
            // the rectangle supplies the last row within the cap, and then more than the cap has room for
            Opcode::FixBadPixelsList { bayer_phase: 0, points, rects: vec![[k as u32, 0, h as u32 - 1, w as u32]], header: Default::default() }
        });
    }

    /// Whether `parse_list` keeps the opcode `id` made of `params` as that opcode, not as an `Unknown`.
    fn is_accepted(op_id: u32, params: &[u8]) -> bool {
        !is_refused(op_id, params)
    }

    /// The numbers every limit of the readers is tested at, as literals: the contract (1e9 for a coefficient, 4 for an
    /// optical centre, 1 for the end of the valid radii) is what is pinned, not the constant that holds it.
    ///
    /// For each `f64` parameter limit of each opcode: the limit itself and the value just below it are accepted, the
    /// value just above is refused, and the same on the negative side where the parameter is signed.
    #[test]
    fn the_numeric_limits_of_the_opcodes_are_at_exactly_their_values() {
        let (coef, centre) = (1e9f64, 4.0f64);
        let within = |limit: f64| [limit, limit.next_down(), -limit, (-limit).next_up(), 0.0];
        let beyond = |limit: f64| [limit.next_up(), (-limit).next_down()];
        // WarpRectilinear: six coefficients per plane and the centre
        let wr = |at: usize, v: f64| {
            let mut vals = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5];
            vals[at] = v;
            let mut p = 1u32.to_be_bytes().to_vec();
            p.extend(be(&vals));
            p
        };
        for at in 0..6 {
            assert!(within(coef).iter().all(|&v| is_accepted(id::WARP_RECTILINEAR, &wr(at, v))), "WarpRectilinear value {at}");
            assert!(beyond(coef).iter().all(|&v| is_refused(id::WARP_RECTILINEAR, &wr(at, v))), "WarpRectilinear value {at}");
        }
        for at in [6, 7] {
            assert!(within(centre).iter().all(|&v| is_accepted(id::WARP_RECTILINEAR, &wr(at, v))), "WarpRectilinear centre {at}");
            assert!(beyond(centre).iter().all(|&v| is_refused(id::WARP_RECTILINEAR, &wr(at, v))), "WarpRectilinear centre {at}");
        }
        // WarpFisheye: four coefficients and the centre
        let fish = |at: usize, v: f64| {
            let mut vals = [1.0, 0.0, 0.0, 0.0, 0.5, 0.5];
            vals[at] = v;
            let mut p = 1u32.to_be_bytes().to_vec();
            p.extend(be(&vals));
            p
        };
        for (at, limit) in [(0, coef), (3, coef), (4, centre), (5, centre)] {
            assert!(within(limit).iter().all(|&v| is_accepted(id::WARP_FISHEYE, &fish(at, v))), "WarpFisheye value {at}");
            assert!(beyond(limit).iter().all(|&v| is_refused(id::WARP_FISHEYE, &fish(at, v))), "WarpFisheye value {at}");
        }
        // FixVignetteRadial: five coefficients and the centre
        let vignette = |at: usize, v: f64| {
            let mut vals = [0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5];
            vals[at] = v;
            be(&vals)
        };
        for (at, limit) in [(0, coef), (4, coef), (5, centre), (6, centre)] {
            assert!(within(limit).iter().all(|&v| is_accepted(id::FIX_VIGNETTE_RADIAL, &vignette(at, v))), "FixVignetteRadial value {at}");
            assert!(beyond(limit).iter().all(|&v| is_refused(id::FIX_VIGNETTE_RADIAL, &vignette(at, v))), "FixVignetteRadial value {at}");
        }
        // MapPolynomial: a degree-1 polynomial's two coefficients
        let poly = |at: usize, v: f64| {
            let mut vals = [0.0, 1.0];
            vals[at] = v;
            let mut p = area([0, 0, 4, 4, 0, 1, 1, 1]);
            p.extend_from_slice(&1u32.to_be_bytes());
            p.extend(be(&vals));
            p
        };
        for at in 0..2 {
            assert!(within(coef).iter().all(|&v| is_accepted(id::MAP_POLYNOMIAL, &poly(at, v))), "MapPolynomial coefficient {at}");
            assert!(beyond(coef).iter().all(|&v| is_refused(id::MAP_POLYNOMIAL, &poly(at, v))), "MapPolynomial coefficient {at}");
        }
        // WarpRectilinear2: all nineteen values of a set, the centre, and the valid radii
        let wr2 = |at: usize, v: f64| {
            let mut k = wr2_set(&[(0, 1.0)]);
            k[at] = v;
            wr2_params(&[k], [0.5, 0.5], 0)
        };
        for at in 0..17 {
            assert!(within(coef).iter().all(|&v| is_accepted(id::WARP_RECTILINEAR2, &wr2(at, v))), "WarpRectilinear2 value {at}");
            assert!(beyond(coef).iter().all(|&v| is_refused(id::WARP_RECTILINEAR2, &wr2(at, v))), "WarpRectilinear2 value {at}");
        }
        let wr2c = |at: usize, v: f64| {
            let mut c = [0.5, 0.5];
            c[at] = v;
            wr2_params(&[wr2_set(&[(0, 1.0)])], c, 0)
        };
        for at in 0..2 {
            assert!(within(centre).iter().all(|&v| is_accepted(id::WARP_RECTILINEAR2, &wr2c(at, v))), "WarpRectilinear2 centre {at}");
            assert!(beyond(centre).iter().all(|&v| is_refused(id::WARP_RECTILINEAR2, &wr2c(at, v))), "WarpRectilinear2 centre {at}");
        }
        // valid radii: 0 <= min < max <= 1
        let radii = |min: f64, max: f64| {
            let mut k = wr2_set(&[(0, 1.0)]);
            (k[17], k[18]) = (min, max);
            wr2_params(&[k], [0.5, 0.5], 0)
        };
        assert!(is_accepted(id::WARP_RECTILINEAR2, &radii(0.0, 1.0)), "the widest range");
        assert!(is_accepted(id::WARP_RECTILINEAR2, &radii(-0.0, 1.0)), "a negative zero is zero");
        assert!(is_accepted(id::WARP_RECTILINEAR2, &radii(0.0, 1.0f64.next_down())));
        assert!(is_accepted(id::WARP_RECTILINEAR2, &radii(1.0f64.next_down(), 1.0)), "min just below max");
        assert!(is_accepted(id::WARP_RECTILINEAR2, &radii(0.0, f64::MIN_POSITIVE)), "max just above min");
        assert!(is_refused(id::WARP_RECTILINEAR2, &radii(0.0, 1.0f64.next_up())), "max past 1");
        assert!(is_refused(id::WARP_RECTILINEAR2, &radii((-0.0f64).next_down(), 1.0)), "min below 0");
        assert!(is_refused(id::WARP_RECTILINEAR2, &radii(0.5, 0.5)), "min = max");
        assert!(is_refused(id::WARP_RECTILINEAR2, &radii(0.5, 0.5f64.next_down())), "min above max");
        assert!(is_refused(id::WARP_RECTILINEAR2, &radii(0.0, 0.0)), "an empty range");
        // reciprocalRadial is any non-zero LONG
        for (value, on) in [(0u32, false), (1, true), (2, true), (u32::MAX, true)] {
            let p = wr2_params(&[wr2_set(&[(0, 1.0)])], [0.5, 0.5], value);
            assert!(matches!(parsed(id::WARP_RECTILINEAR2, &p), Opcode::WarpRectilinear2 { reciprocal, .. } if reciprocal == on), "{value}");
        }
        // the f32 limit of gains, deltas and scales (1e6)
        for bad in [1.0e6f32.next_up(), (-1.0e6f32).next_down()] {
            assert!(is_refused(id::GAIN_MAP, &gain_map_bytes(&[1.0, bad, 1.0, 1.0])), "{bad}");
            assert!(is_refused(id::DELTA_PER_ROW, &per_line_bytes(&[bad])), "{bad}");
        }
        for good in [1.0e6f32, 1.0e6f32.next_down(), -1.0e6, (-1.0e6f32).next_up(), 0.0] {
            assert!(is_accepted(id::GAIN_MAP, &gain_map_bytes(&[1.0, good, 1.0, 1.0])), "{good}");
            assert!(is_accepted(id::SCALE_PER_COLUMN, &per_line_bytes(&[good])), "{good}");
        }
    }

    /// The count limits of the readers: the most planes of a warp (4), table entries (65536), the degree of a
    /// polynomial (8) and the opcodes of a list (4096), each at the limit (accepted), just under it and just over it
    /// (refused, with the data that count needs so the count is the only thing wrong).
    #[test]
    fn the_count_limits_of_the_opcodes_are_at_exactly_their_values() {
        // warps: 0 and 5 planes are refused, 1 to 4 accepted, in each of the three warp opcodes
        for n in 0..=6usize {
            let want = (1..=4).contains(&n);
            let mut wr1 = (n as u32).to_be_bytes().to_vec();
            wr1.extend(be(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0].repeat(n)));
            wr1.extend(be(&[0.5, 0.5]));
            let mut fish = (n as u32).to_be_bytes().to_vec();
            fish.extend(be(&[1.0, 0.0, 0.0, 0.0].repeat(n)));
            fish.extend(be(&[0.5, 0.5]));
            let sets = vec![wr2_set(&[(0, 1.0)]); n];
            for (op_id, p) in [(id::WARP_RECTILINEAR, wr1), (id::WARP_FISHEYE, fish), (id::WARP_RECTILINEAR2, wr2_params(&sets, [0.5, 0.5], 0))] {
                assert_eq!(is_accepted(op_id, &p), want, "{n} planes of opcode {op_id}");
            }
        }
        // a table: 65535, 65536 entries accepted, 65537 refused, none refused
        for (n, want) in [(0usize, false), (1, true), (65535, true), (65536, true), (65537, false)] {
            let mut p = area([0, 0, 4, 4, 0, 1, 1, 1]);
            p.extend_from_slice(&(n as u32).to_be_bytes());
            p.extend(std::iter::repeat_n(0u8, 2 * n));
            assert_eq!(is_accepted(id::MAP_TABLE, &p), want, "{n} table entries");
        }
        // a polynomial of degree 0 to 8 is accepted, 9 and past refused (its coefficients are all there)
        for (deg, want) in [(0usize, true), (1, true), (7, true), (8, true), (9, false), (10, false)] {
            let mut p = area([0, 0, 4, 4, 0, 1, 1, 1]);
            p.extend_from_slice(&(deg as u32).to_be_bytes());
            p.extend(be(&vec![0.5; deg + 1]));
            assert_eq!(is_accepted(id::MAP_POLYNOMIAL, &p), want, "degree {deg}");
        }
        // a list: 4095, 4096 read whole; 4097 read to 4096 with the last one counted as unread
        for (declared, read, unread) in [(4095usize, 4095usize, 0usize), (4096, 4096, 0), (4097, 4096, 1), (4100, 4096, 4)] {
            let mut w = ListWriter::new();
            for i in 0..declared {
                w.op(1000 + i as u32, &[]);
            }
            let (list, left) = parse_list_report(&w.finish());
            assert_eq!((list.len(), left), (read, unread), "{declared} declared");
            assert!(declared <= 4096 || list.last().map(Opcode::id) == Some(1000 + 4095), "the first {read} are the ones read");
        }
        // a list that declares more than it holds
        let mut short = ListWriter::new().op(1000, &[]).finish();
        short[..4].copy_from_slice(&4097u32.to_be_bytes());
        assert_eq!(parse_list_report(&short).1, 4096);
    }

    #[test]
    fn vignette_and_warp_identity() {
        let mut img = Rgb32f::from_fn(9, 7, |x, y| [x as f32 / 9.0, y as f32 / 7.0, 0.5]);
        let orig = img.clone();
        let mut p = be(&[0.0; 5]);
        p.extend(be(&[0.5, 0.5]));
        let mut warp = 1u32.to_be_bytes().to_vec();
        warp.extend(be(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5]));
        let list = parse_list(&ListWriter::new().op(3, &p).op(1, &warp).finish());
        assert_eq!(list.len(), 2);
        apply_list3(&list, &mut img).unwrap();
        for (a, b) in img.data.iter().zip(&orig.data) {
            for c in 0..3 {
                assert!((a[c] - b[c]).abs() < 1e-5);
            }
        }
        // positive k0 brightens the corners more than the centre
        let mut p = be(&[1.0, 0.0, 0.0, 0.0, 0.0]);
        p.extend(be(&[0.5, 0.5]));
        let list = parse_list(&ListWriter::new().op(3, &p).finish());
        let mut flat = Rgb32f::filled(9, 9, [0.5; 3]);
        apply_list3(&list, &mut flat).unwrap();
        assert!(flat.get(0, 0)[0] > 0.85 && (flat.get(4, 4)[0] - 0.5).abs() < 0.01, "{:?}", flat.get(0, 0));
    }

    #[test]
    fn warp_barrel_moves_pixels_outward() {
        let img = Rgb32f::from_fn(31, 31, |x, y| if x == 24 && y == 15 { [1.0; 3] } else { [0.0; 3] });
        // source radius = r (1 + k r²) with k < 0 → content moves outward
        let out = warp_rectilinear(&img, &[[1.0, -0.6, 0.0, 0.0, 0.0, 0.0]], [0.5, 0.5]).unwrap();
        let (bx, _) = (0..31).map(|x| (x, out.get(x, 15)[0])).fold((0, 0.0), |a, b| if b.1 > a.1 { b } else { a });
        assert!(bx >= 25, "{bx}");
    }

    /// One opcode of every kind (all fourteen ids, and an unrecognised one), each well formed.
    fn one_of_each() -> Vec<Opcode> {
        let a = Area { top: 1, left: 2, bottom: 30, right: 40, plane: 0, planes: 3, row_pitch: 1, col_pitch: 2 };
        vec![
            Opcode::WarpRectilinear { planes: vec![[1.0, 0.01, -0.002, 0.0, 1e-4, -2e-4]; 3], center: [0.5, 0.49], header: Default::default() },
            Opcode::WarpFisheye { planes: vec![[1.0, 0.1, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() },
            Opcode::FixVignetteRadial { k: [0.1, 0.2, 0.0, 0.0, 0.0], center: [0.5, 0.5], header: Default::default() },
            Opcode::FixBadPixelsConstant { constant: 0, bayer_phase: 1, header: Default::default() },
            Opcode::FixBadPixelsList { bayer_phase: 0, points: vec![(3, 4)], rects: vec![[1, 1, 2, 2]], header: Default::default() },
            Opcode::TrimBounds { top: 1, left: 1, bottom: 9, right: 9, header: Default::default() },
            Opcode::MapTable { area: a, table: vec![0, 100, 65535], header: Default::default() },
            Opcode::MapPolynomial { area: a, coefficients: vec![0.0, 1.0, -0.1], header: Default::default() },
            Opcode::GainMap {
                area: a,
                points_v: 2,
                points_h: 1,
                spacing: [1.0, 1.0],
                origin: [0.0, 0.0],
                map_planes: 1,
                gains: vec![1.0, 1.5],
                header: Default::default(),
            },
            Opcode::DeltaPerRow { area: a, deltas: vec![0.1, 0.2], header: Default::default() },
            Opcode::DeltaPerColumn { area: a, deltas: vec![0.3], header: Default::default() },
            Opcode::ScalePerRow { area: a, scales: vec![1.1], header: Default::default() },
            Opcode::ScalePerColumn { area: a, scales: vec![0.9, 1.0], header: Default::default() },
            Opcode::WarpRectilinear2 {
                planes: vec![wr2_set(&[(0, 0.5), (3, 0.1)]), wr2_set(&[(0, 0.25)])],
                center: [0.5, 0.49],
                reciprocal: true,
                header: OpcodeHeader::OPTIONAL,
            },
            Opcode::Unknown { id: 77, params: vec![1, 2, 3], header: OpcodeHeader::OPTIONAL },
        ]
    }

    #[test]
    fn write_parse_roundtrip() {
        let list = one_of_each();
        assert_eq!(parse_list(&write_list(&list)), list);
    }

    /// The version words and flag words a header can carry in these tests: the native versions (the stored `None`), the
    /// neighbours of 1.6 and 1.7, a version from a later specification, one with patch bits, zero and the largest word;
    /// flags with bit 0, bit 1, both, one past them, the top bit alone and with them, and all bits.
    const VERSIONS: [u32; 10] = [0x0103_0000, 0x0105_0000, 0x0106_0000, 0x0107_0000, 0x0108_0000, 0x0200_0000, 0x0103_0001, 0, u32::MAX, 0x0106_ffff];
    const FLAGS: [u32; 9] = [0, 1, 2, 3, 4, 0x8000_0000, 0x8000_0001, 0x8000_0003, u32::MAX];

    /// Every kind of opcode, with every combination of the flag bits and a header version above 1.7, below 1.3 and past
    /// anything, is read back with the header words it was written with, and the words are the ones in the list's bytes:
    /// the version word at bytes 8..12 and the flags at 12..16 of the opcode's frame, whatever the variant.
    #[test]
    fn every_opcode_keeps_its_version_word_and_flags_through_write_and_parse() {
        for op in one_of_each() {
            for version in VERSIONS {
                for flags in FLAGS {
                    let op = op.clone().with_header(OpcodeHeader::read(op.id(), version, flags));
                    let bytes = write_list(std::slice::from_ref(&op));
                    let what = format!("id {} version {version:#x} flags {flags:#x}", op.id());
                    assert_eq!(bytes.get(8..12), Some(&version.to_be_bytes()[..]), "{what}: version word in the bytes");
                    assert_eq!(bytes.get(12..16), Some(&flags.to_be_bytes()[..]), "{what}: flags in the bytes");
                    let (read, unread) = parse_list_report(&bytes);
                    assert_eq!((read.as_slice(), unread), (std::slice::from_ref(&op), 0), "{what}");
                    assert_eq!(read[0].version_word(), version, "{what}");
                    assert_eq!(read[0].is_optional(), flags & 1 != 0, "{what}");
                    // and a second write is the same bytes
                    assert_eq!(write_list(&read), bytes, "{what}");
                }
            }
        }
    }

    /// An opcode the app builds has the header of an opcode it writes (the version its id was defined in, no flags), and a
    /// header read from a file whose version is that one is the same header: where "the native version" ends is contract
    /// (1.6 is the version of id 14 only, 1.3 of every other id).
    #[test]
    fn the_native_header_is_the_one_an_opcode_the_app_builds_has() {
        for op in one_of_each() {
            assert_eq!(*op.clone().with_header(OpcodeHeader::REQUIRED).header(), OpcodeHeader::default());
            let native: u32 = if op.id() == 14 { 0x0106_0000 } else { 0x0103_0000 };
            let other: u32 = if op.id() == 14 { 0x0103_0000 } else { 0x0106_0000 };
            assert_eq!(OpcodeHeader::read(op.id(), native, 0), OpcodeHeader::REQUIRED, "id {}", op.id());
            assert_ne!(OpcodeHeader::read(op.id(), other, 0), OpcodeHeader::REQUIRED, "id {}: another version is the file's statement", op.id());
            assert_ne!(OpcodeHeader::read(op.id(), native + 1, 0), OpcodeHeader::REQUIRED, "id {}: one past the native word", op.id());
            assert_ne!(OpcodeHeader::read(op.id(), native - 1, 0), OpcodeHeader::REQUIRED, "id {}: one below the native word", op.id());
            assert_eq!(op.clone().with_header(OpcodeHeader::read(op.id(), native, 0)).version_word(), native);
        }
        assert_eq!(OpcodeHeader::OPTIONAL.flags(), 1);
        assert_eq!(OpcodeHeader::read(14, 0x0106_0000, 1), OpcodeHeader::OPTIONAL);
    }

    /// A parsed list of hostile header words never panics and never changes what the opcode does: a known opcode with a
    /// version word from a later specification, or flags with every bit set, is read as the opcode it is (the reader does
    /// not refuse a known id for its version word), and a blob cut inside a header reads as the opcodes before it.
    #[test]
    fn hostile_header_words_are_kept_and_never_panic() {
        let delta = ListWriter::new().op_headed(id::DELTA_PER_ROW, u32::MAX, u32::MAX, &per_line_bytes(&[1.0])).finish();
        let (read, unread) = parse_list_report(&delta);
        assert_eq!(unread, 0);
        assert!(matches!(read[..], [Opcode::DeltaPerRow { .. }]), "{read:?}");
        assert_eq!((read[0].version_word(), read[0].header().flags()), (u32::MAX, u32::MAX));
        assert_eq!(write_list(&read), delta);
        for cut in 0..delta.len() {
            let (read, unread) = parse_list_report(&delta[..cut]);
            assert!(read.is_empty() && unread == usize::from(cut >= 4), "cut at {cut}: {read:?}, {unread}");
        }
        // the optional bit is the least significant one only: flags 2 and the top bit alone are required opcodes
        assert!(
            [2u32, 0x8000_0000, 0xffff_fffe]
                .iter()
                .all(|&f| !Opcode::Unknown { id: 9, params: vec![], header: OpcodeHeader::with_flags(f) }.is_optional())
        );
        assert!(
            [1u32, 3, 0x8000_0001, u32::MAX]
                .iter()
                .all(|&f| Opcode::Unknown { id: 9, params: vec![], header: OpcodeHeader::with_flags(f) }.is_optional())
        );
    }

    /// An opcode re-expressed for a crop or for a binned image keeps the header it had (the version of its id is the same
    /// id, and the flags are the file's), for every opcode `cropped` and `binned` can re-express: the lens corrections, a
    /// gain map, a table and a polynomial.
    #[test]
    fn re_expressed_opcodes_keep_their_header() {
        let (w, h) = (90usize, 64usize);
        let all = Area { top: 0, left: 0, bottom: h as u32, right: w as u32, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 };
        let mut wr2 = wr2_set(&[(0, 1.0), (1, 0.01)]);
        (wr2[17], wr2[18]) = (0.0, 1.0);
        let header = |id| OpcodeHeader::read(id, 0x0108_0000, 0x8000_0003);
        let ops = [
            Opcode::WarpRectilinear { planes: vec![[1.0, 0.01, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: header(id::WARP_RECTILINEAR) },
            Opcode::WarpRectilinear2 { planes: vec![wr2], center: [0.5, 0.5], reciprocal: false, header: header(id::WARP_RECTILINEAR2) },
            Opcode::FixVignetteRadial { k: [0.1, 0.0, 0.0, 0.0, 0.0], center: [0.5, 0.5], header: header(id::FIX_VIGNETTE_RADIAL) },
            Opcode::GainMap {
                area: all,
                points_v: 2,
                points_h: 2,
                spacing: [1.0, 1.0],
                origin: [0.0, 0.0],
                map_planes: 1,
                gains: vec![1.0; 4],
                header: header(id::GAIN_MAP),
            },
            Opcode::MapTable { area: all, table: vec![0, 1, 2], header: header(id::MAP_TABLE) },
            Opcode::MapPolynomial { area: all, coefficients: vec![0.0, 1.0], header: header(id::MAP_POLYNOMIAL) },
        ];
        for op in &ops {
            assert_ne!(*op.header(), OpcodeHeader::default());
            let binned = op.binned(2, w, h).unwrap_or_else(|| panic!("{op:?} binned"));
            assert_eq!(binned.header(), op.header(), "binned {op:?}");
            if op.is_lens_correction() {
                let cropped = op.cropped(w, h, crate::Rect::new(10, 8, 60, 40)).unwrap_or_else(|| panic!("{op:?} cropped"));
                assert_eq!(cropped.header(), op.header(), "cropped {op:?}");
            }
        }
    }

    /// The backward version a list asks of a reader (DNG 1.7.1.0, Compatibility Issues 7 and 16): the highest version word of
    /// the opcodes not marked optional, never below the version their id was defined in; an optional opcode asks for none.
    #[test]
    fn the_required_version_of_a_list_is_the_highest_of_its_required_opcodes() {
        let unknown = |version: u32, flags: u32| Opcode::Unknown { id: 0x7000, params: vec![], header: OpcodeHeader::read(0x7000, version, flags) };
        let wr2 = |version: u32, flags: u32| Opcode::WarpRectilinear2 {
            planes: vec![wr2_set(&[(0, 1.0)])],
            center: [0.5, 0.5],
            reciprocal: false,
            header: OpcodeHeader::read(14, version, flags),
        };
        assert_eq!(required_dng_version(&[]), None);
        assert_eq!(required_dng_version(&[unknown(0x0109_0000, 1)]), None, "only an optional opcode");
        assert_eq!(required_dng_version(&[unknown(0x0109_0000, 3)]), None, "optional with the preview bit as well");
        assert_eq!(required_dng_version(&[unknown(0x0105_0000, 0)]), Some((1, 5)));
        assert_eq!(required_dng_version(&[unknown(0x0105_0000, 2)]), Some((1, 5)), "the preview bit alone is not the optional bit");
        assert_eq!(required_dng_version(&[unknown(0x0105_0000, 0), unknown(0x0107_0000, 1)]), Some((1, 5)), "the optional one is left out");
        assert_eq!(required_dng_version(&[unknown(0x0105_0000, 0), unknown(0x0107_0000, 0)]), Some((1, 7)));
        assert_eq!(required_dng_version(&[unknown(0, 0)]), Some((1, 3)), "never below the 1.3 set");
        assert_eq!(required_dng_version(&[wr2(0x0106_0000, 0)]), Some((1, 6)));
        assert_eq!(required_dng_version(&[wr2(0x0106_0000, 1)]), None, "an optional WarpRectilinear2 asks for nothing");
        assert_eq!(required_dng_version(&[wr2(0x0103_0000, 0)]), Some((1, 6)), "id 14 is a 1.6 opcode whatever its header says");
        assert_eq!(required_dng_version(&[wr2(0x0106_0000, 1), wr2(0x0106_0000, 0)]), Some((1, 6)));
        assert_eq!(required_dng_version(&[unknown(u32::MAX, 0)]), Some((255, 255)), "any word fits the two bytes");
    }

    /// The DNG 1.6 skip rule follows the optional bit (bit 0) of the `WarpRectilinear2` and nothing else of its flags, and
    /// only a `WarpRectilinear2` the reader understood starts it.
    #[test]
    fn the_skip_rule_follows_the_optional_bit_of_a_warp_rectilinear2() {
        let wr = Opcode::WarpRectilinear { planes: vec![[1.0, 0.0, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() };
        let wr2 = |flags: u32| Opcode::WarpRectilinear2 {
            planes: vec![wr2_set(&[(0, 1.0)])],
            center: [0.5, 0.5],
            reciprocal: false,
            header: OpcodeHeader::with_flags(flags),
        };
        for (flags, skips) in [(0u32, false), (1, true), (2, false), (3, true), (0x8000_0000, false), (0x8000_0001, true), (u32::MAX, true)] {
            let list = [wr2(flags), wr.clone()];
            assert_eq!(applied_ops(&list).count(), if skips { 1 } else { 2 }, "flags {flags:#x}");
        }
        let refused_optional = Opcode::Unknown { id: id::WARP_RECTILINEAR2, params: vec![], header: OpcodeHeader::OPTIONAL };
        assert_eq!(applied_ops(&[refused_optional, wr.clone()]).count(), 2, "a refused WarpRectilinear2 starts no skip");
    }

    /// The id a variant reports is the one the writer puts in its header and the one the reader maps back to the same
    /// variant: all fourteen ids are used once each, the classifier knows each, and the writer's version header agrees.
    #[test]
    fn every_variant_has_its_own_id_through_the_writer_and_the_reader() {
        let list = one_of_each();
        let mut ids: Vec<u32> = list.iter().map(Opcode::id).collect();
        assert_eq!(ids.pop(), Some(77), "the unrecognised one keeps its own id");
        ids.sort_unstable();
        assert_eq!(ids, (id::WARP_RECTILINEAR..=id::WARP_RECTILINEAR2).collect::<Vec<_>>(), "every id once");
        assert!(ids.iter().all(|&i| id::is_known(i)) && !id::is_known(0) && !id::is_known(15) && !id::is_known(77));
        for op in &list {
            let bytes = write_list(std::slice::from_ref(op));
            assert_eq!(bytes.get(4..8), Some(&op.id().to_be_bytes()[..]), "{op:?}");
            // (the numbers of the specification: DNG 1.3 defined ids 1 to 13, DNG 1.6 id 14; an id this reader does not know
            // is written as it was read, 1.3 here)
            let version: u32 = if op.id() == 14 { 0x0106_0000 } else { 0x0103_0000 };
            assert_eq!(bytes.get(8..12), Some(&version.to_be_bytes()[..]), "{op:?}");
            assert_eq!(parse_list(&bytes).first().map(Opcode::id), Some(op.id()));
        }
        // (the list's `WarpRectilinear2` is optional: a reader may skip it, so it asks for nothing)
        assert_eq!(required_dng_version(&list), Some((1, 3)));
        assert_eq!(required_dng_version(&list[..2]), Some((1, 3)));
        assert_eq!(required_dng_version(&[]), None);
    }

    /// What the appliers skip is what the classifier says they skip: exactly the applied opcodes change a buffer.
    #[test]
    fn the_classifier_says_which_opcodes_the_appliers_run() {
        let by_id: Vec<(u32, Disposition)> = one_of_each().iter().map(|op| (op.id(), op.disposition())).collect();
        for (i, d) in by_id {
            let want = match i {
                id::WARP_FISHEYE | id::TRIM_BOUNDS => Disposition::NotImplemented,
                77 => Disposition::Unrecognised,
                _ => Disposition::Applied,
            };
            assert_eq!(d, want, "id {i}");
        }
        // a known id read as Unknown is a refused opcode, not an unrecognised one
        assert_eq!(Opcode::Unknown { id: id::GAIN_MAP, params: vec![], header: Default::default() }.disposition(), Disposition::Malformed);
        assert_eq!(Opcode::Unknown { id: 15, params: vec![], header: Default::default() }.disposition(), Disposition::Unrecognised);
        // the cost accounting charges a skipped opcode nothing and the others (but the list-3 warps) something
        for op in one_of_each() {
            let cost = op_cost(&op, 16, 16, 1);
            assert_eq!(cost == 0, !op.is_applied() || op.is_lens_correction() && !matches!(op, Opcode::FixVignetteRadial { .. }), "{op:?}: {cost}");
        }
    }

    #[test]
    fn truncated_lists_do_not_panic() {
        let mut gm = area([0, 0, 3, 4, 0, 1, 1, 1]);
        gm.extend_from_slice(&[0xff; 64]);
        let blob = ListWriter::new().op(9, &gm).op(5, &[0xff; 12]).op(1, &[0, 0, 0, 9]).finish();
        for n in 0..blob.len() {
            let l = parse_list(&blob[..n]);
            let mut buf = vec![0.5f32; 12];
            apply_list(&l, &mut buf, 4, 3, 1, None, 1.0);
        }
    }

    /// `WarpRectilinear2` parameter bytes (spec 1.6.0.0: N, then per set kr0..kr14, kt0, kt1, min/max valid radius,
    /// then the centre and `reciprocalRadial`).
    fn wr2_params(sets: &[[f64; WR2_LEN]], center: [f64; 2], reciprocal: u32) -> Vec<u8> {
        let mut p = (sets.len() as u32).to_be_bytes().to_vec();
        for s in sets {
            p.extend(be(s));
        }
        p.extend(be(&center));
        p.extend_from_slice(&reciprocal.to_be_bytes());
        p
    }

    fn wr2_set(kr: &[(usize, f64)]) -> [f64; WR2_LEN] {
        let mut k = [0.0; WR2_LEN];
        for &(i, v) in kr {
            k[i] = v;
        }
        k[18] = 1.0;
        k
    }

    #[test]
    fn warp_rectilinear2_parses_the_spec_layout() {
        let mut k = wr2_set(&[(0, 1.0), (1, 0.25), (14, -2.0)]);
        k[15] = 0.001;
        k[16] = -0.002;
        k[17] = 0.1;
        k[18] = 0.9;
        let blob = ListWriter::new().op(14, &wr2_params(&[k, wr2_set(&[(0, 1.0)])], [0.5, 0.25], 1)).finish();
        let list = parse_list(&blob);
        assert_eq!(
            list,
            vec![Opcode::WarpRectilinear2 {
                planes: vec![k, wr2_set(&[(0, 1.0)])],
                center: [0.5, 0.25],
                reciprocal: true,
                header: Default::default()
            }]
        );
        assert!(list[0].is_applied() && list[0].is_lens_correction());
        // written back as opcode 14, version 1.6.0.0, optional flag kept
        let again = vec![Opcode::WarpRectilinear2 { planes: vec![k], center: [0.5, 0.5], reciprocal: false, header: OpcodeHeader::OPTIONAL }];
        let bytes = write_list(&again);
        assert_eq!(bytes.get(4..8), Some(&14u32.to_be_bytes()[..]));
        assert_eq!(bytes.get(8..12), Some(&0x0106_0000u32.to_be_bytes()[..]));
        assert_eq!(parse_list(&bytes), again);
    }

    #[test]
    fn warp_rectilinear2_identity_leaves_the_image() {
        let img = Rgb32f::from_fn(21, 15, |x, y| [x as f32 / 21.0, y as f32 / 15.0, 0.25]);
        for reciprocal in [false, true] {
            let mut i = img.clone();
            let p = wr2_params(&[wr2_set(&[(0, 1.0)])], [0.5, 0.5], reciprocal as u32);
            apply_list3(&parse_list(&ListWriter::new().op(14, &p).finish()), &mut i).unwrap();
            for (a, b) in i.data.iter().zip(&img.data) {
                for c in 0..3 {
                    assert!((a[c] - b[c]).abs() < 1e-5, "{a:?} {b:?}");
                }
            }
        }
    }

    #[test]
    fn warp_rectilinear2_matches_warp_rectilinear_on_even_terms() {
        // kr0 + kr2 r^2 + kr4 r^4 is WarpRectilinear's kr0 + kr1 r^2 + kr2 r^4
        let img = Rgb32f::from_fn(31, 31, |x, y| [(x * 7 % 13) as f32 / 13.0, (y * 5 % 11) as f32 / 11.0, ((x + y) % 4) as f32 / 4.0]);
        let a = warp_rectilinear(&img, &[[1.0, -0.3, 0.1, 0.0, 0.01, -0.02]], [0.5, 0.5]).unwrap();
        let mut k = wr2_set(&[(0, 1.0), (2, -0.3), (4, 0.1)]);
        k[15] = 0.01;
        k[16] = -0.02;
        let b = warp_rectilinear2(&img, &[k], [0.5, 0.5], false).unwrap();
        for (p, q) in a.data.iter().zip(&b.data) {
            for c in 0..3 {
                assert!((p[c] - q[c]).abs() < 1e-5);
            }
        }
        // odd terms, the reciprocal and the valid-radius clamp give the factor the spec defines
        let k = wr2_set(&[(0, 1.0), (1, 0.5)]);
        assert_eq!(wr2_factor(&k, false, 0.5), Some(1.25));
        assert_eq!(wr2_factor(&k, true, 0.5), Some(0.8));
        let mut k = k;
        k[18] = 0.5; // max_valid_radius
        assert_eq!(wr2_factor(&k, false, 0.9), Some(1.25));
        k[17] = 0.25; // min_valid_radius
        assert_eq!(wr2_factor(&k, false, 0.0), Some(1.125));
        assert_eq!(wr2_factor(&wr2_set(&[]), true, 0.3), None, "1 / 0");
    }

    #[test]
    fn malformed_warp_rectilinear2_is_unknown_not_a_panic() {
        let good = wr2_params(&[wr2_set(&[(0, 1.0)])], [0.5, 0.5], 0);
        let is_wr2 = |p: &[u8]| matches!(parse_list(&ListWriter::new().op(14, p).finish()).as_slice(), [Opcode::WarpRectilinear2 { .. }]);
        assert!(is_wr2(&good));
        // every truncation and any trailing byte
        for n in 0..good.len() {
            assert!(!is_wr2(&good[..n]), "{n}");
        }
        assert!(!is_wr2(&[&good[..], &[0u8][..]].concat()));
        // N = 0, N too big for the data, N beyond the plane limit
        for n in [0u32, 2, 5, u32::MAX] {
            let mut p = good.clone();
            p[..4].copy_from_slice(&n.to_be_bytes());
            assert!(!is_wr2(&p), "N = {n}");
        }
        // non-finite or absurd values, in a coefficient, the valid range and the centre
        let patch = |at: usize, v: f64| {
            let mut p = good.clone();
            p[at..at + 8].copy_from_slice(&v.to_be_bytes());
            p
        };
        for (at, v) in [
            (4, f64::NAN),
            (4 + 8, f64::INFINITY),
            (4 + 8 * 3, 1e300),
            (4 + 8 * 17, -0.5),
            (4 + 8 * 18, 1.5),
            (4 + 8 * 17, 1.0),
            (4 + 19 * 8, f64::NAN),
            (4 + 19 * 8 + 8, 1e30),
        ] {
            assert!(!is_wr2(&patch(at, v)), "{at} {v}");
        }
        // refused ones stay Unknown and are not applied
        let list = parse_list(&ListWriter::new().op(14, &good[..10]).finish());
        assert!(matches!(list.as_slice(), [Opcode::Unknown { id: 14, .. }]));
        let mut img = Rgb32f::filled(5, 5, [0.5; 3]);
        apply_list3(&list, &mut img).unwrap();
        assert_eq!(img.get(2, 2), [0.5; 3]);
        // a hostile but accepted set (huge radial terms) still gives a finite image
        let k = wr2_set(&[(0, 1.0), (14, 1e9), (13, -1e9)]);
        let img = Rgb32f::from_fn(9, 9, |x, y| [x as f32 / 9.0, y as f32 / 9.0, 0.5]);
        for reciprocal in [false, true] {
            let out = warp_rectilinear2(&img, &[k], [0.5, 0.5], reciprocal).unwrap();
            assert!(out.data.iter().all(|p| p.iter().all(|v| v.is_finite())));
        }
    }

    /// A `WarpRectilinear` set held as a `WarpRectilinear2` set ([`rectilinear_as_rectilinear2`], how a chain with a
    /// `WarpRectilinear2` keeps it) has the same source positions, tangential terms and all, across the image and well
    /// past its corners (no radius limit).
    #[test]
    fn a_rectilinear_set_converted_to_rectilinear2_has_the_same_source_positions() {
        let sets = [[1.0, 0.0, 0.0, 0.0, 0.0, 0.0], [0.97, 0.05, -0.012, 0.002, 0.001, -0.0005], [1.1, -0.2, 0.3, -0.1, -0.004, 0.003]];
        for k in sets {
            let k2 = rectilinear_as_rectilinear2(&k);
            assert!(wr2_set_ok(&k2) || k2[18] > 1.0, "{k2:?}");
            for (w, h, c) in [(480usize, 320usize, [0.5, 0.5]), (97, 61, [0.3, 0.8]), (480, 320, [1.4, -0.2])] {
                let frame = OpticalFrame::new(w, h, c);
                for (x, y) in [(0.0, 0.0), (w as f64 - 1.0, h as f64 - 1.0), (12.5, 200.25), (-3000.0, 4000.0), (240.0, 160.0)] {
                    let (a, b) = (rectilinear_source(&frame, &k, x, y), rectilinear2_source(&frame, &k2, false, x, y));
                    assert!(
                        (a.0 - b.0).abs() < 1e-6 * a.0.abs().max(1.0) && (a.1 - b.1).abs() < 1e-6 * a.1.abs().max(1.0),
                        "{k:?} ({x}, {y}): {a:?} vs {b:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn warp_list_order_and_the_optional_skip_rule() {
        let wr2 = |optional: bool| Opcode::WarpRectilinear2 {
            planes: vec![wr2_set(&[(0, 1.0)])],
            center: [0.5, 0.5],
            reciprocal: false,
            header: if optional { OpcodeHeader::OPTIONAL } else { OpcodeHeader::REQUIRED },
        };
        let wr = Opcode::WarpRectilinear { planes: vec![[1.0, 0.0, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() };
        let fish = Opcode::WarpFisheye { planes: vec![[1.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() };
        let vig = Opcode::FixVignetteRadial { k: [0.0; 5], center: [0.5, 0.5], header: Default::default() };
        let d = std::mem::discriminant::<Opcode>;
        let ids = |l: &[Opcode]| applied_ops(l).map(d).collect::<Vec<_>>();
        // WarpRectilinear2 (optional) then WarpRectilinear / WarpFisheye: the second is skipped
        assert_eq!(ids(&[wr2(true), wr.clone()]), vec![d(&wr2(true))]);
        assert_eq!(ids(&[wr2(true), fish.clone()]), vec![d(&wr2(true))]);
        // not optional: both run, in list order
        assert_eq!(ids(&[wr2(false), wr.clone()]), vec![d(&wr2(false)), d(&wr)]);
        // only the opcode immediately after is skipped
        assert_eq!(ids(&[wr2(true), vig.clone(), wr.clone()]), vec![d(&wr2(true)), d(&vig), d(&wr)]);
        // two in a row: both run, and the WarpRectilinear after the optional second one is skipped
        assert_eq!(ids(&[wr2(true), wr2(true), wr.clone()]), vec![d(&wr2(true)); 2]);
        // a WarpRectilinear before the WarpRectilinear2 runs, in list order
        assert_eq!(ids(&[wr.clone(), wr2(true)]), vec![d(&wr), d(&wr2(true))]);
        // the same from bytes: an optional (flag 1) opcode 14 followed by opcode 1
        let w2 = wr2_params(&[wr2_set(&[(0, 1.0)])], [0.5, 0.5], 0);
        let mut one = 1u32.to_be_bytes().to_vec();
        one.extend(be(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5]));
        let mut blob = 2u32.to_be_bytes().to_vec();
        for (id, flags, p) in [(14u32, 1u32, &w2), (1, 1, &one)] {
            for v in [id, 0x0106_0000, flags, p.len() as u32] {
                blob.extend_from_slice(&v.to_be_bytes());
            }
            blob.extend_from_slice(p);
        }
        let list = parse_list(&blob);
        assert_eq!(list.len(), 2);
        assert_eq!(applied_ops(&list).count(), 1);
        // a refused (Unknown) opcode 14 triggers no skip
        let bad = Opcode::Unknown { id: 14, params: vec![], header: OpcodeHeader::OPTIONAL };
        assert!(applied_ops(&[bad, wr]).any(|o| matches!(o, Opcode::WarpRectilinear { .. })));
    }

    /// What `cropped` makes, a writer writes and a reader reads back unchanged: a file's own `WarpRectilinear2` (valid
    /// radii ending at 1) cropped by anything that does not keep the farthest corner used to come back from
    /// `parse_list` as `Unknown`, and with it the merged DNG's lens correction. For every lens opcode kind, source
    /// ranges of valid radii, and crops that keep the farthest corner, lose it, centre on the optical centre, and the
    /// extremes.
    #[test]
    fn cropped_lens_corrections_survive_the_file_round_trip() {
        let (w, h) = (8280usize, 5520usize);
        let set = |lo: f64, hi: f64| {
            let mut k = wr2_set(&[(0, 1.0), (1, 0.01), (2, -0.03), (3, 0.002)]);
            (k[15], k[16], k[17], k[18]) = (0.001, -0.0005, lo, hi);
            k
        };
        let wr2 = |planes: Vec<[f64; WR2_LEN]>, reciprocal, optional: bool| Opcode::WarpRectilinear2 {
            planes,
            center: [0.5, 0.49],
            reciprocal,
            header: if optional { OpcodeHeader::OPTIONAL } else { OpcodeHeader::REQUIRED },
        };
        let ops = [
            Opcode::WarpRectilinear { planes: vec![[1.0, 0.04, -0.01, 0.002, 0.003, -0.002]; 3], center: [0.5, 0.49], header: Default::default() },
            wr2(vec![set(0.0, 1.0)], false, false),
            wr2(vec![set(0.0, 1.0), set(0.1, 1.0), set(0.0, 0.8)], true, true),
            wr2(vec![set(0.05, 0.9)], false, false),
            wr2(vec![set(0.97, 1.0)], false, false),
            Opcode::FixVignetteRadial { k: [-0.3, 0.1, -0.05, 0.02, -0.01], center: [0.5, 0.49], header: Default::default() },
        ];
        let crop = crate::Rect::new;
        // (crop, whether the crop's farthest corner is the image's)
        let kept = [(crop(0, 0, w, h), true), (crop(0, 0, w - 1, h), true), (crop(1, 1, w - 2, h - 2), true)];
        let lost = [
            (crop(4, 3, 8272, 5514), false),
            (crop(500, 400, 6000, 4000), false),
            (crop(1000, 700, 3000, 2000), false),
            (crop(4040, 2660, 200, 150), false), // around the optical centre: the radii are a few percent of the image's
        ];
        for op in &ops {
            for (c, _) in kept.iter().chain(&lost) {
                let cropped = op.cropped(w, h, *c).unwrap_or_else(|| panic!("{op:?} for {c:?}"));
                assert!(cropped.is_well_formed(), "{cropped:?}");
                let back = parse_list(&write_list(std::slice::from_ref(&cropped)));
                assert_eq!(back, vec![cropped.clone()], "{op:?} for {c:?}: not what was written");
                assert!(back[0].is_applied() && back[0].is_lens_correction());
                if let Opcode::WarpRectilinear2 { planes, .. } = &cropped {
                    assert!(planes.iter().all(|k| k[18] <= 1.0 && k[17] < k[18]), "{planes:?}");
                }
            }
        }
        // a crop that keeps the farthest corner leaves the valid radii alone; one that loses it ends them at 1
        let before = wr2(vec![set(0.0, 1.0)], false, false);
        assert_eq!(before.cropped(w, h, kept[0].0), Some(before.clone()));
        let Some(Opcode::WarpRectilinear2 { planes, .. }) = before.cropped(w, h, lost[0].0) else { panic!("cropped") };
        assert_eq!((planes[0][17], planes[0][18]), (0.0, 1.0));
        // a crop so small and far from the optical centre that the re-framed centre cannot be written is refused,
        // not turned into an opcode the reader refuses
        for op in &ops {
            assert_eq!(op.cropped(w, h, crop(8000, 5000, 50, 40)), None, "{op:?}");
            assert_eq!(op.cropped(w, h, crop(0, 0, 2, 5000)), None, "{op:?}");
            assert_eq!(op.cropped(w, h, crop(0, 0, 2, 2)), None, "{op:?}");
        }
        // unsupported opcodes still have none
        assert_eq!(
            Opcode::WarpFisheye { planes: vec![[1.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() }.cropped(w, h, kept[0].0),
            None
        );
    }

    /// A `WarpRectilinear2` whose lower valid radius is, once rescaled for the crop, just below, exactly at and just above 1
    /// (the crop's own farthest radius): every pixel of the crop is then inside the valid range (below), or at or inside its
    /// lower end so the radius clamps to it (at, above) and the factor is one constant. The crop is not dropped at 1
    /// exactly — a centred half-size crop of a lens whose range starts at that radius ratio — and what it makes is the
    /// original's correction on each pixel, writes and reads back unchanged.
    #[test]
    fn a_warp_rectilinear2_crop_whose_lower_radius_reaches_the_crops_edge_keeps_the_correction() {
        let (w, h) = (200usize, 100usize);
        let crop = crate::Rect::new(50, 25, 100, 50);
        let centre = [0.5, 0.5];
        let (_, s) = OpticalFrame::new(w, h, centre).within(crop).unwrap();
        assert!((0.4..0.6).contains(&s), "a centred half-size crop is about half the radius: {s}");
        for (what, lo, constant) in
            [("just below", s * (1.0 - 1e-9), false), ("at", s, true), ("just above", s * (1.0 + 1e-9), true), ("well above", 0.9, true)]
        {
            let mut k = wr2_set(&[(0, 1.0), (1, 0.05), (2, -0.03), (3, 0.002)]);
            (k[15], k[16], k[17], k[18]) = (0.001, -0.0005, lo, 1.0);
            let op = Opcode::WarpRectilinear2 { planes: vec![k], center: centre, reciprocal: false, header: Default::default() };
            assert!(op.is_well_formed(), "{what}");
            let cropped = op.cropped(w, h, crop).unwrap_or_else(|| panic!("{what}: the correction is dropped"));
            assert!(cropped.is_well_formed());
            let Opcode::WarpRectilinear2 { planes, .. } = &cropped else { panic!("{cropped:?}") };
            let c = &planes[0];
            if constant {
                assert_eq!((c[17], c[18]), (0.0, 1.0), "{what}");
                assert!(c[1..15].iter().all(|&v| v == 0.0), "{what}: one constant radial factor");
            } else {
                assert!(c[17] < 1.0 && c[18] == 1.0 && c[1] != 0.0, "{what}: the valid range is kept: {c:?}");
            }
            // the corrected crop is the crop of the corrected whole: the cropped radius r is the original's r·s
            for r in [0.0, 0.2, 0.5, 0.9, 1.0] {
                let (a, b) = (wr2_factor(c, false, r).unwrap(), wr2_factor(&k, false, r * s).unwrap());
                assert!((a - b).abs() < 1e-9, "{what}: r {r}: {a} vs {b}");
            }
            assert_eq!(parse_list(&write_list(std::slice::from_ref(&cropped))), vec![cropped.clone()], "{what}: written and read back");
        }
    }

    /// `cropped` re-expresses a lens correction for a crop: the corrected crop is the crop of the corrected whole. A
    /// linear ramp makes bilinear sampling exact, so only the borders (where the warp reaches past the crop) differ.
    #[test]
    fn cropped_lens_corrections_correct_the_crop_like_the_whole() {
        let (w, h) = (90usize, 64usize);
        let crop = crate::Rect::new(7, 5, 70, 50);
        let ramp = Rgb32f::from_fn(w, h, |x, y| [0.002 * x as f32 + 0.001 * y as f32 + 0.1, 0.3 + 0.0015 * y as f32, 0.2]);
        let mut wr2 = [0.0; WR2_LEN];
        wr2[..5].copy_from_slice(&[1.0, 0.01, -0.03, 0.0, 0.01]);
        wr2[15] = 0.002;
        wr2[16] = -0.001;
        wr2[17] = 0.05;
        wr2[18] = 0.9;
        // valid radii that end at 1 (a file's usual): the crop's 1/s is past it, and the clamp must change no pixel
        let mut to_one = wr2;
        (to_one[17], to_one[18]) = (0.0, 1.0);
        // and a lower valid radius the whole crop lies inside (the factor is one constant over it)
        let mut high_min = wr2;
        (high_min[17], high_min[18]) = (0.98, 1.0);
        let warps = [
            Opcode::WarpRectilinear { planes: vec![[0.97, 0.04, -0.01, 0.002, 0.003, -0.002]], center: [0.47, 0.53], header: Default::default() },
            Opcode::WarpRectilinear2 { planes: vec![wr2], center: [0.52, 0.46], reciprocal: false, header: OpcodeHeader::OPTIONAL },
            Opcode::WarpRectilinear2 { planes: vec![wr2], center: [0.52, 0.46], reciprocal: true, header: Default::default() },
            Opcode::WarpRectilinear2 { planes: vec![to_one], center: [0.52, 0.46], reciprocal: false, header: Default::default() },
            Opcode::WarpRectilinear2 { planes: vec![to_one], center: [0.52, 0.46], reciprocal: true, header: Default::default() },
            Opcode::WarpRectilinear2 { planes: vec![high_min], center: [0.52, 0.46], reciprocal: false, header: Default::default() },
        ];
        for op in &warps {
            let mut whole = ramp.clone();
            apply_list3(std::slice::from_ref(op), &mut whole).unwrap();
            let re = op.cropped(w, h, crop).unwrap();
            let mut part = ramp.clone().into_crop(crop.x, crop.y, crop.width, crop.height);
            apply_list3(std::slice::from_ref(&re), &mut part).unwrap();
            let mut worst = 0f32;
            for y in 6..crop.height - 6 {
                for x in 6..crop.width - 6 {
                    let (a, b) = (whole.data[(y + crop.y) * w + x + crop.x], part.data[y * crop.width + x]);
                    worst = (0..3).map(|c| (a[c] - b[c]).abs()).fold(worst, f32::max);
                }
            }
            assert!(worst < 1e-4, "{op:?} → {re:?}: {worst}");
        }
        // the vignette: the corrected crop is the crop of the corrected whole, through `apply_list3` itself
        let vignette = Opcode::FixVignetteRadial { k: [-0.3, 0.1, -0.05, 0.02, -0.01], center: [0.45, 0.55], header: Default::default() };
        let flat = Rgb32f::filled(w, h, [1.0; 3]);
        let mut whole = flat.clone();
        apply_list3(std::slice::from_ref(&vignette), &mut whole).unwrap();
        let mut part = flat.into_crop(crop.x, crop.y, crop.width, crop.height);
        apply_list3(&[vignette.cropped(w, h, crop).unwrap()], &mut part).unwrap();
        let worst = (0..crop.height)
            .flat_map(|y| (0..crop.width).map(move |x| (x, y)))
            .map(|(x, y)| (whole.data[(y + crop.y) * w + x + crop.x][0] - part.data[y * crop.width + x][0]).abs())
            .fold(0f32, f32::max);
        assert!(worst < 1e-6, "{worst}");
        // no change for a full-frame "crop"; nothing for other opcodes, tiny images or a crop past the edge
        assert_eq!(warps[0].cropped(w, h, crate::Rect::new(0, 0, w, h)).unwrap(), warps[0]);
        assert!(Opcode::TrimBounds { top: 0, left: 0, bottom: 2, right: 2, header: Default::default() }.cropped(w, h, crop).is_none());
        assert!(warps[0].cropped(1, h, crate::Rect::new(0, 0, 1, h)).is_none());
        assert!(warps[0].cropped(w, h, crate::Rect::new(30, 0, 70, 50)).is_none());
        assert!(warps[0].cropped(w, h, crate::Rect::new(usize::MAX, 0, 70, 50)).is_none());
    }

    /// The frame of a binned image gives each of its pixels the normalised position that the middle of its block has in
    /// the full-size frame, once the radius is rescaled by `s` (the full-size normalised position is `s` times the
    /// binned one): for sizes that are and are not multiples of `k`, centres inside and outside the image.
    #[test]
    fn a_binned_frame_gives_each_pixel_the_position_of_the_middle_of_its_block() {
        for (w, h) in [(48usize, 36usize), (50, 37), (53, 41), (47, 31)] {
            for k in [1usize, 2, 3, 4, 6] {
                for c in [[0.5, 0.5], [0.47, 0.52], [0.3, 0.8], [1.1, -0.2]] {
                    let frame = OpticalFrame::new(w, h, c);
                    let (bw, bh) = (w / k, h / k);
                    let (binned, s) = frame.binned(k, bw, bh).unwrap();
                    let half = (k as f64 - 1.0) / 2.0;
                    for j in 0..bh {
                        for i in 0..bw {
                            let (bx, by) = binned.normalised(i as f64, j as f64);
                            let (fx, fy) = frame.normalised((i * k) as f64 + half, (j * k) as f64 + half);
                            assert!((bx * s - fx).abs() < 1e-12 && (by * s - fy).abs() < 1e-12, "{w}x{h} k {k} centre {c:?} pixel ({i}, {j})");
                        }
                    }
                    // the binned frame is one like any other: its centre is a fraction of its own span
                    let rel = binned.relative_centre();
                    assert_eq!(OpticalFrame::new(bw, bh, rel).centre().map(|v| (v * 1e9).round()), binned.centre().map(|v| (v * 1e9).round()));
                }
            }
        }
        // the identity at k = 1, and no frame under 2 x 2 or for a block of none
        let frame = OpticalFrame::new(48, 36, [0.47, 0.52]);
        let (same, s) = frame.binned(1, 48, 36).unwrap();
        assert_eq!((same, s), (frame, 1.0));
        assert!(frame.binned(0, 48, 36).is_none() && frame.binned(24, 2, 1).is_none() && frame.binned(24, 1, 2).is_none());
        assert!(frame.binned(18, 2, 2).is_some());
    }

    /// A binned gain map reads, at binned pixel `(i, j)`, the gain the original reads at the middle of its block: its
    /// grid is the original's in the binned image's own fractions, for every plane, sizes that are and are not a
    /// multiple of `k`, and grids that start inside the picture, at its edge and with spacings past its size.
    #[test]
    fn a_binned_gain_map_reads_the_gain_at_the_middle_of_each_block() {
        let gains: Vec<f32> = (0..2 * 3 * 2).map(|i| 0.6 + 0.13 * i as f32 + 0.05 * (i * i % 7) as f32).collect();
        for (w, h) in [(48usize, 36usize), (50, 37), (53, 41), (47, 31)] {
            for k in [1usize, 2, 3, 4] {
                for (origin, spacing) in
                    [([0.0, 0.0], [1.0, 1.0]), ([0.05, 0.1], [0.45, 0.3]), ([0.25, 0.25], [0.25, 0.25]), ([-0.2, 0.3], [0.7, 0.4])]
                {
                    let area = Area { top: 0, left: 0, bottom: h as u32, right: w as u32, plane: 0, planes: 2, row_pitch: 1, col_pitch: 1 };
                    let op = Opcode::GainMap {
                        area,
                        points_v: 2,
                        points_h: 3,
                        spacing,
                        origin,
                        map_planes: 2,
                        gains: gains.clone(),
                        header: Default::default(),
                    };
                    let Some(Opcode::GainMap { spacing: bs, origin: bo, gains: bg, .. }) = op.binned(k, w, h) else {
                        panic!("{w}x{h} k {k}: not binned")
                    };
                    assert_eq!(bg, gains, "the gains are the gains");
                    let (full, binned) = (GainGrid::new(2, 3, spacing, origin, 2, &gains).unwrap(), GainGrid::new(2, 3, bs, bo, 2, &gains).unwrap());
                    let (bw, bh) = (w / k, h / k);
                    let half = (k as f64 - 1.0) / 2.0;
                    for j in 0..bh {
                        for i in 0..bw {
                            for p in 0..2 {
                                let want = full.at(((j * k) as f64 + half) / h as f64, ((i * k) as f64 + half) / w as f64, p);
                                let got = binned.at(j as f64 / bh as f64, i as f64 / bw as f64, p);
                                assert!(
                                    (got - want).abs() < 1e-5,
                                    "{w}x{h} k {k} origin {origin:?} spacing {spacing:?} ({i}, {j}) plane {p}: {got} vs {want}"
                                );
                            }
                        }
                    }
                }
            }
        }
        // a spacing that cannot be walked reads the first point wherever it is: kept as it is, with its origin
        let area = Area { top: 0, left: 0, bottom: 36, right: 48, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 };
        let flat = |spacing| Opcode::GainMap {
            area,
            points_v: 1,
            points_h: 1,
            spacing,
            origin: [0.3, 0.3],
            map_planes: 1,
            gains: vec![1.5],
            header: Default::default(),
        };
        let Some(Opcode::GainMap { spacing, origin, .. }) = flat([0.0, -1.0]).binned(3, 48, 36) else { panic!("not binned") };
        assert_eq!((spacing, origin), ([0.0, -1.0], [0.3, 0.3]));
    }

    /// What `binned` keeps, moves and refuses: the areas of the pointwise tables move to the block edges outside them, an
    /// opcode the appliers leave out is passed on as it is, what needs every pixel (or cannot be re-expressed) is `None`.
    #[test]
    fn binned_moves_areas_outward_passes_on_what_is_left_out_and_refuses_what_needs_every_pixel() {
        let area = Area { top: 5, left: 3, bottom: 13, right: 10, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 };
        let table = Opcode::MapTable { area, table: vec![0, 30000, 65535], header: Default::default() };
        let poly = Opcode::MapPolynomial { area, coefficients: vec![0.0, 2.0], header: Default::default() };
        for op in [&table, &poly] {
            let (Some(Opcode::MapTable { area: a, .. }) | Some(Opcode::MapPolynomial { area: a, .. })) = op.binned(4, 40, 40) else {
                panic!("{op:?}")
            };
            assert_eq!((a.top, a.left, a.bottom, a.right), (1, 0, 4, 3), "the edges 5, 3, 13, 10 at k = 4: down, down, up, up");
            assert_eq!((a.plane, a.planes, a.row_pitch, a.col_pitch), (0, 1, 1, 1));
            // at k = 1 the area is the area
            assert_eq!(op.binned(1, 40, 40).as_ref(), Some(op));
        }
        // an area that skips rows or columns needs every pixel
        for pitch in [(2, 1), (1, 2)] {
            let skipping =
                Opcode::MapTable { area: Area { row_pitch: pitch.0, col_pitch: pitch.1, ..area }, table: vec![0, 65535], header: Default::default() };
            assert!(skipping.binned(2, 40, 40).is_none(), "pitch {pitch:?}");
        }
        // per-row and per-column tables and bad pixels need every pixel
        for op in [
            Opcode::DeltaPerRow { area, deltas: vec![0.0; 8], header: Default::default() },
            Opcode::DeltaPerColumn { area, deltas: vec![0.0; 7], header: Default::default() },
            Opcode::ScalePerRow { area, scales: vec![1.0; 8], header: Default::default() },
            Opcode::ScalePerColumn { area, scales: vec![1.0; 7], header: Default::default() },
            Opcode::FixBadPixelsConstant { constant: 0, bayer_phase: 0, header: Default::default() },
            Opcode::FixBadPixelsList { bayer_phase: 0, points: vec![(1, 1)], rects: vec![], header: Default::default() },
        ] {
            assert!(op.binned(2, 40, 40).is_none(), "{op:?}");
        }
        // an opcode the appliers leave out is left out of the binned list too, as it is: not a reason to develop at full size
        let malformed = Opcode::GainMap {
            area,
            points_v: 2,
            points_h: 2,
            spacing: [1.0, 1.0],
            origin: [0.0, 0.0],
            map_planes: 1,
            gains: vec![f32::NAN; 4],
            header: Default::default(),
        };
        let nan_centre = Opcode::FixVignetteRadial { k: [0.1; 5], center: [f64::NAN, 0.5], header: Default::default() };
        let out_of_reach = Opcode::WarpRectilinear { planes: vec![[1.0; 6]; 5], center: [0.5, 0.5], header: Default::default() };
        for op in [
            Opcode::WarpFisheye { planes: vec![[1.0; 4]], center: [0.5, 0.5], header: Default::default() },
            Opcode::TrimBounds { top: 0, left: 0, bottom: 4, right: 4, header: Default::default() },
            Opcode::Unknown { id: 99, params: vec![1], header: Default::default() },
            malformed,
            nan_centre,
            out_of_reach,
            Opcode::DeltaPerRow { area, deltas: vec![f32::NAN; 8], header: Default::default() },
        ] {
            let kept = op.binned(2, 40, 40);
            if matches!(op, Opcode::DeltaPerRow { .. }) {
                assert!(kept.is_some(), "a malformed per-row table is left out, not a reason for full size: {op:?}");
            }
            // (compared as text: a NaN is not equal to itself)
            assert_eq!(format!("{kept:?}"), format!("{:?}", Some(&op)), "{op:?}");
        }
        // a picture under one block, or a block of none, has no binned image; a lens opcode needs 2 x 2 blocks
        let warp = Opcode::WarpRectilinear { planes: vec![[1.0, 0.1, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() };
        assert!(table.binned(0, 40, 40).is_none() && table.binned(2, 1, 40).is_none() && table.binned(2, 40, 1).is_none());
        assert!(warp.binned(20, 40, 40).is_some() && warp.binned(21, 40, 40).is_none() && warp.binned(20, 39, 40).is_none());
        // a lens opcode that the full-size picture reads is re-expressed with the same kind of coefficients, and is
        // still an opcode a file could carry
        for op in [warp, Opcode::FixVignetteRadial { k: [-0.3, 0.1, 0.0, 0.0, 0.0], center: [0.5, 0.5], header: Default::default() }] {
            let b = op.binned(3, 50, 37).unwrap();
            assert!(b.is_well_formed() && b.is_applied() && std::mem::discriminant(&b) == std::mem::discriminant(&op), "{b:?}");
            assert_ne!(b, op, "the frame changed, so the opcode did");
        }
        // at k = 1 the lens opcodes and the gain map are the opcode itself
        let wr2 = Opcode::WarpRectilinear2 {
            planes: vec![wr2_set(&[(0, 0.9), (2, -0.1)])],
            center: [0.47, 0.52],
            reciprocal: false,
            header: OpcodeHeader::OPTIONAL,
        };
        assert_eq!(wr2.binned(1, 48, 36).as_ref(), Some(&wr2));
        let shading = Opcode::GainMap {
            area,
            points_v: 1,
            points_h: 2,
            spacing: [1.0, 0.5],
            origin: [0.0, 0.1],
            map_planes: 1,
            gains: vec![1.0, 1.2],
            header: Default::default(),
        };
        assert_eq!(shading.binned(1, 48, 36).as_ref(), Some(&shading));
    }

    /// What the readers that write these opcodes take from the frame: the radius is the distance to the farthest corner of
    /// the `(w - 1) × (h - 1)` box from the centre, wherever the centre is (off the image too); a frame centred in the
    /// middle has half the box's diagonal; the relative centre written is the centre over the span, and 0.5 when
    /// there is no span (a 1-pixel axis, where the relative centre means nothing).
    #[test]
    fn the_frame_radius_is_the_farthest_corner_and_the_relative_centre_is_the_centre_over_the_span() {
        let near = |a: f64, b: f64| (a - b).abs() <= 1e-12 * b.abs().max(1.0);
        for (w, h) in [(2usize, 2usize), (4, 5), (6, 3), (6000, 4000), (9728, 6656)] {
            let (ax, ay) = (w as f64 - 1.0, h as f64 - 1.0);
            for centre in [[0.5, 0.5], [0.2, 0.8], [0.0, 0.0], [1.0, 1.0], [1.3, -0.2], [-0.5, 2.0]] {
                let frame = OpticalFrame::new(w, h, centre);
                let (cx, cy) = (centre[0] * ax, centre[1] * ay);
                let farthest =
                    [(0.0, 0.0), (ax, 0.0), (0.0, ay), (ax, ay)].iter().map(|&(x, y): &(f64, f64)| (x - cx).hypot(y - cy)).fold(0.0, f64::max);
                assert!(near(frame.radius(), farthest), "{w}x{h} {centre:?}: {} vs {farthest}", frame.radius());
                assert!(near(frame.relative_centre()[0], centre[0]) && near(frame.relative_centre()[1], centre[1]), "{w}x{h} {centre:?}");
                // a reader that knows its centre in pixels gets the same frame
                let by_index = OpticalFrame::from_index_centre([ax, ay], [cx, cy]);
                assert_eq!((by_index.radius(), by_index.relative_centre()), (frame.radius(), frame.relative_centre()));
            }
            let middle = OpticalFrame::new(w, h, [0.5, 0.5]);
            assert!(near(middle.radius(), ax.hypot(ay) / 2.0), "{w}x{h}");
            assert_eq!(middle.relative_centre(), [0.5, 0.5]);
        }
        // no span on an axis: the relative centre is the middle of it, the radius is still a divisor
        let one = OpticalFrame::new(1, 1, [0.3, 0.9]);
        assert_eq!(one.relative_centre(), [0.5, 0.5]);
        assert!(one.radius() > 0.0 && one.radius().is_finite());
    }
}
