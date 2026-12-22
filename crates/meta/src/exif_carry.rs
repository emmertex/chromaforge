//! What an Exif block alone carries of a [`Metadata`], for files that can hold Exif but no XMP (AVIF as the app
//! writes it): the fields [`crate::write_xmp`] writes and [`crate::write_exif`] can't, so an export can say what it
//! left out instead of dropping it quietly.
//!
//! The destructuring below names every field of [`Metadata`] without `..`: a new field doesn't compile until it is
//! sorted here.

use crate::Metadata;

/// The set fields of `m` that [`crate::write_xmp`] writes and [`crate::write_exif`] can't, as short names a person
/// knows them by (several fields share one name: "location", "camera details"), each once, in a fixed order.
pub fn exif_leaves_out(m: &Metadata) -> Vec<&'static str> {
    let Metadata {
        // in the Exif block (each must be listed in `metadata_fields` too, which this destructure can't force)
        make: _,
        model: _,
        software: _,
        lens_make: _,
        lens_model: _,
        // in the Exif block when it is a full date (below)
        capture_time,
        exposure_time: _,
        f_number: _,
        iso: _,
        focal_length: _,
        exposure_bias: _,
        gps: _,
        artist: _,
        copyright: _,
        caption: _,
        // the file itself says these (its pixel size and upright pixels)
        orientation: _,
        width: _,
        height: _,
        // written by neither
        stabilization: _,
        regions: _,
        focus: _,
        image_number: _,
        mechanical_shutter_count: _,
        maker_note_serial: _,
        maker_note_lens: _,
        camera_notes: _,
        maker_note_iso: _,
        fuji_recipe: _,
        // XMP only
        serial_number,
        lens_serial_number,
        lens_spec,
        focal_length_35mm,
        flash,
        exposure_program,
        metering_mode,
        white_balance,
        copyright_marked,
        usage_terms,
        copyright_url,
        title,
        headline,
        description_writer,
        category,
        alt_text,
        extended_description,
        sublocation,
        city,
        state,
        country,
        country_code,
        contact,
        keywords,
        supplemental_categories,
        subject_code,
        hierarchical_keywords,
        rating,
        label,
    } = m;
    let text = |s: &Option<String>| s.as_deref().is_some_and(|s| !s.trim().is_empty());
    let any_text = |v: &[&Option<String>]| v.iter().any(|s| text(s));
    let list = |v: &[&Vec<String>]| v.iter().any(|l| l.iter().any(|s| !s.trim().is_empty()));
    let found: [(&'static str, bool); 12] = [
        // Exif's date can't say a year or a month alone ([`crate::write_exif`] leaves it out)
        ("capture time", capture_time.is_some_and(|t| !t.is_full())),
        ("title", any_text(&[title, headline])),
        ("description details", any_text(&[description_writer, category, alt_text, extended_description])),
        ("keywords", list(&[keywords, hierarchical_keywords, supplemental_categories, subject_code])),
        ("location", any_text(&[sublocation, city, state, country, country_code])),
        ("creator contact", !contact.is_empty()),
        ("usage terms", text(usage_terms)),
        ("copyright URL", text(copyright_url)),
        ("copyright status", copyright_marked.is_some()),
        ("rating", rating.is_some_and(|r| r != 0)),
        ("label", text(label)),
        (
            "camera details",
            text(serial_number)
                || text(lens_serial_number)
                || lens_spec.is_some()
                || focal_length_35mm.is_some()
                || flash.is_some()
                || exposure_program.is_some()
                || metering_mode.is_some()
                || white_balance.is_some(),
        ),
    ];
    found.into_iter().filter(|(_, set)| *set).map(|(name, _)| name).collect()
}

/// An exposure time or f-number that states one (finite, above zero).
fn positive(v: Option<f64>) -> Option<f64> {
    v.filter(|v| v.is_finite() && *v > 0.0)
}

/// An ISO speed that states one.
fn positive_iso(v: Option<u32>) -> Option<u32> {
    v.filter(|v| *v > 0)
}

