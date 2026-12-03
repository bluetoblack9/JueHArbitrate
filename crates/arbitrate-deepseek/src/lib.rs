//! DeepSeek provider request infrastructure.

pub mod files;
pub mod han;
pub mod resolve;
pub mod transport;
pub mod vision;
pub mod wire;

pub use arbitrate_core::types::format_hit_ratio;

mod asr;
mod client;
mod error;
mod fim;
mod retry;
mod search;
mod stream;
mod tts;

pub use asr::{ASR_MAX_BYTES, ASR_MAX_SECONDS, AsrResponse};
pub use client::{Client, DEFAULT_BASE_URL};
pub use error::{ApiError, Error};
pub use files::{
    FILE_MAX_BYTES, FILE_PURPOSE_RICH_LAYOUT_RECOGNITION, FILE_PURPOSE_TEXT_RECOGNITION,
    FILE_PURPOSE_USER_DATA, FileObject, FileUploadRequest,
};
pub use fim::{FimChoice, FimRequest, FimResponse};
pub use han::TTS_MAX_BILLABLE_CHARS;
pub use resolve::{
    FileResolver, OwnedFileClock, OwnedFileLoader, OwnedFileResolver, resolve_files,
    resolve_files_owned, without_files,
};
pub use search::{
    SEARCH_COUNT_MAX, SEARCH_QUERY_MAX_CHARS, SearchRequest, SearchResponse, SearchResult,
};
pub use stream::{StreamEvent, strip_reasoning_content};
pub use tts::{
    TTS_AUDIO_PCM, TTS_AUDIO_WAV, TTS_MAX_BODY_BYTES, TTS_VOICE_STELLA, TTS_VOICE_TIDE, TtsRequest,
};
pub use vision::{ImageLoader, is_vision_model, resolve_images, without_images};
