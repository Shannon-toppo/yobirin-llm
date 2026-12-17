//! ダミーのエンジンを差して、ModelManager の状態の移り変わりを確かめる。
//! tokio の時間を止めて進める（start_paused）ので、アイドルタイマーも一瞬で試せる。

use async_trait::async_trait;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use yobirin_core::config::{Config, GpuSelector};
use yobirin_core::engine::{Backend, Device, Engine, EngineError, ExitReason, LaunchSpec, RunningInstance};
use yobirin_core::state::{Command, ModelState};
use yobirin_core::upstream::{Upstream, UpstreamError};
use yobirin_manager::{EngineProvider, ModelManager};

// ---------- ダミーのエンジン ----------

#[derive(Default)]
struct FakeEngine {
    starts: AtomicUsize,
    stops: AtomicUsize,
    /// 次の何回の起動で「読み込み中に落ちる」か
    die_while_loading: AtomicUsize,
    ready_delay: Duration,
    supports_sleep: bool,
    instances: Mutex<Vec<Arc<Ctl>>>,
    last_spec: Mutex<Option<LaunchSpec>>,
}

struct Ctl {
    exit: watch::Sender<Option<ExitReason>>,
    sleep: watch::Sender<bool>,
}

impl Ctl {
    fn crash(&self) {
        let _ = self.exit.send(Some(ExitReason::Exited { code: Some(1) }));
    }
    fn set_sleeping(&self, v: bool) {
        let _ = self.sleep.send(v);
    }
    fn alive(&self) -> bool {
        self.exit.borrow().is_none()
    }
}

struct FakeInstance {
    ctl: Arc<Ctl>,
    engine: Arc<FakeEngine>,
    die: bool,
    sleep_enabled: bool,
    url: String,
}

struct Provider(Arc<FakeEngine>);

impl EngineProvider for Provider {
    fn engine(&self, _kind: &str, _c: &Config) -> Result<Arc<dyn Engine>, EngineError> {
        Ok(Arc::new(EngineHandle(self.0.clone())))
    }
}

struct EngineHandle(Arc<FakeEngine>);

#[async_trait]
impl Engine for EngineHandle {
    fn kind(&self) -> &'static str {
        "fake"
    }
    async fn list_devices(&self) -> Result<Vec<Device>, EngineError> {
        let d = |id: &str, name: &str| Device { id: id.into(), name: name.into(), uuid: Some(format!("GPU-{id}")), vram_mib: 8192, backend: Backend::Cuda };
        Ok(vec![d("CUDA0", "RTX 4070 Ti"), d("CUDA1", "RTX 3070")])
    }
    async fn start(&self, spec: &LaunchSpec) -> Result<Box<dyn RunningInstance>, EngineError> {
        let n = self.0.starts.fetch_add(1, Ordering::SeqCst);
        *self.0.last_spec.lock().unwrap() = Some(spec.clone());
        let die = self
            .0
            .die_while_loading
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
            .is_ok();
        let (tx, _) = watch::channel(None);
        let (stx, _) = watch::channel(false);
        let ctl = Arc::new(Ctl { exit: tx, sleep: stx });
        self.0.instances.lock().unwrap().push(ctl.clone());
        let sleep_enabled = self.0.supports_sleep && spec.sleep_idle_secs.is_some();
        Ok(Box::new(FakeInstance { ctl, engine: self.0.clone(), die, sleep_enabled, url: format!("http://fake/{n}") }))
    }
}

#[async_trait]
impl RunningInstance for FakeInstance {
    fn base_url(&self) -> &str {
        &self.url
    }
    async fn wait_ready(&self) -> Result<(), EngineError> {
        tokio::time::sleep(self.engine.ready_delay).await;
        if self.die {
            self.ctl.crash();
            return Err(EngineError::ExitedWhileLoading { code: Some(1) });
        }
        Ok(())
    }
    async fn wait_exit(&self) -> ExitReason {
        let mut rx = self.ctl.exit.subscribe();
        loop {
            if let Some(r) = rx.borrow_and_update().clone() {
                return r;
            }
            if rx.changed().await.is_err() {
                return ExitReason::Exited { code: None };
            }
        }
    }
    fn supports_sleep(&self) -> bool {
        self.sleep_enabled
    }
    fn is_sleeping(&self) -> bool {
        self.sleep_enabled && *self.ctl.sleep.borrow()
    }
    async fn wait_sleep_change(&self, currently_sleeping: bool) -> Option<bool> {
        if !self.sleep_enabled {
            return None;
        }
        let mut srx = self.ctl.sleep.subscribe();
        let mut erx = self.ctl.exit.subscribe();
        loop {
            if erx.borrow().is_some() {
                return None;
            }
            let cur = *srx.borrow_and_update();
            if cur != currently_sleeping {
                return Some(cur);
            }
            tokio::select! {
                r = srx.changed() => if r.is_err() { return None; },
                _ = erx.changed() => if erx.borrow().is_some() { return None; },
            }
        }
    }
    async fn stop(&self, _grace: Duration) -> Result<(), EngineError> {
        if self.ctl.alive() {
            self.engine.stops.fetch_add(1, Ordering::SeqCst);
            let _ = self.ctl.exit.send(Some(ExitReason::Stopped));
        }
        Ok(())
    }
}

