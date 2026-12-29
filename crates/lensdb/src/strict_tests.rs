use crate::LensDb;

/// A database with one profile per entry: (maker, the names it goes by).
fn db(lenses: &[(&str, &[&str])]) -> LensDb {
    let body: String = lenses
        .iter()
        .map(|(maker, names)| {
            let models: String = names.iter().map(|n| format!("<model>{n}</model>")).collect();
            format!(
                r#"<lens><maker>{maker}</maker>{models}<cropfactor>1</cropfactor><calibration><distortion model="poly3" focal="50" k1="0.01"/></calibration></lens>"#
            )
        })
        .collect();
    LensDb::parse(&format!("<lensdatabase>{body}</lensdatabase>")).unwrap()
}

/// (the camera's name, the database's maker, its profile's names, whether they are one lens)
#[test]
fn a_full_name_matches_its_own_version_only() {
    let cases: &[(&str, &str, &[&str], bool)] = &[
        // Nikon: series letter, generation, stabiliser and focus drive all count; ED and IF don't
        ("AF-S Nikkor 400mm f/2.8G ED", "Nikon", &["Nikon AF-S Nikkor 400mm f/2.8G ED"], true),
        ("AF-S Nikkor 400mm f/2.8D IF-ED II", "Nikon", &["Nikon AF-S Nikkor 400mm f/2.8G ED"], false),
        ("AF-S Nikkor 24-70mm f/2.8G ED", "Nikon", &["Nikkor AF-S 24-70 mm f/2.8G"], true),
        ("AF-S Nikkor 70-200mm f/2.8G ED VR II", "Nikon", &["Nikon AF-S Nikkor 70-200mm f/2.8G ED VR"], false),
        ("AF-P DX Nikkor 18-55mm f/3.5-5.6G", "Nikon", &["Nikon AF-P DX Nikkor 18-55mm f/3.5-5.6G VR"], false),
        ("AF-S Zoom-Nikkor 80-200mm f/2.8D IF-ED", "Nikon", &["Nikon AF Zoom-Nikkor 80-200mm f/2.8D ED"], false),
        ("AF Zoom-Nikkor 35-70mm f/2.8D N", "Nikon", &["Nikon AF Zoom-Nikkor 35-70mm f/2.8D"], false),
        ("Nikkor H 50mm f/2", "Nikon", &["Nikon Nikkor 50mm f/2"], false),
        ("AF Zoom-Nikkor 80-200mm f/2.8 ED", "Nikon", &["Nikon AF Zoom-Nikkor 80-200mm f/2.8D ED"], false),
        ("AF-S Nikkor 24-70mm f/2.8G ED", "Nikon", &["Nikon AF-S Nikkor 24-70mm f/4G ED"], false),
        // a teleconverter makes another optical system
        ("AF-S Nikkor 400mm f/2.8G ED", "Nikon", &["Nikon AF-S Nikkor 400mm f/2.8G ED + converter"], false),
        // Sigma's product line, however each side writes it, and its year
        ("Sigma 150-600mm F5-6.3 DG OS HSM | S", "Sigma", &["Sigma 150-600mm f/5-6.3 DG OS HSM | C"], false),
        ("Sigma 24-70mm F2.8 DG OS HSM | A", "Sigma", &["Sigma 24-70mm F2.8 DG OS HSM | Art 017"], true),
        ("Sigma 24-70mm F2.8 DG OS HSM | A", "Sigma", &["Sigma 24-70mm f/2.8 IF EX DG HSM"], false),
        ("Sigma 70-200mm F2.8 DG OS HSM | S", "Sigma", &["70-200mm F2.8 DG OS HSM | Sports 018"], true),
        // "[A]" is the database's note: the camera's table says it for some of those lenses only
        ("Sigma 50mm F1.4 DG HSM | A", "Sigma", &["Sigma 50mm f/1.4 DG HSM [A]"], true),
        ("Sigma 18-35mm F1.8 DC HSM", "Sigma", &["Sigma 18-35mm f/1.8 DC HSM [A]"], true),
        ("Sigma 50mm F1.4 EX DG HSM", "Sigma", &["Sigma 50mm f/1.4 DG HSM [A]"], false),
        // APO and EX: a database may add them, not drop them
        ("Sigma 150-500mm F5-6.3 DG OS HSM", "Sigma", &["Sigma 150-500mm f/5-6.3 APO DG OS HSM"], true),
        ("Sigma 70-300mm F4-5.6 APO DG Macro", "Sigma", &["Sigma 70-300mm f/4-5.6 DG Macro"], false),
        // model codes: any in common, read over all of a profile's names
        ("Tamron SP AF 90mm f/2.8 [Di] Macro 1:1 (172E/272E)", "Tamron", &["Tamron SP AF 90mm f/2.8 Di Macro 1:1"], true),
        ("Tamron SP AF 90mm f/2.8 [Di] Macro 1:1 (172E/272E)", "Tamron", &["Tamron SP AF 90mm F2.8 Macro (272E)"], true),
        ("Tamron SP AF 90mm f/2.8 [Di] Macro 1:1 (172E/272E)", "Tamron", &["Tamron SP AF 90mm F2.8 Macro (F004)"], false),
        (
            "Tamron SP 90mm f/2.8 Di VC USD Macro (F017)",
            "Tamron",
            &["Tamron SP 90mm f/2.8 Di VC USD Macro", "Tamron SP 90mm Di VC USD Macro 2.8 F004"],
            false,
        ),
        ("Tamron 17-35mm f/2.8-4 Di OSD (A037)", "Tamron", &["Tamron SP AF 17-35mm f/2.8-4 Di"], false),
        ("Tamron SP 150-600mm f/5-6.3 Di VC USD G2", "Tamron", &["Tamron SP 150-600mm f/5-6.3 Di VC USD"], false),
        // other makers' lines
        ("Tokina opera 16-28mm F2.8", "Tokina", &["Tokina AF 16-28mm f/2.8 AT-X"], false),
        ("Zeiss Milvus 85mm f/1.4", "Zeiss", &["Zeiss Otus 85mm f/1.4"], false),
        ("Samyang AE 85mm f/1.4", "Samyang", &["Samyang AF 85mm f/1.4"], false),
        // the maker is the name's own, or Nikon's for a Nikkor: never another's, and a name with neither matches none
        ("Sigma 50mm f/1.4", "Nikon", &["Nikon 50mm f/1.4"], false),
        ("AF Nikkor 50mm f/1.8D", "Sigma", &["Sigma 50mm f/1.8D"], false),
        ("50mm f/1.8", "Nikon", &["Nikon 50mm f/1.8"], false),
        ("Manual Lens No CPU", "Nikon", &["Manual Lens No CPU"], false),
        ("Nikkor", "Nikon", &["Nikon Nikkor"], false),
        ("", "Nikon", &["Nikon 50mm f/1.8"], false),
    ];
    for (camera_name, maker, names, same) in cases {
        let found = db(&[(maker, names)]).find_lens_strict(camera_name, None).is_some();
        assert_eq!(found, *same, "{camera_name:?} against {names:?}");
    }
    // hostile lengths never panic
    let long = format!("Nikkor {}", "1".repeat(100_000));
    assert!(db(&[("Nikon", &["Nikon 50mm"])]).find_lens_strict(&long, None).is_none());
}

