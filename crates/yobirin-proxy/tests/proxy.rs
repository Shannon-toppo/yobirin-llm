//! 偽物の上流（llama-server のふり）と偽物の Upstream を使って、プロキシを確かめる。

use async_trait::async_trait;
use bytes::Bytes;
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use yobirin_core::config::Config;
use yobirin_core::state::ModelState;
use yobirin_core::upstream::{Lease, Upstream, UpstreamError};
use yobirin_proxy::{bind, serve, ProxyDeps};

// ---------- 偽物の llama-server ----------

#[derive(Default)]
struct FakeLlama {
    last_body: Mutex<Option<Value>>,
}

async fn start_fake_llama(fake: Arc<FakeLlama>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let fake = fake.clone();
            tokio::spawn(async move {
                let svc = hyper::service::service_fn(move |req: Request<Incoming>| {
                    let fake = fake.clone();
                    async move {
                        let body = req.into_body().collect().await.unwrap().to_bytes();
                        let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                        let stream = v["stream"].as_bool().unwrap_or(false);
                        *fake.last_body.lock().unwrap() = Some(v);
                        type B = http_body_util::combinators::BoxBody<Bytes, std::convert::Infallible>;
                        let resp: Response<B> = if stream {
                            // 300 ms ごとに 1 チャンク
                            let (tx, rx) = tokio::sync::mpsc::channel::<Result<Frame<Bytes>, std::convert::Infallible>>(4);
                            tokio::spawn(async move {
                                for (i, w) in ["Hel", "lo", "!"].iter().enumerate() {
                                    if i > 0 {
                                        tokio::time::sleep(Duration::from_millis(300)).await;
                                    }
                                    let chunk = format!("data: {}\n\n", json!({"choices":[{"delta":{"content":w}}]}));
                                    if tx.send(Ok(Frame::data(Bytes::from(chunk)))).await.is_err() {
                                        return;
                                    }
                                }
                                let _ = tx.send(Ok(Frame::data(Bytes::from_static(b"data: [DONE]\n\n")))).await;
                            });
                            let s = tokio_stream::wrappers::ReceiverStream::new(rx);
                            Response::builder()
                                .header(header::CONTENT_TYPE, "text/event-stream")
                                .body(StreamBody::new(s).boxed())
                                .unwrap()
                        } else {
                            let out = json!({"choices":[{"message":{"role":"assistant","content":"会議は来週の月曜日に変更されました。"}}]});
                            Response::builder()
                                .header(header::CONTENT_TYPE, "application/json")
                                .header("access-control-allow-origin", "*") // 上流の CORS ヘッダーは外に出さない
                                .body(Full::new(Bytes::from(out.to_string())).boxed())
                                .unwrap()
                        };
                        Ok::<_, std::convert::Infallible>(resp)
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(s), svc).await;
            });
        }
    });
    format!("http://{addr}")
}

// ---------- 偽物の Upstream ----------

struct FakeUpstream {
    base_url: String,
    fail: bool,
    acquired: AtomicUsize,
    active: Arc<AtomicUsize>,
    failures: AtomicUsize,
    cfg: Arc<Config>,
}

struct Guard(Arc<AtomicUsize>);
impl Drop for Guard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl Upstream for FakeUpstream {
    async fn acquire(&self) -> Result<Lease, UpstreamError> {
        self.acquired.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            return Err(UpstreamError::Suspended);
        }
        self.active.fetch_add(1, Ordering::SeqCst);
        Ok(Lease {
            base_url: self.base_url.clone(),
            model: Arc::new(self.cfg.models[0].clone()),
            waited_for_load: Duration::ZERO,
            guard: Box::new(Guard(self.active.clone())),
        })
    }
    fn report_failure(&self, lease: Lease) {
        self.failures.fetch_add(1, Ordering::SeqCst);
        drop(lease);
    }
}

// ---------- 準備 ----------

struct Env {
    url: String,
    up: Arc<FakeUpstream>,
    llama: Arc<FakeLlama>,
}

