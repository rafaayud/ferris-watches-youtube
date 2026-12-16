use anyhow::{Result, ensure};
use serde::Deserialize;
use std::{env, fs, path::PathBuf};
use ytt_adapters::{Ffmpeg, Whisper};
use ytt_core::domain::Segment;
use ytt_core::ports::SpeechToText;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    audio: PathBuf,
    prompt: String,
    language: Option<String>,
    segments: Vec<(i64, i64, String)>,
}

fn check_segment(
    actual: &Segment,
    (start_cs, end_cs, text): (i64, i64, String),
    case: usize,
    index: usize,
) -> Result<()> {
    ensure!(
        actual.start == start_cs as f64 / 100.0,
        "case {case}, segment {index}: start changed"
    );
    ensure!(
        actual.end == end_cs as f64 / 100.0,
        "case {case}, segment {index}: end changed"
    );
    ensure!(
        actual.text == text,
        "case {case}, segment {index}: text changed"
    );
    Ok(())
}

#[test]
fn rejects_null_bytes_before_decoding() {
    let whisper = Whisper::new(PathBuf::new(), 1, Ffmpeg { bin: String::new() });
    for (prompt, language, field) in [("a\0b", None, "prompt"), ("", Some("e\0n"), "language")] {
        let error = whisper
            .transcribe("unused".as_ref(), prompt, language, &|_| {})
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("Whisper {field} contains a null byte")
        );
    }
}

#[test]
#[ignore = "needs WHISPER_MODEL and GOLDEN_SPEECH"]
fn speech_matches_reference_segments() -> Result<()> {
    let file = PathBuf::from(env::var("GOLDEN_SPEECH")?);
    let cases: Vec<Case> = serde_json::from_slice(&fs::read(&file)?)?;
    ensure!(
        cases.iter().any(|case| !case.segments.is_empty()),
        "no reference speech"
    );
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get() as i32);
    let whisper = Whisper::new(
        env::var("WHISPER_MODEL")?.into(),
        threads,
        Ffmpeg {
            bin: env::var("FFMPEG").unwrap_or_else(|_| "ffmpeg".into()),
        },
    );
    for (i, case) in cases.into_iter().enumerate() {
        let audio = file.parent().expect("fixture file").join(case.audio);
        let actual = whisper.transcribe(&audio, &case.prompt, case.language.as_deref(), &|_| {})?;
        ensure!(
            actual.len() == case.segments.len(),
            "case {i}: segment count changed"
        );
        for (j, (segment, reference)) in actual.iter().zip(case.segments).enumerate() {
            check_segment(segment, reference, i, j)?;
        }
    }
    Ok(())
}
