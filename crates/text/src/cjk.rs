#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CjkScript {
    Japanese,
    SimplifiedChinese,
    TraditionalChinese,
    Korean,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CjkChar {
    Han,
    Kana,
    Hangul,
    Bopomofo,
}

impl CjkChar {
    pub fn preferred(self, order: &[CjkScript; 4]) -> CjkScript {
        match self {
            CjkChar::Kana => CjkScript::Japanese,
            CjkChar::Hangul => CjkScript::Korean,
            CjkChar::Bopomofo => CjkScript::TraditionalChinese,
            CjkChar::Han => order[0],
        }
    }
}

pub fn classify(c: char) -> Option<CjkChar> {
    let u = c as u32;
    Some(match u {
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7AF | 0xD7B0..=0xD7FF | 0xFFA0..=0xFFDC => CjkChar::Hangul,
        0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF65..=0xFF9F | 0x1B000..=0x1B16F => CjkChar::Kana,
        0x3100..=0x312F | 0x31A0..=0x31BF => CjkChar::Bopomofo,
        0x2E80..=0x2FDF | 0x3000..=0x303F | 0x3190..=0x319F | 0x31C0..=0x31EF | 0x3200..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF => CjkChar::Han,
        0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF64 | 0xFFE0..=0xFFEF | 0x20000..=0x3FFFF => CjkChar::Han,
        _ => return None,
    })
}

pub fn script_order(locale: Option<&str>) -> [CjkScript; 4] {
    use CjkScript::*;
    let tag = locale.unwrap_or("").split(['.', '@']).next().unwrap_or("").to_ascii_lowercase().replace('_', "-");
    let mut parts = tag.split('-');
    let lang = parts.next().unwrap_or("");
    let rest: Vec<&str> = parts.collect();
    match lang {
        "ja" => [Japanese, SimplifiedChinese, TraditionalChinese, Korean],
        "ko" => [Korean, TraditionalChinese, SimplifiedChinese, Japanese],
        "zh" | "yue" => {
            let hant = rest.iter().any(|p| matches!(*p, "hant" | "tw" | "hk" | "mo"));
            let hans = rest.iter().any(|p| matches!(*p, "hans" | "cn" | "sg"));
            if (hant || lang == "yue") && !hans {
                [TraditionalChinese, SimplifiedChinese, Japanese, Korean]
            } else {
                [SimplifiedChinese, TraditionalChinese, Japanese, Korean]
            }
        }
        _ => [SimplifiedChinese, TraditionalChinese, Japanese, Korean],
    }
}

pub fn ui_locale() -> Option<&'static str> {
    static LOCALE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    LOCALE.get_or_init(detect_locale).as_deref()
}

pub fn ui_script_order() -> [CjkScript; 4] {
    script_order(ui_locale())
}

fn detect_locale() -> Option<String> {
    locale_from(|k| std::env::var(k).ok(), os_locale)
}

/// The locale to order CJK scripts by: `LCC_TEXT_LOCALE`, else the OS setting, else the first of
/// `LC_ALL`, `LC_MESSAGES`, `LANG`, `LANGUAGE` (the first entry of a `:` list) that is set and not the
/// C/POSIX locale. `var` reads one environment variable; `os` is only asked when the override is unset.
fn locale_from(var: impl Fn(&str) -> Option<String>, os: impl FnOnce() -> Option<String>) -> Option<String> {
    let env = |k: &str| var(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty() && v != "C" && v != "POSIX" && !v.starts_with("C."));
    if let Some(v) = env("LCC_TEXT_LOCALE") {
        return Some(v);
    }
    if let Some(v) = os() {
        return Some(v);
    }
    ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"].iter().find_map(|k| env(k)).map(|v| v.split(':').next().unwrap_or("").to_string())
}

/// Largest preferences file read for the OS language (inclusive); only macOS reads one, and the test pins the figure everywhere.
#[cfg(any(target_os = "macos", test))]
const MAX_PREFERENCES_BYTES: u64 = 4 << 20;

