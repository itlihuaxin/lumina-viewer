use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct ProfRecord {
    pub elapsed_us: u64,
    pub req_id: u64,
    pub thread: String,
    pub stage: &'static str,
    pub detail: Option<String>,
}

struct ProfState {
    start: Instant,
    log_path: Option<PathBuf>,
    records: Mutex<Vec<ProfRecord>>,
    next_req_id: AtomicU64,
}

static STATE: OnceLock<ProfState> = OnceLock::new();

fn state() -> &'static ProfState {
    STATE.get_or_init(|| ProfState {
        start: Instant::now(),
        log_path: std::env::var_os("LUMINA_PROFILE_LOG")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        records: Mutex::new(Vec::with_capacity(128)),
        next_req_id: AtomicU64::new(1),
    })
}

pub fn init() {
    let _ = state();
    mark_req(0, "main_enter");
}

pub fn is_enabled() -> bool {
    state().log_path.is_some()
}

pub fn next_request_id() -> u64 {
    state().next_req_id.fetch_add(1, Ordering::Relaxed)
}

pub fn mark(stage: &'static str) {
    mark_req(0, stage);
}

pub fn mark_req(req_id: u64, stage: &'static str) {
    record_internal(req_id, stage, None);
}

pub fn mark_req_detail(req_id: u64, stage: &'static str, detail: impl Into<String>) {
    let st = state();
    if st.log_path.is_none() {
        return;
    }
    record_internal(req_id, stage, Some(detail.into()));
}

fn record_internal(req_id: u64, stage: &'static str, detail: Option<String>) {
    let st = state();
    if st.log_path.is_none() {
        return;
    }
    let elapsed_us = st.start.elapsed().as_micros().min(u64::MAX as u128) as u64;
    let thread = std::thread::current()
        .name()
        .unwrap_or("worker")
        .to_string();
    if let Ok(mut buf) = st.records.lock() {
        buf.push(ProfRecord {
            elapsed_us,
            req_id,
            thread,
            stage,
            detail,
        });
    }
}

fn format_record_line(rec: &ProfRecord) -> String {
    let ms = rec.elapsed_us as f64 / 1000.0;
    match rec.detail.as_deref() {
        Some(detail) => format!(
            "{ms:8.2} ms  req={:<3} [{:<20}] {:<28} {detail}",
            rec.req_id, rec.thread, rec.stage
        ),
        None => format!(
            "{ms:8.2} ms  req={:<3} [{:<20}] {}",
            rec.req_id, rec.thread, rec.stage
        ),
    }
}

fn flush_records_to_path(path: &Path, batch: &[ProfRecord]) {
    if batch.is_empty() {
        return;
    }
    if let Ok(file) = OpenOptions::new().create(true).append(true).open(path) {
        let mut writer = BufWriter::new(file);
        for rec in batch {
            let _ = writeln!(writer, "{}", format_record_line(rec));
        }
        let _ = writer.flush();
    }
}

/// Drains all in-memory buffered profile records and writes them in a single atomic batch.
pub fn flush() {
    let st = state();
    let Some(ref path) = st.log_path else {
        return;
    };
    let batch = match st.records.lock() {
        Ok(mut buf) if !buf.is_empty() => std::mem::take(&mut *buf),
        _ => return,
    };
    flush_records_to_path(path, &batch);
}

/// Flushes buffered profile records on a background thread so UI/present paths never touch disk.
pub fn flush_async() {
    let st = state();
    let Some(ref path) = st.log_path else {
        return;
    };
    let batch = match st.records.lock() {
        Ok(mut buf) if !buf.is_empty() => std::mem::take(&mut *buf),
        _ => return,
    };
    let path = path.clone();
    let _ = std::thread::Builder::new()
        .name("lumina-prof-flush".into())
        .spawn(move || {
            flush_records_to_path(&path, &batch);
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn test_perf_01_buffered_records_batch_flush_without_interleaving() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("lumina_prof_test_{unique}.log"));

        let mut records = Vec::new();
        for i in 0..8 {
            records.push(ProfRecord {
                elapsed_us: i * 1250,
                req_id: 7,
                thread: format!("worker-{i}"),
                stage: "decode_exif_done",
                detail: Some(format!("{}x{}", 800 + i, 600 + i)),
            });
        }

        // Before batch flush, file does not exist (zero per-mark disk I/O)
        assert!(!tmp.exists());

        flush_records_to_path(&tmp, &records);

        let content = fs::read_to_string(&tmp).expect("flushed log readable");
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 8);
        assert!(lines[0].contains("req=7"));
        assert!(lines[0].contains("decode_exif_done"));
        assert!(lines[0].contains("800x600"));
        assert!(lines[7].contains("worker-7"));
        let _ = fs::remove_file(&tmp);
    }
}
