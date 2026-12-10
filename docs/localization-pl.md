# Polski

- **Włączanie:** **Edytuj → Język → Polski** lub **Ustawienia → Ogólne → Język** (zapisywane od razu).
- **Polecenie / sterowanie:** `app.language.polish`, `ui.set {"language":"pl"}` (akceptuje `pl-PL`, `pl_PL.UTF-8`), headless `CHROMAFORGE_LANGUAGE=pl`.
- **Katalogi:** `crates/ui-egui/locales/pl.json` (2 159 pozycji), `pl-formats.json` (291 szablonów). Dodane w #1100 (AI) + uzupełnienie 2026-10-15 przez `@lewandowskit` (AI); bez korekty profesjonalnego tłumacza. Brakujące klucze i błędy techniczne niższych warstw wyświetlają się po angielsku.

## Konwencje

- **Menu:** Plik, Edytuj, Widok, Zdjęcie, Okno, Pomoc.
- **Terminy:** Library = Biblioteka, Develop = Wywoływanie, Preset = Ustawienie wstępne, Stack = Stos, Masking = Maskowanie, Virtual Copy = Kopia wirtualna, Filmstrip = Pasek zdjęć, Clarity = Przejrzystość, Dehaze = Usuń zamglenie, Vibrance = Dynamika, Saturation = Nasycenie, Highlights = Światła, Shadows = Cienie, Whites = Biele, Blacks = Czernie.
- **Typografia i daty:** cudzysłów `„…”`, ścieżki `Edytuj → Cofnij`, data `20.09.2026`, dzień `Niedziela, 20.09.2026`, miesiąc `09.2026`, czas 24h `16:04:05`.
- **Liczby i rzeczowniki:** mechanizm rozróżnia tylko „jeden” i „wiele” (polski ma 3 formy: 1 zdjęcie / 2 zdjęcia / 5 zdjęć) → liczba po rzeczowniku („Zaimportowane zdjęcia: 22”, „Usuń zdjęcia (3)”, „Oczekujące zdjęcia: 2”) + `{:.0}` dla końcówki angielskiej ([localization.md](localization.md)). Liczba przed rzeczownikiem dozwolona tylko po przyimku z dopełniaczem („z 10 zdjęć”, „dla 3 zaznaczonych zdjęć”). Wzorce `{n} {noun}` (np. Odszumianie AI) mają postać `{noun}: {n}` z identycznym tłumaczeniem obu form (`photo waiting` / `photos waiting`).
- **Font:** wbudowany Inter zawiera polskie znaki i cudzysłowy.
- **Uzupełnienie (2026-10-15):** przetłumaczono 40 komunikatów `pl-formats.json` (maski, pokaz slajdów, import Lightroom, słowa kluczowe, osoby, panoramy, błąd krytyczny) + 2 strzałki; poprawiono 25 form dopełniacza po liczbie (2–4, 22–24…) i `{} failed`; daty `{month} {year}` i `{weekday}, {day} {month} {year}` na `dd.mm.yyyy`.

## Weryfikacja

- `i18n::tests::polish_switches_formats_dates_and_reads_every_count`: menu/kanał sterowania, zapis języka, tagi `pl-*`, daty, czas, liczby 0–111 (w tym 2–4, 22–25), niezmienione nazwy użytkownika, polskie znaki.
- `catalogs_agree_on_placeholders_and_report_gaps`: zgodność placeholderów. Zobacz [localization.md](localization.md).
