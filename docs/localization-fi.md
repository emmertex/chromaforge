# Suomi

- **Käyttöönotto:** **Muokkaa → Kieli → Suomi** tai **Asetukset → Yleiset → Kieli** (tallentuu heti).
- **Komento / ohjaus:** `app.language.finnish`, `ui.set {"language":"fi"}` (hyväksyy `fi-FI`, `fi_FI.UTF-8`), headless `CHROMAFORGE_LANGUAGE=fi`.
- **Luettelot:** `crates/ui-egui/locales/fi.json`, `fi-formats.json` (kaikkien luetteloiden yhdiste; laadittu tekoälyllä/Claudella, äidinkielinen tarkistus `@roopeg`, ei ammattikääntäjää).

## Käytännöt ja laajuus

- **Valikot:** Tiedosto, Muokkaa, Näytä, Kuva, Ikkuna, Ohje.
- **Sanasto:** Library = Kirjasto, Develop = Kehitys, Collection = Kokoelma, Album = Albumi, Preset = Esiasetus, Catalog = Katalogi (listat ”luettelo”), Snapshot = Tilannevedos, Version = Versio, Print (moduuli) = Tulostus, `Print…` = Tulosta…, Exposure = Valotus, Contrast = Kontrasti, Clarity = Selkeys, Texture = Tekstuuri, Dehaze = Sumunpoisto, Vibrance = Eloisuus, Saturation = Värikylläisyys, Hue = Sävy, Tint = Värisävy, Temperature = Lämpötila, White Balance = Valkotasapaino, Highlights = Huippuvalot, Shadows = Varjot, Whites = Valkoiset, Blacks = Mustat, Sharpening = Terävöinti, Noise Reduction = Kohinanpoisto, Grain = Rakeisuus, Vignette = Vinjetti, Color Grading = Väriluokittelu, Tone Curve = Sävykäyrä, Defringe = Värivirheen korjaus, Feather = Häivytys, Crop = Rajaus, Straighten = Suorista, Mask = Maski, Brush = Sivellin, Radial = Säteittäinen, Linear Gradient = Lineaarinen liukuväri, Soft Proofing = Vedoksen esikatselu, Spot = Täplä, Heal = Paranna, Clone = Kloonaa, Point Color = Pistevärit, Point Curve = Pistekäyrä, Flag = Lippu, Pick = Valitse (Valittu kuva), Reject = Hylätty, Rating = Luokitus (Star rating = Tähtiluokitus), Label = Merkintä, Color Label = Värimerkintä, Keyword = Avainsana, Smart Album = Älyalbumi, Filmstrip = Filminauha, Virtual Copy = Virtuaalikopio, Stack = Pino, Template = Mallipohja (AI Model = Malli), Detection = Havaitseminen, Recently Deleted = Äskettäin poistetut, My Photos = Omat kuvat.
- **Muodot:** päivä `20.9.2026`, viikonpäivä pienellä (`sunnuntai 20.9.2026`), kuukausi–vuosi `9/2026`, 24h-aika `16:04:05`, yksiköt `kt`/`Mt`/`Gt`, prosentti `50 %`.
- **Määrät:** luku sanan jälkeen (”Tuotuja kuvia: 22”, ”Odottavia kuvia: 2”) ja `{:.0}` englannin monikkopäätteelle; yksikkötaivutuksessa luku voi olla sisällä (”{n} kuvalta”, ”{n} kuvassa”).
- **Fontti:** Inter sisältää `ä`, `ö`, `å` ja `” ”`.
- **Englanniksi jäävät:** Mitä uutta -tiedotteet, alemman tason tekniset virheet, käännöskerroksen ulkopuoliset viestit. Kirjastotiedot ja lähdemerkkijonot eivät muutu.

## Testaus

- `i18n::tests` tarkistaa komennon, vaihdon valikosta/ohjauskanavasta, tallennuksen, paikkamerkit, päivän/ajan ja suomen kirjaimet; Rust tarkistaa muotoilumallit käännösvaiheessa. `i18n::tests::translation_gaps_report` listaa puutteet epäonnistumatta.
- **Tarkistuskohteet:** ”Väriluokittelu”, ”Valoalueet / Valkoiset”, ”Näyttövedos”, ”Älyalbumi”, ”Pino”, ”Pistevärit”, ”Tekoälykohinanpoisto”, luovat esiasetukset. Lisäysohje: [localization.md](localization.md).
