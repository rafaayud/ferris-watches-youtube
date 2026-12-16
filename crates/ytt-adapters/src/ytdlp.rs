use crate::run;
use anyhow::{Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use ytt_core::domain::{VideoId, VideoMeta, VideoUrl};
use ytt_core::ports::VideoSource;

/// yt-dlp CLI. Downloads reuse the extracted info JSON (`--load-info-json`),
/// so YouTube is only queried once per run.
pub struct YtDlp {
    pub bin: String,
}

impl YtDlp {
    /// `tag` keeps concurrent calls (audio and video run in parallel) on separate files.
    fn cmd(&self, meta: &VideoMeta, workdir: &Path, tag: &str) -> Result<Command> {
        let staging = workdir.join("staging");
        std::fs::create_dir_all(&staging)?;
        let info = staging.join(format!("info-{tag}.json"));
        std::fs::write(&info, &meta.source_info)?;
        let mut c = Command::new(&self.bin);
        c.args(["--no-progress", "--no-playlist", "--load-info-json"])
            .arg(info);
        Ok(c)
    }

    fn download(
        &self,
        meta: &VideoMeta,
        workdir: &Path,
        format: &str,
        stem: &str,
    ) -> Result<PathBuf> {
        let out = run(self
            .cmd(meta, workdir, stem)?
            .args(["-f", format, "--print", "after_move:filepath", "-o"])
            .arg(workdir.join(format!("{stem}.%(ext)s"))))?;
        let path = String::from_utf8(out)?
            .lines()
            .last()
            .context("yt-dlp printed no file path")?
            .trim()
            .to_owned();
        Ok(PathBuf::from(path))
    }
}

impl VideoSource for YtDlp {
    fn metadata(&self, url: &VideoUrl) -> Result<VideoMeta> {
        let raw = run(Command::new(&self.bin)
            .args(["-J", "--no-playlist", "--"])
            .arg(url.as_str()))?;
        let v: Value = serde_json::from_slice(&raw).context("yt-dlp -J returned invalid JSON")?;
        let s = |k: &str| v[k].as_str().map(str::to_owned);
        Ok(VideoMeta {
            id: VideoId::parse(v["id"].as_str().unwrap_or_default())?,
            url: s("webpage_url").unwrap_or_else(|| url.as_str().to_owned()),
            title: s("title").unwrap_or_else(|| "Untitled".into()),
            uploader: s("uploader").or_else(|| s("channel")),
            duration_s: v["duration"].as_f64().map(|d| d as u32),
            upload_date: s("upload_date")
                .filter(|d| d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit()))
                .map(|d| format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..])),
            language: s("language"),
            manual_captions: v["subtitles"]
                .as_object()
                .map(|m| m.keys().filter(|k| *k != "live_chat").cloned().collect())
                .unwrap_or_default(),
            source_info: String::from_utf8(raw)?,
        })
    }

    fn captions(&self, meta: &VideoMeta, language: &str, workdir: &Path) -> Result<String> {
        run(self
            .cmd(meta, workdir, "subs")?
            .args([
                "--skip-download",
                "--write-subs",
                "--sub-format",
                "vtt",
                "--sub-langs",
                language,
                "-o",
            ])
            .arg(workdir.join("subs")))?;
        let file = workdir.join(format!("subs.{language}.vtt"));
        std::fs::read_to_string(&file)
            .with_context(|| format!("no caption file {}", file.display()))
    }

    fn audio(&self, meta: &VideoMeta, workdir: &Path) -> Result<PathBuf> {
        self.download(meta, workdir, "bestaudio/best", "audio")
    }

    fn video(&self, meta: &VideoMeta, workdir: &Path) -> Result<PathBuf> {
        // Video-only stream, H.264 first: it decodes several times faster than VP9/AV1.
        self.download(
            meta,
            workdir,
            "bv*[height<=720][vcodec^=avc1]/bv*[height<=720]/b[height<=720]/bv*/b",
            "video",
        )
    }
}
