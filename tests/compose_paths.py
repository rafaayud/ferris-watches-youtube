"""Run from the repository root with Python 3. Add --smoke for Docker Desktop."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


# Local stand-in for yt-dlp. Ferris still parses captions and renders the PDF.
SAMPLE = r"""set -eu
cat > /tmp/lesson <<'SH'
#!/bin/sh
set -eu
if [ "$1" = "-J" ]; then
    echo '{"id":"lesson","title":"Test","language":"en","subtitles":{"en":[]}}'
    exit 0
fi
while [ "$1" != "-o" ]; do shift; done
printf 'WEBVTT\n\n00:00.000 --> 00:01.000\nHello Ferris\n' > "$2.en.vtt"
SH
chmod +x /tmp/lesson
YTDLP=/tmp/lesson ytt run https://example.org/lesson --no-screenshots --pdf
"""


def check(smoke):
    cli = ["docker", "compose"] if shutil.which("docker") else ["docker-compose"]
    if shutil.which("docker-compose") and subprocess.run(
        cli + ["version"], capture_output=True
    ).returncode:
        cli = ["docker-compose"]
    subprocess.run(cli + ["version"], check=True)
    env = os.environ.copy()
    env.setdefault("DOCKER_CONFIG", str(Path.home() / ".docker"))
    for name in ("HOME", "USERPROFILE", "TRANSCRIPTS_DIR"):
        env.pop(name, None)
    with tempfile.TemporaryDirectory(prefix="Ferris test ", dir=Path.cwd().parent) as tmp:
        base = Path(tmp)
        empty = base / "empty.env"
        empty.touch()
        compose = cli + ["-p", "ferris-path-check", "--env-file", str(empty),
                         "-f", "docker-compose.yml"]
        if smoke:
            if sys.platform == "linux":
                env["YTT_USER"] = f"{os.getuid()}:{os.getgid()}"
            overlay = base / "smoke.yaml"
            overlay.write_text("services:\n  ytt:\n    image: ferris-path-check:local\n"
                               "    network_mode: none\n", encoding="utf-8")
            compose += ["-f", str(overlay)]
            subprocess.run(compose + ["build", "ytt"], check=True,
                           env={**env, "TRANSCRIPTS_DIR": str(base / "build")})

        def verify(label, settings, expected, write=False):
            child = {**env, **settings}
            config = subprocess.run(compose + ["config", "--format", "json"],
                                    env=child, capture_output=True)
            if expected is None:
                if not config.returncode or b"TRANSCRIPTS_DIR" not in config.stderr:
                    raise RuntimeError(f"{label} should require an output path")
            else:
                if config.returncode:
                    raise RuntimeError(config.stderr.decode(errors="replace"))
                service = json.loads(config.stdout)["services"]["ytt"]
                mount, = [v for v in service["volumes"] if v["target"] == "/data"]
                reported = Path(service["environment"]["HOST_DATA_DIR"])
                if mount["type"] != "bind" or Path(mount["source"]) != expected or reported != expected:
                    raise RuntimeError(f"{label} expected {expected}, got {mount} and {reported}")
                if write and smoke:
                    if sys.platform == "linux":
                        expected.mkdir(parents=True, exist_ok=True)
                    subprocess.run(compose + ["run", "--rm", "-T", "--no-deps",
                                   "--entrypoint", "/bin/sh", "ytt", "-s"],
                                   env=child, input=SAMPLE.encode(), check=True)
                    output = expected / "lesson"
                    if "Hello Ferris" not in (output / "transcript.md").read_text(encoding="utf-8"):
                        raise RuntimeError(f"{label} missing caption text")
                    if not (output / "transcript.pdf").read_bytes().startswith(b"%PDF-"):
                        raise RuntimeError(f"{label} missing PDF")
                    print(f"PASS {label} wrote Markdown and PDF", flush=True)
            print(f"PASS {label}", flush=True)

        home, profile, custom = base / "Home", base / "Profile", base / "Vídeos de clase"
        native = "USERPROFILE" if os.name == "nt" else "HOME"
        verify("native default", {native: str(home)}, home / "youtube-transcripts", True)
        verify("empty HOME", {"HOME": "", "USERPROFILE": str(profile)}, profile / "youtube-transcripts")
        both = {"HOME": str(home), "USERPROFILE": str(profile)}
        verify("HOME priority", both, home / "youtube-transcripts")
        verify("custom directory", {**both, "TRANSCRIPTS_DIR": str(custom)}, custom, True)
        verify("custom without home", {"TRANSCRIPTS_DIR": str(custom)}, custom)
        verify("no directory", {}, None)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--smoke", action="store_true", help="build Ferris and write test files")
    check(parser.parse_args().smoke)
