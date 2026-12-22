//! One-shot import of 1.x data: rebuilds `report.rvl` bundles from the stored
//! `samples.parquet` files so existing reports open in 2.0.

use crate::db::Db;
use crate::files::FileStore;
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::record::Field;
use reveal_engine::bundle;
use reveal_engine::model::{FormatKind, SampleRef, Tool};
use reveal_engine::rollup::{Meta, Rollup};
use std::fs::File;
use std::path::Path;
use std::time::Instant;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub migrated: usize,
    pub skipped: usize,
    pub failed: Vec<(String, String)>,
}

/// Rebuilds the bundle for one report; returns `(rows_imported, rows_skipped)`.
pub fn convert_parquet(
    parquet: &Path,
    bundle_path: &Path,
    source_name: &str,
    size_bytes: u64,
) -> Result<(u64, u64), String> {
    let started = Instant::now();
    let file = File::open(parquet).map_err(|e| format!("opening {}: {e}", parquet.display()))?;
    let reader =
        SerializedFileReader::new(file).map_err(|e| format!("reading parquet {}: {e}", parquet.display()))?;
    let iter = reader.get_row_iter(None).map_err(|e| format!("iterating {}: {e}", parquet.display()))?;
    let mut rollup = Rollup::new(1);
    let (mut good, mut skipped) = (0u64, 0u64);
    for row in iter {
        let row = row.map_err(|e| format!("decoding a row of {}: {e}", parquet.display()))?;
        let mut ts: Option<i64> = None;
        let mut elapsed: Option<i64> = None;
        let mut label = String::new();
        let mut code = String::new();
        let mut url = String::new();
        let mut success: Option<bool> = None;
        let (mut bytes, mut sent, mut grp, mut all, mut latency, mut idle, mut connect) =
            (None, None, None, None, None, None, None);
        for (name, field) in row.get_column_iter() {
            match (name.as_str(), field) {
                ("timestamp_ms", Field::Long(v)) => ts = Some(*v),
                ("elapsed", Field::Long(v)) => elapsed = Some(*v),
                ("label", Field::Str(v)) => label.clone_from(v),
                ("response_code", Field::Str(v)) => code.clone_from(v),
                ("url", Field::Str(v)) => url.clone_from(v),
                ("success", Field::Bool(v)) => success = Some(*v),
                ("bytes", Field::Long(v)) => bytes = Some(*v),
                ("sent_bytes", Field::Long(v)) => sent = Some(*v),
                ("grp_threads", Field::Long(v)) => grp = Some(*v),
                ("all_threads", Field::Long(v)) => all = Some(*v),
                ("latency", Field::Long(v)) => latency = Some(*v),
                ("idle_time", Field::Long(v)) => idle = Some(*v),
                ("connect", Field::Long(v)) => connect = Some(*v),
                _ => {}
            }
        }
        let (Some(ts_ms), Some(elapsed)) = (ts, elapsed) else {
            skipped += 1;
            continue;
        };
        let mut s = SampleRef::new(ts_ms, elapsed, &label);
        s.response_code = &code;
        s.url = &url;
        s.success = success;
        s.bytes = bytes;
        s.sent_bytes = sent;
        s.grp_threads = grp;
        s.all_threads = all;
        s.latency = latency;
        s.idle_time = idle;
        s.connect = connect;
        if rollup.add(&s).is_err() {
            skipped += 1;
            continue;
        }
        good += 1;
    }
    if good == 0 {
        return Err(format!("{} has no usable rows ({skipped} skipped)", parquet.display()));
    }
    let meta = Meta {
        tool: Tool::Jmeter,
        format: FormatKind::JmeterCsv,
        source_name: source_name.to_string(),
        size_bytes,
        rejected: skipped,
        reject_reasons: if skipped > 0 {
            vec![("missing timestamp or elapsed".to_string(), skipped)]
        } else {
            vec![]
        },
        ingest_secs: started.elapsed().as_secs_f64(),
        engine_version: env!("CARGO_PKG_VERSION").to_string(),
    };
    let report = rollup.finish(meta);
    bundle::save(&report, bundle_path).map_err(|e| format!("writing {}: {e}", bundle_path.display()))?;
    Ok((good, skipped))
}