async fn setup(base_url: Option<String>, fail: bool) -> Env {
    let llama = Arc::new(FakeLlama::default());
    let base = match base_url {
        Some(u) => u,
        None => start_fake_llama(llama.clone()).await,
    };
    let cfg = Arc::new(Config::initial(Path::new(".")));
    let up = Arc::new(FakeUpstream {
        base_url: base,
        fail,
        acquired: AtomicUsize::new(0),
        active: Arc::new(AtomicUsize::new(0)),
        failures: AtomicUsize::new(0),
        cfg: cfg.clone(),
    });
    let listener = bind(0).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let deps = ProxyDeps {
        upstream: up.clone(),
        config: Arc::new(move || cfg.clone()),
        state: Arc::new(|| ModelState::Ready),
    };
    tokio::spawn(serve(listener, deps, std::future::pending()));
    Env { url, up, llama }
}

fn client() -> Client<hyper_util::client::legacy::connect::HttpConnector, Full<Bytes>> {
    Client::builder(TokioExecutor::new()).build_http()
}

fn post(url: &str, body: &Value, origin: Option<&str>) -> Request<Full<Bytes>> {
    let mut b = Request::post(url).header(header::CONTENT_TYPE, "application/json").header(header::AUTHORIZATION, "Bearer x");
    if let Some(o) = origin {
        b = b.header(header::ORIGIN, o);
    }
    b.body(Full::new(Bytes::from(body.to_string()))).unwrap()
}

fn pot_default(stream: bool) -> Value {
    json!({
        "temperature": 0.1, "top_p": 0.99, "frequency_penalty": 0, "presence_penalty": 0, "stream": stream,
        "model": "gpt-3.5-turbo",
        "messages": [
            {"role": "system", "content": "You are a professional translation engine."},
            {"role": "user", "content": "Translate into Japanese:\n\"\"\"\nThe meeting has been moved to next Monday.\n\"\"\""}
        ]
    })
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(50)).await;
}

// ---------- テスト ----------

#[tokio::test]
async fn non_stream_is_rewritten_and_returned() {
    let env = setup(None, false).await;
    let resp = client().request(post(&format!("{}/v1/chat/completions", env.url), &pot_default(false), None)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().get("access-control-allow-origin").is_none(), "上流の CORS ヘッダーは消す");
    let body: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "会議は来週の月曜日に変更されました。");

    let sent = env.llama.last_body.lock().unwrap().clone().unwrap();
    assert_eq!(sent["messages"], json!([{"role": "user", "content": "The meeting has been moved to next Monday."}]));
    assert_eq!(sent["chat_template_kwargs"], json!({"target_lang": "auto"}));
    assert_eq!(sent["model"], "plamo-3-translate-2b");
    assert!(sent.get("top_p").is_none());
    settle().await;
    assert_eq!(env.up.active.load(Ordering::SeqCst), 0, "応答の後で枠を返す");
}

