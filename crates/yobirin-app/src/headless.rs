//! 確認用の headless モード。トレイを出さず、ログを標準出力に出して動く。
//!
//! ```text
//! yobirin-llm --headless [--config <path>] [--idle <秒>] [--script <手順,…>]
//! ```
//! 手順（カンマ区切り）:
//! - `devices`     GPU の一覧を表示
//! - `r` / `r:本文` 翻訳を 1 件依頼（本文を省くと既定の日本語文）
//! - `p:N`         翻訳を N 件同時に依頼
//! - `u`           今すぐアンロード
//! - `w:N`         N 秒待つ
//! - `s`           状態と llama-server のプロセスを表示
//! - `gpu:名前`    GPU を切り替える（設定を反映）
//! - `serve` / `serve:N`  プロキシを起動して Ctrl+C まで（N 秒まで）受け付ける
//! - `hold`        終了せずに待ち続ける（強制終了の確認用）
//! - `q`           終了処理をして終わる

use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use yobirin_core::config::{Config, GpuSelector};
use yobirin_core::state::Command;
use yobirin_core::upstream::Upstream;
use yobirin_manager::ModelManager;

use crate::{engines::Engines, paths};

const DEFAULT_TEXT: &str = "会議は来週の月曜日に変更されました。";

pub fn run(args: &[String]) -> i32 {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_target(false)
        .init();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
    match rt.block_on(main(args)) {
        Ok(()) => 0,
        Err(e) => {
            tracing::error!("{e}");
            1
        }
    }
}

fn opt<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

async fn main(args: &[String]) -> Result<(), String> {
    let config_path = opt(args, "--config").map(Into::into).unwrap_or_else(paths::default_config_path);
    let mut cfg = if config_path.exists() {
        Config::load(&config_path).map_err(|e| e.to_string())?
    } else {
        let c = Config::initial(&paths::default_models_dir());
        c.save(&config_path).map_err(|e| e.to_string())?;
        tracing::info!(path = %config_path.display(), "初期設定を作りました");
        c
    };
    if let Some(idle) = opt(args, "--idle") {
        cfg.idle_timeout_sec = idle.parse().map_err(|_| "--idle は秒数で指定してください")?;
    }
    tracing::info!(config = %config_path.display(), model = %cfg.active_model, idle = cfg.idle_timeout_sec, "headless モードで起動します");

    let job = Arc::new(yobirin_platform::Job::new_kill_on_close().map_err(|e| format!("ジョブオブジェクトを作れません: {e}"))?);
    let engines = Arc::new(Engines { log_dir: paths::log_dir(), job });
    let m = ModelManager::new(cfg, engines);

    let script = opt(args, "--script").unwrap_or("devices,r,s,q");
    for step in script.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (cmd, arg) = step.split_once(':').map(|(a, b)| (a, Some(b))).unwrap_or((step, None));
        println!("\n>>> {step}");
        match cmd {
            "devices" => match m.devices(true).await {
                Ok(list) => list.iter().for_each(|d| println!("  {} | {} | {} | uuid={:?}", d.id, d.label(), d.name, d.uuid)),
                Err(e) => println!("  エラー: {e}"),
            },
            "r" => request(&m, arg.unwrap_or(DEFAULT_TEXT)).await,
            "p" => {
                let n: usize = arg.and_then(|a| a.parse().ok()).unwrap_or(3);
                let tasks: Vec<_> = (0..n)
                    .map(|i| {
                        let m = m.clone();
                        tokio::spawn(async move { request(&m, &format!("{i}番目の依頼です。{DEFAULT_TEXT}")).await })
                    })
                    .collect();
                for t in tasks {
                    let _ = t.await;
                }
            }
            "u" => m.command(Command::UnloadNow),
            "w" => tokio::time::sleep(Duration::from_secs(arg.and_then(|a| a.parse().ok()).unwrap_or(1))).await,
            "s" => status(&m),
            "gpu" => {
                let mut c = (*m.config()).clone();
                c.gpu = arg.map(|n| GpuSelector { name: n.to_string(), index: 0 });
                m.command(Command::ApplyConfig(Box::new(c)));
            }
            "serve" => serve(&m, arg.and_then(|a| a.parse().ok())).await?,
            "hold" => {
                println!("  終了せずに待ちます（pid {}）", std::process::id());
                std::future::pending::<()>().await;
            }
            "q" => {
                m.shutdown().await;
                status(&m);
                return Ok(());
            }
            other => println!("  不明な手順: {other}"),
        }
    }
    m.shutdown().await;
    Ok(())
}

