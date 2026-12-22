//! On-disk report bundle (`report.rvl`).
//!
//! `RVL2 | schema u16 LE | payload length u64 LE | zstd(bincode(Report))`.
//! `RVL1` bundles (written by 2.0) are `RVL1 | zstd(bincode(Report))` with the schema 1 layout.
//!
//! bincode is positional: changing `Report` means bumping [`SCHEMA_VERSION`] and keeping a
//! frozen copy of the previous layout that maps to the new one in [`decode`].

use crate::rollup::Report;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

const MAGIC_V1: &[u8; 4] = b"RVL1";
const MAGIC_V2: &[u8; 4] = b"RVL2";

/// Layout of `Report` written by this build.
pub const SCHEMA_VERSION: u16 = 1;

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
    #[error("bundle {path} has schema version {found}, but this build reads up to {supported}; upgrade Reveal to open it")]
    UnsupportedVersion { path: String, found: u16, supported: u16 },
    #[error(
        "bundle {path} is truncated or corrupt: header declares {declared} payload bytes, found {found}"
    )]
    Length { path: String, declared: u64, found: u64 },
    #[error("encoding or decoding bundle {path}: {source}")]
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
    w.write_all(MAGIC_V2).map_err(io)?;
    w.write_all(&SCHEMA_VERSION.to_le_bytes()).map_err(io)?;
    let len_at = w.stream_position().map_err(io)?;
    w.write_all(&0u64.to_le_bytes()).map_err(io)?;
    let start = w.stream_position().map_err(io)?;
    let mut enc = zstd::stream::write::Encoder::new(w, 3).map_err(io)?;
    bincode::serialize_into(&mut enc, report)
        .map_err(|source| BundleError::Decode { path: p.clone(), source })?;
    let mut w = enc.finish().map_err(io)?;
    let len = w.stream_position().map_err(io)? - start;
    w.seek(SeekFrom::Start(len_at)).map_err(io)?;
    w.write_all(&len.to_le_bytes()).map_err(io)?;
    w.flush().map_err(io)?;
    drop(w);
    std::fs::rename(&tmp, path).map_err(io)?;
    Ok(std::fs::metadata(path).map_err(io)?.len())
}

/// Decodes a compressed payload of the given schema version into the current `Report`.
fn decode(payload: impl Read, version: u16, path: &str) -> Result<Report, BundleError> {
    if version != SCHEMA_VERSION {
        return Err(BundleError::UnsupportedVersion {
            path: path.to_string(),
            found: version,
            supported: SCHEMA_VERSION,
        });
    }
    let dec = zstd::stream::read::Decoder::new(payload)
        .map_err(|source| BundleError::Io { path: path.to_string(), source })?;
    bincode::deserialize_from(dec).map_err(|source| BundleError::Decode { path: path.to_string(), source })
}

pub fn load(path: &Path) -> Result<Report, BundleError> {
    let p = path.display().to_string();
    let io = |source| BundleError::Io { path: p.clone(), source };
    let file = File::open(path).map_err(io)?;
    let size = file.metadata().map_err(io)?.len();
    let mut r = BufReader::new(file);
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic).map_err(io)?;
    let mut report = match &magic {
        MAGIC_V1 => decode(r, 1, &p)?,
        MAGIC_V2 => {
            let mut version = [0u8; 2];
            r.read_exact(&mut version).map_err(io)?;
            let mut len = [0u8; 8];
            r.read_exact(&mut len).map_err(io)?;
            let declared = u64::from_le_bytes(len);
            let found = size - r.stream_position().map_err(io)?;
            let version = u16::from_le_bytes(version);
            if version <= SCHEMA_VERSION && declared != found {
                return Err(BundleError::Length { path: p, declared, found });
            }
            decode(r, version, &p)?
        }
        _ => return Err(BundleError::BadMagic { path: p, found: magic }),
    };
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

    fn fixture() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rvl1-sample.rvl")
    }

    #[test]
    fn rvl1_bundles_written_by_2_0_still_load() {
        assert_eq!(&std::fs::read(fixture()).unwrap()[..4], b"RVL1");
        let r = load(&fixture()).unwrap();
        assert_eq!(r.totals.rows, 400);
        assert_eq!(r.labels.len(), 4);
        assert_eq!(r.meta.format, FormatKind::JmeterCsv);
        assert_eq!(r.overall_hist.quantile(1.0), Some(8500.0));
    }

    #[test]
    fn saved_bundles_carry_an_rvl2_header() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.rvl");
        let r = load(&fixture()).unwrap();
        save(&r, &path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..4], b"RVL2");
        assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), SCHEMA_VERSION);
        let len = u64::from_le_bytes(bytes[6..14].try_into().unwrap());
        assert_eq!(len, bytes.len() as u64 - 14);
        assert_eq!(load(&path).unwrap().totals, r.totals);
    }

    #[test]
    fn a_future_schema_version_is_named_in_the_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.rvl");
        save(&load(&fixture()).unwrap(), &path).unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[4..6].copy_from_slice(&7u16.to_le_bytes());
        std::fs::write(&path, bytes).unwrap();
        let err = load(&path).unwrap_err().to_string();
        assert!(err.contains("schema version 7") && err.contains("up to 1"), "{err}");
    }

    #[test]
    fn a_truncated_payload_fails_with_both_lengths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.rvl");
        save(&load(&fixture()).unwrap(), &path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 5]).unwrap();
        let err = load(&path).unwrap_err().to_string();
        let declared = bytes.len() - 14;
        assert!(err.contains("truncated") && err.contains(&declared.to_string()), "{err}");
    }
}
