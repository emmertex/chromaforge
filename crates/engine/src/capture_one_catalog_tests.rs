//! What a Capture One catalog's records become: albums, metadata, keywords and variants, and what the import
//! says about records it can't read or can't bring across.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::tests::{layer, sqlite, sqlite_damaged};
use super::*;

const ALBUM: i64 = 2;
const PROJECT: i64 = 7;
const SYSTEM: i64 = 9;
const SMART: i64 = 11;
const UNKNOWN: i64 = 13;

/// `base` with `extra`'s columns on top.
fn merged(mut base: Value, extra: Value) -> Value {
    if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
        base.extend(extra.clone());
    }
    base
}

/// Image `pk`, on a drive that isn't there.
fn image(pk: i64, name: &str) -> Value {
    json!({"Z_PK": pk, "ZIMAGEFILENAME": name, "ZIMAGELOCATION": 1, "ZWIDTH": 6000, "ZHEIGHT": 4000})
}

/// Variant `pk` of `image`, with its metadata on layer `100 + pk`.
fn variant(pk: i64, image: i64) -> Value {
    json!({"Z_PK": pk, "ZIMAGE": image, "ZVARIANTUUID": format!("v{pk}"), "ZADJUSTMENTLAYER": 100 + pk})
}

/// The metadata layer `layer`, with `values`.
fn meta(layer: i64, values: Value) -> Value {
    merged(json!({"Z_PK": layer, "ZLAYER": layer, "ZBASIC_RATING": null, "ZCOLOR_TAG_INDEX": null, "ZCONTENT_KEYWORDS": null}), values)
}

fn collection(pk: i64, entity: i64, parent: i64, name: &str) -> Value {
    json!({"Z_PK": pk, "Z_ENT": entity, "ZPARENT": parent, "ZNAME": name, "ZTRASHCOLLECTION": null})
}

fn image_member(pk: i64, collection: i64, image: i64) -> Value {
    json!({"Z_PK": pk, "ZCOLLECTION": collection, "ZIMAGE": image})
}

fn variant_member(pk: i64, collection: i64, variant: i64) -> Value {
    json!({"Z_PK": pk, "ZCOLLECTION": collection, "ZVARIANT": variant})
}

fn position(collection: i64, image: i64, index: i64) -> Value {
    json!({"ZCOLLECTION": collection, "ZIMAGE": image, "ZMANUALSORTINDEX": index})
}