/// プロキシを起動して、Ctrl+C（または指定の秒数）まで受け付ける。
async fn serve(m: &ModelManager, secs: Option<u64>) -> Result<(), String> {
    let port = m.config().port;
    let listener = yobirin_proxy::bind(port)
        .await
        .map_err(|e| format!("127.0.0.1:{port} で待ち受けられません（別のプログラムが使っている可能性があります）: {e}"))?;
    let (mc, ms) = (m.clone(), m.clone());
    let deps = yobirin_proxy::ProxyDeps {
        upstream: Arc::new(m.clone()),
        config: Arc::new(move || mc.config()),
        state: Arc::new(move || ms.state()),
    };
    println!("  http://127.0.0.1:{port}/v1/chat/completions で受け付けます（Ctrl+C で終了）");
    let stop = async move {
        match secs {
            Some(s) => tokio::time::sleep(Duration::from_secs(s)).await,
            None => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    };
    yobirin_proxy::serve(listener, deps, stop).await;
    Ok(())
}

fn status(m: &ModelManager) {
    println!("  状態: {:?}", m.state());
    let out = std::process::Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq llama-server.exe", "/FO", "CSV", "/NH"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let pids: Vec<String> = out
        .lines()
        .filter(|l| l.contains("llama-server"))
        .filter_map(|l| l.split(',').nth(1).map(|p| p.trim_matches('"').to_string()))
        .collect();
    println!("  llama-server のプロセス: {}", if pids.is_empty() { "なし".to_string() } else { pids.join(", ") });
    if pids.is_empty() {
        return;
    }
    let names = std::process::Command::new("nvidia-smi")
        .args(["--query-gpu=uuid,name", "--format=csv,noheader"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let apps = std::process::Command::new("nvidia-smi")
        .args(["--query-compute-apps=pid,gpu_uuid", "--format=csv,noheader"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    for line in apps.lines() {
        let mut it = line.split(',').map(str::trim);
        if let (Some(pid), Some(uuid)) = (it.next(), it.next())
            && pids.iter().any(|p| p == pid)
        {
            let name = names.lines().find(|l| l.starts_with(uuid)).and_then(|l| l.split(',').nth(1)).unwrap_or("?").trim();
            println!("  nvidia-smi: pid {pid} は {name} を使用");
        }
    }
}

/// pot の初期プロンプトの形で 1 件依頼する（段階 3 のプロキシの代わり）。
async fn request(m: &ModelManager, text: &str) {
    let t0 = Instant::now();
    let lease = match m.acquire().await {
        Ok(l) => l,
        Err(e) => {
            println!("  acquire に失敗: {e}");
            return;
        }
    };
    let pot_body = serde_json::json!({
        "temperature": 0.1, "top_p": 0.99, "stream": false, "model": "gpt-3.5-turbo",
        "messages": [
            {"role": "system", "content": "You are a professional translation engine."},
            {"role": "user", "content": format!("Translate into Japanese:\n\"\"\"\n{text}\n\"\"\"")}
        ]
    });
    let cfg = m.config();
    let rw = match yobirin_core::rewrite(&pot_body, &lease.model, cfg.target) {
        Ok(r) => r,
        Err(e) => {
            println!("  rewrite に失敗: {e}");
            return;
        }
    };
    let result = post_json(&lease.base_url, "/v1/chat/completions", &rw.body).await;
    let total = t0.elapsed();
    match result {
        Ok(v) => println!(
            "  [{}] 読み込み待ち {:?} / 全体 {:?} / 翻訳先 {} ({:?})\n  => {}",
            lease.model.id,
            lease.waited_for_load,
            total,
            rw.target.code,
            rw.target.reason,
            v["choices"][0]["message"]["content"].as_str().unwrap_or("(内容なし)").trim()
        ),
        Err(e) => {
            println!("  上流との通信に失敗: {e}");
            m.report_failure(lease);
            return;
        }
    }
    drop(lease);
}

/// 確認用の最小限の HTTP クライアント（Content-Length の応答だけを想定）。
async fn post_json(base: &str, path: &str, body: &serde_json::Value) -> Result<serde_json::Value, String> {
    let hostport = base.trim_start_matches("http://");
    let payload = serde_json::to_vec(body).map_err(|e| e.to_string())?;
    let mut s = tokio::net::TcpStream::connect(hostport).await.map_err(|e| e.to_string())?;
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {hostport}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    s.write_all(head.as_bytes()).await.map_err(|e| e.to_string())?;
    s.write_all(&payload).await.map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).await.map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&buf);
    let (headers, body) = text.split_once("\r\n\r\n").ok_or("応答が不完全です")?;
    let status = headers.split_whitespace().nth(1).unwrap_or("?");
    if status != "200" {
        return Err(format!("HTTP {status}: {body}"));
    }
    serde_json::from_str(body).map_err(|e| format!("JSON ではありません: {e}"))
}
