//! 設定・ログの保存場所（SPEC 3.8, 3.10）。

use std::path::PathBuf;

const APP_DIR: &str = "yobirin-llm";

/// `%APPDATA%\yobirin-llm\config.toml`
pub fn default_config_path() -> PathBuf {
    env_dir("APPDATA").join(APP_DIR).join("config.toml")
}

/// `%LOCALAPPDATA%\yobirin-llm\logs`
pub fn log_dir() -> PathBuf {
    env_dir("LOCALAPPDATA").join(APP_DIR).join("logs")
}

/// 初回起動時のモデルフォルダの初期値：exe と同じ場所の `models`
pub fn default_models_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("models")))
        .unwrap_or_else(|| PathBuf::from("models"))
}

fn env_dir(var: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}
