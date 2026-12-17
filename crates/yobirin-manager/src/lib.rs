//! ModelManager（SPEC 3.4）。
//!
//! - 推論の枠は 1 つ（FIFO のセマフォ）。依頼は届いた順に枠を待つ。
//! - 枠を取った依頼が、未ロードなら読み込みを行う。後ろで待つ依頼は、枠が空いたときには
//!   読み込み済みなので、読み込みは 1 回だけになる。
//! - 読み込みは別タスクで行うので、待っている側（HTTP 接続）が切れても中断されない。
//! - 最後の Lease が返ってから `idle_timeout_sec` が過ぎたら、インスタンスを止める。
//! - 「今すぐアンロード」「設定変更による再起動」も枠を取ってから行うので、
//!   それより前に届いていた依頼を処理し終えてから実行される。
//!
//! エンジンの実体は知らない（`EngineProvider` 経由で `Engine` trait だけを使う）。

use async_trait::async_trait;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, watch, OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;
use yobirin_core::config::{Config, GpuSelector, ModelDef};
use yobirin_core::engine::{Device, Engine, EngineError, ExitReason, LaunchSpec, RunningInstance};
use yobirin_core::state::{Command, Event, ModelState, NotifyLevel};
use yobirin_core::upstream::{Lease, Upstream, UpstreamError};

/// 異常終了がこの回数・この時間内に続いたら Failed にする。
const CRASH_LIMIT: usize = 3;
const CRASH_WINDOW: Duration = Duration::from_secs(60);
/// 停止を待つ時間。
const STOP_GRACE: Duration = Duration::from_secs(5);
/// 終了時に、推論中の依頼を待つ時間。
const SHUTDOWN_WAIT: Duration = Duration::from_secs(5);

/// 設定の `engine` の名前から、エンジンを作る。
pub trait EngineProvider: Send + Sync {
    fn engine(&self, kind: &str, config: &Config) -> Result<Arc<dyn Engine>, EngineError>;
}

#[derive(Clone)]
pub struct ModelManager {
    inner: Arc<Inner>,
}

struct Inner {
    provider: Arc<dyn EngineProvider>,
    slot: Arc<Semaphore>,
    st: Mutex<St>,
    state_tx: watch::Sender<ModelState>,
    events: broadcast::Sender<Event>,
}

struct St {
    config: Arc<Config>,
    phase: Phase,
    /// アイドルタイマーの世代。依頼・設定変更のたびに増やし、古いタイマーを無効にする。
    idle_gen: u64,
    crashes: VecDeque<Instant>,
    devices: Option<Vec<Device>>,
    shutting_down: bool,
    next_id: u64,
}

enum Phase {
    Unloaded,
    Ready(Loaded),
    /// 理由は ModelState::Failed の側に持つ
    Failed,
}

#[derive(Clone)]
struct Loaded {
    id: u64,
    inst: Arc<dyn RunningInstance>,
    model: Arc<ModelDef>,
    /// アイドル時のスリープ（VRAM 解放・プロセス維持）をエンジン側が管理しているか
    sleep_managed: bool,
}

impl ModelManager {
    pub fn new(config: Config, provider: Arc<dyn EngineProvider>) -> Self {
        let (state_tx, _) = watch::channel(ModelState::Unloaded);
        let (events, _) = broadcast::channel(64);
        Self {
            inner: Arc::new(Inner {
                provider,
                slot: Arc::new(Semaphore::new(1)),
                st: Mutex::new(St {
                    config: Arc::new(config),
                    phase: Phase::Unloaded,
                    idle_gen: 0,
                    crashes: VecDeque::new(),
                    devices: None,
                    shutting_down: false,
                    next_id: 1,
                }),
                state_tx,
                events,
            }),
        }
    }

    pub fn state(&self) -> ModelState {
        self.inner.state_tx.borrow().clone()
    }

