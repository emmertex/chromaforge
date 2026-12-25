//! AI keywords (issue #1945): which words describe a photo, from its CLIP image embedding.
//!
//! Zero-shot: every word of a vocabulary is written into a short prompt ("a photo of dog") and embedded by CLIP's
//! text tower once; a photo's image embedding (the one semantic search already keeps) is compared with each by cosine
//! similarity, and the words that stand out are its keywords ([`pick`]). No extra model, no training, nothing leaves
//! the machine.
//!
//! "Stand out" has two parts, because CLIP's raw similarities sit in a narrow band (about 0.15–0.35 for ViT-B/32) and
//! shift from photo to photo: a word must reach an absolute floor (`min_score`) *and* be well above the photo's
//! average over the whole vocabulary (`min_z` standard deviations). The second part keeps a busy photo, which is a
//! little like everything, from collecting every word.
//!
//! The built-in vocabulary ([`BUILTIN`]) is our own list of everyday photo subjects, scenes and moods (plain English
//! nouns and adjectives; no list was copied). Users add their own words and ban others ([`vocabulary`]).

use std::collections::HashSet;

/// Most words a vocabulary may hold (built-in + the user's).
pub const MAX_VOCABULARY: usize = 5_000;
/// Longest word or phrase kept (characters).
pub const MAX_WORD_CHARS: usize = 64;
/// Most keywords one photo is given.
pub const MAX_KEYWORDS: usize = 50;
/// Defaults for [`Options`].
pub const DEFAULT_MAX_KEYWORDS: usize = 8;
pub const DEFAULT_MIN_SCORE: f32 = 0.20;
pub const DEFAULT_MIN_Z: f32 = 2.0;

/// How a photo caption starts: the standard zero-shot wording from CLIP's paper. The one definition of it: the keyword
/// prompts ([`prompt`]), the aesthetic caption pairs ([`crate::aesthetic::PROMPTS`]) and the search-query wrapper
/// (`clip::prompt_variants`, which leaves a text alone that already starts this way) all use it, so a text written in
/// this form is embedded as written, never wrapped a second time.
pub const PHOTO_PROMPT_PREFIX: &str = "a photo of ";

/// The prompt a word is embedded in. Simple prompts are what CLIP was trained to match.
pub fn prompt(word: &str) -> String {
    format!("{PHOTO_PROMPT_PREFIX}{word}")
}

/// How [`pick`] chooses.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    pub max_keywords: usize,
    /// The least cosine similarity a word needs.
    pub min_score: f32,
    /// How many standard deviations above the photo's mean similarity a word needs.
    pub min_z: f32,
}

impl Default for Options {
    fn default() -> Self {
        Options { max_keywords: DEFAULT_MAX_KEYWORDS, min_score: DEFAULT_MIN_SCORE, min_z: DEFAULT_MIN_Z }
    }
}

/// One chosen keyword.
#[derive(Debug, Clone, PartialEq)]
pub struct Pick {
    pub word: String,
    /// Cosine similarity between the photo and the word's prompt.
    pub score: f32,
    /// How many standard deviations it is above the photo's mean over the vocabulary.
    pub z: f32,
}

/// A word as kept: trimmed, inner whitespace collapsed, no keyword-path separators (`|`, `>`) or commas, at most
/// [`MAX_WORD_CHARS`] characters. Empty when nothing is left.
pub fn clean_word(w: &str) -> String {
    let joined = w
        .split(|c: char| c.is_whitespace() || c == '|' || c == '>' || c == ',' || c.is_control())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    joined.chars().take(MAX_WORD_CHARS).collect::<String>().trim().to_string()
}

/// The words to try: the built-in list (unless `builtin` is false) and `extra`, each once (case ignored), without
/// those in `banned`, at most [`MAX_VOCABULARY`].
pub fn vocabulary(builtin: bool, extra: &[String], banned: &[String]) -> Vec<String> {
    let banned: HashSet<String> = banned.iter().map(|b| clean_word(b).to_lowercase()).filter(|b| !b.is_empty()).collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let base = if builtin { BUILTIN } else { &[] };
    for w in base.iter().map(|w| (*w).to_string()).chain(extra.iter().cloned()) {
        if out.len() >= MAX_VOCABULARY {
            break;
        }
        let w = clean_word(&w);
        let key = w.to_lowercase();
        if w.is_empty() || banned.contains(&key) || !seen.insert(key) {
            continue;
        }
        out.push(w);
    }
    out
}

