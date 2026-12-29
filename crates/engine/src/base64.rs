//! Standard padded base64 for images returned inside JSON replies (`slideshow.preview`, the control
//! channel's `ui.render {inline: true}`), where a file path would name a file on the other machine.
//! The MCP server reads and writes them with these two functions.

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

/// What the plug-in host and SDK read: padded to a multiple of four, unused low bits ignored.
const CODEC: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::RequireCanonical).with_decode_allow_trailing_bits(true),
);

/// Encode `bytes` as standard padded base64 (RFC 4648).
pub fn encode(bytes: &[u8]) -> String {
    CODEC.encode(bytes)
}

/// Decode standard padded base64; `None` for anything else (whitespace and missing padding included).
pub fn decode(text: &str) -> Option<Vec<u8>> {
    CODEC.decode(text).ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn rfc4648_vectors() {
        for (i, o) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")]
        {
            assert_eq!(super::encode(i.as_bytes()), o);
            assert_eq!(super::decode(o).as_deref(), Some(i.as_bytes()));
        }
        assert_eq!(super::encode(&[0xff, 0xfe, 0xfd]), "//79");
    }

    /// The engine's codec (MCP and the control channel), the plug-in host's and the SDK's take and
    /// refuse the same text. The SDK is a separate MIT crate and the host is below the engine, so
    /// they keep their own code; this holds them together.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_engine_host_and_sdk_codecs_agree() {
        use lcc_plugin_sdk::base64 as sdk;
        use lcc_plugins::b64 as host;

        let cases: [(&str, Option<&[u8]>); 26] = [
            ("", Some(b"")),
            ("Zg==", Some(b"f")),
            ("Zm8=", Some(b"fo")),
            ("Zm9v", Some(b"foo")),
            ("Zm9vYmFy", Some(b"foobar")),
            ("//79", Some(&[0xff, 0xfe, 0xfd])),
            // bits past the last byte are ignored
            ("Zh==", Some(b"f")),
            ("Zm9=", Some(b"fo")),
            ("====", None),
            ("AAAA====", None),
            ("Zg=", None),
            ("Zg===", None),
            ("Zg= =", None),
            ("Zg", None),
            ("Z===", None),
            ("Z", None),
            ("AAA", None),
            ("=AAA", None),
            ("Zm=8", None),
            ("Zg==Zg==", None),
            ("Zg==\n", None),
            (" Zg==", None),
            ("Zm9v!", None),
            ("Zm-_", None),
            ("\u{e9}\u{e9}", None),
            ("Zm9vYg==Zm9v", None),
        ];
        for (text, bytes) in cases {
            assert_eq!(super::decode(text).as_deref(), bytes, "engine {text:?}");
            assert_eq!(host::decode(text).ok().as_deref(), bytes, "host {text:?}");
            assert_eq!(sdk::decode(text).ok().as_deref(), bytes, "SDK {text:?}");
        }
        let data: Vec<u8> = (0..=255u8).chain((0..100u8).map(|i| i.wrapping_mul(37))).collect();
        for n in 0..=data.len() {
            let bytes = &data[..n];
            let text = super::encode(bytes);
            assert_eq!(host::encode(bytes), text, "{n}");
            assert_eq!(sdk::encode(bytes), text, "{n}");
            assert_eq!(super::decode(&text).as_deref(), Some(bytes), "{n}");
            assert_eq!(host::decode(&text).ok().as_deref(), Some(bytes), "{n}");
            assert_eq!(sdk::decode(&text).ok().as_deref(), Some(bytes), "{n}");
        }
    }
}
