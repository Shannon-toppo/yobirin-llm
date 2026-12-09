//! Proxy から見た上流の trait（SPEC 2.3）。Proxy はこれだけに依存する。

use crate::config::ModelDef;
use async_trait::async_trait;
use std::sync::Arc;

/// 推論の枠を借りている間の権利。drop すると枠を返し、アイドルタイマーが始まる。
pub struct Lease {
    /// 上流の基底 URL（例: "http://127.0.0.1:52341"）
    pub base_url: String,
    /// 使うモデルの定義（プロファイルを含む）
    pub model: Arc<ModelDef>,
    /// 読み込みを待った時間（ログ用）
    pub waited_for_load: std::time::Duration,
    /// drop で枠を返すためのガード（実装側が中身を決める）
    pub guard: Box<dyn Send + Sync>,
}

impl std::fmt::Debug for Lease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lease")
            .field("base_url", &self.base_url)
            .field("model", &self.model.id)
            .field("waited_for_load", &self.waited_for_load)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum UpstreamError {
    /// 読み込みに失敗した（503）
    #[error("モデルを読み込めません: {0}")]
    LoadFailed(String),
    /// 自動の再起動を止めている（503）
    #[error("異常が続いたため停止中です。トレイメニューの「再試行」で再開できます")]
    Suspended,
    /// アプリの終了中（503）
    #[error("終了処理中です")]
    ShuttingDown,
    /// 設定に問題がある（503）
    #[error("設定に問題があります: {0}")]
    Config(String),
}

#[async_trait]
pub trait Upstream: Send + Sync {
    /// 必要なら読み込みを開始して完了まで待ち、推論の枠（同時に 1 つ）を確保して返す。
    async fn acquire(&self) -> Result<Lease, UpstreamError>;
    /// 推論中の上流が異常終了したことを知らせる（502 を返した後に呼ぶ）
    fn report_failure(&self, lease: Lease);
}
