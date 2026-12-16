use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use ytt_core::domain::{
    Artifact, Options, SampledFrame, TranscriptSource, VideoId, VideoMeta, screenshot_path,
};
use ytt_core::ports::ArtifactStore;

pub struct FsStore {
    pub root: PathBuf,
}

const MANIFEST: &str = "manifest.json";
const MARKDOWN: &str = "transcript.md";
const PDF: &str = "transcript.pdf";
const VERSION: u8 = 1;

#[derive(Serialize, Deserialize)]
struct Manifest {
    version: u8,
    #[serde(flatten)]
    artifact: Artifact,
    files: BTreeMap<PathBuf, u64>,
}

fn inventory(dir: &Path, a: &Artifact) -> Result<BTreeMap<PathBuf, u64>> {
    let mut names = vec![PathBuf::from(MARKDOWN)];
    if a.options.pdf {
        ensure!(has_pdf(&dir.join(PDF)), "renderer produced no PDF");
        names.push(PathBuf::from(PDF));
    }
    for (folder, expected) in [
        ("frames", a.screenshots > 0),
        ("media", !a.options.delete_media),
    ] {
        let path = dir.join(folder);
        if !expected {
            ensure!(!path.try_exists()?, "unexpected {folder} directory");
            continue;
        }
        let before = names.len();
        for entry in fs::read_dir(path)? {
            names.push(Path::new(folder).join(entry?.file_name()));
        }
        let count = names.len() - before;
        ensure!(
            count > 0 && (folder != "frames" || count == a.screenshots),
            "incomplete {folder}"
        );
    }
    names
        .into_iter()
        .map(|name| {
            let meta = fs::metadata(dir.join(&name))?;
            ensure!(
                meta.is_file() && meta.len() > 0,
                "invalid output {}",
                name.display()
            );
            Ok((name, meta.len()))
        })
        .collect()
}

fn remove_if_present(path: &Path, directory: bool) -> Result<()> {
    let result = if directory {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match result {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        other => other.with_context(|| format!("cannot remove {}", path.display())),
    }
}

fn has_pdf(path: &Path) -> bool {
    let mut magic = [0; 5];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && &magic == b"%PDF-"
}

impl FsStore {
    fn dir(&self, id: &VideoId) -> PathBuf {
        self.root.join(id.as_str())
    }

    fn scratch(&self, id: &VideoId) -> PathBuf {
        self.root.join(format!(".work-{}", id.as_str()))
    }
}

impl ArtifactStore for FsStore {
    fn find(&self, id: &VideoId) -> Option<Artifact> {
        let dir = self.dir(id);
        let raw = fs::read(dir.join(MANIFEST)).ok()?;
        let Manifest {
            version,
            artifact: mut a,
            files,
        } = serde_json::from_slice(&raw).ok()?;
        if version != VERSION || &a.id != id || inventory(&dir, &a).ok()? != files {
            return None;
        }
        // The same data directory may be mounted at a different path inside Docker.
        a.dir = dir;
        a.markdown = a.dir.join(MARKDOWN);
        a.pdf = a.options.pdf.then(|| a.dir.join(PDF));
        Some(a)
    }

    fn workdir(&self, id: &VideoId) -> Result<PathBuf> {
        fs::create_dir_all(&self.root)?;
        let scratch = self.scratch(id);
        // Exclusive creation also guards CLI and server runs sharing a data directory.
        fs::create_dir(&scratch).with_context(|| {
            format!(
                "cannot reserve {} (active or interrupted run)",
                scratch.display()
            )
        })?;
        let media = scratch.join("media");
        if let Err(e) = fs::create_dir(&media) {
            self.finish(id)?;
            return Err(e.into());
        }
        Ok(media)
    }

    fn stage(
        &self,
        meta: &VideoMeta,
        markdown: &str,
        frames: &[&SampledFrame],
        source: TranscriptSource,
        opts: &Options,
    ) -> Result<Artifact> {
        let dir = self.scratch(&meta.id);
        if !frames.is_empty() {
            fs::create_dir(dir.join("frames"))?;
        }
        for f in frames {
            fs::rename(&f.image, dir.join(screenshot_path(f.index)))?;
        }
        let markdown_path = dir.join(MARKDOWN);
        fs::write(&markdown_path, markdown)?;
        Ok(Artifact {
            id: meta.id.clone(),
            title: meta.title.clone(),
            dir,
            markdown: markdown_path,
            pdf: None,
            screenshots: frames.len(),
            source,
            options: opts.clone(),
        })
    }

    fn publish(&self, mut a: Artifact) -> Result<Artifact> {
        let scratch = self.scratch(&a.id);
        let media = scratch.join("media");
        if a.options.delete_media {
            fs::remove_dir_all(&media)?;
        } else {
            remove_if_present(&media.join("staging"), true)?;
        }
        a.dir = self.dir(&a.id);
        a.markdown = a.dir.join(MARKDOWN);
        a.pdf = a.options.pdf.then(|| a.dir.join(PDF));
        let manifest = Manifest {
            version: VERSION,
            files: inventory(&scratch, &a)?,
            artifact: a,
        };
        fs::write(
            scratch.join(MANIFEST),
            serde_json::to_vec_pretty(&manifest)?,
        )?;
        let a = manifest.artifact;
        fs::create_dir_all(&a.dir)?;
        // A partial replacement must never satisfy a cache lookup.
        remove_if_present(&a.dir.join(MANIFEST), false)?;
        for name in ["frames", "media", PDF, MARKDOWN, MANIFEST] {
            let dest = a.dir.join(name);
            if name == "frames" || name == "media" {
                remove_if_present(&dest, true)?;
            }
            let staged = scratch.join(name);
            if staged.try_exists()? {
                fs::rename(staged, dest)?;
            } else if name == PDF {
                remove_if_present(&dest, false)?;
            }
        }
        Ok(a)
    }

    fn finish(&self, id: &VideoId) -> Result<()> {
        let scratch = self.scratch(id);
        fs::remove_dir_all(&scratch).with_context(|| format!("cannot remove {}", scratch.display()))
    }
}