    pub fn watch_state(&self) -> watch::Receiver<ModelState> {
        self.inner.state_tx.subscribe()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    pub fn config(&self) -> Arc<Config> {
        self.inner.st.lock().unwrap().config.clone()
    }

    /// デバイスの一覧（キャッシュ。`refresh` で取り直す）。
    pub async fn devices(&self, refresh: bool) -> Result<Vec<Device>, EngineError> {
        self.inner.devices(refresh).await
    }

    /// UI などからのコマンドを受け付ける（すぐに戻り、処理は裏で行う）。
    pub fn command(&self, cmd: Command) {
        let inner = self.inner.clone();
        match cmd {
            Command::UnloadNow => {
                tokio::spawn(async move {
                    if let Ok(_permit) = inner.slot.clone().acquire_owned().await {
                        inner.unload("今すぐアンロード").await;
                    }
                });
            }
            Command::Retry => inner.retry(),
            Command::ApplyConfig(cfg) => inner.apply_config(*cfg),
            Command::Shutdown => {
                tokio::spawn(async move { inner.shutdown().await });
            }
        }
    }

    /// 終了処理を行い、終わるまで待つ。
    pub async fn shutdown(&self) {
        self.inner.shutdown().await;
    }
}

#[async_trait]
impl Upstream for ModelManager {
    async fn acquire(&self) -> Result<Lease, UpstreamError> {
        // 呼び出し側（HTTP 接続）が途中で切れても、読み込みを中断しないように別タスクで行う。
        // 受け取り手がいなくなった Lease はタスクの終わりで drop され、枠が返る。
        let inner = self.inner.clone();
        tokio::spawn(acquire_inner(inner))
            .await
            .unwrap_or_else(|e| Err(UpstreamError::LoadFailed(format!("内部エラー: {e}"))))
    }

    fn report_failure(&self, lease: Lease) {
        tracing::warn!(model = %lease.model.id, "推論中に上流との通信が失敗しました");
        // 異常終了そのものは、インスタンスの監視タスクが検知して状態を変える。
        drop(lease);
    }
}

async fn acquire_inner(inner: Arc<Inner>) -> Result<Lease, UpstreamError> {
    let permit = inner.slot.clone().acquire_owned().await.map_err(|_| UpstreamError::ShuttingDown)?;

    let ready = {
        let st = inner.st.lock().unwrap();
        if st.shutting_down {
            return Err(UpstreamError::ShuttingDown);
        }
        match &st.phase {
            Phase::Ready(l) => Some(l.clone()),
            Phase::Failed => return Err(UpstreamError::Suspended),
            Phase::Unloaded => None,
        }
    };

    let t0 = Instant::now();
    let (loaded, waited) = match ready {
        Some(l) => (l, Duration::ZERO),
        None => (inner.load().await?, t0.elapsed()),
    };

    {
        let mut st = inner.st.lock().unwrap();
        st.idle_gen += 1; // 動いているアイドルタイマーを無効にする
    }
    inner.set_state(ModelState::Busy);

    Ok(Lease {
        base_url: loaded.inst.base_url().to_string(),
        model: loaded.model.clone(),
        waited_for_load: waited,
        guard: Box::new(SlotGuard { inner: inner.clone(), inst_id: loaded.id, _permit: permit }),
    })
}

/// Lease が持つガード。drop で「待機中」に戻し、アイドルタイマーを始める。
struct SlotGuard {
    inner: Arc<Inner>,
    inst_id: u64,
    _permit: OwnedSemaphorePermit,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let mut st = self.inner.st.lock().unwrap();
        if let Phase::Ready(l) = &st.phase && l.id == self.inst_id {
            let next = if l.sleep_managed && l.inst.is_sleeping() {
                ModelState::Sleeping
            } else {
                ModelState::Ready
            };
            self.inner.set_state(next);
            self.inner.schedule_idle(&mut st);
        }
        // 枠（_permit）はこの後に返る
    }
}

impl Inner {
    fn set_state(&self, s: ModelState) {
        let changed = self.state_tx.send_if_modified(|cur| {
            if *cur != s {
                *cur = s.clone();
                true
            } else {
                false
            }
        });
        if changed {
            tracing::info!(state = ?s, "状態");
            let _ = self.events.send(Event::StateChanged(s));
        }
    }

    fn notify(&self, level: NotifyLevel, title: &str, message: impl Into<String>) {
        let _ = self.events.send(Event::Notify { level, title: title.into(), message: message.into() });
    }

    fn fail(&self, reason: String) -> UpstreamError {
        tracing::error!(%reason, "異常状態にします");
        self.st.lock().unwrap().phase = Phase::Failed;
        self.set_state(ModelState::Failed(reason.clone()));
        self.notify(NotifyLevel::Error, "yobirin-llm：モデルを読み込めません", reason.clone());
        UpstreamError::LoadFailed(reason)
    }

    async fn devices(&self, refresh: bool) -> Result<Vec<Device>, EngineError> {
        let cfg = {
            let st = self.st.lock().unwrap();
            if !refresh && let Some(d) = &st.devices {
                return Ok(d.clone());
            }
            st.config.clone()
        };
        let kind = cfg.active_model().map(|m| m.engine.clone()).unwrap_or_else(|| "llamacpp".into());
        let list = self.provider.engine(&kind, &cfg)?.list_devices().await?;
        self.st.lock().unwrap().devices = Some(list.clone());
        let _ = self.events.send(Event::DevicesChanged(list.clone()));
        Ok(list)
    }

