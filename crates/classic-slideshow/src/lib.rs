//! Classic Slideshow logic, UI-independent: settings ([`settings`]), tokens ([`tokens`]), timing
//! ([`timeline`]), compositor ([`compose`]), music ([`music`]), export ([`export`]).

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod compose;
pub mod export;
pub mod music;
pub mod settings;
pub mod timeline;
pub mod tokens;

pub use settings::{SavedSlideshow, Settings, Template, builtin_templates};
pub use timeline::{Frame, Plan, Segment};
pub use tokens::SlideInfo;
