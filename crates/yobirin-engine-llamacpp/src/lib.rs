//! `Engine` trait の llama.cpp 実装（SPEC 3.5）。
//!
//! llama.cpp 固有のこと（起動引数、`--list-devices`、`/health`、GPU を絞る環境変数）は
//! すべてこの crate に閉じ込める。

pub mod devices;

use async_trait::async_trait;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{oneshot, watch};
use yobirin_core::engine::{Backend, Device, Engine, EngineError, ExitReason, LaunchSpec, RunningInstance};
use yobirin_platform::{free_local_port, hidden_command, Job};

const EXE_NAME: &str = "llama-server.exe";

/// `llama-server --help` から判別した対応フラグ。実行ファイルのパス＋更新日時ごとにキャッシュする。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServerCapabilities {
    pub fit: bool,
    pub load_mode: bool,
    pub no_mmap: bool,
    pub no_warmup: bool,
    pub cache_ram: bool,
    pub ctx_checkpoints: bool,
    pub no_ui: bool,
    pub no_webui: bool,
    pub threads_http: bool,
    pub split_mode: bool,
    pub no_mmproj_auto: bool,
    pub sleep_idle_seconds: bool,
}

impl ServerCapabilities {
    /// `--help` の出力から対応フラグを読み取る。
    pub fn from_help(help: &str) -> Self {
        let mut caps = Self::default();
        for tok in help.split(|c: char| c.is_whitespace() || c == ',') {
            match tok {
                "--fit" => caps.fit = true,
                "--load-mode" => caps.load_mode = true,
                "--no-mmap" => caps.no_mmap = true,
                "--no-warmup" => caps.no_warmup = true,
                "--cache-ram" => caps.cache_ram = true,
                "--ctx-checkpoints" => caps.ctx_checkpoints = true,
                "--no-ui" => caps.no_ui = true,
                "--no-webui" => caps.no_webui = true,
                "--threads-http" => caps.threads_http = true,
                "--split-mode" => caps.split_mode = true,
                "--no-mmproj-auto" => caps.no_mmproj_auto = true,
                "--sleep-idle-seconds" => caps.sleep_idle_seconds = true,
                _ => {}
            }
        }
        caps
    }
}

type CapsKey = (PathBuf, Option<SystemTime>);

fn caps_cache() -> &'static Mutex<HashMap<CapsKey, ServerCapabilities>> {
    static CACHE: OnceLock<Mutex<HashMap<CapsKey, ServerCapabilities>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

pub struct LlamaCppEngine {
    exe: PathBuf,
    log_dir: PathBuf,
    job: Arc<Job>,
}

impl LlamaCppEngine {
    /// `exe_setting` は設定の `llama_server_path`（空なら PATH から探す）。
    pub fn new(exe_setting: &str, log_dir: PathBuf, job: Arc<Job>) -> Result<Self, EngineError> {
        Ok(Self { exe: resolve_exe(exe_setting)?, log_dir, job })
    }

    pub fn exe(&self) -> &Path {
        &self.exe
    }

    fn log_file(&self) -> std::io::Result<std::fs::File> {
        std::fs::create_dir_all(&self.log_dir)?;
        let name = format!("llama-server-{}.log", chrono::Local::now().format("%Y%m%d"));
        std::fs::OpenOptions::new().create(true).append(true).open(self.log_dir.join(name))
    }

    async fn capabilities(&self) -> ServerCapabilities {
        let key = (self.exe.clone(), file_mtime(&self.exe));
        if let Some(c) = caps_cache().lock().unwrap().get(&key).copied() {
            return c;
        }
        let mut cmd = hidden_command(&self.exe);
        cmd.arg("--help").stdin(Stdio::null());
        let caps = match tokio::time::timeout(Duration::from_secs(10), cmd.output()).await {
            Ok(Ok(out)) => {
                let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
                ServerCapabilities::from_help(&text)
            }
            other => {
                tracing::warn!(exe = %self.exe.display(), "llama-server --help を読めませんでした: {other:?}");
                ServerCapabilities::default()
            }
        };
        tracing::debug!(exe = %self.exe.display(), ?caps, "llama-server の対応フラグ");
        caps_cache().lock().unwrap().insert(key, caps);
        caps
    }
}

