//! Composition root: the one place that names adapters and binds them to ports.

mod http;
mod mcp;

use anyhow::{Context, Result, bail};
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use ytt_adapters::{Ffmpeg, FsStore, Pandoc, Whisper, YtDlp};
use ytt_core::{Options, Stage, Transcriber};

const USAGE: &str = "\
usage:
  ytt serve                      HTTP API + MCP on $BIND (default 127.0.0.1:8790)
  ytt run <url> [flags]          one transcript, written under $DATA_DIR

flags (run):
  --screenshots | --no-screenshots   embed changed frames (asked interactively, default no)
  --pdf                              also compile transcript.pdf (pandoc + XeLaTeX)
  --keep-media                       keep downloaded audio/video (deleted by default)
  --no-captions                      always use Whisper, even if the video has captions
  --language <code>                  caption language / Whisper language (default: auto)
  --interval <secs>                  screenshot sampling interval (default 5)
  --crop-left <fraction>             ignore this left share of the frame for change detection
  --min-changed <fraction>           changed-pixel share needed to keep a frame (default 0.003)
  --max-frames <n>                   cap on screenshots (default 300)
  --force                            ignore a cached transcript

env: DATA_DIR (./transcripts) HOST_DATA_DIR WHISPER_MODEL (models/ggml-large-v3-turbo-q5_0.bin)
     WHISPER_THREADS YTDLP FFMPEG PANDOC PDF_FONT BIND";

fn env(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_owned())
}

pub fn data_dir() -> PathBuf {
    PathBuf::from(env("DATA_DIR", "transcripts"))
}

fn compose() -> Transcriber {
    let ffmpeg = || Ffmpeg {
        bin: env("FFMPEG", "ffmpeg"),
    };
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let threads = env("WHISPER_THREADS", &cores.to_string())
        .parse()
        .unwrap_or(cores as i32);
    Transcriber {
        source: Box::new(YtDlp {
            bin: env("YTDLP", "yt-dlp"),
        }),
        stt: Box::new(Whisper::new(
            env("WHISPER_MODEL", "models/ggml-large-v3-turbo-q5_0.bin").into(),
            threads,
            ffmpeg(),
        )),
        frames: Box::new(ffmpeg()),
        docs: Box::new(Pandoc {
            bin: env("PANDOC", "pandoc"),
            font: std::env::var("PDF_FONT").ok(),
        }),
        store: Box::new(FsStore { root: data_dir() }),
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| matches!(a.as_str(), "--help" | "-h")) {
        println!("{USAGE}");
        return Ok(());
    }
    match args.first().map(String::as_str) {
        Some("serve") => http::serve(compose(), env("BIND", "127.0.0.1:8790")),
        Some("run") => run_cli(&args[1..]),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}

fn run_cli(args: &[String]) -> Result<()> {
    let mut opts = Options::default();
    let (mut url, mut force, mut screenshots) = (None, false, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| {
            it.next()
                .with_context(|| format!("{name} needs a value"))
                .cloned()
        };
        match a.as_str() {
            "--screenshots" => screenshots = Some(true),
            "--no-screenshots" => screenshots = Some(false),
            "--pdf" => opts.pdf = true,
            "--keep-media" => opts.delete_media = false,
            "--no-captions" => opts.use_captions = false,
            "--force" => force = true,
            "--language" => opts.language = Some(val(a)?),
            "--interval" => opts.interval_secs = val(a)?.parse()?,
            "--crop-left" => opts.crop_left = val(a)?.parse()?,
            "--min-changed" => opts.min_changed = val(a)?.parse()?,
            "--max-frames" => opts.max_frames = val(a)?.parse()?,
            s if s.starts_with("--") => bail!("unknown flag {s}\n\n{USAGE}"),
            s if url.is_none() => url = Some(s.to_owned()),
            _ => bail!("expected exactly one video URL"),
        }
    }
    let url = url.with_context(|| format!("missing <url>\n\n{USAGE}"))?;
    opts.screenshots = match screenshots {
        Some(s) => s,
        None if std::io::stdin().is_terminal() => {
            eprint!("Include screenshots of the video? [y/N] ");
            std::io::stderr().flush()?;
            let mut answer = String::new();
            std::io::stdin().lock().read_line(&mut answer)?;
            matches!(answer.trim(), "y" | "Y" | "yes")
        }
        None => false,
    };
    opts.validate()?;

    let svc = compose();
    let meta = svc.resolve(&url)?;
    eprintln!("{} ({})", meta.title, meta.id.as_str());
    let artifact = if !force && let Some(a) = svc.cached(&meta.id, &opts) {
        a
    } else {
        svc.run(&meta, &opts, &|stage| match stage {
            Stage::Transcribing { percent } => eprint!("\rtranscribing {percent:3}%"),
            Stage::CaptionFallback { language, reason } => {
                eprintln!("Cannot use {language} captions ({reason}). Trying Whisper.")
            }
            s => eprintln!("\n{s:?}"),
        })?
    };
    eprintln!();
    println!("{}", artifact.markdown.display());
    if let Some(pdf) = artifact.pdf {
        println!("{}", pdf.display());
    }
    Ok(())
}
