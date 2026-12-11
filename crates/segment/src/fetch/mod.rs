pub use lcc_fetch::*;

use std::path::Path;

pub const SAM3_FILES: &[FileSpec] = &[
    FileSpec {
        name: "vocab.json",
        size: Some(862_328),
        sha256: Some("5047b556ce86ccaf6aa22b3ffccfc52d391ea4accdab9c2f2407da5b742d4363"),
        max: 16 << 20,
    },
    FileSpec {
        name: "merges.txt",
        size: Some(524_619),
        sha256: Some("9fd691f7c8039210e0fced15865466c65820d09b63988b0174bfe25de299051a"),
        max: 16 << 20,
    },
    FileSpec {
        name: crate::WEIGHTS_FILE,
        size: Some(SAM3_WEIGHTS_SIZE),
        sha256: Some("6d06f0a5f84e435071fe6603e61d0b4cc7b40e0d39d487cfd4d67d8cc11cc14a"),
        max: SAM3_WEIGHTS_SIZE,
    },
];

pub const SAM3_WEIGHTS_SIZE: u64 = 3_439_938_512;

pub const DEFAULT_MIRRORS: &[&str] = &[];

pub const MIRRORS_ENV: &str = "SAM3_MIRRORS";

pub fn mirrors(env: Option<&str>, file: Option<&Path>) -> Vec<String> {
    lcc_fetch::mirrors(env, file, DEFAULT_MIRRORS)
}

pub fn options() -> Options {
    Options { token_env: Some(TOKEN_ENV), ..Options::default() }
}

pub const TOKEN_ENV: &str = "SAM3_TOKEN";

pub fn no_mirrors_message() -> String {
    format!(
        "no download location is configured for the SAM 3 model in this build (set {}, or put the files in the model folder yourself; see docs/ai-masks.md)",
        lcc_brand::env_var(MIRRORS_ENV)
    )
}

/// BiRefNet_lite checkpoint (`ZhengPeng7/BiRefNet_lite`, MIT) for Subject/Background masks; pinned by size + SHA-256
/// (HF LFS hash).
pub const BIREFNET_FILES: &[FileSpec] = &[FileSpec {
    name: crate::birefnet::WEIGHTS_FILE,
    size: Some(BIREFNET_WEIGHTS_SIZE),
    sha256: Some("4417d89795250e698c3cb0ae8df15743810065f646f48a694fdfa7ca052d0815"),
    max: BIREFNET_WEIGHTS_SIZE,
}];

pub const BIREFNET_WEIGHTS_SIZE: u64 = 177_634_392;

/// BiRefNet_lite source: author's MIT HF repo (not gated), pinned to a revision so the file can't change under the hash.
pub const BIREFNET_MIRRORS: &[&str] = &["https://huggingface.co/ZhengPeng7/BiRefNet_lite/resolve/aa62cd87eafb9cc43056d08ef3615a14628b831d"];

pub const BIREFNET_MIRRORS_ENV: &str = "BIREFNET_MIRRORS";

pub fn birefnet_mirrors(env: Option<&str>) -> Vec<String> {
    lcc_fetch::mirrors(env, None, BIREFNET_MIRRORS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sam3_mirrors_start_with_the_environment_and_a_missing_file_is_ignored() {
        let m = mirrors(Some("https://a.example/x/"), Some(Path::new("/nonexistent/mirrors.txt")));
        assert!(m.first().is_some_and(|u| u.starts_with("https://a.example/x")), "the environment is tried first");
        assert!(no_mirrors_message().contains(MIRRORS_ENV));
    }
}