/// 実行ファイルを決める。設定が空なら PATH から探す。
pub fn resolve_exe(setting: &str) -> Result<PathBuf, EngineError> {
    let s = setting.trim().trim_matches('"');
    if !s.is_empty() {
        let p = PathBuf::from(s);
        return if p.is_file() { Ok(p) } else { Err(EngineError::ExecutableNotFound(s.to_string())) };
    }
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .map(|dir| dir.join(EXE_NAME))
        .find(|p| p.is_file())
        .ok_or_else(|| EngineError::ExecutableNotFound(format!("{EXE_NAME}（PATH 上に見つかりません）")))
}

/// 起動引数と環境変数の組。
pub type LaunchArgs = (Vec<String>, Vec<(String, String)>);

/// 起動引数と環境変数を組み立てる（後方互換・テスト用：最適化フラグなし）。
pub fn build_launch(spec: &LaunchSpec, port: u16) -> Result<LaunchArgs, EngineError> {
    build_launch_with_caps(spec, port, ServerCapabilities::default()).map(|(a, _)| a)
}

/// 対応フラグを踏まえて起動引数と環境変数を組み立てる。
/// 戻り値の 2 つ目は「`--sleep-idle-seconds` を有効にして起動するか」。
pub fn build_launch_with_caps(spec: &LaunchSpec, port: u16, caps: ServerCapabilities) -> Result<(LaunchArgs, bool), EngineError> {
    let mut args: Vec<String> = vec![
        "-m".into(),
        spec.model_path.to_string_lossy().into_owned(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        port.to_string(),
        "-c".into(),
        spec.ctx_size.to_string(),
        "-np".into(),
        "1".into(),
        "-ngl".into(),
        "999".into(),
    ];
    let mut env = Vec::new();
    if let Some(d) = &spec.device {
        match d.backend {
            Backend::Cuda => {
                let uuid = d.uuid.as_ref().ok_or_else(|| {
                    EngineError::DeviceNotFound(format!("{} の UUID が分かりません（nvidia-smi が必要です）", d.name))
                })?;
                // CUDA から 1 枚だけ見せると、llama-server からは CUDA0 に見える。
                env.push(("CUDA_DEVICE_ORDER".into(), "PCI_BUS_ID".into()));
                env.push(("CUDA_VISIBLE_DEVICES".into(), uuid.clone()));
                // CUDA から隠した GPU を Vulkan 経由で拾わないための保険（段階 0 で Ollama がそうなった）
                env.push(("GGML_VK_VISIBLE_DEVICES".into(), "-1".into()));
                args.extend(["--device".into(), "CUDA0".into()]);
            }
            Backend::Vulkan => {
                let idx = d.id.trim_start_matches("Vulkan");
                env.push(("GGML_VK_VISIBLE_DEVICES".into(), idx.to_string()));
                args.extend(["--device".into(), "Vulkan0".into()]);
            }
            Backend::Other => args.extend(["--device".into(), d.id.clone()]),
        }
    }

    let extra = &spec.extra_args;
    // 起動〜最初のトークン出力までの高速化オプション（利用者が extra_args で明示していればそちらを優先する）
    if caps.fit && !has_any_flag(extra, &["-fit", "--fit"]) {
        args.extend(["-fit".into(), "off".into()]);
    }
    if !has_any_flag(extra, &["-lm", "--load-mode", "--mmap", "--no-mmap"]) {
        if caps.load_mode {
            args.extend(["-lm".into(), "none".into()]);
        } else if caps.no_mmap {
            args.push("--no-mmap".into());
        }
    }
    if caps.no_warmup && !has_any_flag(extra, &["--warmup", "--no-warmup"]) {
        args.push("--no-warmup".into());
    }
    if caps.cache_ram && !has_any_flag(extra, &["-cram", "--cache-ram"]) {
        args.extend(["--cache-ram".into(), "0".into()]);
    }
    if caps.ctx_checkpoints && !has_any_flag(extra, &["-ctxcp", "--ctx-checkpoints", "--swa-checkpoints"]) {
        args.extend(["-ctxcp".into(), "0".into()]);
    }
    if !has_any_flag(extra, &["--ui", "--no-ui", "--webui", "--no-webui"]) {
        if caps.no_ui {
            args.push("--no-ui".into());
        } else if caps.no_webui {
            args.push("--no-webui".into());
        }
    }
    if caps.threads_http && !has_any_flag(extra, &["--threads-http"]) {
        args.extend(["--threads-http".into(), "2".into()]);
    }
    if caps.split_mode && spec.device.is_some() && !has_any_flag(extra, &["-sm", "--split-mode"]) {
        args.extend(["-sm".into(), "none".into()]);
    }
    if caps.no_mmproj_auto
        && !has_any_flag(
            extra,
            &["-mm", "--mmproj", "-mmu", "--mmproj-url", "--mmproj-auto", "--no-mmproj", "--no-mmproj-auto"],
        )
    {
        args.push("--no-mmproj-auto".into());
    }

    let mut sleep_enabled = false;
    if let Some(secs) = spec.sleep_idle_secs {
        if has_any_flag(extra, &["--sleep-idle-seconds"]) {
            sleep_enabled = true;
        } else if caps.sleep_idle_seconds {
            args.extend(["--sleep-idle-seconds".into(), secs.to_string()]);
            sleep_enabled = true;
        } else {
            tracing::warn!(exe = %spec.model_path.display(), "llama-server が --sleep-idle-seconds に未対応のため、通常のアンロードを使います");
        }
    }

    args.extend(extra.iter().cloned());
    Ok(((args, env), sleep_enabled))
}

fn has_any_flag(args: &[String], flags: &[&str]) -> bool {
    args.iter().any(|a| {
        flags.iter().any(|f| {
            a == f || a.strip_prefix(f).is_some_and(|rest| rest.starts_with('='))
        })
    })
}

#[async_trait]
impl Engine for LlamaCppEngine {
    fn kind(&self) -> &'static str {
        "llamacpp"
    }

    async fn list_devices(&self) -> Result<Vec<Device>, EngineError> {
        // 初回ロードのオーバーヘッドを無くすため、デバイス取得と並列で --help のキャッシュを温める
        let mut cmd = hidden_command(&self.exe);
        cmd.arg("--list-devices").env("CUDA_DEVICE_ORDER", "PCI_BUS_ID").stdin(Stdio::null());
        let (out_res, _) = tokio::join!(tokio::time::timeout(Duration::from_secs(30), cmd.output()), self.capabilities());
        let out = out_res
            .map_err(|_| EngineError::Other("--list-devices が 30 秒以内に終わりませんでした".into()))?
            .map_err(|e| EngineError::Spawn(e.to_string()))?;
        let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let mut list = devices::parse_list_devices(&text);
        if list.iter().any(|d| d.backend == Backend::Cuda) {
            let mut smi = hidden_command("nvidia-smi");
            smi.args(["--query-gpu=index,name,uuid", "--format=csv,noheader"]).stdin(Stdio::null());
            match tokio::time::timeout(Duration::from_secs(15), smi.output()).await {
                Ok(Ok(o)) => devices::attach_uuids(&mut list, &devices::parse_nvidia_smi(&String::from_utf8_lossy(&o.stdout))),
                other => tracing::warn!("nvidia-smi で UUID を取れませんでした: {other:?}"),
            }
        }
        tracing::info!(exe = %self.exe.display(), devices = ?list.iter().map(|d| (&d.id, &d.name, &d.uuid)).collect::<Vec<_>>(), "デバイスの一覧");
        Ok(list)
    }

    async fn start(&self, spec: &LaunchSpec) -> Result<Box<dyn RunningInstance>, EngineError> {
        if !spec.model_path.is_file() {
            return Err(EngineError::ModelNotFound(spec.model_path.display().to_string()));
        }
        let caps = self.capabilities().await;
        let port = free_local_port().map_err(|e| EngineError::Spawn(format!("空きポートを取れません: {e}")))?;
        let ((args, env), sleep_enabled) = build_launch_with_caps(spec, port, caps)?;

        let mut log = self.log_file().map_err(|e| EngineError::Spawn(format!("ログファイルを開けません: {e}")))?;
        let _ = writeln!(
            log,
            "\n===== {} 起動: {} {} | env: {:?}",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            self.exe.display(),
            args.join(" "),
            env
        );
        let log = Arc::new(Mutex::new(log));

        let mut cmd = hidden_command(&self.exe);
        cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        // 親（アプリ）の環境に GPU 関係の変数が残っていても影響しないように、毎回明示的に上書き・削除する
        for k in ["CUDA_VISIBLE_DEVICES", "CUDA_DEVICE_ORDER", "GGML_VK_VISIBLE_DEVICES"] {
            cmd.env_remove(k);
        }
        cmd.envs(env.iter().map(|(k, v)| (k, v)));

        let mut child = cmd.spawn().map_err(|e| EngineError::Spawn(format!("{}: {e}", self.exe.display())))?;
        if let Err(e) = self.job.assign(&child) {
            // ジョブに入れられないと、アプリが落ちたときに取り残される。起動を取りやめる。
            drop(child); // kill_on_drop
            return Err(EngineError::Spawn(format!("ジョブオブジェクトに入れられません: {e}")));
        }
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        tracing::info!(pid, port, sleep_enabled, "llama-server を起動しました");
        Ok(Box::new(LlamaInstance::spawn(child, stdout, stderr, log, port, pid, spec.load_timeout, sleep_enabled)))
    }
}

