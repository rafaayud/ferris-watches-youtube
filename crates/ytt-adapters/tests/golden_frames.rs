//! Tripwire for the screenshot selection: replays a video whose kept frames were
//! chosen by hand-checked contact sheets and compares the kept set.
//! GOLDEN_VIDEO=…/video.mp4 GOLDEN_FRAMES=…/frames cargo test -p ytt-adapters -- --ignored

use std::collections::BTreeSet;
use ytt_adapters::Ffmpeg;
use ytt_core::domain::select_frames;
use ytt_core::ports::FrameSampler;

#[test]
#[ignore = "needs GOLDEN_VIDEO and GOLDEN_FRAMES"]
fn kept_frames_match_golden_set() {
    let video = std::env::var("GOLDEN_VIDEO").expect("GOLDEN_VIDEO");
    let golden_dir = std::env::var("GOLDEN_FRAMES").expect("GOLDEN_FRAMES");
    let crop: f32 = std::env::var("GOLDEN_CROP").map_or(0.0, |c| c.parse().unwrap());
    let staging = std::env::temp_dir().join(format!("ytt-golden-{}", std::process::id()));

    let t = std::time::Instant::now();
    let frames = Ffmpeg {
        bin: "ffmpeg".into(),
    }
    .sample(video.as_ref(), 5, crop, &staging)
    .unwrap();
    let thumbs: Vec<&[u8]> = frames.iter().map(|f| f.thumb.as_slice()).collect();
    let kept: BTreeSet<String> = select_frames(
        &thumbs,
        std::env::var("GOLDEN_MIN").map_or(ytt_core::Options::default().min_changed, |m| {
            m.parse().unwrap()
        }),
        2000,
    )
    .into_iter()
    .map(|i| format!("f_{i:04}.jpg"))
    .collect();
    eprintln!("sampled {} frames in {:.1?}", frames.len(), t.elapsed());
    std::fs::remove_dir_all(&staging).ok();

    let golden: BTreeSet<String> = std::fs::read_dir(golden_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    let missing: Vec<_> = golden.difference(&kept).collect();
    let extra: Vec<_> = kept.difference(&golden).collect();
    eprintln!(
        "golden {} kept {} missing {missing:?} extra {extra:?}",
        golden.len(),
        kept.len()
    );
    assert!(missing.is_empty() && extra.is_empty());
}
