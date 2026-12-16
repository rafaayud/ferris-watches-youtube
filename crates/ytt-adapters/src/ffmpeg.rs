use crate::run;
use anyhow::{Result, ensure};
use std::io::{self, Read};
use std::path::Path;
use std::process::Command;
use ytt_core::domain::SampledFrame;
use ytt_core::ports::FrameSampler;

/// Change-detection thumbnail size (8-bit gray).
const THUMB_W: usize = 240;
const THUMB_H: usize = 180;

pub struct Ffmpeg {
    pub bin: String,
}

impl Ffmpeg {
    /// Decodes any audio file to the 16 kHz mono f32 PCM Whisper expects, straight from stdout.
    pub fn pcm_16k(&self, audio: &Path) -> Result<Vec<f32>> {
        let raw = run(Command::new(&self.bin)
            .args(["-nostdin", "-loglevel", "error", "-i"])
            .arg(audio)
            .args(["-ac", "1", "-ar", "16000", "-f", "f32le", "-"]))?;
        Ok(raw
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect())
    }
}

impl FrameSampler for Ffmpeg {
    /// One decode pass, two outputs: gray thumbnails of the uncropped area on stdout,
    /// and full JPEGs (max 960 px wide) in `staging`, numbered from 0.
    fn sample(
        &self,
        video: &Path,
        interval_secs: u32,
        crop_left: f32,
        staging: &Path,
    ) -> Result<Vec<SampledFrame>> {
        std::fs::create_dir_all(staging)?;
        let keep = 1.0 - crop_left;
        let graph = format!(
            "[0:v]fps=1/{interval_secs},split=2[a][b];\
             [a]crop=iw*{keep}:ih:iw*{crop_left}:0,scale={THUMB_W}:{THUMB_H},format=gray[t];\
             [b]scale='min(960,iw)':-2[o]"
        );
        let mut cmd = Command::new(&self.bin);
        cmd.args(["-nostdin", "-loglevel", "error", "-i"])
            .arg(video)
            .args([
                "-filter_complex",
                &graph,
                "-map",
                "[t]",
                "-f",
                "rawvideo",
                "pipe:1",
                "-map",
                "[o]",
                "-q:v",
                "3",
                "-start_number",
                "0",
            ])
            .arg(staging.join("f_%04d.jpg"));

        // Drain stderr via run while reading stdout directly into each frame's buffer.
        let (reader, writer) = io::pipe()?;
        std::thread::scope(|s| {
            let ffmpeg = s.spawn(move || run(cmd.stdout(writer)));
            let frames = read_frames(reader, interval_secs, staging);
            ffmpeg
                .join()
                .map_err(|_| anyhow::anyhow!("ffmpeg worker panicked"))??;
            frames
        })
    }
}

fn read_frames(
    mut input: impl Read,
    interval_secs: u32,
    staging: &Path,
) -> Result<Vec<SampledFrame>> {
    let size = THUMB_W * THUMB_H;
    let mut frames = Vec::new();
    loop {
        let mut thumb = Vec::with_capacity(size);
        input.by_ref().take(size as u64).read_to_end(&mut thumb)?;
        if thumb.is_empty() {
            return Ok(frames);
        }
        ensure!(thumb.len() == size, "ffmpeg returned a partial thumbnail");
        let index = frames.len() as u32;
        frames.push(SampledFrame {
            index,
            at_s: index * interval_secs,
            image: staging.join(format!("f_{index:04}.jpg")),
            thumb,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ytt_core::domain::select_frames;

    #[test]
    fn a_split_read_preserves_a_change_since_the_last_kept_frame() {
        let size = THUMB_W * THUMB_H;
        let mut raw = vec![0; 4 * size];
        raw[size..size + 80].fill(48);
        raw[2 * size..2 * size + 160].fill(48);
        let staging = Path::new("stage");
        for split in [size - 1, size, size + 1, 2 * size + 80] {
            let (a, b) = raw.split_at(split);
            let frames = read_frames(a.chain(b), 5, staging).unwrap();
            let thumbs: Vec<_> = frames.iter().map(|f| f.thumb.as_slice()).collect();
            assert_eq!(thumbs, raw.chunks_exact(size).collect::<Vec<_>>());
            assert_eq!(select_frames(&thumbs, 0.003, 10), [0, 2, 3]);
            assert_eq!(select_frames(&thumbs, 0.003, 2), [0, 2]);
            assert_eq!(frames[2].at_s, 10);
            assert_eq!(frames[2].image, staging.join("f_0002.jpg"));
        }
        assert!(read_frames(&raw[..raw.len() - 1], 5, staging).is_err());
    }
}
