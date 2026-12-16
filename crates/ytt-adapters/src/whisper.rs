use crate::Ffmpeg;
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
};
use ytt_core::domain::Segment;
use ytt_core::ports::SpeechToText;

/// Caption-only jobs skip the model. Speech jobs share one resident context.
pub struct Whisper {
    pub model_path: PathBuf,
    pub threads: i32,
    pub ffmpeg: Ffmpeg,
    session: Mutex<Option<WhisperContext>>,
}

impl Whisper {
    pub fn new(model_path: PathBuf, threads: i32, ffmpeg: Ffmpeg) -> Self {
        whisper_rs::install_logging_hooks();
        Self {
            model_path,
            threads,
            ffmpeg,
            session: Mutex::new(None),
        }
    }

    fn prepare_recording(
        &self,
        audio: &Path,
        session: &mut Option<WhisperContext>,
    ) -> Result<(Vec<f32>, WhisperState)> {
        let pcm = self.ffmpeg.pcm_16k(audio)?;
        let context = match session {
            Some(context) => context,
            None => {
                let path = self
                    .model_path
                    .to_str()
                    .context("model path is not UTF-8")?;
                let model =
                    WhisperContext::new_with_params(path, WhisperContextParameters::default())
                        .with_context(|| format!("cannot load Whisper model {path}"))?;
                session.insert(model)
            }
        };
        Ok((pcm, context.create_state()?))
    }
}

fn whisper_language(language: Option<&str>) -> Result<Option<String>> {
    let language = language
        .and_then(|tag| tag.split('-').next())
        .map(str::to_ascii_lowercase);
    if let Some(code) = &language {
        ensure!(
            !code.contains('\0'),
            "Whisper language contains a null byte"
        );
        ensure!(
            whisper_rs::get_lang_id(code).is_some(),
            "unsupported Whisper language {code}"
        );
    }
    Ok(language)
}

fn report_progress(percent: &AtomicI32, stop: mpsc::Receiver<()>, progress: &(dyn Fn(u8) + Sync)) {
    loop {
        progress(percent.load(Relaxed).clamp(0, 100) as u8);
        if stop.recv_timeout(Duration::from_millis(500)) != Err(RecvTimeoutError::Timeout) {
            break;
        }
    }
}

impl SpeechToText for Whisper {
    fn model(&self) -> String {
        let stem = self
            .model_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        stem.trim_start_matches("ggml-").to_owned()
    }

    fn transcribe(
        &self,
        audio: &Path,
        prompt: &str,
        language: Option<&str>,
        progress: &(dyn Fn(u8) + Sync),
    ) -> Result<Vec<Segment>> {
        let language = whisper_language(language)?;
        ensure!(
            !prompt.contains('\0'),
            "Whisper prompt contains a null byte"
        );
        let mut session = self.session.lock().unwrap_or_else(|p| p.into_inner());
        let (pcm, mut state) = self.prepare_recording(audio, &mut session)?;

        let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        p.set_n_threads(self.threads);
        p.set_language(language.as_deref());
        // Reset history at call entry. Later windows can still use earlier decoded tokens.
        p.set_no_context(true);
        p.set_initial_prompt(prompt);
        p.set_print_progress(false);
        p.set_print_realtime(false);
        p.set_print_timestamps(false);
        let pct = Arc::new(AtomicI32::new(0));
        let sink = pct.clone();
        p.set_progress_callback_safe(move |v: i32| sink.store(v, Relaxed));

        std::thread::scope(|scope| {
            let (_reporter_lifetime, stop) = mpsc::channel();
            scope.spawn(move || report_progress(&pct, stop, progress));
            state.full(p, &pcm)
        })?;

        let segments = state
            .as_iter()
            .map(|s| Segment {
                start: s.start_timestamp() as f64 / 100.0,
                end: s.end_timestamp() as f64 / 100.0,
                text: s
                    .to_str_lossy()
                    .map(|t| t.trim().to_owned())
                    .unwrap_or_default(),
            })
            .filter(|s| !s.text.is_empty())
            .collect();
        Ok(segments)
    }
}
