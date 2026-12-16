#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

struct Lesson(PathBuf);

impl Lesson {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("ytt-{name}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let lesson = Self(root);
        lesson.tool(
            "source",
            r#"
if [ "$1" = -J ]; then
    echo '{"id":"lesson","title":"Vec<T>","language":"en","subtitles":{"en":[],"de":[]}}'
    exit
fi
while [ "$#" -gt 0 ]; do
    case "$1" in
        --sub-langs) lang=$2 ;;
        -o) output=$2 ;;
    esac
    shift
done
printf 'WEBVTT\n\n00:00.000 --> 00:01.000\n%s Box&lt;T&gt;\n' "$lang" > "$output.$lang.vtt"
"#,
        );
        lesson.tool(
            "render",
            r#"
while [ "$1" != -o ]; do shift; done
printf '%%PDF-1.5\nfixture' > "$2"
"#,
        );
        lesson
    }

    fn tool(&self, name: &str, script: &str) {
        let path = self.0.join(name);
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{script}")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ytt"));
        cmd.current_dir(&self.0)
            .env("DATA_DIR", "notes")
            .env("YTDLP", self.0.join("source"))
            .env("PANDOC", self.0.join("render"))
            .args(["run", "https://example.org/lesson", "--no-screenshots"]);
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }

    fn success(&self, args: &[&str]) {
        let result = self.run(args);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    fn output(&self) -> PathBuf {
        self.0.join("notes/lesson")
    }
}

impl Drop for Lesson {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn pdf_in_relative_directory() {
    let lesson = Lesson::new("relative");
    lesson.success(&["--pdf"]);
    assert!(lesson.output().join("transcript.pdf").is_file());
    assert!(!lesson.output().join("media").exists());
}

#[test]
fn a_failed_replacement_preserves_the_previous_documents() {
    let lesson = Lesson::new("rerun");
    lesson.success(&["--pdf"]);
    let md = lesson.output().join("transcript.md");
    let pdf = lesson.output().join("transcript.pdf");
    let expected = fs::read(&md).unwrap();
    lesson.tool("render", "exit 1");
    assert!(
        !lesson
            .run(&["--force", "--language", "de", "--pdf"])
            .status
            .success()
    );
    assert_eq!(fs::read(&md).unwrap(), expected);
    assert!(pdf.is_file());
    assert!(!lesson.output().join("media").exists());
    assert!(!lesson.run(&["--language", "de", "--pdf"]).status.success());
}

#[test]
fn retry_requires_a_real_pdf_and_the_requested_language() {
    let lesson = Lesson::new("retry");
    let pdf = lesson.output().join("transcript.pdf");
    lesson.success(&["--pdf"]);
    fs::remove_file(&pdf).unwrap();
    lesson.success(&["--pdf"]);
    assert!(pdf.is_file());
    lesson.success(&["--language", "de"]);
    let md = fs::read_to_string(lesson.output().join("transcript.md")).unwrap();
    assert!(md.contains("de Box"), "{md}");
    assert!(!pdf.exists());
}

#[test]
fn failed_pdf_cannot_become_a_cache_hit() {
    let lesson = Lesson::new("failure");
    lesson.tool("render", "exit 1");
    for _ in 0..2 {
        assert!(!lesson.run(&["--pdf"]).status.success());
        assert!(!lesson.output().join("manifest.json").exists());
        assert!(!lesson.output().join("media").exists());
    }
    lesson.tool("render", "exit 0");
    assert!(!lesson.run(&["--pdf"]).status.success());
}

#[test]
fn code_survives_markdown_rendering() {
    let lesson = Lesson::new("code");
    lesson.success(&[]);
    let md = fs::read_to_string(lesson.output().join("transcript.md")).unwrap();
    assert!(md.contains(r"Vec\<T\>") && md.contains(r"Box\<T\>"), "{md}");
}

#[test]
fn incompatible_runs_cannot_share_downloads() {
    let lesson = Lesson::new("writers");
    let log = lesson.0.join("second.log");
    // The renderer runs while the first job owns the work directory.
    lesson.tool(
        "render",
        r#"
if "$YTT" run https://example.org/lesson --no-screenshots --language de > "$LOG" 2>&1; then
    exit 1
fi
while [ "$1" != -o ]; do shift; done
printf '%%PDF-1.5\nfixture' > "$2"
"#,
    );
    let first = lesson
        .command()
        .env("YTT", env!("CARGO_BIN_EXE_ytt"))
        .env("DATA_DIR", lesson.0.join("notes"))
        .env("LOG", &log)
        .arg("--pdf")
        .output()
        .unwrap();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let error = fs::read_to_string(log).unwrap();
    assert!(error.contains("cannot reserve"), "{error}");
    lesson.success(&["--language", "de"]);
}

#[test]
fn incomplete_outputs_are_rebuilt_without_force() {
    let lesson = Lesson::new("repair");
    let args = ["--keep-media", "--pdf"];
    let pdf = lesson.output().join("transcript.pdf");
    let subs = lesson.output().join("media/subs.en.vtt");
    lesson.success(&args);
    let expected = fs::read(&pdf).unwrap();
    fs::write(&pdf, &expected[..10]).unwrap();
    lesson.success(&args);
    assert_eq!(fs::read(&pdf).unwrap(), expected);
    fs::remove_file(&subs).unwrap();
    lesson.success(&args);
    assert!(subs.is_file());
}

#[test]
fn upgrading_an_unversioned_result_refreshes_the_transcript() {
    let lesson = Lesson::new("upgrade");
    lesson.success(&[]);
    let path = lesson.output().join("manifest.json");
    let mut legacy: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    legacy.as_object_mut().unwrap().remove("version");
    fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let md = lesson.output().join("transcript.md");
    let current = fs::read_to_string(&md).unwrap();
    fs::write(&md, current.replace("en Box", "fr Box")).unwrap();
    lesson.success(&[]);
    assert_eq!(fs::read_to_string(&md).unwrap(), current);
}
