//! What another device's value does to the hash of a photo record (`lcc_catalog::record::fp`).

use lcc_catalog::record::fp;
use lcc_develop::DevelopSettings;
use serde_json::json;

use crate::Session;

#[test]
fn device_sync_takes_edited_from_the_other_device_so_the_hash_changes_though_no_history_step_is_added() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let hash = |s: &Session| fp(s.catalog.photo(id).unwrap()).unwrap();
    let before = hash(&s);
    let steps = s.catalog.photo(id).unwrap().history.len();
    let mut d = DevelopSettings::default();
    d.light.exposure = 0.9;
    // the real function that writes the other device's value of a field
    super::record::apply(&mut s, id, "develop", &json!({"s": d})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().develop.light.exposure, 0.9);
    assert!(s.catalog.photo(id).unwrap().edited.is_some(), "edited is set from the clock of this device");
    assert_eq!(s.catalog.photo(id).unwrap().history.len(), steps, "no History step");
    assert_ne!(hash(&s), before, "device sync changes the record");
    // a device that sends default settings makes the photo unedited again
    let after = hash(&s);
    super::record::apply(&mut s, id, "develop", &json!({"s": DevelopSettings::default()})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().edited, None);
    assert_ne!(hash(&s), after);
    // its other fields are compared fields
    let before = hash(&s);
    super::record::apply(&mut s, id, "rating", &json!(4)).unwrap();
    assert_ne!(hash(&s), before);
}
