//! コア（ModelManager とプロキシ）を、UI とは別のスレッドの tokio ランタイムで動かす。
//!
//! - UI からの `UiCommand` を処理する
//! - ModelManager のイベントを `UiUpdate` にして UI へ送る
//! - config.toml の変更を監視して読み込み直す（SPEC 3.8）
//! - プロキシのポートが変わったら、プロキシだけを起動し直す

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::{mpsc, oneshot};
use yobirin_core::config::Config;
use yobirin_core::state::{Command, Event, NotifyLevel};
use yobirin_manager::ModelManager;
use yobirin_platform::Job;

use crate::engines::Engines;
use crate::ui::{UiCommand, UiSink, UiUpdate};

/// コアのスレッドを起動する。戻り値は UI からコマンドを送る口。
pub fn spawn(config_path: PathBuf, cfg: Config, log_dir: PathBuf, ui: UiSink) -> mpsc::UnboundedSender<UiCommand> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::Builder::new()
        .name("core".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("tokio runtime");
            rt.block_on(core_main(config_path, cfg, log_dir, ui, rx));
        })
        .expect("core thread");
    tx
}

async fn core_main(config_path: PathBuf, cfg: Config, log_dir: PathBuf, ui: UiSink, mut rx: mpsc::UnboundedReceiver<UiCommand>) {
    let job = match Job::new_kill_on_close() {
        Ok(j) => Arc::new(j),
        Err(e) => {
            // ジョブが無いと、アプリが落ちたときに llama-server が取り残される。起動しない。
            tracing::error!(error = %e, "ジョブオブジェクトを作れません");
            ui.notify(NotifyLevel::Error, "yobirin-llm を開始できません", format!("ジョブオブジェクトを作れません: {e}"));
            ui.send(UiUpdate::Exited);
            return;
        }
    };
    let engines = Arc::new(Engines { log_dir, job });
    let m = ModelManager::new(cfg.clone(), engines);
    ui.send(UiUpdate::Config(Arc::new(cfg.clone())));

    // ModelManager のイベントを UI へ
    {
        let mut ev = m.subscribe();
        let ui = ui.clone();
        tokio::spawn(async move {
            loop {
                match ev.recv().await {
                    Ok(Event::StateChanged(s)) => ui.send(UiUpdate::State(s)),
                    Ok(Event::DevicesChanged(d)) => ui.send(UiUpdate::Devices(d)),
                    Ok(Event::Notify { level, title, message }) => ui.send(UiUpdate::Notify { level, title, message }),
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        });
    }
    // GPU の一覧を先に取っておく（メニューに出すため）
    {
        let (m, ui) = (m.clone(), ui.clone());
        tokio::spawn(async move {
            if let Err(e) = m.devices(false).await {
                ui.notify(NotifyLevel::Warning, "yobirin-llm：GPU の一覧を取れません", e.to_string());
            }
        });
    }

    let mut proxy = Proxy::default();
    proxy.start(&m, cfg.port, &ui).await;

    let mut known = mtime(&config_path);
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { break };
                tracing::info!(?cmd, "メニューの操作");
                match cmd {
                    UiCommand::SetGpu(g) => {
                        let mut c = (*m.config()).clone();
                        c.gpu = g;
                        save_and_apply(&m, &mut proxy, c, &config_path, &mut known, &ui).await;
                    }
                    UiCommand::SetIdle(secs) => {
                        let mut c = (*m.config()).clone();
                        c.idle_timeout_sec = secs;
                        save_and_apply(&m, &mut proxy, c, &config_path, &mut known, &ui).await;
                    }
                    UiCommand::UnloadNow => m.command(Command::UnloadNow),
                    UiCommand::Retry => {
                        m.command(Command::Retry);
                        if proxy.failed() {
                            proxy.start(&m, m.config().port, &ui).await;
                        }
                    }
                    UiCommand::Exit => break,
                }
            }
            _ = tick.tick() => {
                let now = mtime(&config_path);
                if now.is_some() && now != known {
                    known = now;
                    match Config::load(&config_path) {
                        Ok(c) if c != *m.config() => {
                            tracing::info!("config.toml の変更を読み込みました");
                            apply(&m, &mut proxy, c, &ui).await;
                        }
                        Ok(_) => {}
                        Err(e) => {
                            tracing::error!(error = %e, "config.toml を読めません。それまでの設定を使い続けます");
                            ui.notify(NotifyLevel::Error, "yobirin-llm：設定ファイルを読めません", format!("{e}\nそれまでの設定を使い続けます。"));
                        }
                    }
                }
            }
        }
    }

    tracing::info!("終了処理を始めます");
    proxy.stop().await;
    m.shutdown().await;
    tracing::info!("終了処理が終わりました");
    ui.send(UiUpdate::Exited);
}

async fn save_and_apply(m: &ModelManager, proxy: &mut Proxy, c: Config, path: &Path, known: &mut Option<SystemTime>, ui: &UiSink) {
    if let Err(e) = c.save(path) {
        tracing::error!(error = %e, "設定を保存できません");
        ui.notify(NotifyLevel::Error, "yobirin-llm：設定を保存できません", e.to_string());
    }
    *known = mtime(path);
    apply(m, proxy, c, ui).await;
}

async fn apply(m: &ModelManager, proxy: &mut Proxy, c: Config, ui: &UiSink) {
    let port_changed = m.config().port != c.port;
    m.command(Command::ApplyConfig(Box::new(c.clone())));
    if port_changed || proxy.failed() {
        proxy.stop().await;
        proxy.start(m, c.port, ui).await;
    }
    ui.send(UiUpdate::Config(Arc::new(c)));
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// プロキシの起動・停止。
#[derive(Default)]
struct Proxy {
    stop_tx: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
    failed: bool,
}

impl Proxy {
    fn failed(&self) -> bool {
        self.failed
    }

    async fn start(&mut self, m: &ModelManager, port: u16, ui: &UiSink) {
        match yobirin_proxy::bind(port).await {
            Ok(listener) => {
                let (mc, ms) = (m.clone(), m.clone());
                let deps = yobirin_proxy::ProxyDeps {
                    upstream: Arc::new(m.clone()),
                    config: Arc::new(move || mc.config()),
                    state: Arc::new(move || ms.state()),
                };
                let (tx, rx) = oneshot::channel::<()>();
                self.task = Some(tokio::spawn(yobirin_proxy::serve(listener, deps, async move {
                    let _ = rx.await;
                })));
                self.stop_tx = Some(tx);
                self.failed = false;
                tracing::info!(port, "プロキシの受け付けを始めました");
                ui.send(UiUpdate::Proxy(Ok(port)));
            }
            Err(e) => {
                self.failed = true;
                let msg = format!("127.0.0.1:{port} で待ち受けられません。別のプログラムが使っている可能性があります（{e}）。設定でポートを変えてください。");
                tracing::error!(port, error = %e, "プロキシを開始できません");
                ui.send(UiUpdate::Proxy(Err(msg.clone())));
                ui.notify(NotifyLevel::Error, "yobirin-llm：ポートを使えません", msg);
            }
        }
    }

    async fn stop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(3), t).await;
        }
    }
}