/// Every set field of `m` that an export's Exif block or XMP packet carries, as short names (each once, the Exif
/// block's first, then [`exif_leaves_out`]'s): what a file that holds no metadata at all leaves out. The
/// program's name in Software and the orientation (an export's pixels are upright) are not counted (FX-188).
pub fn metadata_fields(m: &Metadata) -> Vec<&'static str> {
    let text = |s: &Option<String>| s.as_deref().is_some_and(|s| !s.trim().is_empty());
    let exif: [(&'static str, bool); 6] = [
        ("caption", text(&m.caption)),
        ("creator", text(&m.artist)),
        ("copyright", text(&m.copyright)),
        ("capture time", m.capture_time.is_some()),
        ("location", m.gps.is_some()),
        (
            "camera details",
            [&m.make, &m.model, &m.lens_make, &m.lens_model].into_iter().any(text)
                || positive(m.exposure_time).is_some()
                || positive(m.f_number).is_some()
                || positive_iso(m.iso).is_some()
                || m.focal_length.is_some()
                || m.exposure_bias.is_some(),
        ),
    ];
    let mut out: Vec<&'static str> = exif.into_iter().filter(|(_, set)| *set).map(|(name, _)| name).collect();
    for name in exif_leaves_out(m) {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// The part of `m` an OpenEXR export writes as the format's standard header attributes (#1806): the copyright notice
/// as `owner` (the creator when there is no notice), the caption as `comments`, a fully stated capture time as
/// `capDate`/`utcOffset`, the GPS position, and the exposure time, f-number and ISO. Everything else is left out
/// ([`exr_leaves_out`]); the encoder writes exactly the fields set here, so the two can't disagree.
pub fn exr_carries(m: &Metadata) -> Metadata {
    let text = |s: &Option<String>| s.clone().filter(|s| !s.trim().is_empty());
    let finite = |v: Option<f64>| v.filter(|v| v.is_finite());
    let copyright = text(&m.copyright);
    Metadata {
        artist: if copyright.is_none() { text(&m.artist) } else { None },
        copyright,
        caption: text(&m.caption),
        // a date stated only to the year or month would be written as a made-up day and time
        capture_time: m.capture_time.filter(crate::DateTime::is_full),
        gps: m.gps.filter(crate::Gps::on_globe).map(|g| crate::Gps { altitude: finite(g.altitude), ..g }),
        exposure_time: positive(m.exposure_time),
        f_number: positive(m.f_number),
        iso: positive_iso(m.iso),
        ..Default::default()
    }
}

/// What an OpenEXR export leaves out of `m`: [`metadata_fields`] of what [`exr_carries`] doesn't write.
pub fn exr_leaves_out(m: &Metadata) -> Vec<&'static str> {
    let carried = exr_carries(m);
    let mut rest = m.clone();
    if carried.copyright.is_some() {
        rest.copyright = None;
    }
    if carried.artist.is_some() {
        rest.artist = None;
    }
    if carried.caption.is_some() {
        rest.caption = None;
    }
    if carried.capture_time.is_some() {
        rest.capture_time = None;
    }
    if carried.gps.is_some() {
        rest.gps = None;
    }
    if carried.exposure_time.is_some() {
        rest.exposure_time = None;
    }
    if carried.f_number.is_some() {
        rest.f_number = None;
    }
    if carried.iso.is_some() {
        rest.iso = None;
    }
    metadata_fields(&rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exif_carries_camera_date_gps_and_copyright_and_leaves_the_rest_out() {
        // nothing set: nothing left out
        assert!(exif_leaves_out(&Metadata::default()).is_empty());
        // what the Exif block holds is never reported
        let carried = Metadata {
            make: Some("Cam".into()),
            model: Some("X".into()),
            artist: Some("Me".into()),
            copyright: Some("© Me".into()),
            caption: Some("A caption".into()),
            capture_time: crate::DateTime::parse_iso("2026-11-28T10:00:00"),
            gps: Some(crate::Gps { latitude: 1.0, longitude: 2.0, altitude: None }),
            iso: Some(100),
            ..Default::default()
        };
        assert!(exif_leaves_out(&carried).is_empty(), "{:?}", exif_leaves_out(&carried));
        // and each of these is, once, in order
        let m = Metadata {
            title: Some("T".into()),
            headline: Some("H".into()),
            keywords: vec!["k".into()],
            city: Some("Porto".into()),
            usage_terms: Some("Ask first".into()),
            copyright_url: Some("https://example.com".into()),
            copyright_marked: Some(true),
            rating: Some(4),
            label: Some("Red".into()),
            serial_number: Some("123".into()),
            contact: crate::CreatorContact { email: "me@example.com".into(), ..Default::default() },
            ..carried
        };
        assert_eq!(
            exif_leaves_out(&m),
            [
                "title",
                "keywords",
                "location",
                "creator contact",
                "usage terms",
                "copyright URL",
                "copyright status",
                "rating",
                "label",
                "camera details"
            ]
        );
        // blank text and a zero rating are not set
        let blank = Metadata { title: Some("  ".into()), keywords: vec![" ".into()], rating: Some(0), ..Default::default() };
        assert!(exif_leaves_out(&blank).is_empty());
    }

    /// A file with no metadata at all names every field it was given, each once: the Exif block's, then the rest.
    #[test]
    fn metadata_fields_names_the_exif_part_and_the_rest() {
        assert!(metadata_fields(&Metadata::default()).is_empty());
        // the program's name and the orientation are not the photo's metadata
        let app = Metadata { software: Some("App".into()), orientation: Some(crate::Orientation::Normal), ..Default::default() };
        assert!(metadata_fields(&app).is_empty(), "{:?}", metadata_fields(&app));
        let m = Metadata {
            copyright: Some("© Me".into()),
            artist: Some("Me".into()),
            iso: Some(100),
            gps: Some(crate::Gps { latitude: 1.0, longitude: 2.0, altitude: None }),
            city: Some("Porto".into()),
            serial_number: Some("123".into()),
            title: Some("T".into()),
            ..Default::default()
        };
        assert_eq!(metadata_fields(&m), ["creator", "copyright", "location", "camera details", "title"]);
        // blank text is not set
        assert!(metadata_fields(&Metadata { copyright: Some(" ".into()), ..Default::default() }).is_empty());
    }

    /// The Exif side of the list is true: each field said to be in the Exif block reads back from it.
    #[test]
    fn what_is_said_to_be_in_exif_reads_back_from_it() {
        let m = Metadata {
            make: Some("Cam".into()),
            model: Some("X".into()),
            artist: Some("Me".into()),
            copyright: Some("© Me".into()),
            caption: Some("A caption".into()),
            software: Some("App".into()),
            lens_model: Some("50mm".into()),
            iso: Some(200),
            ..Default::default()
        };
        let back = crate::read_exif(&crate::write_exif(&m).unwrap());
        assert_eq!((back.make, back.model, back.artist, back.copyright), (m.make, m.model, m.artist, m.copyright));
        assert_eq!((back.caption, back.software, back.lens_model, back.iso), (m.caption, m.software, m.lens_model, m.iso));
    }

    /// OpenEXR writes owner, comments, capture date, position and exposure; the rest is named as left out.
    #[test]
    fn exr_carries_its_header_subset_and_names_the_rest() {
        let m = Metadata {
            copyright: Some("© Me".into()),
            artist: Some("Me".into()),
            caption: Some("A caption".into()),
            capture_time: crate::DateTime::parse_iso("2026-11-28T10:00:00+10:00"),
            gps: Some(crate::Gps { latitude: -27.5, longitude: 153.0, altitude: Some(12.0) }),
            exposure_time: Some(0.004),
            f_number: Some(2.8),
            iso: Some(200),
            ..Default::default()
        };
        let c = exr_carries(&m);
        assert_eq!((c.copyright.as_deref(), c.artist.as_deref(), c.caption.as_deref()), (Some("© Me"), None, Some("A caption")));
        assert!(c.capture_time.is_some() && c.gps.is_some() && c.iso == Some(200));
        // the creator has no EXR attribute of its own when a notice takes `owner`
        assert_eq!(exr_leaves_out(&m), ["creator"]);
        // no notice: the creator is the owner
        let creator_only = Metadata { copyright: None, ..m.clone() };
        assert_eq!(exr_carries(&creator_only).artist.as_deref(), Some("Me"));
        assert!(exr_leaves_out(&creator_only).is_empty());
        // place names, keywords, camera names and a year-only date are left out
        let more = Metadata {
            city: Some("Porto".into()),
            keywords: vec!["k".into()],
            make: Some("Cam".into()),
            capture_time: crate::DateTime::parse_iso("1983"),
            ..creator_only
        };
        assert_eq!(exr_leaves_out(&more), ["capture time", "camera details", "keywords", "location"]);
        // hostile numbers are not carried
        let bad = Metadata {
            gps: Some(crate::Gps { latitude: f64::NAN, longitude: 1.0, altitude: None }),
            exposure_time: Some(f64::INFINITY),
            f_number: Some(-1.0),
            ..Default::default()
        };
        assert_eq!(exr_carries(&bad), Metadata::default());
    }
}

#[cfg(test)]
mod boundary_tests {
    use super::*;

    /// Exif's date can't say a year or a month alone, so such a date is left out and named; a full one is carried.
    #[test]
    fn a_year_or_month_capture_date_is_named_as_left_out_of_exif() {
        for (date, left) in [("1983", true), ("1983-04", true), ("1983-04-05", false), ("1983-04-05T06:07:08", false)] {
            let m = Metadata { capture_time: crate::DateTime::parse_iso(date), ..Default::default() };
            assert!(m.capture_time.is_some(), "{date}");
            let want: &[&str] = if left { &["capture time"] } else { &[] };
            assert_eq!(exif_leaves_out(&m), want, "{date}");
            // and it is what the Exif writer does
            let back = crate::read_exif(&crate::write_exif(&m).unwrap());
            assert_eq!(back.capture_time.is_none(), left, "{date}");
            assert_eq!(metadata_fields(&m), ["capture time"], "{date}: named once");
        }
    }

    /// A position off the globe is not carried into OpenEXR (nor written by the Exif writer); the edges are on it.
    #[test]
    fn only_a_position_on_the_globe_is_carried() {
        for (latitude, longitude, on) in [
            (90.0, 180.0, true),
            (-90.0, -180.0, true),
            (89.999, 179.999, true),
            (90.001, 0.0, false),
            (-90.001, 0.0, false),
            (0.0, 180.001, false),
            (0.0, -180.001, false),
            (f64::NAN, 0.0, false),
            (0.0, f64::INFINITY, false),
        ] {
            let m = Metadata { gps: Some(crate::Gps { latitude, longitude, altitude: None }), ..Default::default() };
            assert_eq!(exr_carries(&m).gps.is_some(), on, "{latitude} {longitude}");
            let left: &[&str] = if on { &[] } else { &["location"] };
            assert_eq!(exr_leaves_out(&m), left, "{latitude} {longitude}");
            assert_eq!(crate::read_exif(&crate::write_exif(&m).unwrap()).gps.is_some(), on, "{latitude} {longitude}");
        }
    }

    /// An exposure time, f-number or ISO of zero or less states nothing: it is not reported as camera details lost.
    #[test]
    fn a_zero_or_negative_exposure_value_is_not_a_camera_detail() {
        for m in [
            Metadata { exposure_time: Some(0.0), ..Default::default() },
            Metadata { exposure_time: Some(f64::NAN), ..Default::default() },
            Metadata { f_number: Some(-1.0), ..Default::default() },
            Metadata { f_number: Some(0.0), ..Default::default() },
            Metadata { iso: Some(0), ..Default::default() },
        ] {
            assert!(metadata_fields(&m).is_empty(), "{m:?}: {:?}", metadata_fields(&m));
            assert!(exr_leaves_out(&m).is_empty(), "{m:?}");
        }
        for m in [
            Metadata { exposure_time: Some(1e-6), ..Default::default() },
            Metadata { f_number: Some(1e-6), ..Default::default() },
            Metadata { iso: Some(1), ..Default::default() },
        ] {
            assert_eq!(metadata_fields(&m), ["camera details"], "{m:?}");
        }
    }

    /// A creator contact of blank fields states nothing, so nothing is lost with it.
    #[test]
    fn a_blank_creator_contact_is_not_left_out() {
        let with = |email: &str| Metadata { contact: crate::CreatorContact { email: email.into(), ..Default::default() }, ..Default::default() };
        assert!(exif_leaves_out(&with("  ")).is_empty());
        assert_eq!(exif_leaves_out(&with("a@b.c")), ["creator contact"]);
    }
}