/// The keywords for a photo: `image` against each of `words` (`word_vectors[i]` embeds `prompt(words[i])`), best
/// first. Vectors of the wrong length or with non-finite values score 0. Empty when the vocabulary is too small to
/// tell anything apart (fewer than 3 words) or nothing stands out.
pub fn pick(image: &[f32], words: &[String], word_vectors: &[Vec<f32>], opts: &Options) -> Vec<Pick> {
    let n = words.len().min(word_vectors.len());
    if n < 3 || image.is_empty() || opts.max_keywords == 0 {
        return Vec::new();
    }
    let scores: Vec<f32> = word_vectors.iter().take(n).map(|v| crate::store::cosine(image, v)).collect();
    let mean = scores.iter().map(|&s| f64::from(s)).sum::<f64>() / n as f64;
    let var = scores.iter().map(|&s| (f64::from(s) - mean).powi(2)).sum::<f64>() / n as f64;
    let sd = var.sqrt();
    if !sd.is_finite() || sd <= 1e-9 {
        return Vec::new();
    }
    let mut picks: Vec<Pick> = words
        .iter()
        .zip(scores.iter())
        .filter_map(|(w, &score)| {
            let z = ((f64::from(score) - mean) / sd) as f32;
            (score.is_finite() && z.is_finite() && score >= opts.min_score && z >= opts.min_z).then(|| Pick { word: w.clone(), score, z })
        })
        .collect();
    picks.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.word.cmp(&b.word)));
    picks.truncate(opts.max_keywords.min(MAX_KEYWORDS));
    picks
}