// ---------- 準備 ----------

fn setup(idle: u64, engine: FakeEngine) -> (ModelManager, Arc<FakeEngine>) {
    let mut cfg = Config::initial(Path::new("."));
    cfg.idle_timeout_sec = idle;
    let engine = Arc::new(engine);
    (ModelManager::new(cfg, Arc::new(Provider(engine.clone()))), engine)
}

fn slow() -> FakeEngine {
    FakeEngine { ready_delay: Duration::from_secs(2), ..Default::default() }
}

async fn settle() {
    // 裏のタスクを進める
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
}

// ---------- テスト ----------

#[tokio::test(start_paused = true)]
async fn concurrent_requests_load_only_once() {
    let (m, e) = setup(300, slow());
    let mut handles = Vec::new();
    for _ in 0..3 {
        let m = m.clone();
        handles.push(tokio::spawn(async move {
            let lease = m.acquire().await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await; // 推論
            (lease.base_url.clone(), lease.waited_for_load)
        }));
    }
    let mut results = Vec::new();
    for h in handles {
        results.push(h.await.unwrap());
    }
    assert_eq!(e.starts.load(Ordering::SeqCst), 1, "読み込みは 1 回だけ");
    assert!(results.iter().all(|(u, _)| u == "http://fake/0"));
    assert_eq!(results.iter().filter(|(_, w)| *w > Duration::ZERO).count(), 1, "読み込みを待ったのは最初の 1 件だけ");
    settle().await;
    assert_eq!(m.state(), ModelState::Ready);
}

