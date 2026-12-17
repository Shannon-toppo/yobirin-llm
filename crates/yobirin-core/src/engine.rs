//! 推論エンジンの trait（SPEC 2.3）。
//!
//! llama.cpp 固有のこと（起動引数、`--list-devices` の読み取り、`/health`、環境変数）は
//! 実装側（`yobirin-engine-llamacpp`）に閉じ込める。ModelManager はこの trait だけを使う。
//! 将来 vLLM などを足すときは、この trait を実装した crate を追加する。

use async_trait::async_trait;
use std::path::PathBuf;
use std::time::Duration;

/// GPU のバックエンド。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Backend {
    Cuda,
    Vulkan,
    Other,
}

/// エンジンが見つけたデバイス（GPU）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// エンジン内での ID（例: "CUDA0", "Vulkan2"）。起動のたびに変わりうるので保存しない。
    pub id: String,
    /// 表示名・保存用の名前（例: "NVIDIA GeForce RTX 4070 Ti"）
    pub name: String,
    /// 分かれば GPU の UUID（CUDA の GPU を環境変数で絞るのに使う）
    pub uuid: Option<String>,
    pub vram_mib: u64,
    pub backend: Backend,
}

impl Device {
    /// メニューなどに出す表示（例: "RTX 4070 Ti (12 GB)"）
    pub fn label(&self) -> String {
        let short = self.name.trim_start_matches("NVIDIA ").trim_start_matches("GeForce ");
        format!("{} ({} GB)", short, (self.vram_mib + 512) / 1024)
    }
}

/// 起動に必要な情報。エンジンの種類に依存しない形で渡す。
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchSpec {
    pub model_path: PathBuf,
    pub ctx_size: u32,
    /// 使うデバイス。None ならエンジンの既定。
    pub device: Option<Device>,
    pub extra_args: Vec<String>,
    /// 準備完了を待つ上限
    pub load_timeout: Duration,
    /// アイドル時にエンジン側でスリープさせる秒数（None ならプロセス終了型）
    pub sleep_idle_secs: Option<u64>,
}

/// インスタンスの終わり方。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitReason {
    /// こちらから止めた
    Stopped,
    /// 自分で終了した（異常終了を含む）
    Exited { code: Option<i32> },
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("エンジンの実行ファイルが見つかりません: {0}")]
    ExecutableNotFound(String),
    #[error("モデルファイルが見つかりません: {0}")]
    ModelNotFound(String),
    #[error("指定した GPU が見つかりません: {0}")]
    DeviceNotFound(String),
    #[error("起動に失敗しました: {0}")]
    Spawn(String),
    #[error("読み込み中にプロセスが終了しました（終了コード {code:?}）")]
    ExitedWhileLoading { code: Option<i32> },
    #[error("読み込みが {0:?} 以内に終わりませんでした")]
    LoadTimeout(Duration),
    #[error("{0}")]
    Other(String),
}

/// 推論エンジン（llama.cpp, vLLM, …）。
#[async_trait]
pub trait Engine: Send + Sync {
    /// 設定の `engine` に書く名前（"llamacpp" など）
    fn kind(&self) -> &'static str;
    /// 使えるデバイスの一覧
    async fn list_devices(&self) -> Result<Vec<Device>, EngineError>;
    /// インスタンスを起動する（準備完了は待たない）
    async fn start(&self, spec: &LaunchSpec) -> Result<Box<dyn RunningInstance>, EngineError>;
}

/// 起動中の 1 インスタンス。
#[async_trait]
pub trait RunningInstance: Send + Sync {
    /// OpenAI 互換 API の基底 URL（例: "http://127.0.0.1:52341"）
    fn base_url(&self) -> &str;
    /// 準備完了まで待つ。途中で終了したらエラー。
    /// 中断したいときは、この future を drop すればよい。
    async fn wait_ready(&self) -> Result<(), EngineError>;
    /// インスタンスが終了するまで待つ（異常終了の検知に使う）
    async fn wait_exit(&self) -> ExitReason;
    /// エンジン自身がアイドル時のスリープ（VRAM 解放・プロセス維持）を管理しているか
    fn supports_sleep(&self) -> bool {
        false
    }
    /// 現在スリープ状態か
    fn is_sleeping(&self) -> bool {
        false
    }
    /// スリープ状態が `currently_sleeping` から変わるまで待つ。非対応または終了時は None。
    async fn wait_sleep_change(&self, _currently_sleeping: bool) -> Option<bool> {
        None
    }
    /// 止めて、終了を確認する
    async fn stop(&self, grace: Duration) -> Result<(), EngineError>;
}