#[tokio::test]
async fn pot_path_variants_are_accepted() {
    let env = setup(None, false).await;
    for p in ["/v1/chat/completions", "/chat/completions"] {
        let resp = client().request(post(&format!("{}{p}", env.url), &pot_default(false), None)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{p}");
    }
}

#[tokio::test]
async fn sse_is_streamed_without_buffering() {
    let env = setup(None, false).await;
    let t0 = Instant::now();
    let resp = client().request(post(&format!("{}/v1/chat/completions", env.url), &pot_default(true), None)).await.unwrap();
    assert_eq!(resp.headers()[header::CONTENT_TYPE], "text/event-stream");
    let mut body = resp.into_body();
    let mut arrivals = Vec::new();
    let mut text = String::new();
    while let Some(f) = body.frame().await {
        if let Ok(d) = f.unwrap().into_data() {
            arrivals.push(t0.elapsed());
            text.push_str(std::str::from_utf8(&d).unwrap());
        }
    }
    assert!(text.contains("\"Hel\"") && text.contains("[DONE]"));
    assert!(arrivals[0] < Duration::from_millis(250), "最初のチャンクは、全体が終わる前に届く: {arrivals:?}");
    assert!(*arrivals.last().unwrap() >= Duration::from_millis(550), "{arrivals:?}");
    settle().await;
    assert_eq!(env.up.active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn client_disconnect_mid_stream_releases_lease() {
    let env = setup(None, false).await;
    let resp = client().request(post(&format!("{}/v1/chat/completions", env.url), &pot_default(true), None)).await.unwrap();
    let mut body = resp.into_body();
    let _first = body.frame().await;
    assert_eq!(env.up.active.load(Ordering::SeqCst), 1, "流している間は枠を持つ");
    drop(body); // 途中で切る
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(env.up.active.load(Ordering::SeqCst), 0, "切れたら枠を返す");
    assert_eq!(env.up.failures.load(Ordering::SeqCst), 0, "利用者側で切れたのは上流の異常ではない");
}

#[tokio::test]
async fn completed_responses_are_not_reported_as_failures() {
    let env = setup(None, false).await;
    for stream in [false, true] {
        let resp = client().request(post(&format!("{}/v1/chat/completions", env.url), &pot_default(stream), None)).await.unwrap();
        let _ = resp.into_body().collect().await.unwrap();
    }
    settle().await;
    assert_eq!(env.up.failures.load(Ordering::SeqCst), 0);
    assert_eq!(env.up.active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn acquire_failure_returns_503() {
    let env = setup(None, true).await;
    let resp = client().request(post(&format!("{}/v1/chat/completions", env.url), &pot_default(false), None)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["error"]["type"], "unavailable_error");
}

#[tokio::test]
async fn upstream_down_returns_502_and_reports_failure() {
    let port = yobirin_platform_free_port();
    let env = setup(Some(format!("http://127.0.0.1:{port}")), false).await;
    let resp = client().request(post(&format!("{}/v1/chat/completions", env.url), &pot_default(false), None)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(env.up.failures.load(Ordering::SeqCst), 1);
    assert_eq!(env.up.active.load(Ordering::SeqCst), 0);
}

fn yobirin_platform_free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

#[tokio::test]
async fn bad_json_is_rejected_without_loading() {
    let env = setup(None, false).await;
    let req = Request::post(format!("{}/v1/chat/completions", env.url)).body(Full::new(Bytes::from_static(b"{not json"))).unwrap();
    assert_eq!(client().request(req).await.unwrap().status(), StatusCode::BAD_REQUEST);
    let resp = client().request(post(&format!("{}/v1/chat/completions", env.url), &json!({"messages": []}), None)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(env.up.acquired.load(Ordering::SeqCst), 0, "壊れた依頼でモデルを読み込まない");
}

#[tokio::test]
async fn models_and_health_do_not_load() {
    let env = setup(None, false).await;
    let resp = client().request(Request::get(format!("{}/v1/models", env.url)).body(Full::default()).unwrap()).await.unwrap();
    let v: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let ids: Vec<_> = v["data"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids, ["yobirin", "plamo-3-translate-2b", "hy-mt2-1.8b"]);
    let resp = client().request(Request::get(format!("{}/health", env.url)).body(Full::default()).unwrap()).await.unwrap();
    let v: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(v["state"], "待機中");
    assert_eq!(env.up.acquired.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cors_only_for_tauri_origins() {
    let env = setup(None, false).await;
    let pre = |origin: &str| {
        Request::builder()
            .method(Method::OPTIONS)
            .uri(format!("{}/v1/chat/completions", env.url))
            .header(header::ORIGIN, origin)
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "content-type,authorization")
            .body(Full::default())
            .unwrap()
    };
    let ok = client().request(pre("https://tauri.localhost")).await.unwrap();
    assert_eq!(ok.status(), StatusCode::NO_CONTENT);
    assert_eq!(ok.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "https://tauri.localhost");
    assert_eq!(ok.headers()[header::ACCESS_CONTROL_ALLOW_HEADERS], "content-type,authorization");

    let ng = client().request(pre("https://evil.example")).await.unwrap();
    assert!(ng.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());

    let resp = client()
        .request(post(&format!("{}/v1/chat/completions", env.url), &pot_default(true), Some("tauri://localhost")))
        .await
        .unwrap();
    assert_eq!(resp.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "tauri://localhost");
    let _ = resp.into_body().collect().await;
}