    /// 読み込む。呼び出し側は枠を持っていること。
    async fn load(self: &Arc<Self>) -> Result<Loaded, UpstreamError> {
        self.set_state(ModelState::Loading);
        let cfg = self.st.lock().unwrap().config.clone();
        let Some(model) = cfg.active_model().cloned() else {
            return Err(self.fail(format!("使うモデル「{}」が設定にありません", cfg.active_model)));
        };
        let engine = match self.provider.engine(&model.engine, &cfg) {
            Ok(e) => e,
            Err(e) => return Err(self.fail(e.to_string())),
        };
        let devices = match self.devices(false).await {
            Ok(d) => d,
            Err(e) => return Err(self.fail(format!("GPU の一覧を取れません: {e}"))),
        };
        let device = match resolve_device(cfg.gpu.as_ref(), &devices) {
            Ok(d) => d,
            Err(e) => return Err(self.fail(e)),
        };
        let sleep_idle_secs = (cfg.sleep_on_idle && cfg.idle_timeout_sec > 0).then_some(cfg.idle_timeout_sec);
        let spec = LaunchSpec {
            model_path: model.path.clone().into(),
            ctx_size: model.ctx_size,
            device,
            extra_args: model.extra_args.clone(),
            load_timeout: Duration::from_secs(cfg.load_timeout_sec.max(1)),
            sleep_idle_secs,
        };

        // 読み込み中に落ちたら 1 回だけやり直す（空きポートを他に取られた場合など）
        let mut last_err = String::new();
        for attempt in 0..2 {
            let inst: Arc<dyn RunningInstance> = match engine.start(&spec).await {
                Ok(i) => Arc::from(i),
                Err(e) => return Err(self.fail(e.to_string())),
            };
            match inst.wait_ready().await {
                Ok(()) => {
                    let sleep_managed = sleep_idle_secs.is_some() && inst.supports_sleep();
                    let loaded = {
                        let mut st = self.st.lock().unwrap();
                        let id = st.next_id;
                        st.next_id += 1;
                        let l = Loaded { id, inst: inst.clone(), model: Arc::new(model.clone()), sleep_managed };
                        st.phase = Phase::Ready(l.clone());
                        l
                    };
                    self.watch_exit(loaded.clone());
                    if sleep_managed {
                        self.watch_sleep(loaded.clone());
                    }
                    self.set_state(ModelState::Ready);
                    return Ok(loaded);
                }
                Err(e) => {
                    let _ = inst.stop(STOP_GRACE).await;
                    last_err = e.to_string();
                    let retryable = matches!(e, EngineError::ExitedWhileLoading { .. });
                    if retryable && attempt == 0 {
                        tracing::warn!(error = %e, "読み込み中に終了しました。もう一度起動します");
                        continue;
                    }
                    break;
                }
            }
        }
        Err(self.fail(last_err))
    }

    /// インスタンスの異常終了を監視する。
    fn watch_exit(self: &Arc<Self>, loaded: Loaded) {
        let inner = self.clone();
        tokio::spawn(async move {
            let reason = loaded.inst.wait_exit().await;
            if reason == ExitReason::Stopped {
                return;
            }
            let mut st = inner.st.lock().unwrap();
            if !matches!(&st.phase, Phase::Ready(l) if l.id == loaded.id) {
                return;
            }
            let now = Instant::now();
            st.crashes.push_back(now);
            while st.crashes.front().is_some_and(|t| now.duration_since(*t) > CRASH_WINDOW) {
                st.crashes.pop_front();
            }
            tracing::warn!(?reason, recent = st.crashes.len(), "推論エンジンが異常終了しました");
            if st.crashes.len() >= CRASH_LIMIT {
                let msg = format!("{} 秒以内に {} 回異常終了したため、自動の再起動を止めました", CRASH_WINDOW.as_secs(), CRASH_LIMIT);
                st.phase = Phase::Failed;
                drop(st);
                inner.set_state(ModelState::Failed(msg.clone()));
                inner.notify(NotifyLevel::Error, "yobirin-llm：停止しました", msg);
            } else {
                st.phase = Phase::Unloaded;
                drop(st);
                inner.set_state(ModelState::Unloaded);
                inner.notify(NotifyLevel::Warning, "yobirin-llm", "推論エンジンが異常終了しました。次の依頼で起動し直します");
            }
        });
    }

    /// インスタンスのスリープ遷移を監視して状態に反映する。
    fn watch_sleep(self: &Arc<Self>, loaded: Loaded) {
        let inner = self.clone();
        tokio::spawn(async move {
            let mut sleeping = loaded.inst.is_sleeping();
            while let Some(next) = loaded.inst.wait_sleep_change(sleeping).await {
                sleeping = next;
                let st = inner.st.lock().unwrap();
                if !matches!(&st.phase, Phase::Ready(l) if l.id == loaded.id) {
                    return;
                }
                if inner.slot.available_permits() > 0 {
                    let state = if sleeping { ModelState::Sleeping } else { ModelState::Ready };
                    drop(st);
                    inner.set_state(state);
                }
            }
        });
    }

