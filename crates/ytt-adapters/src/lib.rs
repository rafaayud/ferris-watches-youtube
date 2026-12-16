mod ffmpeg;
mod pandoc;
mod store;
mod whisper;
mod ytdlp;

pub use ffmpeg::Ffmpeg;
pub use pandoc::Pandoc;
pub use store::FsStore;
pub use whisper::Whisper;
pub use ytdlp::YtDlp;

use anyhow::{Context, Result, bail};
use std::process::Command;

/// Runs a tool to completion and returns stdout; a non-zero exit carries stderr's tail.
fn run(cmd: &mut Command) -> Result<Vec<u8>> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let out = cmd
        .output()
        .with_context(|| format!("cannot start {name}; is it installed?"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let tail: Vec<&str> = err.lines().rev().take(6).collect();
        bail!(
            "{name} failed ({}): {}",
            out.status,
            tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
        );
    }
    Ok(out.stdout)
}
