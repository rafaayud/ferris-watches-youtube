use crate::run;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;
use ytt_core::ports::DocumentRenderer;

/// pandoc with the XeLaTeX engine.
pub struct Pandoc {
    pub bin: String,
    /// Optional `mainfont`; None keeps LaTeX's Latin Modern.
    pub font: Option<String>,
}

impl DocumentRenderer for Pandoc {
    fn pdf(&self, markdown: &Path) -> Result<PathBuf> {
        let dir = markdown
            .parent()
            .context("markdown has no parent directory")?;
        let pdf = markdown.with_extension("pdf");
        let mut c = Command::new(&self.bin);
        // Images are relative to the markdown, so run from its directory.
        // implicit_figures off: LaTeX floats would move screenshots away from their text.
        c.current_dir(dir)
            .arg(markdown.file_name().context("markdown has no file name")?)
            .args([
                "-f",
                "markdown-implicit_figures-raw_html-raw_tex-tex_math_dollars-smart",
                "--pdf-engine=xelatex",
                "--fail-if-warnings",
                "-o",
            ])
            .arg(pdf.file_name().context("PDF has no file name")?)
            .args([
                "-V",
                "geometry:margin=2cm",
                "-V",
                "papersize=a4",
                // Keep the image and its timestamp on the same page.
                "-V",
                r"header-includes=\clubpenalty=10000\widowpenalty=10000",
                "-V",
                "colorlinks=true",
                "-V",
                "urlcolor=blue",
                "-V",
                "linkcolor=blue",
            ]);
        if let Some(f) = &self.font {
            c.args(["-V", &format!("mainfont={f}")]);
        }
        run(&mut c)?;
        Ok(pdf)
    }
}