/// Of several calibrations of the one lens: the camera's mount first, then a frame at least as large as the camera's.
#[test]
fn the_calibration_that_covers_the_cameras_frame_is_taken() {
    let entry = |mount: &str, crop: f64, tag: &str| {
        format!(
            r#"<lens><maker>Nikon</maker><model>Nikon AF Nikkor 50mm f/1.8D</model><model>{tag}</model><mount>{mount}</mount><cropfactor>{crop}</cropfactor><calibration><distortion model="poly3" focal="50" k1="0.01"/></calibration></lens>"#
        )
    };
    let db = LensDb::parse(&format!(
        r#"<lensdatabase><camera><maker>Nikon</maker><model>FX</model><mount>F</mount><cropfactor>1</cropfactor></camera><camera><maker>Nikon</maker><model>DX</model><mount>F</mount><cropfactor>1.5</cropfactor></camera>{}{}{}</lensdatabase>"#,
        entry("F", 1.5, "dx"),
        entry("F", 1.0, "fx"),
        entry("Other", 1.0, "other")
    ))
    .unwrap();
    let pick = |body: &str| {
        let camera = db.find_camera("Nikon", body);
        db.find_lens_strict("AF Nikkor 50mm f/1.8D", camera).and_then(|p| p.models.last().cloned())
    };
    assert_eq!(pick("FX").as_deref(), Some("fx"), "the smaller frame's calibration doesn't cover it");
    assert_eq!(pick("DX").as_deref(), Some("dx"), "the camera's own frame size");
    // a camera the database doesn't list: the largest frame, which covers any body
    assert_eq!(db.find_lens_strict("AF Nikkor 50mm f/1.8D", None).and_then(|p| p.models.last().cloned()).as_deref(), Some("fx"));
}

