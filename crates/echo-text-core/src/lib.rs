//! GPUI-free text logic shared by Echo and verification tools: emoji detection
//! and image URLs, message similarity, the words of a draft to spell-check, and
//! timestamp formatting.

pub mod emoji;
pub mod similarity;
pub mod spelling;
mod style;
pub mod timestamp;

pub use emoji::{TextSegment, get_emoji_url, parse_emoji};
pub use similarity::{
    SimilarityCandidate, SimilarityMatch, SimilaritySettings, calculate_similarity,
    detect_similarity, levenshtein_distance,
};
pub use style::EmojiStyle;
