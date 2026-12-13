//! Lecture Studio core: everything that is not HTTP or windows. Reads and writes the same files as the Python app.

pub mod claude;
pub mod compute;
pub mod config;
pub mod covers;
pub mod diary;
pub mod fs;
pub mod hotkeys;
pub mod i18n;
pub mod jobs;
pub mod media;
pub mod models;
pub mod models_store;
pub mod pipeline;
pub mod settings;
pub mod storage;
pub mod timeline;
pub mod transcripts;
pub mod vad;
pub mod whisper;