/// 起動中の llama-server。
struct LlamaInstance {
    base_url: String,
    port: u16,
    pid: Option<u32>,
    load_timeout: Duration,
    sleep_enabled: bool,
    exit_rx: watch::Receiver<Option<ExitReason>>,
    ready_hint_rx: watch::Receiver<bool>,
    sleep_rx: watch::Receiver<bool>,
    kill_tx: Mutex<Option<oneshot::Sender<()>>>,
}

impl LlamaInstance {
    #[allow(clippy::too_many_arguments)]
    fn spawn(
        mut child: tokio::process::Child,
        stdout: Option<tokio::process::ChildStdout>,
        stderr: Option<tokio::process::ChildStderr>,
        log: Arc<Mutex<std::fs::File>>,
        port: u16,
        pid: Option<u32>,
        load_timeout: Duration,
        sleep_enabled: bool,
    ) -> Self {
        let (exit_tx, exit_rx) = watch::channel(None);
        let (ready_hint_tx, ready_hint_rx) = watch::channel(false);
        let (sleep_tx, sleep_rx) = watch::channel(false);
        let (kill_tx, kill_rx) = oneshot::channel::<()>();

        if let Some(out) = stdout {
            tokio::spawn(pump_log(out, log.clone(), ready_hint_tx.clone(), sleep_tx.clone()));
        }
        if let Some(err) = stderr {
            tokio::spawn(pump_log(err, log, ready_hint_tx, sleep_tx));
        }

        tokio::spawn(async move {
            let reason = tokio::select! {
                st = child.wait() => ExitReason::Exited { code: st.ok().and_then(|s| s.code()) },
                _ = kill_rx => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    ExitReason::Stopped
                }
            };
            tracing::info!(pid, ?reason, "llama-server が終了しました");
            let _ = exit_tx.send(Some(reason));
        });
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            port,
            pid,
            load_timeout,
            sleep_enabled,
            exit_rx,
            ready_hint_rx,
            sleep_rx,
            kill_tx: Mutex::new(Some(kill_tx)),
        }
    }

    fn exited(&self) -> Option<ExitReason> {
        self.exit_rx.borrow().clone()
    }
}

