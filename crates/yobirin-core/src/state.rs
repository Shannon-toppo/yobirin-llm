//! 状態・コマンド・イベントの型。UI とコアはこれだけでやり取りする（SPEC 2.1）。

use crate::config::Config;
use crate::engine::Device;

/// モデルの状態（SPEC 3.4）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelState {
    /// 未ロード（灰）
    Unloaded,
    /// ロード中（黄）
    Loading,
    /// 待機中（緑）
    Ready,
    /// スリープ中（紫：モデルを VRAM から下ろし、プロセスを残して待機）
    Sleeping,
    /// 推論中（青）
    Busy,
    /// 異常（赤）。自動では再開しない。
    Failed(String),
}

impl ModelState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Unloaded => "未ロード",
            Self::Loading => "ロード中",
            Self::Ready => "待機中",
            Self::Sleeping => "スリープ中",
            Self::Busy => "推論中",
            Self::Failed(_) => "異常",
        }
    }
}

/// UI などからコアへのコマンド。
#[derive(Debug, Clone)]
pub enum Command {
    /// 今すぐアンロード（推論中・待ち行列があれば、それを処理してから）
    UnloadNow,
    /// 異常状態から未ロードに戻す
    Retry,
    /// 新しい設定を反映する
    ApplyConfig(Box<Config>),
    /// 終了する
    Shutdown,
}

/// コアから UI へのイベント。
#[derive(Debug, Clone)]
pub enum Event {
    StateChanged(ModelState),
    /// デバイスの一覧が分かった・変わった
    DevicesChanged(Vec<Device>),
    /// 利用者に知らせたいこと（トレイ通知）
    Notify { level: NotifyLevel, title: String, message: String },
    /// プロキシが受け付けを始めた／始められなかった
    ProxyListening { port: u16 },
    ProxyFailed { port: u16, reason: String },
    /// 終了処理が終わった
    ShutdownComplete,
}

/// 通知の重要度
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyLevel {
    Info,
    Warning,
    Error,
}

/// 状態表示の行（例: "● 待機中 — PLaMo 3 Translate / RTX 4070 Ti / →en"）を作る。
pub fn status_line(state: &ModelState, model_name: &str, gpu_label: Option<&str>, target_label: Option<&str>) -> String {
    let mut s = format!("● {} — {}", state.label(), model_name);
    if let Some(g) = gpu_label {
        s.push_str(" / ");
        s.push_str(g);
    }
    if let Some(t) = target_label {
        s.push_str(" / →");
        s.push_str(t);
    }
    if let ModelState::Failed(reason) = state {
        s.push('（');
        s.push_str(reason);
        s.push('）');
    }
    s
}
