# Deutsche Oberfläche

> `CHROMAFORGE`, `chromaforge-cli`, `chromaforge`: [`brand.toml`](../brand.toml).

- **Aktivierung:** **Bearbeiten → Sprache → Deutsch** oder **Einstellungen → Allgemein → Sprache** (`language: "de"` in `ui.json`; akzeptiert `de`, `de-DE`, `de_AT.UTF-8`, `de-CH`, speichert `de`).
- **Umfang:** Alle Schlüssel inkl. Befehle/Regler, Menüs, Tastenkürzel, Bibliothek, Bearbeitung, Zuschnitt, Masken, Personen, Import/Export, Einstellungen, eingebaute Vorgaben/Profile, Verlauf, Versionen, Datumsüberschriften, Statusmeldungen, Smart-Album-Regeleditor, Platzhalterhilfen, Ungespeichert-Dialog und eingebettete Versionshinweise.
- **Unübersetzt:** Technische Fehler tieferer Schichten, Dateinamen, Befehls-IDs, Vorlagenplatzhalter, benutzerdefinierte Alben/Vorgaben/Metadaten, SAM-3-Beschreibungen (engl. Beispiele).
- **Schrift:** Inter (alle deutschen Zeichen enthalten).

## Begriffe (Stand 2026-10-24, Agent + Muttersprachler-Stichprobe; Versionshinweise ungeprüft)

| Englisch | Deutsch | Anmerkung |
|---|---|---|
| Panel | Bedienfeld | **Bereich** = Seitenleisten-Abschnitt (Section) |
| Sidecar | Begleitdatei (XMP-Begleitdatei) | |
| Slide | Dia | passend zu „Diashow“ |
| Crop | Zuschnitt, zuschneiden | |
| Flag / Pick / Reject | Markierung / ausgewählt / abgelehnt | |
| Label (Color Label) | Farbmarkierung | nicht nur „Markierung“ |
| Tint | Tönung | „Tonung“ nur für Tonungsvorgaben (z. B. Sepiatonung) |
| Clipping | Beschneidung | „Lichter-/Tiefenbeschneidung“ („Beschnitt“ = Druck) |
| Shutter Speed | Verschlusszeit | |
| Upright | Perspektivkorrektur | |
| Smart Album | Smart-Album | |
| Activity stack | Aktivitätsstapel | |

- **Typografie & Anrede:** ` – ` (Halbgeviertstrich mit Leerzeichen), `…` direkt am Wort (`Importieren…`), `„…“`, Anrede *du* („Ihre“ nur für „von ihnen“).

## Wartung und Prüfung

- **Dateien:** `crates/ui-egui/locales/de.json` (feste Texte), `de-formats.json` (Formate).
- **Platzhalter:** `{app}`, `{cli}`, `{env}` aus `brand.toml` unverändert/undekliniert (`"About {app}"` → `"Über {app}"`); Build-Prüfung durch Rust; engl. Plurale via `{:.0}` ausblenden; neutrale Mengentexte. Datum: `Sonntag, 20.09.2026`.

```sh
cargo test -p lcc-ui-egui i18n::tests
CHROMAFORGE_LANGUAGE=de chromaforge-cli snapshot --demo -o deutsch.png --size 1600x1000
```

- **Tests:** Platzhalter, Menü-/Steuerkanal-Wechsel, Persistenz, Datumsformate, unveränderte Benutzernamen, Umlaute/ß, Schaltflächenbreiten, Sprachwechsel nach Hintergrundprüfung der Quellen; `i18n::tests::translation_gaps_report` listet Lücken. Siehe [localization.md](localization.md).