/// llama-server の stdout / stderr をログファイルへ流しつつ、リッスン開始とスリープ遷移を検知する。
async fn pump_log<R: AsyncRead + Unpin>(
    reader: R,
    log: Arc<Mutex<std::fs::File>>,
    ready_hint_tx: watch::Sender<bool>,
    sleep_tx: watch::Sender<bool>,
) {
    let mut br = BufReader::new(reader);
    let mut buf = Vec::with_capacity(256);
    loop {
        buf.clear();
        match br.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if let Ok(mut f) = log.lock() {
                    let _ = f.write_all(&buf);
                }
                let line = String::from_utf8_lossy(&buf);
                if is_listening_line(&line) {
                    ready_hint_tx.send_if_modified(|v| if !*v { *v = true; true } else { false });
                } else if is_sleep_enter_line(&line) {
                    sleep_tx.send_if_modified(|v| if !*v { *v = true; true } else { false });
                } else if is_sleep_exit_line(&line) {
                    sleep_tx.send_if_modified(|v| if *v { *v = false; true } else { false });
                }
            }
        }
    }
}

fn is_listening_line(line: &str) -> bool {
    line.contains("listening on http://") || line.contains("server is listening on")
}

fn is_sleep_enter_line(line: &str) -> bool {
    line.contains("entering sleeping state")
}

