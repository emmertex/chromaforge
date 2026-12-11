//! `print.template.import`: what is left of the old File ▸ Print dialog's commands.
//!
//! Printing is the Print module's (`printui.*` in the app, `print.render` and
//! `export.contactSheet` headless, see `docs/print.md`). The dialog's `.lcprint` template files
//! are not read any more: importing one is refused with what to do instead, whatever the file
//! holds, so a script that still asks gets an answer rather than a missing command.
use serde_json::Value;

use super::{CommandSpec, always, bad, cmd};
use crate::{Result, Session};

/// File extension of the old dialog's print templates.
pub const LCPRINT_EXT: &str = "lcprint";

/// Why a `.lcprint` file is refused, and what to do instead.
pub const LCPRINT_UNSUPPORTED: &str = "Print templates from the old File ▸ Print dialog (.lcprint) are no longer supported: lay the print out in the Print module and save it with New Template";

/// Whether `path` names an old dialog print template (by its extension, any case).
pub fn is_lcprint(path: &str) -> bool {
    std::path::Path::new(path.trim()).extension().is_some_and(|e| e.eq_ignore_ascii_case(LCPRINT_EXT))
}

fn template_import(_: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.template.import";
    if !p.is_object() && !p.is_null() {
        return Err(bad(ID, "params must be an object"));
    }
    Err(bad(ID, format!("unsupported: {LCPRINT_UNSUPPORTED}")))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![cmd!(query "print.template.import", "Import Print Template", [], None,
        "{path}: unsupported. `.lcprint` templates belonged to the removed File ▸ Print dialog; the call always fails with what to do instead (lay the print out in the Print module, save it with New Template)",
        always, template_import)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lcprint_files_are_refused_with_what_to_do_instead() {
        let mut s = Session::with_demo();
        let dir = lcc_testkit::TempDir::new("lcc-lcprint");
        let file = dir.join("Proofs.lcprint");
        std::fs::write(&file, br#"{"format": "lcprint", "version": 1, "name": "Proofs", "settings": {}}"#).unwrap();
        // a real file, a missing one, garbage and hostile params: the same actionable refusal, never a panic
        let huge = "x".repeat(1 << 16);
        for p in [
            json!({"path": file.to_string_lossy()}),
            json!({"path": dir.join("missing.lcprint").to_string_lossy()}),
            json!({"path": huge}),
            json!({"path": 7}),
            json!({}),
            Value::Null,
        ] {
            let e = s.execute("print.template.import", &p).unwrap_err().to_string();
            assert!(e.contains("unsupported") && e.contains("Print module"), "{p}: {e}");
        }
        assert!(s.execute("print.template.import", &json!([1, 2])).is_err());
        assert!(is_lcprint("/a/Proofs.LCPRINT") && is_lcprint(" b.lcprint ") && !is_lcprint("c.pdf") && !is_lcprint("lcprint"));
        // the dialog's other commands are gone
        for gone in ["print.set", "print.get", "print.exportPdf", "print.template.list", "print.cell.add"] {
            assert!(s.execute(gone, &json!({})).is_err(), "{gone}");
        }
    }
}
