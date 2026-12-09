//! 異常終了の記録。
//!
//! - panic：内容と場所を `app-YYYYMMDD.log` に書く（release は `panic = "abort"` なので、このあとすぐに終了する）
//! - 処理されなかった例外（アクセス違反など）：例外コードとアドレスを書く
//! - 強制終了（タスクマネージャーなど）：その場では書けないので、起動中の印を残し、次の起動で「前回は正常に終了しなかった」と書く
//!
//! ログへは tracing を通さず、ファイルを開き直して直接書く。tracing の書き込み中に panic したときに、
//! 同じロックを待って止まらないようにするため。

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static LOG_DIR: OnceLock<PathBuf> = OnceLock::new();
static LABEL: OnceLock<&'static str> = OnceLock::new();

/// panic と処理されなかった例外をログに書くようにする。`label` はどのプロセスか（「トレイ」「設定画面」）。
pub fn install(log_dir: &Path, label: &'static str) {
    let _ = LOG_DIR.set(log_dir.to_owned());
    let _ = LABEL.set(label);
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let line = panic_line(thread.name().unwrap_or("名前なし"), panic_message(info.payload()), info.location());
        write_line(&line);
        default_hook(info);
    }));
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::SetUnhandledExceptionFilter(Some(on_unhandled_exception));
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s
    } else {
        "（内容を取り出せません）"
    }
}

fn panic_line(thread: &str, message: &str, location: Option<&std::panic::Location<'_>>) -> String {
    let at = location.map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_else(|| "不明".into());
    let label = LABEL.get().copied().unwrap_or("アプリ");
    format!("{label}が異常終了します（panic） thread={thread} at={at} message={message:?}")
}

#[cfg(windows)]
unsafe extern "system" fn on_unhandled_exception(
    info: *const windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
) -> i32 {
    use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_CONTINUE_SEARCH;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let rec = unsafe { info.as_ref().and_then(|p| p.ExceptionRecord.as_ref()) };
    if let Some(rec) = rec {
        let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        let line = exception_line(rec.ExceptionCode as u32, rec.ExceptionAddress as usize, base);
        write_line(&line);
    }
    EXCEPTION_CONTINUE_SEARCH // Windows の既定の処理（エラー報告）に任せる
}

fn exception_line(code: u32, addr: usize, exe_base: usize) -> String {
    let label = LABEL.get().copied().unwrap_or("アプリ");
    let name = match code {
        0xC000_0005 => "アクセス違反",
        0xC000_00FD => "スタックオーバーフロー",
        0xC000_0094 => "0 による整数の除算",
        0xC000_001D => "不正な命令",
        _ => "例外",
    };
    // exe の中のアドレスなら、exe の先頭からの位置で書く（起動ごとに変わらないので、調べるときに使える）
    let at = match addr.checked_sub(exe_base) {
        Some(off) if off < 0x1000_0000 => format!("yobirin-llm.exe+0x{off:x}"),
        _ => format!("0x{addr:x}"),
    };
    format!("{label}が異常終了します（{name}） code=0x{code:08X} address={at}")
}

/// 1 行をその日のログに書く。失敗しても何もしない（異常終了の途中なので）。
fn write_line(message: &str) {
    let Some(dir) = LOG_DIR.get() else { return };
    let now = chrono::Local::now();
    let path = dir.join(format!("app-{}.log", now.format("%Y%m%d")));
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{} ERROR {message}", now.format("%Y-%m-%d %H:%M:%S%.3f"));
        let _ = f.flush();
    }
}

/// 起動中の印。正常に終了したときだけ消すので、次の起動で残っていれば、前回は途中で終わったと分かる。
pub struct RunMarker {
    path: PathBuf,
}

impl RunMarker {
    /// 前回の印が残っていれば警告を書き、今回の印を作る。
    pub fn begin(log_dir: &Path) -> Self {
        let path = log_dir.join("tray.running");
        if let Ok(prev) = std::fs::read_to_string(&path) {
            tracing::warn!(previous = %prev.trim(), "前回のトレイは正常に終了しませんでした。強制終了されたか、異常終了した可能性があります");
        }
        let _ = std::fs::create_dir_all(log_dir);
        let content = format!(
            "pid={} started={}\n",
            std::process::id(),
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
        );
        if let Err(e) = std::fs::write(&path, content) {
            tracing::warn!(error = %e, "起動中の印を作れません");
        }
        Self { path }
    }

    /// 正常に終了するときに呼ぶ。
    pub fn finish(self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 確認用：わざと異常終了させる（debug ビルドだけ）。
#[cfg(debug_assertions)]
pub fn crash_for_test(kind: &str) {
    match kind {
        "panic" => panic!("確認用の panic"),
        #[cfg(windows)]
        "access-violation" => unsafe {
            let p = std::hint::black_box(8usize) as *mut u32;
            std::ptr::write_volatile(p, 1);
        },
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_line_has_thread_location_and_message() {
        let loc = std::panic::Location::caller();
        let line = panic_line("core", "boom", Some(loc));
        assert!(line.contains("thread=core"));
        assert!(line.contains(&format!("{}:{}", loc.file(), loc.line())));
        assert!(line.contains("message=\"boom\""));
    }

    #[test]
    fn exception_line_uses_offset_inside_exe() {
        let line = exception_line(0xC000_0005, 0x1_4000_1234, 0x1_4000_0000);
        assert!(line.contains("アクセス違反"));
        assert!(line.contains("code=0xC0000005"));
        assert!(line.contains("address=yobirin-llm.exe+0x1234"));
        let outside = exception_line(0xE000_0001, 0x7ff0_0000_0010, 0x1_4000_0000);
        assert!(outside.contains("address=0x7ff000000010"));
        assert!(outside.contains("（例外）"));
    }

    #[test]
    fn marker_warns_once_and_is_removed_on_finish() {
        let dir = std::env::temp_dir().join(format!("yobirin-crash-test-{}", std::process::id()));
        let m = RunMarker::begin(&dir);
        assert!(dir.join("tray.running").exists());
        m.finish();
        assert!(!dir.join("tray.running").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