fn is_sleep_exit_line(line: &str) -> bool {
    line.contains("exiting sleeping state")
}

#[async_trait]
impl RunningInstance for LlamaInstance {
    fn base_url(&self) -> &str {
        &self.base_url
    }

    async fn wait_ready(&self) -> Result<(), EngineError> {
        let deadline = tokio::time::Instant::now() + self.load_timeout;
        let mut exit_rx = self.exit_rx.clone();
        let mut ready_hint_rx = self.ready_hint_rx.clone();

        // フェーズ 1：リッスン開始を待つ。
        // Windows ではリッスン前の 127.0.0.1 ポートへの connect() が TCP SYN 再送で ~2 秒ブロックするため、
        // ログの "listening on" をイベント駆動で検知してから /health を叩く。
        // --log-disable などでログが出ない場合の保険として、250ms ごとに短い接続タイムアウト（50ms）で確認する。
        let mut listening = *ready_hint_rx.borrow_and_update();
        let mut watch_hint = true;
        while !listening {
            match self.exited() {
                Some(ExitReason::Exited { code }) => return Err(EngineError::ExitedWhileLoading { code }),
                Some(ExitReason::Stopped) => return Err(EngineError::ExitedWhileLoading { code: None }),
                None => {}
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(EngineError::LoadTimeout(self.load_timeout));
            }
            tokio::select! {
                r = ready_hint_rx.changed(), if watch_hint => {
                    match r {
                        Ok(()) if *ready_hint_rx.borrow_and_update() => listening = true,
                        Ok(()) => {}
                        Err(_) => watch_hint = false,
                    }
                }
                _ = exit_rx.changed() => {}
                _ = tokio::time::sleep(Duration::from_millis(100)) => {
                    match health_status(self.port, Duration::from_millis(50)).await {
                        Some(200) => {
                            tracing::info!(pid = self.pid, "llama-server の準備ができました");
                            return Ok(());
                        }
                        Some(_) => listening = true,
                        None => {}
                    }
                }
            }
        }

        // フェーズ 2：ポートが開いた後に /health == 200 を確認する。
        // 新ビルドはモデル読込後にリッスンするため通常 1 回目（< 1ms）で通る。
        // 旧ビルド（読込中に 503 を返す）では 10ms 間隔で待つ。
        loop {
            match self.exited() {
                Some(ExitReason::Exited { code }) => return Err(EngineError::ExitedWhileLoading { code }),
                Some(ExitReason::Stopped) => return Err(EngineError::ExitedWhileLoading { code: None }),
                None => {}
            }
            if health_status(self.port, Duration::from_millis(200)).await == Some(200) {
                tracing::info!(pid = self.pid, "llama-server の準備ができました");
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(EngineError::LoadTimeout(self.load_timeout));
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
                _ = exit_rx.changed() => {}
            }
        }
    }