    /// アイドルタイマーを（設定し直して）始める。st のロックを持って呼ぶ。
    fn schedule_idle(self: &Arc<Self>, st: &mut St) {
        st.idle_gen += 1;
        let secs = st.config.idle_timeout_sec;
        if secs == 0 || !matches!(&st.phase, Phase::Ready(l) if !l.sleep_managed) {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let generation = st.idle_gen;
        let inner = self.clone();
        rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(secs)).await;
            if inner.st.lock().unwrap().idle_gen != generation {
                return;
            }
            // 推論中・待ち行列があるなら何もしない（その Lease が返るときに設定し直される）
            let Ok(_permit) = inner.slot.clone().try_acquire_owned() else { return };
            if inner.st.lock().unwrap().idle_gen != generation {
                return;
            }
            inner.unload("アイドル").await;
        });
    }

    /// インスタンスを止めて未ロードにする。呼び出し側は枠を持っていること。
    async fn unload(&self, why: &str) {
        let loaded = {
            let mut st = self.st.lock().unwrap();
            st.idle_gen += 1;
            match std::mem::replace(&mut st.phase, Phase::Unloaded) {
                Phase::Ready(l) => Some(l),
                other => {
                    st.phase = other; // Failed / Unloaded はそのまま
                    None
                }
            }
        };
        if let Some(l) = loaded {
            tracing::info!(why, model = %l.model.id, "アンロードします");
            if let Err(e) = l.inst.stop(STOP_GRACE).await {
                tracing::error!(error = %e, "停止できませんでした");
            }
            self.set_state(ModelState::Unloaded);
        }
    }

    fn retry(&self) {
        let mut st = self.st.lock().unwrap();
        if matches!(st.phase, Phase::Failed) {
            st.phase = Phase::Unloaded;
            st.crashes.clear();
            st.devices = None;
            drop(st);
            self.set_state(ModelState::Unloaded);
        }
    }

    fn apply_config(self: &Arc<Self>, new: Config) {
        let mut st = self.st.lock().unwrap();
        let change = st.config.diff(&new);
        let exe_changed = st.config.llama_server_path != new.llama_server_path;
        st.config = Arc::new(new);
        tracing::info!(?change, "設定を反映します");
        if exe_changed {
            st.devices = None;
        }
        if change.restart_engine {
            if matches!(st.phase, Phase::Failed) {
                st.phase = Phase::Unloaded;
                st.crashes.clear();
                drop(st);
                self.set_state(ModelState::Unloaded);
            } else {
                drop(st);
                let inner = self.clone();
                tokio::spawn(async move {
                    if let Ok(_permit) = inner.slot.clone().acquire_owned().await {
                        inner.unload("設定の変更").await;
                    }
                });
            }
        } else if change.idle_timeout {
            // 推論中でなければタイマーを設定し直す（推論中なら Lease が返るときに設定される）
            if self.slot.available_permits() > 0 {
                self.schedule_idle(&mut st);
            } else {
                st.idle_gen += 1;
            }
        }
    }

    async fn shutdown(&self) {
        self.st.lock().unwrap().shutting_down = true;
        let permit = tokio::time::timeout(SHUTDOWN_WAIT, self.slot.clone().acquire_owned()).await;
        if permit.is_err() {
            tracing::warn!("推論中の依頼が終わらないまま終了します");
        }
        // 枠を取れなかった場合でも止める
        let loaded = {
            let mut st = self.st.lock().unwrap();
            match std::mem::replace(&mut st.phase, Phase::Unloaded) {
                Phase::Ready(l) => Some(l),
                _ => None,
            }
        };
        if let Some(l) = loaded {
            let _ = l.inst.stop(STOP_GRACE).await;
        }
        self.slot.close();
        self.set_state(ModelState::Unloaded);
        let _ = self.events.send(Event::ShutdownComplete);
    }
}

/// 保存した GPU の選択を、デバイスの一覧から引く。見つからなければエラー（勝手に別の GPU を使わない）。
pub fn resolve_device(sel: Option<&GpuSelector>, devices: &[Device]) -> Result<Option<Device>, String> {
    match sel {
        None => Ok(devices.first().cloned()),
        Some(s) => devices
            .iter()
            .filter(|d| d.name == s.name)
            .nth(s.index as usize)
            .cloned()
            .map(Some)
            .ok_or_else(|| format!("設定した GPU「{}」が見つかりません", s.name)),
    }
}
