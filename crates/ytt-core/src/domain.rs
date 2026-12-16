//! Domain model and the pure rules: caption choice, frame selection, VTT parsing, markdown.

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::path::PathBuf;

/// Path-safe video id; it names the output directory.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VideoId(String);

impl VideoId {
    pub fn parse(raw: &str) -> Result<Self> {
        let ok = !raw.is_empty()
            && raw.len() <= 64
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        ensure!(ok, "invalid video id {raw:?}");
        Ok(Self(raw.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An http(s) URL, handed to tools as a single argv entry after `--`.
#[derive(Clone, Debug)]
pub struct VideoUrl(String);

impl VideoUrl {
    pub fn parse(raw: &str) -> Result<Self> {
        let raw = raw.trim();
        let ok = (raw.starts_with("https://") || raw.starts_with("http://"))
            && raw.len() <= 2048
            && !raw.chars().any(char::is_whitespace);
        ensure!(ok, "expected an http(s) URL, got {raw:?}");
        Ok(Self(raw.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VideoMeta {
    pub id: VideoId,
    pub url: String,
    pub title: String,
    pub uploader: Option<String>,
    pub duration_s: Option<u32>,
    pub upload_date: Option<String>,
    pub language: Option<String>,
    /// Languages with human-made subtitles (auto-generated captions excluded).
    pub manual_captions: Vec<String>,
    /// Opaque extractor payload the source adapter reuses to skip re-extraction.
    #[serde(skip)]
    pub source_info: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    /// Sample the video and embed slides that changed.
    pub screenshots: bool,
    /// Also compile transcript.pdf with pandoc + XeLaTeX.
    pub pdf: bool,
    /// Delete downloaded audio/video once the transcript is written.
    pub delete_media: bool,
    /// Use the video's own human-made captions when present instead of Whisper.
    pub use_captions: bool,
    /// ISO code; None lets captions follow the video language and Whisper auto-detect.
    pub language: Option<String>,
    pub interval_secs: u32,
    /// Fraction of the frame width, from the left, ignored when detecting changes
    /// (for example, a speaker camera inset).
    pub crop_left: f32,
    /// Fraction of thumbnail pixels that must change by >= PIXEL_DELTA to keep a frame.
    pub min_changed: f32,
    pub max_frames: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            screenshots: false,
            pdf: false,
            delete_media: true,
            use_captions: true,
            language: None,
            interval_secs: 5,
            crop_left: 0.0,
            min_changed: 0.003,
            max_frames: 300,
        }
    }
}

impl Options {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=600).contains(&self.interval_secs),
            "interval_secs must be 1..=600"
        );
        ensure!(
            (0.0..0.9).contains(&self.crop_left),
            "crop_left must be in [0, 0.9)"
        );
        ensure!(
            (0.0..1.0).contains(&self.min_changed),
            "min_changed must be in [0, 1)"
        );
        ensure!(
            (1..=2000).contains(&self.max_frames),
            "max_frames must be 1..=2000"
        );
        if let Some(l) = &self.language {
            let ok = !l.is_empty()
                && l.len() <= 12
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
            ensure!(ok, "invalid language {l:?}");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TranscriptSource {
    Captions { language: String },
    Whisper { model: String },
}

pub struct Transcript {
    pub source: TranscriptSource,
    pub segments: Vec<Segment>,
}

/// One sampled frame: a grayscale change-detection thumbnail plus the full image on disk.
pub struct SampledFrame {
    pub index: u32,
    pub at_s: u32,
    pub image: PathBuf,
    pub thumb: Vec<u8>,
}

/// What a finished run leaves behind; persisted as manifest.json next to the markdown.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Artifact {
    pub id: VideoId,
    pub title: String,
    pub dir: PathBuf,
    pub markdown: PathBuf,
    pub pdf: Option<PathBuf>,
    pub screenshots: usize,
    pub source: TranscriptSource,
    pub options: Options,
}

/// A thumbnail pixel counts as changed when it moves by at least this many gray levels.
pub const PIXEL_DELTA: u8 = 48;

pub fn screenshot_path(index: u32) -> String {
    format!("frames/f_{index:04}.jpg")
}

/// Caption language to use, if the video has human-made captions worth using.
pub fn pick_caption_language(meta: &VideoMeta, opts: &Options) -> Option<String> {
    let tracks = &meta.manual_captions;
    let language = opts.language.as_deref().or(meta.language.as_deref());
    let preferred = language.unwrap_or("en");
    let base = preferred.split('-').next()?;
    let exact = |code: &str| tracks.iter().find(|c| c.eq_ignore_ascii_case(code));
    if let Some(track) = exact(preferred).or_else(|| exact(base)) {
        return Some(track.clone());
    }
    tracks
        .iter()
        .find(|c| {
            c.split('-')
                .next()
                .is_some_and(|s| s.eq_ignore_ascii_case(base))
        })
        .or_else(|| {
            if language.is_none() {
                tracks.first()
            } else {
                None
            }
        })
        .cloned()
}

/// Indices of frames whose content changed versus the previously kept frame.
/// Over `max_frames`, keeps the largest changes, still in time order.
pub fn select_frames(thumbs: &[&[u8]], min_changed: f32, max_frames: usize) -> Vec<usize> {
    let mut kept: Vec<(usize, f32)> = Vec::new();
    let mut last: Option<&[u8]> = None;
    for (i, t) in thumbs.iter().enumerate() {
        let score = match last {
            None => 1.0,
            Some(prev) => {
                let changed = t
                    .iter()
                    .zip(prev)
                    .filter(|(a, b)| a.abs_diff(**b) >= PIXEL_DELTA)
                    .count();
                changed as f32 / t.len().max(1) as f32
            }
        };
        if score > 0.0 && score >= min_changed {
            kept.push((i, score));
            last = Some(t);
        }
    }
    if kept.len() > max_frames {
        kept.sort_by(|a, b| b.1.total_cmp(&a.1));
        kept.truncate(max_frames);
        kept.sort_by_key(|k| k.0);
    }
    kept.into_iter().map(|k| k.0).collect()
}

/// Merge duplicate cues only when they describe overlapping speech.
pub fn parse_vtt(vtt: &str) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    let mut lines = vtt.lines();
    while let Some(line) = lines.next() {
        let Some((a, b)) = line.split_once("-->") else {
            continue;
        };
        let (Some(start), Some(end)) = (
            vtt_time(a),
            vtt_time(b.split_whitespace().next().unwrap_or("")),
        ) else {
            continue;
        };
        let mut text = String::new();
        for l in lines.by_ref().take_while(|l| !l.trim().is_empty()) {
            text.push(' ');
            text.push_str(&strip_tags(l));
        }
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start || text.is_empty()
        {
            continue;
        }
        if let Some(previous) = out.last_mut().filter(|p| p.text == text && start < p.end) {
            previous.end = previous.end.max(end);
        } else {
            out.push(Segment { start, end, text });
        }
    }
    out
}

fn vtt_time(s: &str) -> Option<f64> {
    let parts: Vec<f64> = s
        .trim()
        .replace(',', ".")
        .split(':')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    match parts[..] {
        [h, m, s] => Some(h * 3600.0 + m * 60.0 + s),
        [m, s] => Some(m * 60.0 + s),
        _ => None,
    }
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn clock(s: f64) -> String {
    let s = s as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

/// A paragraph closes at a screenshot or after this much speech, so text without slides stays readable.
const PARAGRAPH_SECS: f64 = 60.0;

fn literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (offset, c) in text.char_indices() {
        match c {
            '\n' | '\r' => out.push(' '),
            '&' if text[offset + 1..]
                .starts_with(|ch: char| ch == '#' || ch.is_ascii_alphabetic()) =>
            {
                out.push_str("\\&")
            }
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '$' | '~' | '^' | '|' | '#' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// Transcript markdown with screenshots interleaved at their timestamps.
/// `shots` are (seconds, relative image path), in time order.
pub fn render_markdown(meta: &VideoMeta, t: &Transcript, shots: &[(u32, String)]) -> String {
    let mut md = format!("# {}\n\n", literal(&meta.title));
    let mut line: Vec<String> = [
        meta.uploader.as_deref().map(literal),
        meta.upload_date.clone(),
    ]
    .into_iter()
    .flatten()
    .collect();
    line.push(format!("[{0}]({0})", meta.url));
    if let Some(d) = meta.duration_s {
        line.push(clock(d as f64));
    }
    let _ = writeln!(md, "{}\n", line.join(" · "));
    let source = match &t.source {
        TranscriptSource::Captions { language } => format!("the video's own captions ({language})"),
        TranscriptSource::Whisper { model } => {
            format!("Whisper {model} (machine transcription, unreviewed)")
        }
    };
    let _ = write!(md, "Transcript from {}.", literal(&source));
    if !shots.is_empty() {
        let _ = write!(
            md,
            " Screenshot times mark the start of each sampling interval."
        );
    }
    md.push_str(" For educational use only. Check quotations against the recording.\n\n");

    let link = |s: f64| {
        format!(
            "**[{}]({}{}t={})**",
            clock(s),
            meta.url,
            if meta.url.contains('?') { "&" } else { "?" },
            s as u64
        )
    };
    let mut para: Vec<&Segment> = Vec::new();
    let flush = |para: &mut Vec<&Segment>, md: &mut String| {
        if let Some(first) = para.first() {
            let text = para
                .iter()
                .map(|s| s.text.trim())
                .collect::<Vec<_>>()
                .join(" ");
            let _ = writeln!(md, "{} {}\n", link(first.start), literal(&text));
            para.clear();
        }
    };
    let mut shots = shots.iter().peekable();
    for seg in &t.segments {
        while let Some((at, path)) = shots.next_if(|(at, _)| (*at as f64) <= seg.start) {
            flush(&mut para, &mut md);
            let _ = writeln!(
                md,
                "![{0}]({path})\n*Screenshot near {0}*\n",
                clock(*at as f64)
            );
        }
        if para
            .first()
            .is_some_and(|f| seg.start - f.start >= PARAGRAPH_SECS)
        {
            flush(&mut para, &mut md);
        }
        para.push(seg);
    }
    flush(&mut para, &mut md);
    for (at, path) in shots {
        let _ = writeln!(
            md,
            "![{0}]({path})\n*Screenshot near {0}*\n",
            clock(*at as f64)
        );
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta() -> VideoMeta {
        VideoMeta {
            id: VideoId::parse("abc_-1").unwrap(),
            url: "https://youtu.be/abc".into(),
            title: "T".into(),
            uploader: None,
            duration_s: Some(3700),
            upload_date: None,
            language: Some("en".into()),
            manual_captions: vec!["de".into(), "en-US".into()],
            source_info: String::new(),
        }
    }

    #[test]
    fn heading_keeps_a_trailing_hash() {
        let mut video = meta();
        video.title = "Talk on C#".into();
        let t = Transcript {
            source: TranscriptSource::Captions {
                language: "en".into(),
            },
            segments: vec![],
        };
        assert!(render_markdown(&video, &t, &[]).starts_with(r"# Talk on C\#"));
    }

    #[test]
    fn regional_language_prefers_its_base_over_a_translation() {
        let mut video = meta();
        video.language = Some("pt-BR".into());
        video.manual_captions = vec!["en".into(), "pt".into()];
        assert_eq!(
            pick_caption_language(&video, &Options::default()).as_deref(),
            Some("pt")
        );
        video.manual_captions.pop();
        assert_eq!(pick_caption_language(&video, &Options::default()), None);
    }

    #[test]
    fn caption_repetitions_and_literal_entities_survive() {
        let cues =
            parse_vtt("00:00.000 --> 00:01.000\n&amp;lt;\n\n00:02.000 --> 00:03.000\n&amp;lt;\n");
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "&lt;");
    }

    #[test]
    fn a_change_at_the_threshold_counts_but_identical_frames_do_not() {
        let a = [0; 1000];
        let mut b = a;
        b[..3].fill(48);
        assert_eq!(select_frames(&[&a, &b], 0.003, 10), vec![0, 1]);
        assert_eq!(select_frames(&[&a, &a], 0.0, 10), vec![0]);
    }

    #[test]
    fn rules() {
        assert!(VideoId::parse("../x").is_err());
        assert!(VideoUrl::parse("file:///etc/passwd").is_err());
        assert!(VideoUrl::parse("https://youtu.be/x --exec").is_err());

        let m = meta();
        assert_eq!(
            pick_caption_language(&m, &Options::default()).as_deref(),
            Some("en-US")
        );
        let de = Options {
            language: Some("de".into()),
            ..Options::default()
        };
        assert_eq!(pick_caption_language(&m, &de).as_deref(), Some("de"));
        let fr = Options {
            language: Some("fr".into()),
            ..Options::default()
        };
        assert_eq!(pick_caption_language(&m, &fr), None);

        // Change is measured against the last *kept* frame, so slow drift still triggers.
        let a = [0u8; 1000];
        let mut b = a;
        b[..3].fill(255); // 0.3% changed > 0.2%
        let mut c = b;
        c[3] = 255; // only 0.1% vs b
        assert_eq!(select_frames(&[&a, &a, &b, &c], 0.002, 10), vec![0, 2]);
        assert_eq!(select_frames(&[&a, &b], 0.002, 1), vec![0]);

        let vtt = "WEBVTT\n\n00:00:01.000 --> 00:00:02.500 align:start\n<c>Hello</c> &amp;\nworld\n\n00:01.0 --> 00:02.0\nHello & world\n\n01:05.000 --> 01:06.000\nnext\n";
        let segs = parse_vtt(vtt);
        assert_eq!(segs.len(), 2);
        assert_eq!(
            (segs[0].start, segs[0].text.as_str()),
            (1.0, "Hello & world")
        );
        assert_eq!(segs[1].start, 65.0);

        let t = Transcript {
            source: TranscriptSource::Whisper { model: "m".into() },
            segments: segs,
        };
        let md = render_markdown(
            &m,
            &t,
            &[(0, screenshot_path(0)), (60, screenshot_path(12))],
        );
        let order: Vec<_> = ["f_0000", "Hello & world", "f_0012", "**[01:05]", "next"]
            .iter()
            .map(|s| md.find(s).unwrap())
            .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{md}");
        assert!(md.contains("1:01:40") && md.contains("https://youtu.be/abc?t=65"));
    }
}