    async fn wait_exit(&self) -> ExitReason {
        let mut rx = self.exit_rx.clone();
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
        self.sleep_enabled && *self.sleep_rx.borrow()
    }

    async fn wait_sleep_change(&self, currently_sleeping: bool) -> Option<bool> {
        if !self.sleep_enabled {
            return None;
        }
        let mut sleep_rx = self.sleep_rx.clone();
        let mut exit_rx = self.exit_rx.clone();
        loop {
            if exit_rx.borrow().is_some() {
                return None;
            }
            let cur = *sleep_rx.borrow_and_update();
            if cur != currently_sleeping {
                return Some(cur);
            }
            tokio::select! {
                r = sleep_rx.changed() => {
                    if r.is_err() { return None; }
                }
                _ = exit_rx.changed() => {
                    if exit_rx.borrow().is_some() { return None; }
                }
            }
        }
    }

    async fn stop(&self, grace: Duration) -> Result<(), EngineError> {
        // llama-server には外から穏やかに止める手段がないので、TerminateProcess で止める。
        if let Some(tx) = self.kill_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
        tokio::time::timeout(grace, self.wait_exit())
            .await
            .map(|_| ())
            .map_err(|_| EngineError::Other(format!("llama-server（pid {:?}）が {grace:?} 以内に終了しませんでした", self.pid)))
    }
}

