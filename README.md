<div align="center">

<img src="docs/assets/mark.svg" alt="" width="86">

# Ferris Watches Youtube

**Turn a video into a transcript with links back to the recording.**

Save the text on your computer as Markdown. Add screenshots or a PDF if you like.

[Get started](#get-started) · [Options](#options) · [Docker](#docker) · [HTTP API](#local-http-api) · [MCP](#mcp-for-claude-code)

<picture>
  <source media="(max-width: 600px)" srcset="docs/assets/flow-small.svg">
  <img src="docs/assets/flow.svg" alt="Captions or speech recognition turn Gil Tene's talk into a transcript with optional screenshots. The 05:00 link replays his explanation of why a chart that stops at p95 hides the slowest 5% of requests." width="1000">
</picture>

<sub>Illustrated example from Gil Tene's <em>How NOT to Measure Latency</em> at Strange Loop 2015. <a href="https://youtu.be/lJ8ydIuPFeU?t=300">Watch at 05:00</a></sub>

</div>

## How it works

1. **Give `ytt` a video link.** It looks for captions supplied by the publisher. If it can't use them, Whisper transcribes the audio on your computer.
2. **Choose whether to include pictures.** With screenshots on, `ytt` checks the picture every five seconds by default and places changed frames near the matching text. It can miss brief changes between samples.
3. **Open `transcript.md`.** Search for a phrase and follow its timestamp to check the recording. Add `--pdf` for a printable copy.

Use recordings you have permission to download and process. The downloader contacts the video platform. Check quotations against the recording.

## Get started

Run these commands from the project folder. For a local server in a container, see [Docker](#docker).

Install stable Rust, a C++ compiler, CMake, Clang and libclang. You also need `yt-dlp`, Deno for YouTube and FFmpeg. For PDF output, install Pandoc and XeLaTeX.

### Build the command

```bash
cargo build --locked --release
```

On Apple silicon, add `--features metal` to use the GPU.

### Set up speech recognition

Skip this step if you only need videos with usable [manual captions](GLOSSARY.md). Without a model, a video that needs speech recognition will fail.

Download the default Whisper model once. It takes about 574 MB.

```bash
mkdir -p models && curl -fL -o models/ggml-large-v3-turbo-q5_0.bin \
  https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin
```

To use another compatible Whisper model, set `WHISPER_MODEL` to its file path.

### Make a transcript

Replace `YOUR_VIDEO_URL` with the video link. In a terminal, `ytt` asks whether to include screenshots.

```bash
./target/release/ytt run "YOUR_VIDEO_URL"
```

To include screenshots and a PDF in the same run, use the following command.

```bash
./target/release/ytt run "YOUR_VIDEO_URL" --screenshots --pdf
```

Open `transcripts/VIDEO_ID/transcript.md` with a Markdown viewer. Keep `frames/` next to it so the pictures load. The PDF appears in the same folder. Set `DATA_DIR` to change where files go.

**Save a copy before changing settings.** A successful rerun can replace the previous files for that video. See [reuse and cleanup](#reuse-and-cleanup).

## Options

The table uses JSON and MCP names. CLI flags use hyphens, such as `--crop-left`.
Use `--interval` for `interval_secs`, `--no-captions` to force Whisper, and `--keep-media` to retain downloads on success.
The CLI asks about screenshots only in a terminal. Use `--no-screenshots` to skip the prompt.

| Field | Default | Meaning |
|---|---|---|
| `screenshots` | `false` | embed frames whose picture changed |
| `pdf` | `false` | also compile `transcript.pdf` |
| `delete_media` | `true` | delete downloaded audio/video afterwards (`--keep-media` keeps them) |
| `use_captions` | `true` | use the video's human-made captions when present (`--no-captions` forces Whisper) |
| `language` | auto | caption language and Whisper language |
| `interval_secs` | `5` | screenshot sampling interval |
| `crop_left` | `0` | left share of the frame ignored for change detection (for example, a speaker inset) |
| `min_changed` | `0.003` | share of changed thumbnail pixels needed to keep a frame |
| `max_frames` | `300` | maximum number of screenshots, with priority for the largest changes |
| `force` | `false` | ignore the cached transcript |

Set `PDF_FONT` to an installed font that covers the language of the recording. Pandoc warnings, including missing characters, stop PDF publication.

## Docker

Compose saves transcripts in `youtube-transcripts` under `HOME`, falling back to `USERPROFILE` on Windows when `HOME` is unset or empty.
If neither variable is available, Compose uses `./transcripts/youtube-transcripts` in the project. Set `TRANSCRIPTS_DIR` to an absolute path to override any default.

For videos that need speech recognition, [download the model](#set-up-speech-recognition) into `models/` first. Docker on macOS uses the CPU. Use the native build for Metal.

```bash
docker compose up -d --build        # API + MCP on 127.0.0.1:8790, output in ~/youtube-transcripts
```

`TRANSCRIPTS_DIR` changes the output folder and `YTT_PORT` the host port. `docker compose build --build-arg WITH_PDF=0` drops TeX from the image.
To refresh yt-dlp, run `docker compose build --no-cache`, then restart with `docker compose up -d`.
`WHISPER_THREADS` overrides the thread count. By default Whisper uses all available cores.

On Linux, use the following commands in place of the command above. Create the output directory as the host user and run the container with that user's numeric ID.
Ensure this user can read the model. Without an override, the image runs as UID 10001.

```bash
mkdir -p "${TRANSCRIPTS_DIR:-$HOME/youtube-transcripts}"
YTT_USER="$(id -u):$(id -g)" docker compose up -d --build
```

## Local HTTP API

Start the optional server with `./target/release/ytt serve`. The HTTP and MCP interfaces are experimental.
Use a dedicated output directory and keep the server on a trusted machine. It has no authentication. Replace `YOUR_VIDEO_URL` with your link and `VIDEO_ID` with the `id` returned by the first request.

```bash
curl -X POST localhost:8790/jobs -H 'content-type: application/json' \
     -d '{"url":"YOUR_VIDEO_URL","screenshots":true}'
curl 'localhost:8790/jobs/VIDEO_ID?wait=600'       # long-poll for up to 600 seconds
```

Repeat the status request while `state` is `running`. If it returns `failed`, check `error`. Fetch the transcript only when `state` is `done`. An earlier version may still exist on disk.

```bash
curl localhost:8790/files/VIDEO_ID/transcript.md   # frames at /files/VIDEO_ID/frames/...
```

Jobs use the video ID. Identical requests join a running job. A different or forced request for a running video returns HTTP 409.
If another request with different settings replaces a job while you wait, HTTP returns 409 and MCP reports a tool error.
Wait for completion before retrying. The maximum wait is 600 seconds.

## MCP for Claude Code

Start the [local server](#local-http-api) first. An MCP client can send the transcript to its model provider. Check its data policy before connecting.

The server supports MCP over Streamable HTTP at `/mcp` and returns JSON.
Both `transcribe_video` and `get_transcript` accept `wait_secs` and return the Markdown by default when the job finishes.
Set `include_markdown` to `false` to return only job metadata and paths. Clients can impose their own response limits.
The following command registers the local server for all your Claude Code sessions.

```bash
claude mcp add --transport http --scope user youtube-transcriber http://127.0.0.1:8790/mcp
```

Cloud sessions and claude.ai connectors cannot reach `127.0.0.1`. Exposing it to them needs a
public HTTPS endpoint with authentication, which this server deliberately does not have.

## Reuse and cleanup

Each video has one output directory. A successful replacement can remove earlier PDFs, screenshots and retained downloads.
Copy any version you want to keep elsewhere before running with different settings.
The cache checks all options, the Whisper model name when applicable, and the names and sizes of the output files.
Older, unversioned documents stay on disk. Submit the URL again to rebuild them before looking them up by ID.
It still resolves the URL. Use `--force` after a source correction or a change to the model file or PDF font.

Each run reserves `.work-<id>` under the output directory. A render failure leaves the previous documents in place.
The program removes scratch files on success and on ordinary errors. A power loss or forced stop can leave a work directory.
Check that no process is using it before removing it. An interrupted final file replacement can require a fresh run.

## Performance

`yt-dlp -J` reads the metadata once. Later downloads reuse that JSON through `--load-info-json`.
The tool looks for manual captions in the requested language or the video's reported language, including regional variants. When neither is known, it tries English, then the first available manual track. If no usable track matches, Whisper uses the video title as its prompt.

Matching captions skip model loading and speech recognition. Without captions, each hour of audio
needs about 230 MB of decoded samples, plus temporary buffers and the Whisper model.
Speech jobs share one model per process and decode one recording at a time.
Screenshot selection samples the whole video before it applies `max_frames`.
Screenshot times label the start of each sampling interval. The selected image can fall later in that interval.

With screenshots enabled, the video download runs in parallel with transcription and prefers H.264. FFmpeg writes a JPEG and a 240×180 grayscale thumbnail at each sample time. The first frame stays. By default, at least 0.3% of thumbnail pixels must change by 48 gray levels or more relative to the last selected frame.

## How the three crates fit together

```
crates/ytt        composition root + driving adapters (CLI, HTTP job API, MCP)
   │  names adapters, binds them to ports
   ▼
crates/ytt-adapters   driven adapters: YtDlp, Ffmpeg, Whisper (whisper-rs), Pandoc, FsStore
   │  implement ports
   ▼
crates/ytt-core   domain (types, caption choice, frame selection, VTT parsing, markdown),
                  ports (VideoSource, SpeechToText, FrameSampler, DocumentRenderer, ArtifactStore),
                  application service (Transcriber)
```

`ytt-core` depends only on `serde` and `anyhow`. The service calls synchronous ports for external tools, inference and storage.
It uses scoped threads for transcription and screenshots. The HTTP server runs blocking jobs outside Tokio's async workers.

## Tests

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

The regular suite runs offline. CLI integration tests use local stand-ins for downloads and PDF generation on Unix.
The optional frame test requires your own video and an independently checked set of frame filenames.

```bash
GOLDEN_VIDEO=…/video.mp4 GOLDEN_FRAMES=…/frames \
  cargo test --locked --release -p ytt-adapters --test golden_frames -- --ignored
```

The optional speech test checks each [segment](GLOSSARY.md) before Markdown groups the text into paragraphs.
Keep the recordings and reference JSON outside the repository. Use the same model, backend and available core count as the reference run.
The test loads one model and processes cases in order. Reverse the order to check a different recording first.

```bash
WHISPER_MODEL=/path/to/model.bin GOLDEN_SPEECH=/path/to/cases.json \
  cargo test --locked --release -p ytt-adapters --features metal --test golden_speech -- --ignored
```

Omit `--features metal` for a CPU reference. Each case gives the audio path relative to the JSON file, the title prompt and expected segments.
Use `null` for automatic language detection. Each segment lists start and end times in hundredths of a second and the exact text after trimming.

```json
[{"audio":"clip.wav","prompt":"Example","language":null,"segments":[[0,150,"Hello."]]}]
```

## Educational purpose and liability waiver

This project is intended for educational purposes only, to help people prepare, study and discuss educational content and talks.
The [MIT license](LICENSE) governs the software. This statement of purpose adds no restriction to that license.

Use only recordings you have permission to download and process. Follow the platform's terms and applicable law.
The license grants no rights to videos, captions, slides or other third-party material.
Check your rights before sharing a transcript or screenshot.

Captions and speech recognition can misstate names, code and numbers. Check the recording before relying on a quotation.
The authors and contributors provide the software "as is", without warranty. You use it and its outputs at your own risk.
To the fullest extent permitted by law, you waive claims against the authors, contributors and copyright holders
for losses or damages arising from use of the software or its outputs. This waiver does not affect rights that the law makes nonwaivable.
