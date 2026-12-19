use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Instant;

struct ProfState {
    start: Instant,
    log_path: Option<PathBuf>,
}

static STATE: OnceLock<ProfState> = OnceLock::new();

fn state() -> &'static ProfState {
    STATE.get_or_init(|| ProfState {
        start: Instant::now(),
        log_path: std::env::var_os("LUMINA_PROFILE_LOG").map(PathBuf::from),
    })
}

pub fn init() {
    let _ = state();
    mark("main_enter");
}

pub fn mark(label: &str) {
    let st = state();
    let Some(ref path) = st.log_path else {
        return;
    };
    let ms = st.start.elapsed().as_secs_f64() * 1000.0;
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{ms:8.2} ms  {label}");
    }
}
