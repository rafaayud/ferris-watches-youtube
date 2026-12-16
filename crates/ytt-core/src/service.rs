//! Application service: one use case, "turn a video URL into a transcript artifact".

use crate::domain::*;
use crate::ports::*;
use anyhow::{Result, ensure};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum Stage {
    Captions,
    CaptionFallback { language: String, reason: String },
    DownloadingAudio,
    Transcribing { percent: u8 },
    Screenshots,
    Rendering,
    Pdf,
}

pub struct Transcriber {
    pub source: Box<dyn VideoSource>,
    pub stt: Box<dyn SpeechToText>,
    pub frames: Box<dyn FrameSampler>,
    pub docs: Box<dyn DocumentRenderer>,
    pub store: Box<dyn ArtifactStore>,
}

impl Transcriber {
    pub fn resolve(&self, url: &str) -> Result<VideoMeta> {
        self.source.metadata(&VideoUrl::parse(url)?)
    }

    pub fn cached(&self, id: &VideoId, opts: &Options) -> Option<Artifact> {
        self.store.find(id).filter(|a| {
            a.options == *opts
                && match &a.source {
                    TranscriptSource::Captions { .. } => opts.use_captions,
                    TranscriptSource::Whisper { model } => *model == self.stt.model(),
                }
        })
    }

    pub fn run(
        &self,
        meta: &VideoMeta,
        opts: &Options,
        progress: &(dyn Fn(Stage) + Sync),
    ) -> Result<Artifact> {
        opts.validate()?;
        let work = self.store.workdir(&meta.id)?;
        let result = self.build(meta, opts, &work, progress);
        match (result, self.store.finish(&meta.id)) {
            (Err(error), Err(cleanup)) => {
                Err(error.context(format!("cleanup failed: {cleanup:#}")))
            }
            (Ok(_), Err(cleanup)) => Err(cleanup),
            (result, Ok(())) => result,
        }
    }

    fn build(
        &self,
        meta: &VideoMeta,
        opts: &Options,
        work: &Path,
        progress: &(dyn Fn(Stage) + Sync),
    ) -> Result<Artifact> {
        // Transcript and screenshots are independent: run them side by side.
        let (transcript, frames) = std::thread::scope(|s| {
            let shots = opts.screenshots.then(|| {
                s.spawn(|| {
                    let video = self.source.video(meta, work)?;
                    progress(Stage::Screenshots);
                    self.frames.sample(
                        &video,
                        opts.interval_secs,
                        opts.crop_left,
                        &work.join("staging"),
                    )
                })
            });
            let transcript = self.transcript(meta, opts, work, progress);
            let frames = shots.map_or(Ok(Vec::new()), |h| {
                h.join()
                    .map_err(|_| anyhow::anyhow!("screenshot worker panicked"))?
            });
            (transcript, frames)
        });
        let (transcript, frames) = (transcript?, frames?);

        progress(Stage::Rendering);
        let thumbs: Vec<&[u8]> = frames.iter().map(|f| f.thumb.as_slice()).collect();
        let kept: Vec<&SampledFrame> = select_frames(&thumbs, opts.min_changed, opts.max_frames)
            .into_iter()
            .map(|i| &frames[i])
            .collect();
        let shots: Vec<(u32, String)> = kept
            .iter()
            .map(|f| (f.at_s, screenshot_path(f.index)))
            .collect();
        let md = render_markdown(meta, &transcript, &shots);
        let mut artifact = self
            .store
            .stage(meta, &md, &kept, transcript.source, opts)?;

        if opts.pdf {
            progress(Stage::Pdf);
            artifact.pdf = Some(self.docs.pdf(&artifact.markdown)?);
        }
        self.store.publish(artifact)
    }

    /// Human-made captions when available (no inference needed), else Whisper.
    fn transcript(
        &self,
        meta: &VideoMeta,
        opts: &Options,
        work: &Path,
        progress: &(dyn Fn(Stage) + Sync),
    ) -> Result<Transcript> {
        if let Some(language) = opts
            .use_captions
            .then(|| pick_caption_language(meta, opts))
            .flatten()
        {
            progress(Stage::Captions);
            let reason = match self
                .source
                .captions(meta, &language, work)
                .map(|v| parse_vtt(&v))
            {
                Ok(segments) if !segments.is_empty() => {
                    return Ok(Transcript {
                        source: TranscriptSource::Captions { language },
                        segments,
                    });
                }
                Ok(_) => "no usable cues".to_owned(),
                Err(e) => format!("{e:#}"),
            };
            progress(Stage::CaptionFallback { language, reason });
        }
        progress(Stage::DownloadingAudio);
        let audio = self.source.audio(meta, work)?;
        let segments =
            self.stt
                .transcribe(&audio, &meta.title, opts.language.as_deref(), &|p| {
                    progress(Stage::Transcribing { percent: p })
                })?;
        ensure!(!segments.is_empty(), "Whisper returned no speech");
        Ok(Transcript {
            source: TranscriptSource::Whisper {
                model: self.stt.model(),
            },
            segments,
        })
    }
}