#[cfg(target_os = "macos")]
fn os_locale() -> Option<String> {
    let home = std::env::var_os("HOME")?;
    let path = std::path::Path::new(&home).join("Library/Preferences/.GlobalPreferences.plist");
    let meta = std::fs::metadata(&path).ok()?;
    if meta.len() > MAX_PREFERENCES_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    bplist_first_language(&bytes)
}

#[cfg(target_os = "windows")]
fn os_locale() -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("reg")
        .args(["query", "HKCU\\Control Panel\\International", "/v", "LocaleName"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().find(|l| l.contains("LocaleName")).and_then(|l| l.split_whitespace().last()).map(str::to_string)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn os_locale() -> Option<String> {
    None
}

pub fn bplist_first_language(b: &[u8]) -> Option<String> {
    if b.len() < 40 || !b.starts_with(b"bplist00") {
        return None;
    }
    let t = b.get(b.len() - 32..)?;
    let offset_size = *t.get(6)? as usize;
    let ref_size = *t.get(7)? as usize;
    let be = |s: &[u8]| s.iter().fold(0u64, |a, &x| (a << 8) | x as u64);
    let num_objects = usize::try_from(be(t.get(8..16)?)).ok()?;
    let top = usize::try_from(be(t.get(16..24)?)).ok()?;
    let table = usize::try_from(be(t.get(24..32)?)).ok()?;
    if !(1..=8).contains(&offset_size) || !(1..=8).contains(&ref_size) || num_objects > b.len() {
        return None;
    }
    let offset = |obj: usize| -> Option<usize> {
        if obj >= num_objects {
            return None;
        }
        let at = table.checked_add(obj.checked_mul(offset_size)?)?;
        usize::try_from(be(b.get(at..at.checked_add(offset_size)?)?)).ok()
    };
    let header = |obj: usize| -> Option<(u8, usize, usize)> {
        let at = offset(obj)?;
        let m = *b.get(at)?;
        let (kind, low) = (m >> 4, (m & 0x0F) as usize);
        if low != 0x0F || !matches!(kind, 0x5 | 0x6 | 0xA | 0xD) {
            return Some((kind, low, at + 1));
        }
        let im = *b.get(at + 1)?;
        if im >> 4 != 0x1 {
            return None;
        }
        let n = 1usize.checked_shl((im & 0x0F) as u32)?;
        let count = usize::try_from(be(b.get(at + 2..at.checked_add(2 + n)?)?)).ok()?;
        Some((kind, count, at + 2 + n))
    };
    let string = |obj: usize| -> Option<String> {
        let (kind, n, start) = header(obj)?;
        match kind {
            0x5 => b.get(start..start.checked_add(n)?).map(|s| String::from_utf8_lossy(s).into_owned()),
            0x6 => {
                let s = b.get(start..start.checked_add(n.checked_mul(2)?)?)?;
                Some(String::from_utf16_lossy(&s.as_chunks::<2>().0.iter().map(|p| u16::from_be_bytes(*p)).collect::<Vec<_>>()))
            }
            _ => None,
        }
    };
    let obj_ref = |at: usize| -> Option<usize> { usize::try_from(be(b.get(at..at.checked_add(ref_size)?)?)).ok() };
    let (kind, n, start) = header(top)?;
    if kind != 0xD {
        return None;
    }
    for i in 0..n {
        let key = obj_ref(start.checked_add(i.checked_mul(ref_size)?)?)?;
        if string(key).as_deref() != Some("AppleLanguages") {
            continue;
        }
        let val = obj_ref(start.checked_add(n.checked_add(i)?.checked_mul(ref_size)?)?)?;
        let (akind, an, astart) = header(val)?;
        if akind != 0xA || an == 0 {
            return None;
        }
        return string(obj_ref(astart)?).filter(|s| !s.is_empty());
    }
    None
}

pub fn families(script: CjkScript) -> &'static [&'static str] {
    match script {
        CjkScript::Japanese => {
            &["Hiragino Sans", "Hiragino Kaku Gothic ProN", "Yu Gothic", "Meiryo", "Noto Sans CJK JP", "Noto Sans JP", "IPAexGothic"]
        }
        CjkScript::SimplifiedChinese => &[
            "PingFang SC",
            "Hiragino Sans GB",
            "Microsoft YaHei",
            "Noto Sans CJK SC",
            "Noto Sans SC",
            "WenQuanYi Micro Hei",
            "WenQuanYi Zen Hei",
            "Heiti SC",
        ],
        CjkScript::TraditionalChinese => &["PingFang TC", "Microsoft JhengHei", "Noto Sans CJK TC", "Noto Sans TC", "Hiragino Sans CNS", "Heiti TC"],
        CjkScript::Korean => &["Apple SD Gothic Neo", "Malgun Gothic", "Noto Sans CJK KR", "Noto Sans KR", "NanumGothic", "UnDotum"],
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontFile {
    pub path: std::path::PathBuf,
    pub family: &'static str,
}

#[cfg(not(target_arch = "wasm32"))]
pub fn font_files(script: CjkScript) -> Vec<FontFile> {
    use CjkScript::*;
    let f = |p: &str, family: &'static str| FontFile { path: p.into(), family };
    if cfg!(target_os = "macos") {
        let pingfang = |family| mac_pingfang().map(|path| FontFile { path, family });
        match script {
            Japanese => vec![f("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc", ""), f("/System/Library/Fonts/ヒラギノ角ゴシック W4.ttc", "")],
            SimplifiedChinese => pingfang("PingFang SC")
                .into_iter()
                .chain([f("/System/Library/Fonts/Hiragino Sans GB.ttc", ""), f("/System/Library/Fonts/STHeiti Light.ttc", "Heiti SC")])
                .collect(),
            TraditionalChinese => pingfang("PingFang TC").into_iter().chain([f("/System/Library/Fonts/STHeiti Light.ttc", "Heiti TC")]).collect(),
            Korean => vec![f("/System/Library/Fonts/AppleSDGothicNeo.ttc", "Apple SD Gothic Neo")],
        }
    } else if cfg!(target_os = "windows") {
        let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
        let w = |file: &str, family: &'static str| FontFile { path: std::path::Path::new(&dir).join("Fonts").join(file), family };
        match script {
            Japanese => vec![w("YuGothR.ttc", "Yu Gothic"), w("YuGothM.ttc", "Yu Gothic"), w("meiryo.ttc", "Meiryo"), w("msgothic.ttc", "")],
            SimplifiedChinese => vec![w("msyh.ttc", "Microsoft YaHei"), w("msyh.ttf", ""), w("simsun.ttc", "")],
            TraditionalChinese => vec![w("msjh.ttc", "Microsoft JhengHei"), w("msjh.ttf", ""), w("mingliu.ttc", "")],
            Korean => vec![w("malgun.ttf", ""), w("gulim.ttc", "")],
        }
    } else {
        let noto = match script {
            Japanese => "Noto Sans CJK JP",
            SimplifiedChinese => "Noto Sans CJK SC",
            TraditionalChinese => "Noto Sans CJK TC",
            Korean => "Noto Sans CJK KR",
        };
        let mut v: Vec<FontFile> = [
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/local/share/fonts/noto/NotoSansCJK-Regular.ttc",
            "/usr/local/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/local/share/fonts/noto/NotoSansCJK-VF.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/google-noto-sans-cjk-fonts/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/google-noto-sans-cjk-vf-fonts/NotoSansCJK-VF.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-VF.ttc",
        ]
        .iter()
        .map(|p| f(p, noto))
        .collect();
        v.extend(match script {
            Japanese => vec![
                f("/usr/share/fonts/opentype/ipafont-gothic/ipag.ttf", ""),
                f("/usr/share/fonts/truetype/fonts-japanese-gothic.ttf", ""),
                f("/usr/share/fonts/truetype/takao-gothic/TakaoPGothic.ttf", ""),
            ],
            SimplifiedChinese | TraditionalChinese => vec![
                f("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc", ""),
                f("/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc", ""),
                f("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", ""),
                f("/usr/share/fonts/wenquanyi/wqy-zenhei/wqy-zenhei.ttc", ""),
            ],
            Korean => vec![
                f("/usr/share/fonts/truetype/nanum/NanumGothic.ttf", ""),
                f("/usr/share/fonts/nanum/NanumGothic.ttf", ""),
                f("/usr/share/fonts/truetype/unfonts-core/UnDotum.ttf", ""),
                f("/usr/share/fonts/un-core/UnDotum.ttf", ""),
            ],
        });
        with_flatpak_host_fonts(v)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn with_flatpak_host_fonts(files: Vec<FontFile>) -> Vec<FontFile> {
    let mut candidates = Vec::new();
    for file in files {
        let host = if cfg!(target_os = "linux") {
            file.path
                .strip_prefix("/usr/share/fonts")
                .ok()
                .map(|relative| FontFile { path: std::path::Path::new("/run/host/fonts").join(relative), family: file.family })
        } else {
            None
        };
        candidates.push(file);
        candidates.extend(host);
    }
    candidates
}

#[cfg(not(target_arch = "wasm32"))]
pub fn last_resort_files() -> Vec<FontFile> {
    let f = |p: &str| FontFile { path: p.into(), family: "" };
    if cfg!(target_os = "macos") {
        vec![f("/System/Library/Fonts/Supplemental/Arial Unicode.ttf"), f("/Library/Fonts/Arial Unicode.ttf")]
    } else if cfg!(target_os = "windows") {
        let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
        vec![FontFile { path: std::path::Path::new(&dir).join("Fonts").join("ARIALUNI.TTF"), family: "" }]
    } else {
        with_flatpak_host_fonts(vec![
            f("/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf"),
            f("/usr/share/fonts/google-droid-sans-fonts/DroidSansFallbackFull.ttf"),
        ])
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn mac_pingfang() -> Option<std::path::PathBuf> {
    use std::path::{Path, PathBuf};
    let old = PathBuf::from("/System/Library/Fonts/PingFang.ttc");
    if old.is_file() {
        return Some(old);
    }
    let roots = [Path::new("/System/Library/AssetsV2"), Path::new("/System/Library/AssetsV2/PreinstalledAssetsV2/InstallWithOs")];
    for root in roots {
        let Ok(rd) = std::fs::read_dir(root) else { continue };
        for e in rd.flatten().take(512) {
            if !e.file_name().to_string_lossy().starts_with("com_apple_MobileAsset_Font") {
                continue;
            }
            let Ok(assets) = std::fs::read_dir(e.path()) else { continue };
            for a in assets.flatten().take(4096) {
                let p = a.path().join("AssetData/PingFang.ttc");
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

pub fn face_index_for_family(bytes: &[u8], family: &str) -> u32 {
    use skrifa::{MetadataProvider, raw::FileRef, string::StringId};
    if family.is_empty() {
        return 0;
    }
    let Ok(FileRef::Collection(c)) = FileRef::new(bytes) else { return 0 };
    for (i, f) in c.iter().enumerate() {
        let Ok(f) = f else { continue };
        let named = [StringId::TYPOGRAPHIC_FAMILY_NAME, StringId::FAMILY_NAME]
            .iter()
            .any(|id| f.localized_strings(*id).any(|s| s.chars().eq(family.chars())));
        if named {
            return i as u32;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use CjkScript::*;

    #[test]
    fn locale_orders() {
        assert_eq!(script_order(Some("ja_JP.UTF-8"))[0], Japanese);
        assert_eq!(script_order(Some("ja"))[0], Japanese);
        assert_eq!(script_order(Some("zh_CN.UTF-8"))[0], SimplifiedChinese);
        assert_eq!(script_order(Some("zh-Hans-CN"))[0], SimplifiedChinese);
        assert_eq!(script_order(Some("zh-Hant-TW"))[0], TraditionalChinese);
        assert_eq!(script_order(Some("zh_TW"))[0], TraditionalChinese);
        assert_eq!(script_order(Some("zh-HK"))[0], TraditionalChinese);
        assert_eq!(script_order(Some("zh-Hans-HK"))[0], SimplifiedChinese);
        assert_eq!(script_order(Some("ko-KR"))[0], Korean);
        for l in [None, Some(""), Some("en_US.UTF-8"), Some("C"), Some("de"), Some("!!@@")] {
            let o = script_order(l);
            assert_eq!(o[0], SimplifiedChinese);
            assert_ne!(o[0], Japanese);
        }
        for l in ["ja", "ko", "zh-TW", "zh", "en"] {
            let o = script_order(Some(l));
            for s in [Japanese, SimplifiedChinese, TraditionalChinese, Korean] {
                assert!(o.contains(&s), "{l}: {o:?}");
            }
        }
    }

    #[test]
    fn type_tool_fallback_follows_locale() {
        let pos = |v: &[String], f: &str| v.iter().position(|x| x == f).unwrap();
        let ja = crate::fonts::fallback_candidates(&script_order(Some("ja_JP")));
        assert!(pos(&ja, "Hiragino Sans") < pos(&ja, "PingFang SC"));
        assert!(pos(&ja, "Noto Sans CJK JP") < pos(&ja, "Noto Sans CJK SC"));
        let sc = crate::fonts::fallback_candidates(&script_order(Some("zh_CN")));
        assert!(pos(&sc, "PingFang SC") < pos(&sc, "Hiragino Sans"));
        assert!(pos(&sc, "Microsoft YaHei") < pos(&sc, "Microsoft JhengHei"));
        let tc = crate::fonts::fallback_candidates(&script_order(Some("zh-Hant")));
        assert!(pos(&tc, "PingFang TC") < pos(&tc, "PingFang SC"));
        let ko = crate::fonts::fallback_candidates(&script_order(Some("ko")));
        assert!(pos(&ko, "Apple SD Gothic Neo") < pos(&ko, "PingFang SC"));
        assert!(pos(&ko, "Malgun Gothic") < pos(&ko, "Yu Gothic"));
        for v in [&ja, &sc, &tc, &ko] {
            assert!(pos(v, "Arial Unicode MS") > pos(v, "Noto Sans CJK KR"));
            assert!(pos(v, "Noto Sans") < pos(v, "Hiragino Sans"));
        }
    }

    /// Every edge of every range `classify` knows, with its neighbour on the other side; a one-off edge
    /// (`..=` vs `..`) or a shifted bound moves one of these.
    #[test]
    fn classify_pins_every_range_edge() {
        use CjkChar::{Bopomofo as B, Han as H, Hangul as G, Kana as K};
        #[rustfmt::skip]
        let edges: &[(u32, Option<CjkChar>)] = &[
            (0x10FF, None), (0x1100, Some(G)), (0x11FF, Some(G)), (0x1200, None),                    // Hangul Jamo
            (0x2E7F, None), (0x2E80, Some(H)), (0x2FDF, Some(H)), (0x2FE0, None),                    // CJK radicals, Kangxi
            (0x2FFF, None), (0x3000, Some(H)), (0x303F, Some(H)),                                    // CJK symbols and punctuation
            (0x3040, Some(K)), (0x30FF, Some(K)),                                                    // Hiragana, Katakana
            (0x3100, Some(B)), (0x312F, Some(B)),                                                    // Bopomofo
            (0x3130, Some(G)), (0x318F, Some(G)),                                                    // Hangul compatibility Jamo
            (0x3190, Some(H)), (0x319F, Some(H)),                                                    // Kanbun
            (0x31A0, Some(B)), (0x31BF, Some(B)),                                                    // Bopomofo extended
            (0x31C0, Some(H)), (0x31EF, Some(H)),                                                    // CJK strokes
            (0x31F0, Some(K)), (0x31FF, Some(K)),                                                    // Katakana extension
            (0x3200, Some(H)), (0x33FF, Some(H)), (0x3400, Some(H)), (0x4DBF, Some(H)),              // enclosed CJK, compatibility, Ext A
            (0x4DC0, None), (0x4DFF, None), (0x4E00, Some(H)), (0x9FFF, Some(H)), (0xA000, None),    // hexagrams, unified ideographs
            (0xA95F, None), (0xA960, Some(G)), (0xA97F, Some(G)), (0xA980, None),                    // Jamo extended A
            (0xABFF, None), (0xAC00, Some(G)), (0xD7AF, Some(G)), (0xD7B0, Some(G)), (0xD7FF, Some(G)), // Hangul syllables, Jamo extended B
            (0xF8FF, None), (0xF900, Some(H)), (0xFAFF, Some(H)), (0xFB00, None),                    // compatibility ideographs
            (0xFE2F, None), (0xFE30, Some(H)), (0xFE4F, Some(H)), (0xFE50, None),                    // CJK compatibility forms
            (0xFEFF, None), (0xFF00, Some(H)), (0xFF64, Some(H)),                                    // fullwidth forms up to the halfwidth katakana
            (0xFF65, Some(K)), (0xFF9F, Some(K)), (0xFFA0, Some(G)), (0xFFDC, Some(G)),              // halfwidth katakana, halfwidth Hangul
            (0xFFDD, None), (0xFFDF, None), (0xFFE0, Some(H)), (0xFFEF, Some(H)), (0xFFF0, None),    // fullwidth signs
            (0x1AFFF, None), (0x1B000, Some(K)), (0x1B16F, Some(K)), (0x1B170, None),                // Kana supplement and extended
            (0x1FFFF, None), (0x20000, Some(H)), (0x3FFFF, Some(H)), (0x40000, None),                // CJK extensions B and later
        ];
        for &(cp, want) in edges {
            let c = char::from_u32(cp).expect("a scalar value");
            assert_eq!(classify(c), want, "U+{cp:04X}");
        }
    }

    fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(name, _)| *name == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn locale_precedence_and_c_locale_filtering() {
        let os_ja = || Some("ja-JP".to_string());
        let no_os = || None;
        // the override beats the OS setting beats the environment
        let all = lookup(&[("LCC_TEXT_LOCALE", "ko"), ("LC_ALL", "de"), ("LANG", "fr")]);
        assert_eq!(locale_from(&all, os_ja).as_deref(), Some("ko"));
        let env_only = lookup(&[("LC_ALL", "de"), ("LANG", "fr")]);
        assert_eq!(locale_from(&env_only, os_ja).as_deref(), Some("ja-JP"));
        assert_eq!(locale_from(&env_only, no_os).as_deref(), Some("de"));
        // the OS is not consulted when the override is set
        let asked = std::cell::Cell::new(false);
        assert_eq!(
            locale_from(&all, || {
                asked.set(true);
                None
            })
            .as_deref(),
            Some("ko")
        );
        assert!(!asked.get());
        // LC_ALL, LC_MESSAGES, LANG, LANGUAGE in that order; unset, blank and C/POSIX entries are passed over
        let order = lookup(&[("LANGUAGE", "ja"), ("LANG", "zh_TW"), ("LC_MESSAGES", "ko")]);
        assert_eq!(locale_from(&order, no_os).as_deref(), Some("ko"));
        for c in ["C", "POSIX", "C.UTF-8", "C.utf8", "", "   "] {
            let pairs = [("LC_ALL", c), ("LANG", "zh_TW.UTF-8")];
            assert_eq!(locale_from(lookup(&pairs), no_os).as_deref(), Some("zh_TW.UTF-8"), "{c:?} is skipped");
        }
        // only a lone "C" prefix is the C locale; "Cs" (Czech) is a language
        assert_eq!(locale_from(lookup(&[("LANG", "cs_CZ")]), no_os).as_deref(), Some("cs_CZ"));
        assert_eq!(locale_from(lookup(&[("LANG", " ja_JP ")]), no_os).as_deref(), Some("ja_JP"), "trimmed");
        // LANGUAGE is a colon list: its first entry
        assert_eq!(locale_from(lookup(&[("LANGUAGE", "ja:en")]), no_os).as_deref(), Some("ja"));
        assert_eq!(locale_from(lookup(&[]), no_os), None);
    }

    #[test]
    fn preferences_size_limit_and_short_property_lists_are_pinned() {
        assert_eq!(MAX_PREFERENCES_BYTES, 4 * 1024 * 1024);
        // a property list shorter than its 32-byte trailer plus header never parses and never panics
        for n in 0..=48usize {
            let mut b = b"bplist00".to_vec();
            b.resize(n.max(8), 0);
            assert_eq!(bplist_first_language(&b), None, "{n} bytes");
        }
    }

    #[test]
    fn classify_chars() {
        let order = script_order(Some("en"));
        assert_eq!(classify('a'), None);
        assert_eq!(classify('é'), None);
        assert_eq!(classify('图'), Some(CjkChar::Han));
        assert_eq!(classify('圖'), Some(CjkChar::Han));
        assert_eq!(classify('レ'), Some(CjkChar::Kana));
        assert_eq!(classify('ー'), Some(CjkChar::Kana));
        assert_eq!(classify('카'), Some(CjkChar::Hangul));
        assert_eq!(classify('ㄅ'), Some(CjkChar::Bopomofo));
        assert_eq!(CjkChar::Kana.preferred(&order), Japanese);
        assert_eq!(CjkChar::Hangul.preferred(&order), Korean);
        assert_eq!(CjkChar::Han.preferred(&order), SimplifiedChinese);
        assert_eq!(CjkChar::Han.preferred(&script_order(Some("ja"))), Japanese);
    }

    const SAMPLE: &[u8] = &[
        0x62, 0x70, 0x6c, 0x69, 0x73, 0x74, 0x30, 0x30, 0xd3, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x5b, 0x41, 0x70, 0x70, 0x6c, 0x65, 0x4c, 0x6f,
        0x63, 0x61, 0x6c, 0x65, 0x5c, 0x41, 0x4b, 0x4c, 0x61, 0x73, 0x74, 0x4c, 0x6f, 0x63, 0x61, 0x6c, 0x65, 0x5e, 0x41, 0x70, 0x70, 0x6c, 0x65,
        0x4c, 0x61, 0x6e, 0x67, 0x75, 0x61, 0x67, 0x65, 0x73, 0x55, 0x7a, 0x68, 0x5f, 0x54, 0x57, 0x55, 0x65, 0x6e, 0x5f, 0x55, 0x53, 0xa2, 0x07,
        0x08, 0x5a, 0x7a, 0x68, 0x2d, 0x48, 0x61, 0x6e, 0x74, 0x2d, 0x54, 0x57, 0x55, 0x65, 0x6e, 0x2d, 0x55, 0x53, 0x08, 0x0f, 0x1b, 0x28, 0x37,
        0x3d, 0x43, 0x46, 0x51, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x57,
    ];

    #[test]
    fn reads_apple_languages_and_rejects_garbage() {
        assert_eq!(bplist_first_language(SAMPLE).as_deref(), Some("zh-Hant-TW"));
        assert_eq!(script_order(bplist_first_language(SAMPLE).as_deref())[0], TraditionalChinese);
        assert_eq!(bplist_first_language(b""), None);
        assert_eq!(bplist_first_language(b"bplist00"), None);
        assert_eq!(bplist_first_language(&[0xFF; 64]), None);
        for n in 0..SAMPLE.len() {
            let _ = bplist_first_language(&SAMPLE[..n]);
        }
        for i in 0..SAMPLE.len() {
            for v in [0x00, 0x0F, 0x5F, 0xAF, 0xDF, 0xFF] {
                let mut b = SAMPLE.to_vec();
                b[i] = v;
                let _ = bplist_first_language(&b);
            }
        }
    }

    #[test]
    fn face_index_handles_bad_data() {
        assert_eq!(face_index_for_family(b"", "PingFang SC"), 0);
        assert_eq!(face_index_for_family(b"ttcf\0\0\0\0garbage", "PingFang SC"), 0);
        let inter = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
        assert_eq!(face_index_for_family(inter, "Inter"), 0);
        assert_eq!(face_index_for_family(inter, ""), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pingfang_faces_by_name() {
        let Some(p) = mac_pingfang() else {
            lcc_testkit::skip!(System, "PingFang is not installed");
            return;
        };
        let Ok(bytes) = std::fs::read(&p) else {
            lcc_testkit::skip!(System, "{} is unreadable", p.display());
            return;
        };
        let sc = face_index_for_family(&bytes, "PingFang SC");
        let tc = face_index_for_family(&bytes, "PingFang TC");
        assert_ne!(sc, tc);
    }
}
