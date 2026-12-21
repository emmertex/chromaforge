//! Video clip export (M14.8): decode the trimmed range of a clip, grade every frame, encode, mux.
//!
//! Sources: plan/video-filmcraft.md §6 option A (own design over FilmCraft's public crate APIs).
//!
//! - Demux/decode via `lcc-video` (not `filmcraft-codecs`: it pulls symphonia, MPL-2.0, rejected
//!   by licence policy): `FrameReader::frame_at` decodes from the previous sync sample, so the
//!   first exported frame is exactly the one displayed at `trim_in`, even mid-GOP.
//! - Grade: the caller's closure per [`GradeFrame`] (`lcc_raster::Rgb32f`, linear light).
//! - Encode: RGB → Y'CbCr (BT.709, limited range) as 8-bit 4:2:0 H.264 (`filmcraft-h264enc`) or
//!   10-bit 4:2:2 ProRes 422 (`filmcraft-prores`).
//! - Audio ([`encode_audio_range`]): the first audio track `lcc_video::AudioReader` decodes
//!   (AAC, Opus, AC-3 / E-AC-3; MP4/MOV, Matroska, TS), folded to mono or stereo, encoded once
//!   per clip: AAC-LC for MP4 (encoder delay hidden with an edit list, resampled to 48 kHz off
//!   AAC rates), 16-bit PCM (`sowt`) for ProRes MOV.
//!   Any length (decoded and encoded block by block); a clip whose sound isn't decoded here is written
//!   without it and says so ([`ClipReport::audio_note`]).
//! - Mux: `filmcraft-isobmff` `Mp4Writer` (MP4 brand for H.264, QuickTime for ProRes).
//!
//! Written to `<out>.partial` and renamed on success; error or cancel removes it, so a failed
//! export never leaves a truncated movie behind.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
mod audio;
#[cfg(not(target_arch = "wasm32"))]
pub use audio::{AudioCodecOut, AudioNote, AudioPacket, ClipAudio, EncodedAudioTrack, MAX_ENCODED_BYTES, encode_audio_range, encode_pcm_track};
#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(not(target_arch = "wasm32"))]
pub use native::*;
#[cfg(not(target_arch = "wasm32"))]
mod sequence;
#[cfg(not(target_arch = "wasm32"))]
pub use sequence::SequenceWriter;