#[tokio::test(start_paused = true)]
async fn unloads_after_idle_but_never_while_busy() {
    let (m, e) = setup(60, FakeEngine::default());
    let lease = m.acquire().await.unwrap();
    assert_eq!(m.state(), ModelState::Busy);
    tokio::time::sleep(Duration::from_secs(120)).await; // 待ち時間より長く推論しても
    assert_eq!(e.stops.load(Ordering::SeqCst), 0, "推論中には下ろさない");
    drop(lease);
    settle().await;
    assert_eq!(m.state(), ModelState::Ready);

    tokio::time::sleep(Duration::from_secs(59)).await;
    settle().await;
    assert_eq!(e.stops.load(Ordering::SeqCst), 0);
    tokio::time::sleep(Duration::from_secs(2)).await;
    settle().await;
    assert_eq!(e.stops.load(Ordering::SeqCst), 1, "待ち時間が過ぎたら下ろす");
    assert_eq!(m.state(), ModelState::Unloaded);

    // 次の依頼で読み込み直す
    drop(m.acquire().await.unwrap());
    assert_eq!(e.starts.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn new_request_resets_idle_timer() {
    let (m, e) = setup(60, FakeEngine::default());
    drop(m.acquire().await.unwrap());
    tokio::time::sleep(Duration::from_secs(50)).await;
    drop(m.acquire().await.unwrap());
    tokio::time::sleep(Duration::from_secs(50)).await;
    settle().await;
    assert_eq!(e.stops.load(Ordering::SeqCst), 0, "最後の応答から数え直す");
    tokio::time::sleep(Duration::from_secs(11)).await;
    settle().await;
    assert_eq!(e.stops.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn idle_zero_keeps_model_loaded() {
    let (m, e) = setup(0, FakeEngine::default());
    drop(m.acquire().await.unwrap());
    tokio::time::sleep(Duration::from_secs(24 * 3600)).await;
    settle().await;
    assert_eq!(e.stops.load(Ordering::SeqCst), 0);
    assert_eq!(m.state(), ModelState::Ready);
}

#[tokio::test(start_paused = true)]
async fn crash_restarts_on_next_request_then_suspends_after_three() {
    let (m, e) = setup(300, FakeEngine::default());
    for i in 0..2 {
        drop(m.acquire().await.unwrap());
        e.instances.lock().unwrap().last().unwrap().crash();
        settle().await;
        assert_eq!(m.state(), ModelState::Unloaded, "{i} 回目の異常終了の後は未ロード");
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    drop(m.acquire().await.unwrap());
    e.instances.lock().unwrap().last().unwrap().crash();
    settle().await;
    assert!(matches!(m.state(), ModelState::Failed(_)), "60 秒以内に 3 回で停止");
    assert!(matches!(m.acquire().await, Err(UpstreamError::Suspended)));

    m.command(Command::Retry);
    settle().await;
    assert_eq!(m.state(), ModelState::Unloaded);
    drop(m.acquire().await.unwrap());
    assert_eq!(e.starts.load(Ordering::SeqCst), 4);
}

#[tokio::test(start_paused = true)]
async fn crashes_spread_over_time_do_not_suspend() {
    let (m, e) = setup(300, FakeEngine::default());
    for _ in 0..4 {
        drop(m.acquire().await.unwrap());
        e.instances.lock().unwrap().last().unwrap().crash();
        settle().await;
        tokio::time::sleep(Duration::from_secs(40)).await;
    }
    assert_eq!(m.state(), ModelState::Unloaded);
}

#[tokio::test(start_paused = true)]
async fn dying_while_loading_retries_once_then_fails() {
    let e = FakeEngine { die_while_loading: AtomicUsize::new(1), ..Default::default() };
    let (m, e) = setup(300, e);
    drop(m.acquire().await.expect("1 回目に落ちても、やり直しで成功する"));
    assert_eq!(e.starts.load(Ordering::SeqCst), 2);

    let e2 = FakeEngine { die_while_loading: AtomicUsize::new(2), ..Default::default() };
    let (m2, e2) = setup(300, e2);
    assert!(matches!(m2.acquire().await, Err(UpstreamError::LoadFailed(_))));
    assert_eq!(e2.starts.load(Ordering::SeqCst), 2);
    assert!(matches!(m2.state(), ModelState::Failed(_)));
}

#[tokio::test(start_paused = true)]
async fn unload_now_waits_for_inflight_request() {
    let (m, e) = setup(300, FakeEngine::default());
    let lease = m.acquire().await.unwrap();
    m.command(Command::UnloadNow);
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(e.stops.load(Ordering::SeqCst), 0, "推論中は待つ");
    drop(lease);
    settle().await;
    assert_eq!(e.stops.load(Ordering::SeqCst), 1);
    assert_eq!(m.state(), ModelState::Unloaded);
}

#[tokio::test(start_paused = true)]
async fn gpu_change_restarts_after_inflight_and_uses_new_gpu() {
    let (m, e) = setup(300, FakeEngine::default());
    let lease = m.acquire().await.unwrap();
    assert_eq!(e.last_spec.lock().unwrap().as_ref().unwrap().device.as_ref().unwrap().name, "RTX 4070 Ti");

    let mut cfg = (*m.config()).clone();
    cfg.gpu = Some(GpuSelector { name: "RTX 3070".into(), index: 0 });
    m.command(Command::ApplyConfig(Box::new(cfg)));
    settle().await;
    assert_eq!(e.stops.load(Ordering::SeqCst), 0, "推論中は止めない");
    drop(lease);
    settle().await;
    assert_eq!(e.stops.load(Ordering::SeqCst), 1);
    assert_eq!(m.state(), ModelState::Unloaded, "新しい設定での読み込みは次の依頼のとき");

    drop(m.acquire().await.unwrap());
    assert_eq!(e.last_spec.lock().unwrap().as_ref().unwrap().device.as_ref().unwrap().name, "RTX 3070");
}

#[tokio::test(start_paused = true)]
async fn target_change_does_not_restart() {
    let (m, e) = setup(300, FakeEngine::default());
    drop(m.acquire().await.unwrap());
    let mut cfg = (*m.config()).clone();
    cfg.target = yobirin_core::TargetSetting::En;
    m.command(Command::ApplyConfig(Box::new(cfg)));
    settle().await;
    assert_eq!(e.stops.load(Ordering::SeqCst), 0);
    assert_eq!(m.state(), ModelState::Ready);
}

#[tokio::test(start_paused = true)]
async fn missing_gpu_fails_instead_of_using_another() {
    let (m, e) = setup(300, FakeEngine::default());
    let mut cfg = (*m.config()).clone();
    cfg.gpu = Some(GpuSelector { name: "RTX 9090".into(), index: 0 });
    m.command(Command::ApplyConfig(Box::new(cfg)));
    settle().await;
    let err = m.acquire().await.unwrap_err();
    assert!(err.to_string().contains("RTX 9090"), "{err}");
    assert_eq!(e.starts.load(Ordering::SeqCst), 0);
    assert!(matches!(m.state(), ModelState::Failed(_)));
}

#[tokio::test(start_paused = true)]
async fn caller_disconnect_during_load_does_not_leak() {
    let (m, e) = setup(60, slow());
    let m2 = m.clone();
    let h = tokio::spawn(async move { m2.acquire().await.map(|_| ()) });
    tokio::time::sleep(Duration::from_millis(500)).await;
    h.abort(); // 読み込み中に接続が切れた
    tokio::time::sleep(Duration::from_secs(3)).await;
    settle().await;
    assert_eq!(m.state(), ModelState::Ready, "読み込みは最後まで行われ、待機中になる");
    tokio::time::sleep(Duration::from_secs(61)).await;
    settle().await;
    assert_eq!(e.stops.load(Ordering::SeqCst), 1, "誰も使わなければアイドルで下ろされる");
}

#[tokio::test(start_paused = true)]
async fn shutdown_stops_instance_and_rejects_new_requests() {
    let (m, e) = setup(300, FakeEngine::default());
    drop(m.acquire().await.unwrap());
    m.shutdown().await;
    assert_eq!(e.stops.load(Ordering::SeqCst), 1);
    assert!(matches!(m.acquire().await, Err(UpstreamError::ShuttingDown)));
}

#[tokio::test(start_paused = true)]
async fn sleep_on_idle_keeps_process_tracks_sleep_state_and_unload_now_kills_it() {
    let mut cfg = Config::initial(Path::new("."));
    cfg.idle_timeout_sec = 60;
    cfg.sleep_on_idle = true;
    let engine = Arc::new(FakeEngine { supports_sleep: true, ..Default::default() });
    let m = ModelManager::new(cfg, Arc::new(Provider(engine.clone())));

    drop(m.acquire().await.unwrap());
    assert_eq!(engine.last_spec.lock().unwrap().as_ref().unwrap().sleep_idle_secs, Some(60));
    assert_eq!(m.state(), ModelState::Ready);

    // アイドル時間が過ぎても ModelManager 側ではプロセスを止めない
    tokio::time::sleep(Duration::from_secs(120)).await;
    settle().await;
    assert_eq!(engine.stops.load(Ordering::SeqCst), 0);

    // エンジンがスリープに入ったら Sleeping 状態になる
    let ctl = engine.instances.lock().unwrap().last().unwrap().clone();
    ctl.set_sleeping(true);
    settle().await;
    assert_eq!(m.state(), ModelState::Sleeping);

    // スリープ中に依頼が来たら再起動せずに枠を貸し出し、復帰後は Ready に戻る
    let lease = m.acquire().await.unwrap();
    assert_eq!(engine.starts.load(Ordering::SeqCst), 1, "プロセスを再起動しない");
    assert_eq!(m.state(), ModelState::Busy);
    ctl.set_sleeping(false);
    settle().await;
    assert_eq!(m.state(), ModelState::Busy, "推論中は Busy のまま");
    drop(lease);
    settle().await;
    assert_eq!(m.state(), ModelState::Ready);

    // 再度スリープに入ってから「今すぐアンロード」するとプロセスを完全終了する
    ctl.set_sleeping(true);
    settle().await;
    assert_eq!(m.state(), ModelState::Sleeping);
    m.command(Command::UnloadNow);
    settle().await;
    assert_eq!(engine.stops.load(Ordering::SeqCst), 1);
    assert_eq!(m.state(), ModelState::Unloaded);
}

#[tokio::test(start_paused = true)]
async fn sleep_on_idle_falls_back_to_stop_when_engine_does_not_support_sleep() {
    let mut cfg = Config::initial(Path::new("."));
    cfg.idle_timeout_sec = 60;
    cfg.sleep_on_idle = true;
    let engine = Arc::new(FakeEngine { supports_sleep: false, ..Default::default() });
    let m = ModelManager::new(cfg, Arc::new(Provider(engine.clone())));

    drop(m.acquire().await.unwrap());
    tokio::time::sleep(Duration::from_secs(61)).await;
    settle().await;
    assert_eq!(engine.stops.load(Ordering::SeqCst), 1, "非対応エンジンなら従来どおり停止する");
    assert_eq!(m.state(), ModelState::Unloaded);
}
