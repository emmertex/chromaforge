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
        // in the Exif block
        make: _,
        model: _,
        software: _,
        lens_make: _,
        lens_model: _,
        capture_time: _,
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
    let found: [(&'static str, bool); 11] = [
        ("title", any_text(&[title, headline])),
        ("description details", any_text(&[description_writer, category, alt_text, extended_description])),
        ("keywords", list(&[keywords, hierarchical_keywords, supplemental_categories, subject_code])),
        ("location", any_text(&[sublocation, city, state, country, country_code])),
        ("creator contact", *contact != crate::CreatorContact::default()),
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
}
