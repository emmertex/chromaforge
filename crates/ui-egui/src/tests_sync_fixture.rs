//! A made-up three-device sync for the Sync tab's tests and pictures: this phone, a desktop PC and a laptop.

use serde_json::{Value, json};

fn theirs(id: &str, name: &str, photos: u64, have: u64, take: &str) -> Value {
    json!({"id": id, "kind": "collection", "name": name, "owner": "pc", "ownerName": "Desktop PC", "mine": false, "grant": "sync",
        "take": take, "most": "fullSync", "letters": "RT", "photos": photos,
        "progress": [{"depth": "thumb", "have": have, "want": photos}], "details": {"have": photos, "want": photos}})
}

/// `sync.status` on the phone, with `link` as its link to the desktop PC.
pub(crate) fn status(link: Value) -> Value {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let mine = |id: &str, kind: &str, name: &str, photos: u64, grant: &str| {
        json!({"id": id, "kind": kind, "name": name, "owner": "me", "ownerName": "Phone", "mine": true, "grant": grant,
            "take": "none", "most": "none", "letters": "LF", "photos": photos, "progress": []})
    };
    json!({
        "name": "Phone", "running": true, "found": [], "pairing": null, "offers": [],
        "addresses": ["192.168.1.42:7979", "100.64.0.7:7979"],
        "paired": [
            {"deviceId": "pc", "name": "Desktop PC", "online": true, "address": "100.64.0.5:7979"},
            {"deviceId": "lap", "name": "Laptop", "online": false, "address": ""}
        ],
        "links": {"pc": link, "lap": {"running": false, "last": now - 93_000, "error": null}},
        "catalogue": {
            "name": "Main", "photos": 23_062, "unkeyed": 0, "undecided": [], "cameraRoll": "DCIM",
            "group": {"mode": "catalogue", "invited": [], "devices": [
                {"deviceId": "me", "name": "Phone", "me": true, "online": true, "paired": false},
                {"deviceId": "pc", "name": "Desktop PC", "online": true, "paired": true},
                {"deviceId": "lap", "name": "Laptop", "online": false, "paired": true}
            ]},
            "progress": [{"depth": "thumb", "have": 13_350, "want": 22_550}],
            "details": {"have": 22_550, "want": 22_550},
            "everything": {"pc": "thumbnails"}, "everythingChosen": ["pc"],
            "collections": [
                theirs("c2026", "2026", 1_840, 1_840, "thumbnails"),
                theirs("c2025", "2025", 2_310, 2_310, "thumbnails"),
                theirs("archive", "Archive 2010–2019", 18_400, 9_200, "thumbnails"),
                mine("roll", "cameraRoll", "Camera Roll - Phone", 412, "serve"),
                mine("unfiled:me", "unfiled", "", 0, "none"),
            ],
        },
    })
}

/// An exchange that runs.
pub(crate) fn running() -> Value {
    json!({"running": true, "last": 0, "error": null, "sent": 0, "received": 31, "files": 0})
}

/// One that was cut off and carries on by itself.
pub(crate) fn interrupted() -> Value {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    json!({"running": false, "last": now - 300, "error": null, "interrupted": true, "sent": 0, "received": 31, "files": 0})
}

/// One that was cut off, the other device not answering the last try.
pub(crate) fn paused() -> Value {
    let mut link = interrupted();
    link["unheard"] = json!(1);
    link
}