/// Migrates every READY report that has 1.x parquet data but no bundle yet.
pub async fn run(data_dir: &Path, db_path: &Path, log: &(dyn Fn(&str) + Sync)) -> Result<Summary, String> {
    let db = Db::open(db_path).await.map_err(|e| format!("opening database {}: {e}", db_path.display()))?;
    let files = FileStore::new(data_dir);
    files.ensure_dirs().map_err(|e| format!("preparing {}: {e}", data_dir.display()))?;
    let mut summary = Summary::default();
    for id in db.report_ids_newest_first().await.map_err(|e| e.to_string())? {
        let Some(row) = db.report(&id).await.map_err(|e| e.to_string())? else { continue };
        let parquet = data_dir.join("parquet").join(&id).join("samples.parquet");
        if row.status != "READY" || files.bundle(&id).exists() || !parquet.exists() {
            summary.skipped += 1;
            continue;
        }
        let (bundle_path, name, size) =
            (files.bundle(&id), row.source_filename.clone(), row.size_bytes.max(0) as u64);
        let src = parquet.clone();
        let result = tokio::task::spawn_blocking(move || convert_parquet(&src, &bundle_path, &name, size))
            .await
            .map_err(|e| format!("migrating {id}: task failed: {e}"))?;
        match result {
            Ok((rows, skipped)) => {
                db.set_source_meta(&id, "jmeter", FormatKind::JmeterCsv.as_str(), env!("CARGO_PKG_VERSION"))
                    .await
                    .map_err(|e| format!("recording migrated report {id}: {e}"))?;
                log(&format!("migrated {id} ({}): {rows} rows, {skipped} skipped", row.name));
                summary.migrated += 1;
            }
            Err(e) => {
                log(&format!("FAILED {id} ({}): {e}", row.name));
                summary.failed.push((id, e));
            }
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use parquet::basic::{Compression, ZstdLevel};
    use parquet::column::writer::ColumnWriter;
    use parquet::data_type::ByteArray;
    use parquet::file::properties::WriterProperties;
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::parser::parse_message_type;
    use std::sync::Arc;

    fn write_samples(path: &Path, n: usize) {
        let schema = Arc::new(
            parse_message_type(
                "message s { required int64 timestamp_ms; required int64 elapsed; required binary label (UTF8);
                 required binary response_code (UTF8); required boolean success; optional int64 bytes; }",
            )
            .unwrap(),
        );
        let props = Arc::new(
            WriterProperties::builder().set_compression(Compression::ZSTD(ZstdLevel::default())).build(),
        );
        let mut w = SerializedFileWriter::new(File::create(path).unwrap(), schema, props).unwrap();
        let mut rg = w.next_row_group().unwrap();
        let mut col = 0;
        while let Some(mut c) = rg.next_column().unwrap() {
            match c.untyped() {
                ColumnWriter::Int64ColumnWriter(cw) if col == 0 => {
                    let v: Vec<i64> = (0..n as i64).map(|i| 1_700_000_000_000 + i * 10).collect();
                    cw.write_batch(&v, None, None).unwrap();
                }
                ColumnWriter::Int64ColumnWriter(cw) if col == 1 => {
                    let v: Vec<i64> = (0..n as i64).map(|i| 50 + i % 7).collect();
                    cw.write_batch(&v, None, None).unwrap();
                }
                ColumnWriter::ByteArrayColumnWriter(cw) => {
                    let text = if col == 2 { "GET /home" } else { "200" };
                    let v: Vec<ByteArray> = (0..n).map(|_| ByteArray::from(text)).collect();
                    cw.write_batch(&v, None, None).unwrap();
                }
                ColumnWriter::BoolColumnWriter(cw) => {
                    let v: Vec<bool> = (0..n).map(|i| i % 10 != 0).collect();
                    cw.write_batch(&v, None, None).unwrap();
                }
                ColumnWriter::Int64ColumnWriter(cw) => {
                    let v: Vec<i64> = vec![512; n];
                    let defs: Vec<i16> = vec![1; n];
                    cw.write_batch(&v, Some(&defs), None).unwrap();
                }
                _ => unreachable!("unexpected column"),
            }
            c.close().unwrap();
            col += 1;
        }
        rg.close().unwrap();
        w.close().unwrap();
    }

    #[test]
    fn converts_a_1x_samples_file_into_a_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let pq = dir.path().join("samples.parquet");
        write_samples(&pq, 1_000);
        let out = dir.path().join("report.rvl");
        let (good, skipped) = convert_parquet(&pq, &out, "old.jtl", 123).unwrap();
        assert_eq!((good, skipped), (1_000, 0));
        let r = bundle::load(&out).unwrap();
        assert_eq!(r.totals.rows, 1_000);
        assert_eq!(r.labels, vec!["GET /home".to_string()]);
        assert_eq!(r.per_label[0].errors, 100);
        assert_eq!(r.meta.source_name, "old.jtl");
    }

    #[tokio::test]
    async fn migrates_ready_reports_once() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let db_path = dir.path().join("p.db");
        let db = Db::open(&db_path).await.unwrap();
        let r = db.create_report("Old", "old.jtl", 10).await.unwrap();
        db.set_report_status(&r.id, crate::db::ReportStatus::Ready).await.unwrap();
        let pdir = data.join("parquet").join(&r.id);
        std::fs::create_dir_all(&pdir).unwrap();
        write_samples(&pdir.join("samples.parquet"), 500);
        let first = run(&data, &db_path, &|_| {}).await.unwrap();
        assert_eq!((first.migrated, first.skipped, first.failed.len()), (1, 0, 0));
        assert!(FileStore::new(&data).bundle(&r.id).exists());
        let again = run(&data, &db_path, &|_| {}).await.unwrap();
        assert_eq!((again.migrated, again.skipped), (0, 1));
        assert_eq!(db.report(&r.id).await.unwrap().unwrap().tool.as_deref(), Some("jmeter"));
    }
}
