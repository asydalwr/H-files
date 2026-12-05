//! hay-formats: the file formats H-files previews and reads text from. Office Open XML documents,
//! Markdown, EXIF orientation, text encodings and line indexing, syntax highlighting, and the
//! thumbnails design files carry.
//!
//! Each module parses bytes it is handed; none of them lists folders, watches files or knows about
//! the rest of H-files. hay-core re-exports them under their own names (`hay_core::office`, ...).

// Tests may unwrap / panic.
#![cfg_attr(
    test,
    expect(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        reason = "a failing test should stop right there"
    )
)]

pub mod design;
pub mod exif;
pub mod highlight;
pub mod markdown;
pub mod office;
pub mod text;
pub mod text_lines;
