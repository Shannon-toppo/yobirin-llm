//! UI（トレイ）とコアのあいだで受け渡すもの（SPEC 2.1：UI はチャネルだけでコアとやり取りする）。

use std::sync::Arc;
use yobirin_core::config::{Config, GpuSelector};
use yobirin_core::engine::Device;
use yobirin_core::state::{ModelState, NotifyLevel};

/// UI → コア
#[derive(Debug, Clone)]
pub enum UiCommand {
    SetGpu(Option<GpuSelector>),
    SetIdle(u64),
    UnloadNow,
    /// 異常状態からの再開（プロキシが待ち受けに失敗していれば、それもやり直す）
    Retry,
    Exit,
}

/// コア → UI
#[derive(Debug, Clone)]
pub enum UiUpdate {
    State(ModelState),
    Devices(Vec<Device>),
    Config(Arc<Config>),
    Notify { level: NotifyLevel, title: String, message: String },
    /// プロキシの待ち受けの結果（Ok はポート番号、Err は理由）
    Proxy(Result<u16, String>),
    /// 終了処理が終わった
    Exited,
}

/// UI のスレッドを起こす手段（トレイのウィンドウに独自メッセージを送る）。
#[derive(Clone)]
pub struct Waker(Arc<dyn Fn() + Send + Sync>);

impl Waker {
    pub fn new(f: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }
    pub fn wake(&self) {
        (self.0)()
    }
}

/// コアから UI へ送る口。送るたびに UI を起こす。
#[derive(Clone)]
pub struct UiSink {
    tx: std::sync::mpsc::Sender<UiUpdate>,
    waker: Waker,
}

impl UiSink {
    pub fn new(tx: std::sync::mpsc::Sender<UiUpdate>, waker: Waker) -> Self {
        Self { tx, waker }
    }
    pub fn send(&self, u: UiUpdate) {
        if self.tx.send(u).is_ok() {
            self.waker.wake();
        }
    }
    pub fn notify(&self, level: NotifyLevel, title: &str, message: impl Into<String>) {
        self.send(UiUpdate::Notify { level, title: title.into(), message: message.into() });
    }
}