/// A short, stable fingerprint of a vocabulary (FNV-1a over its words), so cached word vectors are reused only for the
/// same list.
pub fn vocabulary_key(words: &[String]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for w in words {
        for b in w.as_bytes().iter().chain(std::iter::once(&0u8)) {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// The built-in vocabulary: everyday photo subjects, scenes, light and moods.
pub const BUILTIN: &[&str] = &[
    // people
    "person",
    "man",
    "woman",
    "child",
    "baby",
    "toddler",
    "teenager",
    "elderly person",
    "couple",
    "family",
    "group of people",
    "crowd",
    "portrait",
    "selfie",
    "bride",
    "groom",
    "wedding",
    "musician",
    "dancer",
    "athlete",
    "chef",
    "soldier",
    "worker",
    "student",
    "smiling face",
    "hands",
    "silhouette",
    // animals
    "dog",
    "puppy",
    "cat",
    "kitten",
    "horse",
    "cow",
    "sheep",
    "goat",
    "pig",
    "chicken",
    "duck",
    "goose",
    "swan",
    "bird",
    "eagle",
    "owl",
    "parrot",
    "seagull",
    "pigeon",
    "penguin",
    "flamingo",
    "butterfly",
    "bee",
    "insect",
    "spider",
    "fish",
    "shark",
    "dolphin",
    "whale",
    "turtle",
    "frog",
    "lizard",
    "snake",
    "deer",
    "fox",
    "rabbit",
    "squirrel",
    "bear",
    "wolf",
    "lion",
    "tiger",
    "elephant",
    "giraffe",
    "zebra",
    "monkey",
    "kangaroo",
    "koala",
    "camel",
    "wildlife",
    "pet",
    // nature and landscape
    "landscape",
    "mountain",
    "hill",
    "valley",
    "cliff",
    "canyon",
    "desert",
    "sand dune",
    "forest",
    "woodland",
    "jungle",
    "tree",
    "palm tree",
    "flower",
    "rose",
    "sunflower",
    "tulip",
    "garden",
    "meadow",
    "field",
    "grass",
    "leaves",
    "autumn leaves",
    "moss",
    "mushroom",
    "river",
    "stream",
    "waterfall",
    "lake",
    "pond",
    "sea",
    "ocean",
    "wave",
    "beach",
    "coast",
    "island",
    "rocks",
    "cave",
    "glacier",
    "volcano",
    "sky",
    "clouds",
    "rainbow",
    "stars",
    "night sky",
    "milky way",
    "moon",
    "sun",
    "aurora",
    "lightning",
    // weather, season, light
    "sunset",
    "sunrise",
    "golden hour",
    "blue hour",
    "night",
    "fog",
    "mist",
    "rain",
    "snow",
    "storm",
    "ice",
    "frost",
    "winter",
    "spring",
    "summer",
    "autumn",
    "backlight",
    "shadow",
    "reflection",
    "long exposure",
    "bokeh",
    // places and buildings
    "city",
    "cityscape",
    "skyline",
    "street",
    "alley",
    "town",
    "village",
    "building",
    "skyscraper",
    "house",
    "cottage",
    "barn",
    "farm",
    "castle",
    "church",
    "cathedral",
    "temple",
    "mosque",
    "ruins",
    "bridge",
    "tower",
    "lighthouse",
    "harbour",
    "pier",
    "market",
    "shop",
    "restaurant",
    "cafe",
    "bar",
    "kitchen",
    "living room",
    "bedroom",
    "office",
    "classroom",
    "library",
    "museum",
    "stadium",
    "park",
    "playground",
    "road",
    "highway",
    "railway",
    "train station",
    "airport",
    "parking lot",
    "construction site",
    "factory",
    "interior",
    "architecture",
    "staircase",
    "window",
    "door",
    "graffiti",
    "monument",
    "statue",
    "fountain",
    // transport
    "car",
    "vintage car",
    "truck",
    "bus",
    "motorcycle",
    "bicycle",
    "train",
    "tram",
    "boat",
    "sailboat",
    "ship",
    "kayak",
    "airplane",
    "helicopter",
    "hot air balloon",
    // food and drink
    "food",
    "breakfast",
    "dinner",
    "dessert",
    "cake",
    "bread",
    "pizza",
    "burger",
    "sushi",
    "salad",
    "fruit",
    "vegetables",
    "coffee",
    "tea",
    "wine",
    "beer",
    "cocktail",
    // objects
    "book",
    "phone",
    "computer",
    "camera",
    "guitar",
    "piano",
    "violin",
    "drum",
    "clock",
    "lamp",
    "candle",
    "chair",
    "table",
    "sofa",
    "bed",
    "toy",
    "teddy bear",
    "balloon",
    "umbrella",
    "hat",
    "glasses",
    "shoes",
    "dress",
    "suit",
    "jewellery",
    "flag",
    "sign",
    "neon sign",
    "poster",
    "painting",
    "sculpture",
    "bottle",
    "cup",
    "plate",
    // events and activities
    "party",
    "birthday",
    "christmas",
    "halloween",
    "fireworks",
    "concert",
    "festival",
    "parade",
    "ceremony",
    "graduation",
    "picnic",
    "camping",
    "hiking",
    "climbing",
    "skiing",
    "snowboarding",
    "surfing",
    "swimming",
    "diving",
    "running",
    "cycling",
    "football",
    "soccer",
    "basketball",
    "tennis",
    "golf",
    "baseball",
    "boxing",
    "yoga",
    "fishing",
    "travel",
    "holiday",
    "shopping",
    "cooking",
    "reading",
    "playing",
    "working",
    "sport",
    "game",
    // style and mood
    "black and white",
    "close-up",
    "macro",
    "aerial view",
    "underwater",
    "panorama",
    "minimalism",
    "abstract",
    "pattern",
    "texture",
    "colourful",
    "vintage",
    "documentary",
    "street photography",
    "still life",
    "product photo",
    "fashion",
    "romantic",
    "calm",
    "dramatic",
    "happy",
    "moody",
    "cosy",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(v: &[f32]) -> Vec<f32> {
        let mut v = v.to_vec();
        crate::store::l2_normalize(&mut v);
        v
    }

    #[test]
    fn builtin_words_are_clean_and_distinct() {
        let mut seen = HashSet::new();
        for w in BUILTIN {
            assert_eq!(clean_word(w), *w, "{w}");
            assert!(seen.insert(w.to_lowercase()), "{w} twice");
        }
        assert!(BUILTIN.len() > 200);
    }

    #[test]
    fn vocabulary_adds_extra_drops_banned_and_duplicates() {
        let v = vocabulary(true, &["Lighthouse".into(), "  my   cat |x ".into(), "".into()], &["DOG".into(), "cat".into()]);
        assert!(!v.iter().any(|w| w.eq_ignore_ascii_case("dog")));
        assert!(!v.iter().any(|w| w == "cat"));
        assert_eq!(v.iter().filter(|w| w.eq_ignore_ascii_case("lighthouse")).count(), 1);
        assert!(v.contains(&"my cat x".to_string()));
        assert_eq!(vocabulary(false, &["a".into(), "A".into(), "b".into()], &[]), vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn vocabulary_is_capped() {
        let extra: Vec<String> = (0..MAX_VOCABULARY * 2).map(|i| format!("w{i}")).collect();
        assert_eq!(vocabulary(true, &extra, &[]).len(), MAX_VOCABULARY);
    }

    #[test]
    fn pick_takes_the_words_that_stand_out() {
        // word i points along axis i; the photo is mostly axis 0, a bit of axis 1
        let dim = 12;
        let words: Vec<String> = (0..dim).map(|i| format!("w{i}")).collect();
        let vecs: Vec<Vec<f32>> = (0..dim).map(|i| (0..dim).map(|j| if i == j { 1.0 } else { 0.0 }).collect()).collect();
        let mut img = vec![0.02f32; dim];
        img[0] = 1.0;
        img[1] = 0.6;
        let img = unit(&img);
        let p = pick(&img, &words, &vecs, &Options { max_keywords: 5, min_score: 0.2, min_z: 1.2 });
        assert_eq!(p.iter().map(|p| p.word.as_str()).collect::<Vec<_>>(), vec!["w0", "w1"]);
        assert!(p[0].score > p[1].score);
        // the cap holds, and a high floor leaves only the best
        assert_eq!(pick(&img, &words, &vecs, &Options { max_keywords: 1, min_score: 0.0, min_z: 0.0 }).len(), 1);
        assert_eq!(pick(&img, &words, &vecs, &Options { max_keywords: 5, min_score: 0.8, min_z: 0.0 }).len(), 1);
    }

    #[test]
    fn pick_refuses_flat_tiny_or_broken_input() {
        let words: Vec<String> = (0..4).map(|i| format!("w{i}")).collect();
        let same = vec![vec![1.0f32, 0.0]; 4];
        assert!(pick(&[1.0, 0.0], &words, &same, &Options::default()).is_empty(), "nothing stands out");
        assert!(pick(&[1.0, 0.0], &words[..2], &same[..2], &Options::default()).is_empty(), "too few words");
        assert!(pick(&[], &words, &same, &Options::default()).is_empty());
        let broken = vec![vec![f32::NAN, 0.0], vec![1.0], vec![0.0, 1.0], vec![1.0, 0.0]];
        let p = pick(&[1.0, 0.0], &words, &broken, &Options { max_keywords: 4, min_score: 0.0, min_z: 0.0 });
        assert!(p.iter().all(|p| p.score.is_finite() && p.z.is_finite()));
    }

    /// A vocabulary and vectors of different lengths use the first `min(words, vectors)` of each.
    #[test]
    fn pick_uses_the_common_part_of_mismatched_lists() {
        let words: Vec<String> = ["aa", "bb", "cc", "dd"].iter().map(|w| w.to_string()).collect();
        // word i points along axis i of 4; the fourth word has no vector
        let vecs: Vec<Vec<f32>> = (0..3).map(|i| (0..4).map(|j| if i == j { 1.0 } else { 0.0 }).collect()).collect();
        let opts = Options { max_keywords: 10, min_score: 0.5, min_z: 0.0 };
        let p = pick(&[1.0, 0.0, 0.0, 0.0], &words, &vecs, &opts);
        assert_eq!(p.iter().map(|p| p.word.as_str()).collect::<Vec<_>>(), vec!["aa"]);
        // the same photo with the vectors of all four words picks the same word: "dd" cannot appear without one
        let mut all = vecs.clone();
        all.push(vec![0.0, 0.0, 0.0, 1.0]);
        assert_eq!(pick(&[0.0, 0.0, 0.0, 1.0], &words, &all, &opts).iter().map(|p| p.word.as_str()).collect::<Vec<_>>(), vec!["dd"]);
        assert!(pick(&[0.0, 0.0, 0.0, 1.0], &words, &vecs, &opts).is_empty(), "no vector for dd, and aa..cc score 0");
        // one vector fewer than 3 words: nothing
        assert!(pick(&[1.0, 0.0, 0.0, 0.0], &words, &vecs[..2], &opts).is_empty());
    }

    /// Three words is the smallest vocabulary that tells anything apart (`n < 3` refuses; 3 does not).
    #[test]
    fn pick_needs_three_words_exactly() {
        let words: Vec<String> = (0..4).map(|i| format!("w{i}")).collect();
        let vecs: Vec<Vec<f32>> = (0..4).map(|i| (0..4).map(|j| if i == j { 1.0 } else { 0.0 }).collect()).collect();
        let opts = Options { max_keywords: 5, min_score: 0.5, min_z: 0.0 };
        let img = [1.0, 0.0, 0.0, 0.0];
        assert!(pick(&img, &words[..2], &vecs[..2], &opts).is_empty());
        assert_eq!(pick(&img, &words[..3], &vecs[..3], &opts).len(), 1);
        assert_eq!(pick(&img, &words[..4], &vecs[..4], &opts).len(), 1);
    }

    /// `score >= min_score` and `z >= min_z` are inclusive: a word exactly on either line is kept, one a hair under is not.
    #[test]
    fn pick_thresholds_are_inclusive() {
        // scores against the image [1, 0]: 1.0, 0.5, 0.0 (three words, so the statistics are defined)
        let words: Vec<String> = ["a", "b", "c"].iter().map(|w| w.to_string()).collect();
        let vecs = vec![vec![1.0f32, 0.0], vec![0.5, 0.866_025_4], vec![0.0, 1.0]];
        let img = [1.0f32, 0.0];
        let all = pick(&img, &words, &vecs, &Options { max_keywords: 5, min_score: -1.0, min_z: -10.0 });
        let (best, middle) = (all[0].clone(), all[1].clone());
        assert_eq!((best.word.as_str(), middle.word.as_str()), ("a", "b"));
        let words_for = |o: Options| pick(&img, &words, &vecs, &o).iter().map(|p| p.word.clone()).collect::<Vec<_>>();
        // min_score exactly at the middle word's score keeps it; just above drops it
        assert_eq!(words_for(Options { max_keywords: 5, min_score: middle.score, min_z: -10.0 }), vec!["a", "b"]);
        assert_eq!(words_for(Options { max_keywords: 5, min_score: middle.score + 1e-4, min_z: -10.0 }), vec!["a"]);
        // the same for min_z
        assert_eq!(words_for(Options { max_keywords: 5, min_score: -1.0, min_z: middle.z }), vec!["a", "b"]);
        assert_eq!(words_for(Options { max_keywords: 5, min_score: -1.0, min_z: middle.z + 1e-3 }), vec!["a"]);
    }

    /// The keyword count is capped at `MAX_KEYWORDS` however many a caller asks for, and one word at a time below it.
    #[test]
    fn pick_caps_the_keyword_count() {
        let dim = MAX_KEYWORDS + 20;
        let words: Vec<String> = (0..dim).map(|i| format!("w{i:03}")).collect();
        // every word but the last twenty is the same direction as the photo; the rest are orthogonal
        let vecs: Vec<Vec<f32>> = (0..dim).map(|i| if i < MAX_KEYWORDS + 5 { vec![1.0, 0.0] } else { vec![0.0, 1.0] }).collect();
        let loose = |max_keywords| Options { max_keywords, min_score: 0.5, min_z: 0.0 };
        assert_eq!(pick(&[1.0, 0.0], &words, &vecs, &loose(usize::MAX)).len(), MAX_KEYWORDS);
        assert_eq!(pick(&[1.0, 0.0], &words, &vecs, &loose(MAX_KEYWORDS)).len(), MAX_KEYWORDS);
        assert_eq!(pick(&[1.0, 0.0], &words, &vecs, &loose(MAX_KEYWORDS - 1)).len(), MAX_KEYWORDS - 1);
    }

    #[test]
    fn clean_word_cut_is_at_exactly_the_character_limit() {
        let at = "é".repeat(MAX_WORD_CHARS);
        assert_eq!(clean_word(&at).chars().count(), MAX_WORD_CHARS);
        assert_eq!(clean_word(&format!("{at}é")), at);
        let under = "x".repeat(MAX_WORD_CHARS - 1);
        assert_eq!(clean_word(&under), under);
    }

    /// A keyword prompt is a complete caption already: the search-query wrapper must leave it alone (no "a photo of a
    /// photo of dog"). Pinned for every built-in word, because the two sides are in different modules.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn keyword_prompts_are_not_wrapped_again_by_the_query_wrapper() {
        for w in BUILTIN {
            let p = prompt(w);
            assert_eq!(crate::clip::prompt_variants(&p), vec![p.clone()], "{w}");
        }
        assert!(prompt("dog").starts_with(PHOTO_PROMPT_PREFIX));
    }

    #[test]
    fn vocabulary_key_changes_with_the_words() {
        let a = vocabulary_key(&["ab".into(), "c".into()]);
        assert_ne!(a, vocabulary_key(&["a".into(), "bc".into()]));
        assert_eq!(a, vocabulary_key(&["ab".into(), "c".into()]));
    }
}
