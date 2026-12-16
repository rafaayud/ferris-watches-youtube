//! Driven ports: what the application needs from the outside world, in domain terms.
//! Synchronous on purpose: every implementation is a subprocess or CPU-bound inference,
//! and the service gets its parallelism from `std::thread::scope`.

use crate::domain::{
    Artifact, Options, SampledFrame, Segment, TranscriptSource, VideoId, VideoMeta, VideoUrl,
};
use anyhow::Result;
use std::path::{Path, PathBuf};

pub trait VideoSource: Send + Sync {
    fn metadata(&self, url: &VideoUrl) -> Result<VideoMeta>;
    /// Raw WebVTT of the human-made captions in `language`.
    fn captions(&self, meta: &VideoMeta, language: &str, workdir: &Path) -> Result<String>;
    fn audio(&self, meta: &VideoMeta, workdir: &Path) -> Result<PathBuf>;
    fn video(&self, meta: &VideoMeta, workdir: &Path) -> Result<PathBuf>;
}

pub trait SpeechToText: Send + Sync {
    fn model(&self) -> String;
    /// `progress` receives 0..=100. `language` None means auto-detect.
    fn transcribe(
        &self,
        audio: &Path,
        prompt: &str,
        language: Option<&str>,
        progress: &(dyn Fn(u8) + Sync),
    ) -> Result<Vec<Segment>>;
}

pub trait FrameSampler: Send + Sync {
    /// One frame every `interval_secs`, full images written under `staging`.
    fn sample(
        &self,
        video: &Path,
        interval_secs: u32,
        crop_left: f32,
        staging: &Path,
    ) -> Result<Vec<SampledFrame>>;
}

pub trait DocumentRenderer: Send + Sync {
    /// Compiles the markdown (with its relative images) to a PDF next to it.
    fn pdf(&self, markdown: &Path) -> Result<PathBuf>;
}

pub trait ArtifactStore: Send + Sync {
    fn find(&self, id: &VideoId) -> Option<Artifact>;
    /// Reserve a fresh download directory for a single writer.
    fn workdir(&self, id: &VideoId) -> Result<PathBuf>;
    /// Stage the documents without replacing a previous result.
    fn stage(
        &self,
        meta: &VideoMeta,
        markdown: &str,
        frames: &[&SampledFrame],
        source: TranscriptSource,
        opts: &Options,
    ) -> Result<Artifact>;
    fn publish(&self, staged: Artifact) -> Result<Artifact>;
    fn finish(&self, id: &VideoId) -> Result<()>;
}
