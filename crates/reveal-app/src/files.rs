//! On-disk layout under the data directory.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct FileStore {
    root: PathBuf,
}

impl FileStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        FileStore { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn report_dir(&self, report_id: &str) -> PathBuf {
        self.root.join("reports").join(report_id)
    }

    pub fn bundle(&self, report_id: &str) -> PathBuf {
        self.report_dir(report_id).join("report.rvl")
    }

    pub fn quarantine(&self, report_id: &str) -> PathBuf {
        self.report_dir(report_id).join("quarantine.jsonl.zst")
    }

    pub fn export(&self, report_id: &str, ext: &str) -> PathBuf {
        self.root.join("exports").join(format!("{report_id}.{ext}"))
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        for sub in ["reports", "exports"] {
            std::fs::create_dir_all(self.root.join(sub))?;
        }
        Ok(())
    }

    /// Removes everything stored for a report (bundle, quarantine, exports, 1.x parquet).
    pub fn remove_report(&self, report_id: &str) -> std::io::Result<()> {
        for dir in [self.report_dir(report_id), self.root.join("parquet").join(report_id)] {
            if dir.exists() {
                std::fs::remove_dir_all(&dir)?;
            }
        }
        for ext in ["html", "html.key", "pdf", "pdf.key"] {
            let f = self.export(report_id, ext);
            if f.exists() {
                std::fs::remove_file(f)?;
            }
        }
        Ok(())
    }
}