/// A catalog with every table a catalog has: one image `a.NEF` with one variant (7), its root collection (1),
/// and nothing else. `with` replaces tables.
struct Catalog(Vec<(&'static str, Vec<Value>)>);

impl Catalog {
    fn new() -> Self {
        let entities = [
            (ALBUM, "AlbumCollection"),
            (PROJECT, "ProjectCollection"),
            (SYSTEM, "VirtualFolderCollection"),
            (SMART, "SmartCollection"),
            (UNKNOWN, "MysteryCollection"),
            (17, "VariantAdjustmentLayer"),
            (18, "VariantDefaultLayer"),
        ];
        Catalog(vec![
            ("ZPATHLOCATION", vec![json!({"Z_PK": 1, "ZWINROOT": "Q:\\", "ZMACROOT": "/Volumes/Gone", "ZRELATIVEPATH": "Photos"})]),
            ("ZIMAGE", vec![image(1, "a.NEF")]),
            ("ZVARIANT", vec![variant(7, 1)]),
            ("ZVARIANTMETADATA", vec![meta(107, json!({}))]),
            ("ZKEYWORD", vec![]),
            ("ZCOLLECTION", vec![collection(1, SYSTEM, 0, "Catalog")]),
            ("ZIMAGEINCOLLECTION", vec![]),
            ("ZVARIANTINCOLLECTION", vec![]),
            ("ZIMAGEINCOLLECTIONPROPERTIES", vec![]),
            ("ZDOCUMENTCONTENT", vec![json!({"Z_PK": 1, "ZROOTCOLLECTION": 1})]),
            ("ZENTITIES", entities.iter().map(|(e, n)| json!({"Z_ENT": e, "ZNAME": n})).collect()),
            ("ZVARIANTLAYER", vec![layer(1, 18, 7, json!({"ZROTATION": 0}))]),
        ])
    }

    fn with(mut self, table: &'static str, rows: Vec<Value>) -> Self {
        match self.0.iter_mut().find(|(name, _)| *name == table) {
            Some(found) => found.1 = rows,
            None => self.0.push((table, rows)),
        }
        self
    }

    fn without(mut self, table: &str) -> Self {
        self.0.retain(|(name, _)| *name != table);
        self
    }

    fn bytes(&self) -> Vec<u8> {
        sqlite(&self.0)
    }
}

/// A temporary folder, removed when dropped.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("c1-records-{tag}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    fn database(&self, bytes: &[u8]) -> PathBuf {
        let db = self.0.join("Test.cocatalogdb");
        std::fs::write(&db, bytes).unwrap();
        db
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn read_path(path: &Path) -> Result<CatalogImport, String> {
    read_with_progress(path, &AtomicBool::new(false), &AtomicUsize::new(0), &AtomicUsize::new(0))
}

fn try_read(bytes: &[u8]) -> Result<CatalogImport, String> {
    let dir = Dir::new("read");
    read_path(&dir.database(bytes))
}

fn read(catalog: &Catalog) -> CatalogImport {
    try_read(&catalog.bytes()).unwrap()
}

/// The catalog imported into a new library, and the report.
fn import(catalog: &Catalog) -> (crate::Session, Value) {
    let dir = Dir::new("import");
    let db = dir.database(&catalog.bytes());
    let mut s = crate::Session::new();
    let report = crate::lightroom_catalog::import(&mut s, &db, false).unwrap();
    (s, report)
}

fn photo(s: &crate::Session, name: &str, copy: Option<&str>) -> lcc_catalog::Photo {
    (**s.catalog.photos().find(|p| p.file_name == name && p.copy_name.as_deref() == copy).unwrap()).clone()
}

fn source_ids(read: &CatalogImport) -> Vec<i64> {
    read.photos.iter().map(|p| p.source_id).collect()
}

fn says(warnings: &[String], part: &str) -> bool {
    warnings.iter().any(|w| w.contains(part))
}

/// The variants of collection `id`, in the album's order.
fn album_order(read: &CatalogImport, id: i64) -> Vec<i64> {
    let mut members: Vec<&Row> = read.members.iter().filter(|m| number(m, "collection") == id).collect();
    members.sort_by_key(|m| text(m, "positionInCollection").to_string());
    members.iter().map(|m| number(m, "image")).collect()
}

/// Two images, the first with a virtual copy (9).
fn two_images() -> Catalog {
    Catalog::new()
        .with("ZIMAGE", vec![image(1, "a.NEF"), image(2, "b.NEF")])
        .with("ZVARIANT", vec![variant(7, 1), variant(8, 2), merged(variant(9, 1), json!({"ZINDEX": 1}))])
        .with("ZVARIANTLAYER", vec![layer(1, 18, 7, json!({})), layer(2, 18, 8, json!({})), layer(3, 18, 9, json!({}))])
}

#[test]
fn a_whole_catalog_imports_with_no_warning() {
    let read = read(&two_images());
    assert_eq!(read.warnings, Vec::<String>::new());
    assert!(read.develop_read);
}

#[test]
fn capture_one_albums_and_groups_import_with_their_members() {
    let catalog = two_images()
        .with("ZCOLLECTION", vec![collection(1, SYSTEM, 0, "Catalog"), collection(2, PROJECT, 1, "Trips"), collection(3, ALBUM, 2, "Coast")])
        .with("ZIMAGEINCOLLECTION", vec![image_member(1, 3, 2)])
        .with("ZVARIANTINCOLLECTION", vec![variant_member(1, 3, 9)]);
    let (s, _) = import(&catalog);
    let album = |name: &str| s.catalog.albums().find(|a| a.name == name).unwrap().clone();
    let (group, coast) = (album("Trips"), album("Coast"));
    assert!(group.folder && group.parent.is_none() && group.photos.is_empty(), "{group:?}");
    assert!(!coast.folder && coast.parent == Some(group.id), "{coast:?}");
    let (b, copy) = (photo(&s, "b.NEF", None).id, photo(&s, "a.NEF", Some("Variant 2")).id);
    assert_eq!(coast.photos.iter().copied().collect::<BTreeSet<_>>(), BTreeSet::from([b, copy]), "the image and the virtual copy");
    assert_eq!(s.catalog.albums().count(), 2);
}

#[test]
fn records_that_cannot_be_read_are_reported() {
    let catalog = two_images().with("ZVARIANTMETADATA", vec![meta(107, json!({"ZSTATUS_TITLE": "ZZLOSSY"})), meta(108, json!({"ZBASIC_RATING": 4}))]);
    let mut bytes = sqlite_damaged(&catalog.0, &[("ZIMAGE", 1), ("ZVARIANTMETADATA", 1)]);
    let at = bytes.windows(7).position(|w| w == b"ZZLOSSY").unwrap();
    bytes[at + 2..at + 4].copy_from_slice(&[0xff, 0xff]);
    let read = try_read(&bytes).unwrap();
    assert_eq!(source_ids(&read), vec![7, 9], "the damaged image is not there");
    let w = &read.warnings;
    for part in [
        "Capture One table ZIMAGE: 1 record could not be read",
        "ZIMAGE is required",
        "Capture One table ZVARIANTMETADATA: 1 record could not be read",
        "not valid UTF-8",
        "restore it from a backup",
    ] {
        assert!(says(w, part), "{part}: {w:?}");
    }
    assert!(!says(w, "Lightroom"), "{w:?}");
    assert!(read.develop_read, "the develop layers were read whole");
}

/// The settings were read whole only when the layer table is there, its layer kinds are named and none of
/// its records was left out; otherwise a setting a variant lacks may be one that couldn't be read.
#[test]
fn develop_read_says_whether_the_layers_were_read_whole() {
    let read_whole = |c: &Catalog| read(c);
    assert!(read_whole(&Catalog::new()).develop_read);
    let layers = |values: Vec<Value>| Catalog::new().with("ZVARIANTLAYER", values);
    let ok = layer(1, 18, 7, json!({}));

    let no_table = read_whole(&Catalog::new().without("ZVARIANTLAYER"));
    assert!(!no_table.develop_read);
    assert!(says(&no_table.warnings, "develop settings were not read: the catalog has no ZVARIANTLAYER table"), "{:?}", no_table.warnings);

    let empty = read_whole(&layers(vec![]));
    assert!(!empty.develop_read);
    assert!(says(&empty.warnings, "its ZVARIANTLAYER table is empty"), "{:?}", empty.warnings);

    for missing in ["VariantAdjustmentLayer", "VariantDefaultLayer"] {
        let mut entities = Catalog::new().0.into_iter().find(|(n, _)| *n == "ZENTITIES").unwrap().1;
        entities.retain(|e| e["ZNAME"] != missing);
        let unnamed = read_whole(&Catalog::new().with("ZENTITIES", entities));
        assert!(!unnamed.develop_read, "{missing}");
        assert!(says(&unnamed.warnings, "doesn't name the adjustment and default layers"), "{missing}: {:?}", unnamed.warnings);
    }

    let two = Catalog::new().with("ZVARIANTLAYER", vec![ok.clone(), layer(2, 17, 7, json!({"ZEXPOSURE": 1.0}))]);
    let damaged = try_read(&sqlite_damaged(&two.0, &[("ZVARIANTLAYER", 1)])).unwrap();
    assert!(!damaged.develop_read);
    assert!(says(&damaged.warnings, "Capture One table ZVARIANTLAYER: 1 record could not be read"), "{:?}", damaged.warnings);
    assert_eq!(damaged.warnings.iter().filter(|w| w.contains("ZVARIANTLAYER: 1 record")).count(), 1, "said once");

    // a damaged list of layer kinds may have lost one, such as the styles
    let entities = try_read(&sqlite_damaged(&Catalog::new().0, &[("ZENTITIES", 0)])).unwrap();
    assert!(!entities.develop_read);

    let bad_variant = read_whole(&layers(vec![ok.clone(), merged(layer(2, 17, 7, json!({})), json!({"ZVARIANT": "seven"}))]));
    assert!(!bad_variant.develop_read);

    // Levels that can't be read are not Levels at rest: that variant says so, the others were read whole
    let unreadable = read_whole(&layers(vec![ok.clone(), layer(2, 17, 7, json!({"ZLEVELSSHADOW": "dark"}))]));
    assert!(unreadable.develop_read);
    assert!(unreadable.photos.iter().any(|p| p.capture_one.as_deref().is_some_and(|d| d.unreadable)));
    assert!(says(&unreadable.warnings, "Capture One Levels: values could not be read"), "{:?}", unreadable.warnings);

    // a column by another name reads as unset
    let mut renamed = ok.clone();
    renamed.as_object_mut().unwrap().remove("ZEXPOSURE");
    let renamed = read_whole(&layers(vec![renamed]));
    assert!(!renamed.develop_read);
    assert!(says(&renamed.warnings, "no ZVARIANTLAYER.ZEXPOSURE column"), "{:?}", renamed.warnings);
}

#[test]
fn missing_tables_and_columns_are_reported() {
    for (table, what) in [
        ("ZVARIANTMETADATA", "ratings, colour tags, keywords, titles"),
        ("ZKEYWORD", "the keyword hierarchy"),
        ("ZCOLLECTION", "albums, groups"),
        ("ZDOCUMENTCONTENT", "albums, groups"),
        ("ZIMAGEINCOLLECTION", "albums, groups"),
        ("ZVARIANTINCOLLECTION", "albums, groups"),
        ("ZENTITIES", "albums, groups"),
    ] {
        let read = read(&Catalog::new().without(table));
        let line = read.warnings.iter().find(|w| w.contains("table(s)")).unwrap_or_else(|| panic!("{table}: {:?}", read.warnings));
        assert!(line.contains(table) && line.contains(what), "{table}: {line}");
    }
    let renamed = Catalog::new().with("ZVARIANTMETADATA", vec![json!({"Z_PK": 1, "ZLAYER": 107, "ZRATING": 4})]);
    let read = read(&renamed);
    for column in ["ZVARIANTMETADATA.ZBASIC_RATING", "ZVARIANTMETADATA.ZCONTENT_KEYWORDS"] {
        assert!(says(&read.warnings, column), "{column}: {:?}", read.warnings);
    }
}

#[test]
fn metadata_that_matches_no_photo_is_reported() {
    let read = read(&Catalog::new().with("ZVARIANT", vec![merged(variant(7, 1), json!({"ZADJUSTMENTLAYER": 999}))]));
    assert!(says(&read.warnings, "could be matched to a photo"), "{:?}", read.warnings);
}

#[test]
fn repeated_image_records_are_refused_before_variants_multiply() {
    let twice = Catalog::new().with("ZIMAGE", vec![image(1, "a.NEF"), image(1, "a.NEF")]).with("ZVARIANT", vec![variant(7, 1), variant(8, 1)]);
    let error = try_read(&twice.bytes()).unwrap_err();
    assert!(error.contains("image 1 more than once") && error.contains("repair"), "{error}");
    // a repeated variant record is left out and said, and the rest imports
    let read = read(&Catalog::new().with("ZVARIANT", vec![variant(7, 1), variant(7, 1)]));
    assert_eq!(source_ids(&read), vec![7]);
    assert!(says(&read.warnings, "1 variant record(s) repeat"), "{:?}", read.warnings);
}

/// Metadata many variants share is kept once for each of them, so each copy counts against the read's budget.
#[test]
fn metadata_shared_by_many_variants_counts_against_the_memory_budget() {
    let variants: Vec<Value> = (1..=30).map(|pk| merged(variant(pk, 1), json!({"ZADJUSTMENTLAYER": 500}))).collect();
    let shared = meta(500, json!({"ZCONTENT_DESCRIPTION": "x".repeat(900), "ZCONTENT_KEYWORDS": "y".repeat(100)}));
    let catalog = Catalog::new().with("ZVARIANT", variants).with("ZVARIANTMETADATA", vec![shared]);
    let dir = Dir::new("budget");
    let db = dir.database(&catalog.bytes());
    let within = |limit: usize| {
        let cancel = AtomicBool::new(false);
        let (mut reader, guard) = open_catalog(&db, &cancel).unwrap();
        reader.limit_memory(limit);
        read_opened(&db, &reader, &guard, &cancel, &AtomicUsize::new(0))
    };
    assert_eq!(within(1 << 20).unwrap().photos.len(), 30);
    // the tables alone fit; thirty copies of the packet don't
    let error = within(48_000).unwrap_err();
    assert!(error.contains("Capture One photos") && error.contains("more memory"), "{error}");
}

#[test]
fn keywords_that_differ_only_in_case_are_one() {
    let read = read(
        &Catalog::new().with("ZVARIANTMETADATA", vec![meta(107, json!({"ZCONTENT_KEYWORDS": "Paris||0,paris||1,animals||2,Animals|Birds||3"}))]),
    );
    assert_eq!(read.photos[0].keywords, ["Paris", "Animals|Birds"]);
}

#[test]
fn a_deep_or_looping_keyword_is_reported() {
    let deep = "a|".repeat(MAX_LEVELS + 1);
    let catalog = Catalog::new()
        .with("ZKEYWORD", vec![json!({"Z_PK": 1, "ZNAME": "Loop", "ZPARENT": 1})])
        .with("ZVARIANTMETADATA", vec![meta(107, json!({"ZCONTENT_KEYWORDS": format!("{deep},Loop")}))]);
    let read = read(&catalog);
    assert!(says(&read.warnings, "1 photo(s) had a keyword more than 128 levels deep"), "{:?}", read.warnings);
    assert!(says(&read.warnings, "1 photo(s) had a keyword whose parents loop"), "{:?}", read.warnings);
}

#[test]
fn iptc_the_library_has_no_field_for_is_reported() {
    for (column, name) in NO_LIBRARY_FIELD {
        let read = read(&Catalog::new().with("ZVARIANTMETADATA", vec![meta(107, json!({*column: "typed"}))]));
        let line = format!("Capture One {name}: filled in on 1 photo(s), not imported");
        assert!(says(&read.warnings, &line), "{column}: {:?}", read.warnings);
        assert!(read.photos[0].xmp.contains("typed"), "the value stays in the packet the archive keeps");
    }
    let catalog = two_images().with(
        "ZVARIANTMETADATA",
        vec![meta(107, json!({"ZSTATUS_PROVIDER": "c", "ZSTATUS_SOURCE": "s"})), meta(108, json!({"ZSTATUS_SOURCE": "s"})), meta(109, json!({}))],
    );
    let read = read(&catalog);
    assert!(says(&read.warnings, "Capture One Credit, Source: filled in on 2 photo(s)"), "{:?}", read.warnings);
    let empty = read_one(json!({"ZSTATUS_PROVIDER": "  ", "ZSTATUS_SOURCE": null}));
    assert!(!says(&empty.warnings, "not imported"), "{:?}", empty.warnings);
}

/// The default catalog with these values on its variant's metadata.
fn read_one(values: Value) -> CatalogImport {
    read(&Catalog::new().with("ZVARIANTMETADATA", vec![meta(107, values)]))
}

#[test]
fn other_filled_iptc_columns_are_reported_and_internal_ones_are_not() {
    let read = read_one(json!({"ZCONTACT_EMAIL": "a@example.test", "ZIMAGE_SCENE": " ", "ZCONTENT_FLAG": 1, "ZINTERNAL": "x", "ZSTATUS_TITLE": "t"}));
    let line = "Capture One metadata the import doesn't bring across: contact email (1 photo(s)). Keep your Capture One catalog if you need it";
    assert!(read.warnings.iter().any(|w| w == line), "{:?}", read.warnings);
    let many: serde_json::Map<String, Value> = (1..=7).map(|i| (format!("ZCONTACT_F{i}"), json!("v"))).collect();
    let read = read_one(Value::Object(many));
    assert!(says(&read.warnings, "contact f5 (1 photo(s)), 2 more."), "{:?}", read.warnings);
}

/// Every IPTC column reaches its XMP property and, where the library has a field, that field.
#[test]
fn every_iptc_column_reaches_its_tag_and_field() {
    type Field = fn(&lcc_catalog::Meta) -> &str;
    let fields: &[(&str, &str, Option<Field>)] = &[
        ("ZCONTENT_HEADLINE", "photoshop:Headline", Some(|m| &m.headline)),
        ("ZCONTENT_DESCRIPTIONWRITER", "photoshop:CaptionWriter", Some(|m| &m.description_writer)),
        ("ZIMAGE_CITY", "photoshop:City", Some(|m| &m.city)),
        ("ZIMAGE_STATE", "photoshop:State", Some(|m| &m.state)),
        ("ZIMAGE_COUNTRY", "photoshop:Country", Some(|m| &m.country)),
        ("ZSTATUS_INSTRUCTIONS", "photoshop:Instructions", None),
        ("ZSTATUS_JOBIDENTIFIER", "photoshop:TransmissionReference", None),
        ("ZSTATUS_PROVIDER", "photoshop:Credit", None),
        ("ZSTATUS_SOURCE", "photoshop:Source", None),
        ("ZCONTENT_CATEGORY", "photoshop:Category", Some(|m| &m.category)),
        ("ZCONTACT_CREATORSTITLE", "photoshop:AuthorsPosition", Some(|m| &m.contact.job_title)),
        ("ZIMAGE_LOCATION", "Iptc4xmpCore:Location", Some(|m| &m.location)),
        ("ZIMAGE_ISOCOUNTRYCODE", "Iptc4xmpCore:CountryCode", Some(|m| &m.country_code)),
        ("ZIMAGE_INTELLECTUALGENRE", "Iptc4xmpCore:IntellectualGenre", None),
        ("ZSTATUS_TITLE", "dc:title", Some(|m| &m.title)),
        ("ZCONTENT_DESCRIPTION", "dc:description", Some(|m| &m.caption)),
        ("ZSTATUS_COPYRIGHTNOTICE", "dc:rights", Some(|m| &m.copyright)),
        ("ZSTATUS_USAGETERMS", "xmpRights:UsageTerms", Some(|m| &m.usage_terms)),
        ("ZCONTACT_CREATOR", "dc:creator", Some(|m| &m.creator)),
    ];
    assert_eq!(fields.len(), IPTC_SIMPLE.len() + IPTC_ALT.len() + 1, "a column added to the import is added here");
    // one value each, told apart by the column (a category code is three characters)
    let value = |column: &str| if column == "ZCONTENT_CATEGORY" { "abc".to_string() } else { format!("value of {column}") };
    let values: serde_json::Map<String, Value> = fields.iter().map(|(c, ..)| (c.to_string(), json!(value(c)))).collect();
    let catalog = Catalog::new().with("ZVARIANTMETADATA", vec![meta(107, Value::Object(values))]);
    let xmp = read(&catalog).photos[0].xmp.clone();
    let (s, _) = import(&catalog);
    let meta = photo(&s, "a.NEF", None).meta;
    for (column, tag, field) in fields {
        let text = value(column);
        let element = xmp.split(&format!("<{tag}>")).nth(1).and_then(|rest| rest.split(&format!("</{tag}>")).next()).unwrap_or_default();
        assert!(element.contains(&text), "{column} under {tag}: {xmp}");
        if let Some(field) = field {
            assert_eq!(field(&meta), text, "{column}");
        }
    }
}

/// What XML can't hold is dropped and a carriage return survives, as in the packets `lcc_meta` writes.
#[test]
fn the_iptc_packet_keeps_text_as_the_apps_own_writer_does() {
    let stated = "a\u{1}\u{FFFE}\u{FFFF}b\r\nc\rd\te <&\"> \u{FFFD}\u{1F989}";
    let packet = iptc_xmp(&|column| (column == "ZSTATUS_TITLE" || column == "ZCONTENT_HEADLINE").then(|| stated.to_string()));
    assert!(!packet.contains(['\r', '\u{1}', '\u{FFFE}', '\u{FFFF}']), "{packet:?}");
    let own = lcc_meta::write_xmp(&lcc_meta::Metadata { title: Some(stated.into()), headline: Some(stated.into()), ..Default::default() }, None);
    let read = |packet: &str| {
        let m = lcc_meta::parse_xmp(packet).unwrap().metadata;
        (m.title, m.headline)
    };
    assert_eq!(read(&packet), read(&own));
    assert_eq!(read(&packet).1.as_deref(), Some("ab\r\nc\rd\te <&\"> \u{FFFD}\u{1F989}"));
}

#[test]
fn a_variants_order_is_its_index_not_its_record_number() {
    let catalog = Catalog::new()
        .with("ZVARIANT", vec![merged(variant(7, 1), json!({"ZINDEX": 1})), merged(variant(8, 1), json!({"ZINDEX": 0}))])
        .with("ZVARIANTMETADATA", vec![meta(107, json!({"ZBASIC_RATING": 1})), meta(108, json!({"ZBASIC_RATING": 5}))])
        .with("ZVARIANTLAYER", vec![layer(1, 18, 7, json!({})), layer(2, 18, 8, json!({})), layer(3, 17, 8, json!({"ZEXPOSURE": 1.0}))]);
    let (s, _) = import(&catalog);
    let (master, copy) = (photo(&s, "a.NEF", None), photo(&s, "a.NEF", Some("Variant 2")));
    assert_eq!((master.rating, master.develop.light.exposure), (5, 1.0), "the variant with the lower index is the photo");
    assert_eq!((copy.rating, copy.develop.light.exposure), (1, 0.0));
    assert_eq!(copy.copy_of, Some(master.id));
}

#[test]
fn images_in_the_catalog_trash_are_left_out_and_said() {
    let catalog = two_images().with("ZIMAGE", vec![image(1, "a.NEF"), merged(image(2, "b.NEF"), json!({"ZISTRASHED": 1}))]);
    let read = read(&catalog);
    assert_eq!(source_ids(&read), vec![7, 9]);
    assert!(says(&read.warnings, "1 image(s) in Capture One's catalog trash were left out"), "{:?}", read.warnings);
}

#[test]
fn the_combined_metadata_wins_then_the_adjustment_then_the_default() {
    let titled = |layer: i64, title: Value, headline: Value, city: Value, rating: Value| {
        meta(layer, json!({"ZSTATUS_TITLE": title, "ZCONTENT_HEADLINE": headline, "ZIMAGE_CITY": city, "ZBASIC_RATING": rating}))
    };
    let catalog = Catalog::new()
        .with("ZVARIANT", vec![merged(variant(7, 1), json!({"ZCOMBINEDSETTINGS": 1, "ZADJUSTMENTLAYER": 2, "ZDEFAULTLAYER": 3}))])
        .with(
            "ZVARIANTMETADATA",
            // the rows in the opposite order of their precedence
            vec![
                titled(3, json!("default"), json!("default"), json!("default"), json!(1)),
                titled(2, json!("adjustment"), json!("adjustment"), Value::Null, json!(2)),
                titled(1, json!("combined"), json!(""), Value::Null, json!(3)),
            ],
        );
    let (s, _) = import(&catalog);
    let p = photo(&s, "a.NEF", None);
    assert_eq!(p.meta.title, "combined");
    assert_eq!(p.meta.headline, "adjustment", "an empty text in a higher layer states nothing");
    assert_eq!(p.meta.city, "default");
    assert_eq!(p.rating, 3);
}

#[test]
fn a_negative_rating_is_a_reject_and_stars_stop_at_five() {
    for (stored, rating, flag) in
        [(-1, 0, lcc_catalog::Flag::Reject), (0, 0, Default::default()), (5, 5, Default::default()), (6, 5, Default::default())]
    {
        let (s, _) = import(&Catalog::new().with("ZVARIANTMETADATA", vec![meta(107, json!({"ZBASIC_RATING": stored}))]));
        let p = photo(&s, "a.NEF", None);
        assert_eq!((p.rating, p.flag), (rating, flag), "{stored}");
    }
}

/// Three images in album 2.
fn album_of_three() -> Catalog {
    Catalog::new()
        .with("ZIMAGE", vec![image(1, "a.NEF"), image(2, "b.NEF"), image(3, "c.NEF")])
        .with("ZVARIANT", vec![variant(7, 1), variant(8, 2), variant(9, 3), merged(variant(10, 1), json!({"ZINDEX": 1}))])
        .with("ZCOLLECTION", vec![collection(1, SYSTEM, 0, "Catalog"), collection(2, ALBUM, 1, "Order")])
        .with("ZIMAGEINCOLLECTION", vec![image_member(1, 2, 1), image_member(2, 2, 2), image_member(3, 2, 3)])
}

#[test]
fn the_arranged_order_of_an_album_is_kept() {
    let catalog = album_of_three().with("ZIMAGEINCOLLECTIONPROPERTIES", vec![position(2, 1, 20), position(2, 2, 10), position(2, 3, 0)]);
    assert_eq!(album_order(&read(&catalog), 2), vec![9, 8, 7]);
    assert_eq!(album_order(&read(&album_of_three()), 2), vec![7, 8, 9], "unarranged: as added");
}

#[test]
fn a_virtual_copy_goes_where_its_image_is_in_an_album() {
    // the copy's membership row has a low number, which is no place in the images' order
    let catalog = album_of_three()
        .with("ZIMAGEINCOLLECTIONPROPERTIES", vec![position(2, 1, 20), position(2, 2, 10), position(2, 3, 30)])
        .with("ZVARIANTINCOLLECTION", vec![variant_member(1, 2, 10)]);
    assert_eq!(album_order(&read(&catalog), 2), vec![8, 7, 10, 9]);
    let unarranged = album_of_three().with("ZVARIANTINCOLLECTION", vec![variant_member(1, 2, 10)]);
    assert_eq!(album_order(&read(&unarranged), 2), vec![7, 10, 8, 9]);
    // an image the user never placed comes after the placed ones
    let partly = album_of_three().with("ZIMAGEINCOLLECTIONPROPERTIES", vec![position(2, 3, 50)]);
    assert_eq!(album_order(&read(&partly), 2), vec![9, 7, 8]);
}

#[test]
fn system_trash_and_smart_collections_stay_out_and_groups_nest_without_images() {
    let catalog = two_images()
        .with(
            "ZCOLLECTION",
            vec![
                merged(collection(1, SYSTEM, 0, "Catalog"), json!({"ZTRASHCOLLECTION": 3})),
                collection(2, SYSTEM, 1, "Recent Imports"),
                collection(3, SYSTEM, 1, "Trash"),
                collection(4, ALBUM, 3, "In the trash"),
                collection(5, PROJECT, 1, "Outer"),
                collection(6, PROJECT, 5, "Inner"),
                collection(7, ALBUM, 6, "Deep"),
                collection(8, SMART, 5, "Five stars"),
                collection(9, SMART, 2, "Built in"),
                merged(collection(10, SYSTEM, 1, "Recent Captures"), json!({"ZLASTCAPTURESCOLLECTION": 10})),
                merged(collection(11, ALBUM, 1, "Names the system ones"), json!({"ZLASTIMPORTSCOLLECTION": 2})),
                collection(12, ALBUM, 2, "Under recent imports"),
            ],
        )
        // a project lists its albums' images as its own
        .with("ZIMAGEINCOLLECTION", vec![image_member(1, 5, 1), image_member(2, 6, 1), image_member(3, 7, 1), image_member(4, 3, 2)]);
    let read = read(&catalog);
    let mut names: Vec<&str> = read.collections.iter().map(|c| text(c, "name")).collect();
    names.sort_unstable();
    assert_eq!(names, ["Deep", "Inner", "Names the system ones", "Outer"]);
    assert_eq!(read.members.len(), 1, "groups take no images: {:?}", read.members);
    assert_eq!(album_order(&read, 7), vec![7]);
    let smart: Vec<&String> = read.warnings.iter().filter(|w| w.contains("smart album")).collect();
    assert_eq!(smart, ["smart album “Five stars”: its search rules aren't read yet; not imported"]);
    assert_eq!(read.warnings.len(), 1, "{:?}", read.warnings);
}

#[test]
fn collections_that_cannot_be_placed_or_are_of_an_unknown_kind_are_reported() {
    let catalog = two_images()
        .with(
            "ZCOLLECTION",
            vec![
                collection(1, SYSTEM, 0, "Catalog"),
                collection(2, UNKNOWN, 1, "Mystery with photos"),
                collection(3, UNKNOWN, 1, "Mystery with albums"),
                collection(4, ALBUM, 3, "Under the mystery"),
                collection(5, UNKNOWN, 1, "Empty mystery"),
                collection(6, ALBUM, 99, "Orphan"),
                json!({"Z_PK": null, "Z_ENT": ALBUM, "ZPARENT": 1, "ZNAME": "No number", "ZTRASHCOLLECTION": null}),
            ],
        )
        .with("ZIMAGEINCOLLECTION", vec![image_member(1, 2, 1)]);
    let read = read(&catalog);
    assert!(read.collections.is_empty(), "{:?}", read.collections);
    let line = read.warnings.iter().find(|w| w.contains("kind the app doesn't know")).unwrap();
    assert!(line.contains("2 collection(s)") && line.contains("Mystery with photos") && line.contains("Mystery with albums"), "{line}");
    assert!(!line.contains("Empty mystery"), "{line}");
    assert!(
        says(&read.warnings, "1 album(s) or group(s) were not imported because a group above them is missing or damaged: “Orphan”"),
        "{:?}",
        read.warnings
    );
    assert!(says(&read.warnings, "1 record(s) have a record number or a link"), "{:?}", read.warnings);
}

/// A record number that isn't a whole number names no record: rounding it or reading it as 0 would put a
/// variant or an album place on another photo.
#[test]
fn a_damaged_link_attaches_nothing_and_is_reported() {
    for bad in [json!(1.5), json!("2")] {
        let catalog = two_images()
            .with("ZVARIANT", vec![variant(7, 1), variant(8, 2), merged(variant(9, 1), json!({"ZIMAGE": bad.clone()}))])
            .with("ZCOLLECTION", vec![collection(1, SYSTEM, 0, "Catalog"), collection(2, ALBUM, 1, "Album")])
            .with("ZIMAGEINCOLLECTION", vec![merged(image_member(1, 2, 1), json!({"ZIMAGE": bad.clone()}))]);
        let read = read(&catalog);
        assert_eq!(source_ids(&read), vec![7, 8], "{bad}");
        assert!(read.members.is_empty(), "{bad}: {:?}", read.members);
        assert!(says(&read.warnings, "2 record(s) have a record number or a link"), "{bad}: {:?}", read.warnings);
    }
    // a whole number stored as a real is the number
    let read = read(&Catalog::new().with("ZVARIANT", vec![merged(variant(7, 1), json!({"ZIMAGE": 1.0}))]));
    assert_eq!(source_ids(&read), vec![7]);
}

#[test]
fn a_file_or_folder_that_names_a_drive_is_not_opened() {
    assert!(has_drive_form("C:a.NEF") && has_drive_form("b:W"));
    assert!(has_drive_form("a:"), "a lone drive is one too");
    assert!(!has_drive_form("ab:c") && !has_drive_form("1:c") && !has_drive_form("C") && !has_drive_form(""));
    let mac = |relative: &str| json!({"Z_PK": 1, "ZWINROOT": "Q:\\", "ZMACROOT": "/Volumes/Gone", "ZRELATIVEPATH": relative});
    let inside = |relative: &str| json!({"Z_PK": 1, "ZISRELATIVE": 1, "ZRELATIVEPATH": relative});
    for (what, location, name) in
        [("file", mac("Photos"), "C:a.NEF"), ("folder", mac("C:Photos"), "a.NEF"), ("folder in the catalog", inside("./B:W"), "a.NEF")]
    {
        let read = read(&Catalog::new().with("ZPATHLOCATION", vec![location]).with("ZIMAGE", vec![image(1, name)]));
        // only Windows has drives: elsewhere these are ordinary names (the Finder stores "B/W" as "B:W")
        let refused = matches!(read.photos[0].original, Original::Refused(_));
        assert_eq!(refused, cfg!(windows), "{what}: {:?}", read.photos[0].original);
        assert_eq!(says(&read.warnings, "are not opened"), cfg!(windows), "{what}: {:?}", read.warnings);
    }
}

#[test]
fn a_volume_name_alone_is_not_looked_for_under_the_catalog() {
    let dir = Dir::new("volume");
    // what resolving the bare name against the catalog's folder would find
    std::fs::create_dir_all(dir.0.join("Backup").join("Photos")).unwrap();
    std::fs::write(dir.0.join("Backup").join("Photos").join("a.NEF"), b"another file").unwrap();
    let location = json!({"Z_PK": 1, "ZVOLUME": "Backup", "ZRELATIVEPATH": "Photos"});
    let db = dir.database(&Catalog::new().with("ZPATHLOCATION", vec![location]).bytes());
    let read = read_path(&db).unwrap();
    assert_eq!(read.photos[0].original, Original::NotHere);
    assert_eq!(read.photos[0].path, Path::new("Backup").join("Photos").join("a.NEF").to_string_lossy());
    assert!(says(&read.warnings, "only by its volume name"), "{:?}", read.warnings);
}

#[test]
fn a_camera_held_on_its_side_gives_an_upright_size() {
    for (degrees, size) in [(0, (6000, 4000)), (90, (4000, 6000)), (180, (6000, 4000)), (270, (4000, 6000)), (-90, (4000, 6000))] {
        // nothing but the camera's defaults, and then with an edit of the variant's own
        for edit in [None, Some(0.5)] {
            let mut layers = vec![layer(1, 18, 7, json!({"ZROTATION": degrees}))];
            layers.extend(edit.map(|ev| layer(2, 17, 7, json!({"ZEXPOSURE": ev}))));
            let (s, _) = import(&Catalog::new().with("ZVARIANTLAYER", layers));
            let p = photo(&s, "a.NEF", None);
            assert_eq!((p.width, p.height), size, "{degrees} {edit:?}");
            assert_eq!(p.develop.orientation, lcc_geom::Orientation::Normal, "the camera's turn is the file's own");
        }
    }
}

#[test]
fn other_databases_in_the_catalog_folder_are_said() {
    let dir = Dir::new("several");
    let catalog = dir.0.join("Shoots.cocatalog");
    std::fs::create_dir_all(&catalog).unwrap();
    let bytes = Catalog::new().bytes();
    std::fs::write(catalog.join("Shoots.cocatalogdb"), &bytes).unwrap();
    assert!(!says(&read_path(&catalog).unwrap().warnings, "database"), "one database");
    std::fs::write(catalog.join("Old.cocatalogdb"), &bytes).unwrap();
    let read = read_path(&catalog).unwrap();
    assert!(says(&read.warnings, "holds 1 other catalog database(s); only Shoots.cocatalogdb was imported"), "{:?}", read.warnings);
    // the database chosen by hand says nothing of the others
    assert!(!says(&read_path(&catalog.join("Old.cocatalogdb")).unwrap().warnings, "database"));
}

/// The folder is looked at up to a limit, and a folder past it is said.
#[test]
fn the_search_for_a_database_stops_at_its_limit() {
    let dir = Dir::new("limit");
    for n in 0..3 {
        std::fs::write(dir.0.join(format!("{n}.cocatalogdb")), b"").unwrap();
    }
    for (limit, found, truncated) in [(2, 2, true), (3, 3, false), (4, 3, false)] {
        let (databases, cut) = databases_in(&dir.0, limit);
        assert_eq!((databases.len(), cut), (found, truncated), "{limit}");
    }
    let chosen = dir.0.join("0.cocatalogdb");
    assert!(other_databases_line(&dir.0, &chosen, 2).is_some_and(|l| l.contains("other catalog database")));
    let single = Dir::new("many-files");
    let chosen = single.database(b"");
    std::fs::write(single.0.join("a.txt"), b"").unwrap();
    assert_eq!(other_databases_line(&single.0, &chosen, 2), None);
    assert!(other_databases_line(&single.0, &chosen, 1).is_some_and(|l| l.contains("more than 1 files")));
}

/// A Lightroom catalog and a Capture One catalog that say the same give the same library records.
#[test]
fn a_lightroom_and_a_capture_one_catalog_give_the_same_records() {
    use crate::lightroom_fixture::{Field as F, Table, text as t, write};
    let n = |v: i64| F::Integer(v);
    let table = |name: &'static str, columns: &'static str, rows: Vec<Vec<F>>| Table { name, columns, rows };
    let row_of = |id: i64, file: i64, master: F, rating: F, pick: i64, label: &str, copy: F| {
        vec![n(id), t(&format!("image-{id}")), t("RAW"), n(4000), n(6000), master, n(pick), rating, n(file), F::Real(0.0), t(label), copy]
    };
    let lightroom = vec![
        table(
            "AgLibraryRootFolder",
            "id_local INTEGER PRIMARY KEY, absolutePath, name, relativePathFromCatalog",
            vec![vec![n(1), t("/Volumes/Gone/"), t("Gone"), F::Null]],
        ),
        table("AgLibraryFolder", "id_local INTEGER PRIMARY KEY, pathFromRoot, rootFolder", vec![vec![n(1), t("Photos/"), n(1)]]),
        table(
            "AgLibraryFile",
            "id_local INTEGER PRIMARY KEY, folder, idx_filename",
            vec![vec![n(1), n(1), t("a.NEF")], vec![n(2), n(1), t("b.NEF")]],
        ),
        table(
            "Adobe_images",
            "id_local INTEGER PRIMARY KEY, id_global, fileFormat, fileHeight, fileWidth, masterImage, pick, rating, rootFile, touchTime, colorLabels, copyName",
            vec![
                row_of(1, 1, F::Null, n(3), 0, "Red", F::Null),
                row_of(2, 2, F::Null, F::Null, -1, "", F::Null),
                row_of(3, 1, n(1), n(5), 0, "Green", t("Variant 2")),
            ],
        ),
        table(
            "AgLibraryKeyword",
            "id_local INTEGER PRIMARY KEY, name, parent",
            vec![vec![n(1), t("Places"), F::Null], vec![n(2), t("Coast"), n(1)], vec![n(3), t("Owls"), F::Null]],
        ),
        table(
            "AgLibraryKeywordImage",
            "id_local INTEGER PRIMARY KEY, image, tag",
            vec![vec![n(1), n(1), n(2)], vec![n(2), n(1), n(3)], vec![n(3), n(3), n(2)], vec![n(4), n(3), n(3)]],
        ),
        table(
            "AgLibraryCollection",
            "id_local INTEGER PRIMARY KEY, creationId, name, parent",
            vec![vec![n(1), t("com.adobe.ag.library.group"), t("Trips"), F::Null], vec![n(2), t("com.adobe.ag.library.collection"), t("Best"), n(1)]],
        ),
        table("AgLibraryCollectionImage", "id_local INTEGER PRIMARY KEY, collection, image", vec![vec![n(1), n(2), n(2)], vec![n(2), n(2), n(3)]]),
    ];
    let capture_one = two_images()
        .with(
            "ZVARIANTMETADATA",
            vec![
                meta(107, json!({"ZBASIC_RATING": 3, "ZCOLOR_TAG_INDEX": 1, "ZCONTENT_KEYWORDS": "Places||0,Places|Coast||1,Owls||2"})),
                meta(108, json!({"ZBASIC_RATING": -1})),
                meta(109, json!({"ZBASIC_RATING": 5, "ZCOLOR_TAG_INDEX": 4, "ZCONTENT_KEYWORDS": "Places||0,Places|Coast||1,Owls||2"})),
            ],
        )
        .with("ZCOLLECTION", vec![collection(1, SYSTEM, 0, "Catalog"), collection(2, PROJECT, 1, "Trips"), collection(3, ALBUM, 2, "Best")])
        .with("ZIMAGEINCOLLECTION", vec![image_member(1, 3, 2)])
        .with("ZVARIANTINCOLLECTION", vec![variant_member(1, 3, 9)]);

    let records = |s: &crate::Session| {
        let label = |id: lcc_catalog::PhotoId| {
            let p = s.catalog.photo(id).unwrap();
            format!("{} {}", p.file_name, p.copy_name.clone().unwrap_or_default())
        };
        let mut photos: Vec<String> = s
            .catalog
            .photos()
            .map(|p| {
                let mut keywords = p.meta.keywords.clone();
                keywords.sort();
                format!("{} {:?} {:?} {:?} {keywords:?} copy of {:?}", label(p.id), p.rating, p.flag, p.label, p.copy_of.map(label))
            })
            .collect();
        photos.sort();
        let mut albums: Vec<String> = s
            .catalog
            .albums()
            .map(|a| {
                let mut members: Vec<String> = a.photos.iter().map(|id| label(*id)).collect();
                members.sort();
                format!("{} {} in {:?}: {members:?}", a.name, a.folder, a.parent.and_then(|p| s.catalog.album(p)).map(|p| &p.name))
            })
            .collect();
        albums.sort();
        (photos, albums)
    };
    let dir = Dir::new("parity");
    let lrcat = dir.0.join("Test.lrcat");
    write(&lrcat, &lightroom);
    let mut a = crate::Session::new();
    crate::lightroom_catalog::import(&mut a, &lrcat, false).unwrap();
    let mut b = crate::Session::new();
    crate::lightroom_catalog::import(&mut b, &dir.database(&capture_one.bytes()), false).unwrap();
    let (lr, c1) = (records(&a), records(&b));
    assert_eq!(lr.0.len(), 3, "{lr:#?}");
    assert_eq!(lr.1.len(), 2, "{lr:#?}");
    assert_eq!(lr, c1);
}

/// Collections are followed up to [`MAX_DEPTH`] records below the root; a deeper one is left out and said.
#[test]
fn a_chain_of_groups_is_followed_to_its_limit() {
    use crate::lightroom_fixture::{Field, Table, text as t, write};
    let n = |v: usize| Field::Integer(v as i64);
    let table = |name: &'static str, columns: &'static str, rows: Vec<Vec<Field>>| Table { name, columns, rows };
    for records in [MAX_DEPTH - 1, MAX_DEPTH, MAX_DEPTH + 1] {
        // groups 2.., each in the one before it, and an album at the bottom
        let row = |pk: usize, entity: i64, name: &str| vec![n(pk), n(entity as usize), n(pk - 1), t(name)];
        let mut collections = vec![row(1, SYSTEM, "Catalog")];
        collections.extend((2..=records).map(|pk| row(pk, PROJECT, "g")));
        collections.push(row(records + 1, ALBUM, "bottom"));
        // (a fixture with larger pages than `sqlite`'s, which a chain this long doesn't fit; its first number
        // is the row's own, so each table declares it the primary key)
        let tables = [
            table("ZPATHLOCATION", "Z_PK INTEGER PRIMARY KEY, ZMACROOT", vec![]),
            table("ZIMAGE", "Z_PK INTEGER PRIMARY KEY, ZIMAGEFILENAME", vec![]),
            table("ZVARIANT", "Z_PK INTEGER PRIMARY KEY, ZIMAGE", vec![]),
            table("ZENTITIES", "Z_ENT INTEGER PRIMARY KEY, ZNAME", vec![vec![n(2), t("AlbumCollection")], vec![n(7), t("ProjectCollection")]]),
            table("ZCOLLECTION", "Z_PK INTEGER PRIMARY KEY, Z_ENT, ZPARENT, ZNAME", collections),
            table("ZDOCUMENTCONTENT", "Z_PK INTEGER PRIMARY KEY, ZROOTCOLLECTION", vec![vec![n(1), n(1)]]),
        ];
        let dir = Dir::new("chain");
        let db = dir.0.join("Chain.cocatalogdb");
        write(&db, &tables);
        let read = read_path(&db).unwrap();
        let kept = read.collections.iter().any(|c| text(c, "name") == "bottom");
        assert_eq!(kept, records <= MAX_DEPTH, "{records}");
        assert_eq!(says(&read.warnings, "“bottom”"), records > MAX_DEPTH, "{records}: {:?}", read.warnings);
    }
}

#[test]
fn extreme_numbers_and_shapes_do_not_panic() {
    for (number, degrees) in [(i64::MAX, 1e308), (i64::MIN, -1e308), (-1, 45.0), (0, 0.0)] {
        let catalog = two_images()
            .with("ZVARIANT", vec![merged(variant(7, 1), json!({"ZINDEX": number})), merged(variant(9, 1), json!({"ZINDEX": number}))])
            .with(
                "ZVARIANTMETADATA",
                vec![meta(107, json!({"ZBASIC_RATING": number, "ZCOLOR_TAG_INDEX": number, "ZCONTENT_KEYWORDS": "||,|,a||||,\u{130}"}))],
            )
            .with("ZCOLLECTION", vec![collection(1, SYSTEM, 0, "Catalog"), collection(2, ALBUM, 1, ""), collection(number, PROJECT, number, "loop")])
            .with("ZIMAGEINCOLLECTION", vec![image_member(number, 2, 1), image_member(2, 2, number)])
            .with("ZVARIANTINCOLLECTION", vec![variant_member(number, 2, 9), variant_member(1, number, number)])
            .with("ZIMAGEINCOLLECTIONPROPERTIES", vec![position(2, 1, number)])
            .with("ZVARIANTLAYER", vec![layer(number, 18, 7, json!({"ZROTATION": degrees})), layer(2, 18, 9, json!({"ZROTATION": "turned"}))]);
        let read = try_read(&catalog.bytes());
        assert!(read.is_ok(), "{number} {degrees}: {read:?}");
    }
}

#[test]
fn an_appledouble_file_is_not_another_database() {
    let dir = Dir::new("appledouble");
    let db = dir.database(&two_images().bytes());
    std::fs::write(dir.0.join("._Test.cocatalogdb"), b"resource fork").unwrap();
    std::fs::write(dir.0.join("._Another.cocatalogdb"), b"resource fork").unwrap();
    assert_eq!(database_file(&dir.0).as_deref(), Some(db.as_path()));
    assert_eq!(other_databases_line(&dir.0, &db, 100), None);
}
