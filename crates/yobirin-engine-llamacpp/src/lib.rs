//! `Engine` trait の llama.cpp 実装（SPEC 3.5）。
//!
//! llama.cpp 固有のこと（起動引数、`--list-devices`、`/health`、GPU を絞る環境変数）は
//! すべてこの crate に閉じ込める。

pub mod devices;

use async_trait::async_trait;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{oneshot, watch};
use yobirin_core::engine::{Backend, Device, Engine, EngineError, ExitReason, LaunchSpec, RunningInstance};
use yobirin_platform::{free_local_port, hidden_command, Job};

const EXE_NAME: &str = "llama-server.exe";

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

/// 起動引数と環境変数を組み立てる（テストしやすいように純粋関数にしてある）。
/// 起動引数と環境変数の組。
pub type LaunchArgs = (Vec<String>, Vec<(String, String)>);

pub fn build_launch(spec: &LaunchSpec, port: u16) -> Result<LaunchArgs, EngineError> {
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
    args.extend(spec.extra_args.iter().cloned());
    Ok((args, env))
}

#[async_trait]
impl Engine for LlamaCppEngine {
    fn kind(&self) -> &'static str {
        "llamacpp"
    }

    async fn list_devices(&self) -> Result<Vec<Device>, EngineError> {
        let mut cmd = hidden_command(&self.exe);
        cmd.arg("--list-devices").env("CUDA_DEVICE_ORDER", "PCI_BUS_ID").stdin(Stdio::null());
        let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
            .await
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
        let port = free_local_port().map_err(|e| EngineError::Spawn(format!("空きポートを取れません: {e}")))?;
        let (args, env) = build_launch(spec, port)?;

        let mut log = self.log_file().map_err(|e| EngineError::Spawn(format!("ログファイルを開けません: {e}")))?;
        {
            use std::io::Write;
            let _ = writeln!(
                log,
                "\n===== {} 起動: {} {} | env: {:?}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                self.exe.display(),
                args.join(" "),
                env
            );
        }
        let log2 = log.try_clone().map_err(|e| EngineError::Spawn(e.to_string()))?;

        let mut cmd = hidden_command(&self.exe);
        cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::from(log)).stderr(Stdio::from(log2));
        // 親（アプリ）の環境に GPU 関係の変数が残っていても影響しないように、毎回明示的に上書き・削除する
        for k in ["CUDA_VISIBLE_DEVICES", "CUDA_DEVICE_ORDER", "GGML_VK_VISIBLE_DEVICES"] {
            cmd.env_remove(k);
        }
        cmd.envs(env.iter().map(|(k, v)| (k, v)));

        let child = cmd.spawn().map_err(|e| EngineError::Spawn(format!("{}: {e}", self.exe.display())))?;
        if let Err(e) = self.job.assign(&child) {
            // ジョブに入れられないと、アプリが落ちたときに取り残される。起動を取りやめる。
            drop(child); // kill_on_drop
            return Err(EngineError::Spawn(format!("ジョブオブジェクトに入れられません: {e}")));
        }
        let pid = child.id();
        tracing::info!(pid, port, "llama-server を起動しました");
        Ok(Box::new(LlamaInstance::spawn(child, port, pid, spec.load_timeout)))
    }
}

/// 起動中の llama-server。
struct LlamaInstance {
    base_url: String,
    port: u16,
    pid: Option<u32>,
    load_timeout: Duration,
    exit_rx: watch::Receiver<Option<ExitReason>>,
    kill_tx: Mutex<Option<oneshot::Sender<()>>>,
}

impl LlamaInstance {
    fn spawn(mut child: tokio::process::Child, port: u16, pid: Option<u32>, load_timeout: Duration) -> Self {
        let (exit_tx, exit_rx) = watch::channel(None);
        let (kill_tx, kill_rx) = oneshot::channel::<()>();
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
            exit_rx,
            kill_tx: Mutex::new(Some(kill_tx)),
        }
    }

    fn exited(&self) -> Option<ExitReason> {
        self.exit_rx.borrow().clone()
    }
}

#[async_trait]
impl RunningInstance for LlamaInstance {
    fn base_url(&self) -> &str {
        &self.base_url
    }

    async fn wait_ready(&self) -> Result<(), EngineError> {
        let deadline = tokio::time::Instant::now() + self.load_timeout;
        let mut exit_rx = self.exit_rx.clone();
        loop {
            match self.exited() {
                Some(ExitReason::Exited { code }) => return Err(EngineError::ExitedWhileLoading { code }),
                Some(ExitReason::Stopped) => return Err(EngineError::ExitedWhileLoading { code: None }),
                None => {}
            }
            if health_status(self.port).await == Some(200) {
                tracing::info!(pid = self.pid, "llama-server の準備ができました");
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(EngineError::LoadTimeout(self.load_timeout));
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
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
async fn health_status(port: u16) -> Option<u16> {
    let fut = async {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.ok()?;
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
}