/// `GET /health` のステータスコード。つながらなければ None。
async fn health_status(port: u16, connect_timeout: Duration) -> Option<u16> {
    let mut s = tokio::time::timeout(connect_timeout, tokio::net::TcpStream::connect(("127.0.0.1", port)))
        .await
        .ok()?
        .ok()?;
    let fut = async {
        s.write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").await.ok()?;
        let mut buf = [0u8; 64];
        let n = s.read(&mut buf).await.ok()?;
        let line = std::str::from_utf8(&buf[..n]).ok()?;
        line.split_whitespace().nth(1)?.parse().ok()
    };
    tokio::time::timeout(Duration::from_secs(2), fut).await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(device: Option<Device>) -> LaunchSpec {
        LaunchSpec {
            model_path: PathBuf::from(r"D:\m.gguf"),
            ctx_size: 4096,
            device,
            extra_args: vec!["--jinja".into()],
            load_timeout: Duration::from_secs(120),
            sleep_idle_secs: None,
        }
    }

    fn all_caps() -> ServerCapabilities {
        ServerCapabilities {
            fit: true,
            load_mode: true,
            no_mmap: false,
            no_warmup: true,
            cache_ram: true,
            ctx_checkpoints: true,
            no_ui: true,
            no_webui: true,
            threads_http: true,
            split_mode: true,
            no_mmproj_auto: true,
            sleep_idle_seconds: true,
        }
    }

    fn dev(id: &str, backend: Backend, uuid: Option<&str>) -> Device {
        Device { id: id.into(), name: "GPU".into(), uuid: uuid.map(Into::into), vram_mib: 8192, backend }
    }

    #[test]
    fn cuda_device_is_narrowed_by_uuid() {
        let (args, env) = build_launch(&spec(Some(dev("CUDA1", Backend::Cuda, Some("GPU-abc")))), 5000).unwrap();
        let joined = args.join(" ");
        assert!(joined.starts_with(r"-m D:\m.gguf --host 127.0.0.1 --port 5000 -c 4096 -np 1 -ngl 999"));
        assert!(joined.ends_with("--device CUDA0 --jinja"), "{joined}");
        assert!(env.contains(&("CUDA_VISIBLE_DEVICES".into(), "GPU-abc".into())));
        assert!(env.contains(&("CUDA_DEVICE_ORDER".into(), "PCI_BUS_ID".into())));
        assert!(env.contains(&("GGML_VK_VISIBLE_DEVICES".into(), "-1".into())));
    }

    #[test]
    fn cuda_without_uuid_is_an_error() {
        assert!(build_launch(&spec(Some(dev("CUDA0", Backend::Cuda, None))), 1).is_err());
    }

    #[test]
    fn vulkan_device_is_narrowed_by_index() {
        let (args, env) = build_launch(&spec(Some(dev("Vulkan2", Backend::Vulkan, None))), 1).unwrap();
        assert!(args.join(" ").contains("--device Vulkan0"));
        assert_eq!(env, vec![("GGML_VK_VISIBLE_DEVICES".to_string(), "2".to_string())]);
    }

    #[test]
    fn no_device_means_no_flags() {
        let (args, env) = build_launch(&spec(None), 1).unwrap();
        assert!(!args.contains(&"--device".to_string()));
        assert!(env.is_empty());
    }

    #[test]
    fn parses_capabilities_without_false_positives() {
        let help = "
-fit,  --fit [on|off]
-lm,   --load-mode MODE
--warmup, --no-warmup
-cram, --cache-ram N
-ctxcp, --ctx-checkpoints N
--ui,  --webui, --no-ui, --no-webui
--no-webui-mcp-proxy
--threads-http N
-sm,   --split-mode {none,layer}
--mmproj-auto, --no-mmproj, --no-mmproj-auto
--sleep-idle-seconds SECONDS
";
        let caps = ServerCapabilities::from_help(help);
        assert_eq!(caps, all_caps());
        let only_proxy = ServerCapabilities::from_help("--no-webui-mcp-proxy");
        assert!(!only_proxy.no_webui && !only_proxy.no_ui);
    }

    #[test]
    fn optimization_flags_and_sleep_are_added_unless_overridden() {
        let mut s = spec(Some(dev("CUDA0", Backend::Cuda, Some("GPU-1"))));
        s.sleep_idle_secs = Some(300);
        let ((args, _), sleep_on) = build_launch_with_caps(&s, 5000, all_caps()).unwrap();
        let joined = args.join(" ");
        assert!(sleep_on);
        for expected in [
            "-fit off",
            "-lm none",
            "--no-warmup",
            "--cache-ram 0",
            "-ctxcp 0",
            "--no-ui",
            "--threads-http 2",
            "-sm none",
            "--no-mmproj-auto",
            "--sleep-idle-seconds 300",
        ] {
            assert!(joined.contains(expected), "missing {expected} in: {joined}");
        }

        // 利用者が extra_args で明示したフラグは上書きしない
        s.extra_args = vec!["--fit".into(), "on".into(), "--load-mode=mmap".into(), "--warmup".into()];
        let ((args2, _), _) = build_launch_with_caps(&s, 5000, all_caps()).unwrap();
        let j2 = args2.join(" ");
        assert!(!j2.contains("-fit off"), "{j2}");
        assert!(!j2.contains("-lm none"), "{j2}");
        assert!(!j2.contains("--no-warmup"), "{j2}");
    }

    #[test]
    fn falls_back_to_no_mmap_and_disables_sleep_on_older_builds() {
        let mut s = spec(None);
        s.sleep_idle_secs = Some(120);
        let old = ServerCapabilities { no_mmap: true, no_webui: true, ..Default::default() };
        let ((args, _), sleep_on) = build_launch_with_caps(&s, 5000, old).unwrap();
        let joined = args.join(" ");
        assert!(!sleep_on, "未対応ビルドでは sleep_enabled=false");
        assert!(joined.contains("--no-mmap"), "{joined}");
        assert!(joined.contains("--no-webui"), "{joined}");
        assert!(!joined.contains("--sleep-idle-seconds"), "{joined}");
    }

    #[test]
    fn detects_listening_and_sleep_log_lines() {
        assert!(is_listening_line("0.00.858.867 I srv  server_on_li: listening on http://127.0.0.1:59919"));
        assert!(is_listening_line("main: server is listening on http://127.0.0.1:8080"));
        assert!(is_sleep_enter_line("0.02.950.020 I srv  handle_sleep: server is entering sleeping state"));
        assert!(is_sleep_exit_line("0.06.216.818 I srv  handle_sleep: server is exiting sleeping state"));
    }
}