/// The frame outranks the mount: a lens listed under the generic "Nikon F" with its full-frame calibration is not
/// beaten by an APS-C calibration listed under the camera's own "Nikon F AF".
#[test]
fn the_frame_outranks_the_mount_name() {
    let entry = |mount: &str, crop: f64, tag: &str| {
        format!(
            r#"<lens><maker>Nikon</maker><model>Nikon AF Zoom-Nikkor 70-210mm f/4</model><model>{tag}</model><mount>{mount}</mount><cropfactor>{crop}</cropfactor><calibration><distortion model="poly3" focal="70" k1="0.01"/></calibration></lens>"#
        )
    };
    let db = LensDb::parse(&format!(
        r#"<lensdatabase><camera><maker>Nikon</maker><model>D850</model><mount>Nikon F AF</mount><cropfactor>1</cropfactor></camera>{}{}</lensdatabase>"#,
        entry("Nikon F", 1.0, "fx"),
        entry("Nikon F AF", 1.5, "dx")
    ))
    .unwrap();
    let camera = db.find_camera("Nikon", "D850");
    assert_eq!(db.find_lens_strict("AF Zoom-Nikkor 70-210mm f/4", camera).and_then(|p| p.models.last().cloned()).as_deref(), Some("fx"));
}

/// Of two profiles one name fits, the one stating the grade the name does.
#[test]
fn a_profile_stating_the_names_grade_is_preferred() {
    let db = db(&[("Sigma", &["Sigma 70-300mm f/4-5.6 APO DG Macro"]), ("Sigma", &["Sigma 70-300mm f/4-5.6 DG Macro"])]);
    let found = |name: &str| db.find_lens_strict(name, None).and_then(|p| p.models.first().cloned());
    assert_eq!(found("Sigma 70-300mm F4-5.6 APO DG Macro").as_deref(), Some("Sigma 70-300mm f/4-5.6 APO DG Macro"));
    assert_eq!(found("Sigma 70-300mm F4-5.6 DG Macro").as_deref(), Some("Sigma 70-300mm f/4-5.6 DG Macro"));
}

/// Each mark of a name counts on its own.
#[test]
fn every_mark_tells_lenses_apart() {
    let pairs: &[(&str, &str)] = &[
        ("AF-S Nikkor 300mm f/4E PF ED VR", "AF-S Nikkor 300mm f/4E ED VR"),
        ("AF-S Nikkor 600mm f/4E FL ED VR", "AF-S Nikkor 600mm f/4E ED VR"),
        ("AF-S DX Nikkor 35mm f/1.8G", "AF-S Nikkor 35mm f/1.8G"),
        ("AF DC-Nikkor 135mm f/2D", "AF Nikkor 135mm f/2D"),
        ("AF Fisheye-Nikkor 16mm f/2.8D", "AF Nikkor 16mm f/2.8D"),
        ("AF-S Nikkor 24-70mm f/2.8E ED VR", "AF-S Nikkor 24-70mm f/2.8G ED"),
        ("Sigma 12-24mm F4.5-5.6 II DG HSM", "Sigma 12-24mm F4.5-5.6 DG HSM"),
        ("Sigma 17-70mm F2.8-4 DC Macro OS HSM", "Sigma 17-70mm F2.8-4 DG Macro OS HSM"),
        ("Tamron 28-300mm f/3.5-6.3 Di VC PZD", "Tamron 28-300mm f/3.5-6.3 Di VC"),
        ("Zeiss Otus 85mm f/1.4", "Zeiss Milvus 85mm f/1.4"),
        ("Zeiss Otus 85mm f/1.4", "Zeiss 85mm f/1.4"),
        ("Tamron SP 15-30mm f/2.8 Di VC USD G2", "Tamron SP 15-30mm f/2.8 Di VC USD"),
    ];
    for (a, b) in pairs {
        let maker = if a.starts_with("Sigma") {
            "Sigma"
        } else if a.starts_with("Tamron") {
            "Tamron"
        } else if a.starts_with("Zeiss") {
            "Zeiss"
        } else {
            "Nikon"
        };
        assert!(db(&[(maker, &[a])]).find_lens_strict(a, None).is_some(), "{a} is itself");
        assert!(db(&[(maker, &[b])]).find_lens_strict(a, None).is_none(), "{a} is not {b}");
        assert!(db(&[(maker, &[a])]).find_lens_strict(b, None).is_none(), "{b} is not {a}");
    }
    // only one side naming model codes settles nothing, from either side
    assert!(db(&[("Tamron", &["Tamron SP 24-70mm f/2.8 Di VC USD"])]).find_lens_strict("Tamron SP 24-70mm f/2.8 Di VC USD (A007)", None).is_some());
    assert!(db(&[("Tamron", &["Tamron SP 24-70mm f/2.8 Di VC USD (A007)"])]).find_lens_strict("Tamron SP 24-70mm f/2.8 Di VC USD", None).is_some());
}
