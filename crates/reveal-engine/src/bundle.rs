//! On-disk report bundle (`report.rvl`): magic + zstd(bincode(Report)).

use crate::rollup::Report;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;

const MAGIC: &[u8; 4] = b"RVL1";

#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    #[error("bundle {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: io::Error,
    },
    #[error("{path} is not a Reveal bundle (bad magic {found:?}); was it produced by another version?")]
    BadMagic { path: String, found: [u8; 4] },
    #[error("decoding bundle {path}: {source}")]
    Decode {
        path: String,
        #[source]
        source: Box<bincode::ErrorKind>,
    },
}

pub fn save(report: &Report, path: &Path) -> Result<u64, BundleError> {
    let p = path.display().to_string();
    let io = |source| BundleError::Io { path: p.clone(), source };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    let tmp = path.with_extension("rvl.tmp");
    let file = File::create(&tmp).map_err(io)?;
    let mut w = BufWriter::new(file);
    w.write_all(MAGIC).map_err(io)?;
    let mut enc = zstd::stream::write::Encoder::new(w, 3).map_err(io)?;
    bincode::serialize_into(&mut enc, report)
        .map_err(|source| BundleError::Decode { path: p.clone(), source })?;
    let mut w = enc.finish().map_err(io)?;
    w.flush().map_err(io)?;
    drop(w);
    std::fs::rename(&tmp, path).map_err(io)?;
    Ok(std::fs::metadata(path).map_err(io)?.len())
}

pub fn load(path: &Path) -> Result<Report, BundleError> {
    let p = path.display().to_string();
    let io = |source| BundleError::Io { path: p.clone(), source };
    let mut r = BufReader::new(File::open(path).map_err(io)?);
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic).map_err(io)?;
    if &magic != MAGIC {
        return Err(BundleError::BadMagic { path: p, found: magic });
    }
    let dec = zstd::stream::read::Decoder::new(r).map_err(io)?;
    let mut report: Report =
        bincode::deserialize_from(dec).map_err(|source| BundleError::Decode { path: p.clone(), source })?;
    report.prepare();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gen::{write_to, GenSpec, Limit};
    use crate::ingest::{ingest_reader, IngestOptions};
    use crate::model::FormatKind;
    use std::io::Cursor;

    fn report() -> Report {
        let mut data = Vec::new();
        write_to(&GenSpec::new(FormatKind::JmeterCsv, 20_000), &mut data, Limit::Rows(20_000)).unwrap();
        ingest_reader(Box::new(Cursor::new(data)), IngestOptions::default(), &|_| {}).unwrap().report
    }

    #[test]
    fn save_load_round_trip_preserves_queries() {
        let r = report();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r/report.rvl");
        let size = save(&r, &path).unwrap();
        assert!(size > 0 && !dir.path().join("r/report.rvl.tmp").exists());
        let back = load(&path).unwrap();
        assert_eq!(back.totals, r.totals);
        assert_eq!(back.labels, r.labels);
        assert_eq!(back.overall_hist.quantile(0.99), r.overall_hist.quantile(0.99));
        assert_eq!(back.scatter, r.scatter);
    }

    #[test]
    fn foreign_files_are_rejected_with_a_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.rvl");
        std::fs::write(&path, b"PAR1....").unwrap();
        let err = load(&path).unwrap_err().to_string();
        assert!(err.contains("not a Reveal bundle"), "{err}");
        assert!(load(&dir.path().join("missing.rvl")).is_err());
    }
}
