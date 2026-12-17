# Čeština

- **Aktivace:** **Úpravy → Jazyk → Čeština** nebo **Nastavení → Obecné → Jazyk** (ukládá se okamžitě).
- **Příkaz / ovládání:** `app.language.czech`, `ui.set {"language":"cs"}` (přijímá i `cs-CZ`, `cs_CZ.UTF-8`), headless `CHROMAFORGE_LANGUAGE=cs`.
- **Katalogy:** `crates/ui-egui/locales/cs.json` (2 394 položek), `cs-formats.json` (297 šablon). Vytvořeno s AI pro `@Losminek` ze sjednocených klíčů (základ ukrajinský katalog) a kódových volání; bez korektury rodilého mluvčího.

## Konvence a rozsah

- **Nabídky:** Soubor, Úpravy, Zobrazení, Fotografie, Okno, Nápověda.
- **Slovník:** Library = Knihovna, Develop = Vyvolat, Collection = Kolekce, Preset = Přednastavení, Flag = Příznak, Pick Flag = Příznak Vybráno, Soft Proofing = Měkký nátisk, Clarity = Zřetelnost, Dehaze = Odstranit opar, Vibrance = Živost, Saturation = Sytost, Highlights = Světla, Shadows = Stíny, Whites = Bílé, Blacks = Černé, Filmstrip = Filmový pás, Virtual Copy = Virtuální kopie, Snapshot = Snímek stavu.
- **Formáty:** datum `20. 9. 2026`, čas 24h `16:04:05`, společné číslování aplikace.
- **Počty:** neutrální formulace („Importováno fotografií: 22“, „Čekající fotografie: 2“); anglický plurál potlačen `{:.0}` (jen jednotné/množné rozlišení).
- **Písmo:** vestavěný Inter pokrývá české znaky i `„…“`.
- **Pokrytí (2026-10-18):** +215 klíčů oproti `de` (66 v jiných katalozích, 149 z lookupů: příkazy, menu, ovládání, HDR/export, obličeje, Ano/Ne, prezentace, tisk, masky, zaostřovací body). 163 řádků poznámek k vydání odstraněno (dialog Co je nového používá anglický fallback; sdílené UI nadpisy jako Library/Masking zůstávají).
- **Nepřeloženo:** technické chyby nižších vrstev, hlášení mimo i18n; beze změny dat knihovny a UI layoutu.

## Ověření a revize

- **Testy:** `i18n::tests` (registrace příkazu, menu/kanál, uložení, placeholdery, datum/čas, české glyfy), Rust kontrola šablon při buildu, `i18n::tests::translation_gaps_report` (výpis chybějících klíčů bez selhání).
- **Korektura:** ověřit „asistované třídění“, „sada“ (Stack), „bodová barva“, „měkký nátisk“, kreativní přednastavení. Viz [localization.md](localization.md).
- **Doplněné i18n volání:** panely osob/obličejů, výběr a instalace modelu, výběr/pojmenování nepojmenovaných obličejů, instrukce tisku PDF, PNG PQ a HDR barevný prostor.
