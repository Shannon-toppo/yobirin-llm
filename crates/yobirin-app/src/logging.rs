//! ログ（SPEC 3.10）。`%LOCALAPPDATA%\yobirin-llm\logs\app-YYYYMMDD.log` に書き、7 日より古いログを消す。

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

const KEEP_DAYS: u64 = 7;

/// 日付が変わったら新しいファイルに切り替える書き込み先。
#[derive(Clone)]
pub struct DailyFile {
    dir: PathBuf,
    cur: Arc<Mutex<Option<(String, File)>>>,
}

impl DailyFile {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, cur: Arc::new(Mutex::new(None)) }
    }
}

pub struct DailyWriter(DailyFile);

impl Write for DailyWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let today = chrono::Local::now().format("%Y%m%d").to_string();
        let mut g = self.0.cur.lock().unwrap();
        if g.as_ref().map(|(d, _)| d != &today).unwrap_or(true) {
            std::fs::create_dir_all(&self.0.dir)?;
            let f = OpenOptions::new().create(true).append(true).open(self.0.dir.join(format!("app-{today}.log")))?;
            *g = Some((today, f));
        }
        g.as_mut().unwrap().1.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        if let Some((_, f)) = self.0.cur.lock().unwrap().as_mut() {
            f.flush()?;
        }
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for DailyFile {
    type Writer = DailyWriter;
    fn make_writer(&'a self) -> Self::Writer {
        DailyWriter(self.clone())
    }
}

/// トレイ常駐時のログの設定（ファイルへ）。
pub fn init_file(dir: &Path) {
    remove_old(dir);
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_target(false)
        .with_ansi(false)
        .with_timer(tracing_subscriber::fmt::time::ChronoLocal::new("%Y-%m-%d %H:%M:%S%.3f".into()))
        .with_writer(DailyFile::new(dir.to_owned()))
        .init();
}

/// headless モードのログの設定（標準出力へ）。
pub fn init_stdout() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_target(false)
        .with_timer(tracing_subscriber::fmt::time::ChronoLocal::new("%H:%M:%S%.3f".into()))
        .init();
}

/// `app-*.log` と `llama-server-*.log` のうち、7 日より古いものを消す。
pub fn remove_old(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let limit = SystemTime::now() - Duration::from_secs(KEEP_DAYS * 24 * 3600);
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let ours = (name.starts_with("app-") || name.starts_with("llama-server-")) && name.ends_with(".log");
        let old = e.metadata().and_then(|m| m.modified()).map(|t| t < limit).unwrap_or(false);
        if ours && old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}
