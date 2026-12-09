//! yobirin-llm — llama-server を管理するタスクトレイ常駐アプリ。
//!
//! - 引数なし：トレイに常駐する（タスクバーにもコンソールにも何も出さない）
//! - `--headless`：確認用。トレイを出さずに、ログを標準出力に出して動く
//! - `--settings`：設定画面を開く（トレイの「設定…」から別プロセスとして起動される）
//! - `--exit`：動いているインスタンスに終了を依頼する
//! - `--config <path>`：設定ファイルの場所を変える（既定は `%APPDATA%\yobirin-llm\config.toml`）

#![cfg_attr(windows, windows_subsystem = "windows")]

mod crash;
mod engines;
mod headless;
mod logging;
mod paths;
mod service;
mod settings;
mod tray;
mod ui;

use yobirin_core::config::Config;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--headless") {
        yobirin_platform::attach_parent_console();
        std::process::exit(headless::run(&args));
    }
    if args.iter().any(|a| a == "--settings") {
        let config_path = opt(&args, "--config").map(Into::into).unwrap_or_else(paths::default_config_path);
        logging::init_file(&paths::log_dir());
        crash::install(&paths::log_dir(), "設定画面");
        std::process::exit(settings::run(config_path, paths::log_dir()));
    }
    if args.iter().any(|a| a == "--exit") {
        std::process::exit(request_exit());
    }
    std::process::exit(run_tray(&args));
}

/// 動いているインスタンスのトレイのウィンドウに、終了の依頼を送る。
fn request_exit() -> i32 {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};
        let class = yobirin_platform::wide(tray::WINDOW_CLASS);
        let hwnd = FindWindowW(class.as_ptr(), std::ptr::null());
        if hwnd.is_null() {
            return 1; // 動いていない
        }
        PostMessageW(hwnd, tray::WM_EXIT_REQUEST, 0, 0);
    }
    0
}

fn run_tray(args: &[String]) -> i32 {
    // 二重起動の防止（2 つ目は何もせずに終了）
    let _single = match yobirin_platform::SingleInstance::acquire("Local\\yobirin-llm") {
        Ok(Some(s)) => s,
        Ok(None) => return 0,
        Err(_) => return 1,
    };
    set_dpi_awareness();

    let log_dir = paths::log_dir();
    logging::init_file(&log_dir);
    crash::install(&log_dir, "トレイ");
    let config_path = opt(args, "--config").map(Into::into).unwrap_or_else(paths::default_config_path);
    tracing::info!(version = env!("CARGO_PKG_VERSION"), config = %config_path.display(), "起動します");
    let marker = crash::RunMarker::begin(&log_dir);
    #[cfg(debug_assertions)]
    if let Some(kind) = opt(args, "--crash-test") {
        crash::crash_for_test(kind);
    }

    let (config, startup_notice) = if config_path.exists() {
        match Config::load(&config_path) {
            Ok(c) => (c, None),
            Err(e) => {
                // 壊れた設定ファイルは上書きしない。初期設定で動かして、利用者に知らせる。
                tracing::error!(error = %e, "設定ファイルを読めません。初期設定で動きます");
                (
                    Config::initial(&paths::default_models_dir()),
                    Some(format!("設定ファイルを読めません。初期設定で動きます。\n{e}")),
                )
            }
        }
    } else {
        let c = Config::initial(&paths::default_models_dir());
        let notice = match c.save(&config_path) {
            Ok(()) => {
                tracing::info!("初期設定を作りました");
                Some(format!("初期設定を作りました。モデルのパスなどを確認してください。\n{}", config_path.display()))
            }
            Err(e) => Some(format!("初期設定を保存できません: {e}")),
        };
        (c, notice)
    };

    let code = tray::run(tray::TrayArgs { config, config_path, log_dir, startup_notice });
    marker.finish();
    tracing::info!("終了しました");
    code
}

fn opt<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn set_dpi_awareness() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}
