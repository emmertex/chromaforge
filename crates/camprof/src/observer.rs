// Ported from RADcamProfiles (github.com/OneSlips/RADcamProfiles, commit dd8003f, crates/engine/src/observer.rs),
// Copyright (c) 2026 RAD Films - Roman Alurkoff, MIT; relicensed MIT OR Apache-2.0 by its author.
// Modified by the porting contributors (2026): no panics on bad input, the app's frame type.
//! CIE standard observers and spectral-to-tristimulus integration.

use crate::color::ColorError;
use crate::data::cmf;
use crate::linalg::Vec3;
use crate::spectrum::Spectrum;

/// Canonical observer names in UI order.
pub const OBSERVER_NAMES: [&str; 1] = ["1931_2"];

/// CIE colour-matching functions (`xbar`, `ybar`, `zbar`).
#[derive(Clone, Debug, PartialEq)]
pub struct Observer {
    name: String,
    xbar: Spectrum,
    ybar: Spectrum,
    zbar: Spectrum,
}

impl Observer {
    /// Load observer from `cmf` tables (case-insensitive, `-` -> `_`, optional `cie_` prefix).
    pub fn by_name(name: &str) -> Result<Self, ColorError> {
        let normalized = name.trim().to_ascii_lowercase().replace('-', "_");
        let normalized = normalized.strip_prefix("cie_").unwrap_or(&normalized).to_string();
        let canonical = match normalized.as_str() {
            "1931_2" => "1931_2",
            other => {
                return Err(ColorError::UnknownObserver(other.to_string()));
            }
        };
        let table = cmf::lookup(canonical).ok_or_else(|| ColorError::UnknownObserver(canonical.to_string()))?;
        let n = table.rows.len();
        let mut x = Vec::with_capacity(n);
        let mut y = Vec::with_capacity(n);
        let mut z = Vec::with_capacity(n);
        for row in table.rows {
            x.push(row[1]);
            y.push(row[2]);
            z.push(row[3]);
        }
        let end = table.start + table.spacing * (n - 1) as f64;
        Ok(Self {
            name: canonical.to_string(),
            xbar: Spectrum::from_uniform(&x, table.start, end, table.spacing),
            ybar: Spectrum::from_uniform(&y, table.start, end, table.spacing),
            zbar: Spectrum::from_uniform(&z, table.start, end, table.spacing),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn bars(&self) -> [&Spectrum; 3] {
        [&self.xbar, &self.ybar, &self.zbar]
    }

    pub fn ybar(&self) -> &Spectrum {
        &self.ybar
    }

    /// `1 / integral(ybar * illuminant)` (`0.0` if integral is `0.0`).
    pub fn weight(&self, illuminant: &Spectrum) -> f64 {
        let y = self.ybar.multiply_and_integrate(illuminant, -1.0, -1.0);
        if y == 0.0 { 0.0 } else { 1.0 / y }
    }

    /// Reflectance XYZ under `illuminant` with `weight` from [`Observer::weight`] (`0.01` engine scale).
    pub fn spec_to_xyz_ill(&self, sample: &Spectrum, illuminant: &Spectrum, weight: f64) -> Vec3 {
        let reflected = sample.multiplied(illuminant);
        Vec3::new(
            reflected.multiply_and_integrate(&self.xbar, -1.0, -1.0) * weight * 0.01,
            reflected.multiply_and_integrate(&self.ybar, -1.0, -1.0) * weight * 0.01,
            reflected.multiply_and_integrate(&self.zbar, -1.0, -1.0) * weight * 0.01,
        )
    }

    /// Self-luminous XYZ at `0.01` engine scale.
    pub fn spec_to_xyz(&self, sample: &Spectrum) -> Vec3 {
        Vec3::new(
            sample.multiply_and_integrate(&self.xbar, -1.0, -1.0) * 0.01,
            sample.multiply_and_integrate(&self.ybar, -1.0, -1.0) * 0.01,
            sample.multiply_and_integrate(&self.zbar, -1.0, -1.0) * 0.01,
        )
    }
}

/// Normalized emissive XYZ (unit max component, or zero).
pub fn spec_to_xyz_normalised(observer: &Observer, sample: &Spectrum) -> Vec3 {
    let xyz = observer.spec_to_xyz(sample);
    if xyz.max() == 0.0 { xyz } else { xyz.normalized() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_canonical_names_resolve() {
        for n in OBSERVER_NAMES {
            let o = Observer::by_name(n).unwrap_or_else(|e| panic!("{n}: {e}"));
            assert_eq!(o.name(), n);
        }
        {
            assert!(Observer::by_name("CIE_1931_2").is_ok());
            assert!(Observer::by_name(" 1931-2 ").is_ok());
            assert!(Observer::by_name("nonsense").is_err());
        }
    }

    #[test]
    fn equal_energy_white_is_neutral_for_every_observer() {
        for n in OBSERVER_NAMES {
            let o = Observer::by_name(n).unwrap();
            let e = Spectrum::from_uniform(&[1.0; 95], 360.0, 830.0, 5.0);
            let xyz = o.spec_to_xyz(&e);
            assert!(xyz.is_finite() && xyz.max() > 0.0, "{n}");
            let xy = crate::color::xyz_to_xy(xyz);
            assert!((xy[0] - 1.0 / 3.0).abs() < 0.02, "{n}: x={}", xy[0]);
            assert!((xy[1] - 1.0 / 3.0).abs() < 0.02, "{n}: y={}", xy[1]);
        }
    }

    #[test]
    fn ybar_alone_is_the_luminance_response() {
        let o = Observer::by_name("1931_2").unwrap();
        let e = Spectrum::from_uniform(&[1.0; 95], 360.0, 830.0, 5.0);
        let xyz = o.spec_to_xyz(&e);
        let y = e.multiply_and_integrate(o.ybar(), -1.0, -1.0) * 0.01;
        assert!((xyz[1] - y).abs() < 1.0e-12);
    }

    #[test]
    fn observer_dependent_weight_normalises_illuminant() {
        let o = Observer::by_name("1931_2").unwrap();
        let e = Spectrum::from_uniform(&[100.0; 95], 360.0, 830.0, 5.0);
        let w = o.weight(&e);
        let sample = Spectrum::from_uniform(&[1.0; 95], 360.0, 830.0, 5.0);
        let xyz = o.spec_to_xyz_ill(&sample, &e, w);
        assert!(xyz.is_finite());
        assert!((xyz[1] - 0.01).abs() < 1.0e-12, "{xyz:?}");
    }
}
