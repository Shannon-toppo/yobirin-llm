//! OpenAI 互換のプロキシ（SPEC 3.1）。
//!
//! - `127.0.0.1:<port>` だけで受ける。
//! - `POST …/chat/completions`：Rewriter で作り直してから上流へ送り、応答（SSE を含む）を
//!   バッファせずに流す。応答の最後まで（または接続が切れるまで）推論の枠（Lease）を持つ。
//! - `GET /v1/models`、`GET /health`：モデルを読み込まずに、その場で返す。
//! - その他の `/v1/*`：補正せずに上流へ素通しする。
//! - pot のストリーミングはブラウザの fetch で送られるので、pot（Tauri）のオリジンにだけ CORS を許可する。
//!
//! 依存するのは `Upstream` trait と、設定・状態を返す関数だけ。

mod body;
mod cors;

use bytes::Bytes;
use http::{header, HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{combinators::BoxBody, BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::client::legacy::{connect::HttpConnector, Client};
use hyper_util::rt::{TokioExecutor, TokioIo};
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;
use tokio::net::TcpListener;
use yobirin_core::config::Config;
use yobirin_core::state::ModelState;
use yobirin_core::upstream::{Upstream, UpstreamError};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type ProxyBody = BoxBody<Bytes, BoxError>;

/// 受け付ける本文の上限（翻訳する文章としては十分に大きい）
const MAX_BODY: usize = 8 * 1024 * 1024;

/// プロキシが使うもの。
#[derive(Clone)]
pub struct ProxyDeps {
    pub upstream: Arc<dyn Upstream>,
    /// 現在の設定（翻訳先・モデルの一覧・本文をログに残すか）
    pub config: Arc<dyn Fn() -> Arc<Config> + Send + Sync>,
    /// 現在の状態（/health 用）
    pub state: Arc<dyn Fn() -> ModelState + Send + Sync>,
}

/// `127.0.0.1:<port>` で待ち受ける。ポートが使われていればエラーを返す。
pub async fn bind(port: u16) -> std::io::Result<TcpListener> {
    TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port))).await
}

/// `shutdown` が完了するまで受け付ける。
pub async fn serve(listener: TcpListener, deps: ProxyDeps, shutdown: impl Future<Output = ()>) {
    let client: Client<HttpConnector, ProxyBody> = Client::builder(TokioExecutor::new()).build_http();
    let ctx = Arc::new(Ctx { deps, client });
    tokio::pin!(shutdown);
    loop {
        let (stream, peer) = tokio::select! {
            _ = &mut shutdown => break,
            r = listener.accept() => match r {
                Ok(x) => x,
                Err(e) => {
                    tracing::warn!(error = %e, "接続を受け付けられません");
                    continue;
                }
            },
        };
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req| {
                let ctx = ctx.clone();
                async move { Ok::<_, std::convert::Infallible>(ctx.handle(req).await) }
            });
            if let Err(e) = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await
            {
                tracing::debug!(%peer, error = %e, "接続が途中で切れました");
            }
        });
    }
    tracing::info!("プロキシの受け付けを止めました");
}

struct Ctx {
    deps: ProxyDeps,
    client: Client<HttpConnector, ProxyBody>,
}

impl Ctx {
    async fn handle(&self, req: Request<Incoming>) -> Response<ProxyBody> {
        let origin = req.headers().get(header::ORIGIN).cloned();
        let mut resp = if req.method() == Method::OPTIONS {
            cors::preflight(&req)
        } else {
            self.route(req).await
        };
        cors::decorate(&mut resp, origin.as_ref());
        resp
    }

    async fn route(&self, req: Request<Incoming>) -> Response<ProxyBody> {
        let path = req.uri().path().to_string();
        match (req.method().clone(), path.as_str()) {
            (Method::POST, p) if p.ends_with("/chat/completions") => self.chat(req).await,
            (Method::GET, "/v1/models" | "/models") => self.models(),
            (Method::GET, "/health" | "/") => self.health(),
            (_, p) if p.starts_with("/v1/") => self.passthrough(req).await,
            _ => error(StatusCode::NOT_FOUND, "not_found", &format!("{path} はありません")),
        }
    }

    fn models(&self) -> Response<ProxyBody> {
        let cfg = (self.deps.config)();
        let mut data = vec![serde_json::json!({"id": cfg.model_alias, "object": "model", "owned_by": "yobirin-llm"})];
        data.extend(cfg.models.iter().map(|m| serde_json::json!({"id": m.id, "object": "model", "owned_by": "yobirin-llm"})));
        json(StatusCode::OK, &serde_json::json!({"object": "list", "data": data}))
    }

    fn health(&self) -> Response<ProxyBody> {
        let cfg = (self.deps.config)();
        let state = (self.deps.state)();
        json(
            StatusCode::OK,
            &serde_json::json!({"status": "ok", "model": cfg.active_model, "state": state.label(), "target": cfg.target.label()}),
        )
    }

    async fn chat(&self, req: Request<Incoming>) -> Response<ProxyBody> {
        let t0 = Instant::now();
        let path = req.uri().path().to_string();
        let raw = match Limited::new(req.into_body(), MAX_BODY).collect().await {
            Ok(b) => b.to_bytes(),
            Err(e) => return error(StatusCode::BAD_REQUEST, "invalid_request_error", &format!("本文を読めません: {e}")),
        };
        let body: serde_json::Value = match serde_json::from_slice(&raw) {
            Ok(v) => v,
            Err(e) => return error(StatusCode::BAD_REQUEST, "invalid_request_error", &format!("JSON ではありません: {e}")),
        };
        let cfg = (self.deps.config)();
        if cfg.log_bodies {
            tracing::info!(body = %body, "受けたリクエスト");
        }
        // 補正できない依頼は、モデルを読み込む前に断る
        if let Some(m) = cfg.active_model()
            && let Err(e) = yobirin_core::rewrite(&body, m, cfg.target)
        {
            return error(StatusCode::BAD_REQUEST, "invalid_request_error", &e.to_string());
        }

        let lease = match self.deps.upstream.acquire().await {
            Ok(l) => l,
            Err(e) => return upstream_error(&e),
        };
        let rw = match yobirin_core::rewrite(&body, &lease.model, cfg.target) {
            Ok(r) => r,
            Err(e) => return error(StatusCode::BAD_REQUEST, "invalid_request_error", &e.to_string()),
        };
        if cfg.log_bodies {
            tracing::info!(body = %rw.body, "上流へ送るリクエスト");
        }
        let stream = rw.body.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
        let payload = serde_json::to_vec(&rw.body).expect("JSON");
        let log = body::ReqLog {
            path: "/v1/chat/completions".into(),
            received_path: path,
            model: lease.model.id.clone(),
            target: format!("{} ({:?})", rw.target.code, rw.target.reason),
            form: format!("{:?}", rw.form),
            stream,
            waited_for_load: lease.waited_for_load,
            started: t0,
            log_bodies: cfg.log_bodies,
        };
        let upstream_req = Request::post(format!("{}/v1/chat/completions", lease.base_url))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, if stream { "text/event-stream" } else { "application/json" })
            .body(full(payload))
            .expect("request");
        self.forward(upstream_req, lease, log).await
    }

    async fn passthrough(&self, req: Request<Incoming>) -> Response<ProxyBody> {
        let t0 = Instant::now();
        let (parts, incoming) = req.into_parts();
        let raw = match Limited::new(incoming, MAX_BODY).collect().await {
            Ok(b) => b.to_bytes(),
            Err(e) => return error(StatusCode::BAD_REQUEST, "invalid_request_error", &format!("本文を読めません: {e}")),
        };
        let lease = match self.deps.upstream.acquire().await {
            Ok(l) => l,
            Err(e) => return upstream_error(&e),
        };
        let pq = parts.uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
        let mut builder = Request::builder().method(parts.method.clone()).uri(format!("{}{}", lease.base_url, pq));
        for (k, v) in parts.headers.iter() {
            if !is_hop_by_hop(k) && k != header::HOST && k != header::AUTHORIZATION && k != header::ORIGIN {
                builder = builder.header(k, v);
            }
        }
        let log = body::ReqLog {
            path: parts.uri.path().to_string(),
            received_path: parts.uri.path().to_string(),
            model: lease.model.id.clone(),
            target: "-".into(),
            form: "passthrough".into(),
            stream: false,
            waited_for_load: lease.waited_for_load,
            started: t0,
            log_bodies: false,
        };
        let upstream_req = builder.body(full(raw)).expect("request");
        self.forward(upstream_req, lease, log).await
    }

    async fn forward(
        &self,
        req: Request<ProxyBody>,
        lease: yobirin_core::upstream::Lease,
        log: body::ReqLog,
    ) -> Response<ProxyBody> {
        let resp = match self.client.request(req).await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(error = %e, model = %log.model, "上流につながりません");
                self.deps.upstream.report_failure(lease);
                return error(StatusCode::BAD_GATEWAY, "upstream_error", &format!("推論エンジンにつながりません: {e}"));
            }
        };
        let (parts, incoming) = resp.into_parts();
        let mut out = Response::builder().status(parts.status);
        for (k, v) in parts.headers.iter() {
            if !is_hop_by_hop(k) && k != header::CONTENT_LENGTH && !k.as_str().starts_with("access-control-") {
                out = out.header(k, v);
            }
        }
        let status = parts.status;
        let body = body::LeaseBody::new(incoming, lease, self.deps.upstream.clone(), log, status);
        out.body(body.boxed()).expect("response")
    }
}

fn is_hop_by_hop(k: &header::HeaderName) -> bool {
    matches!(
        k.as_str(),
        "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "te" | "trailer" | "upgrade"
    )
}

pub(crate) fn full(b: impl Into<Bytes>) -> ProxyBody {
    Full::new(b.into()).map_err(|never| match never {}).boxed()
}

fn json(status: StatusCode, v: &serde_json::Value) -> Response<ProxyBody> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, HeaderValue::from_static("application/json"))
        .body(full(serde_json::to_vec(v).expect("JSON")))
        .expect("response")
}

/// OpenAI 形式のエラー
fn error(status: StatusCode, kind: &str, message: &str) -> Response<ProxyBody> {
    if status.is_server_error() {
        tracing::warn!(%status, message, "エラーを返します");
    } else {
        tracing::info!(%status, message, "エラーを返します");
    }
    json(status, &serde_json::json!({"error": {"message": message, "type": kind, "code": status.as_u16()}}))
}

fn upstream_error(e: &UpstreamError) -> Response<ProxyBody> {
    error(StatusCode::SERVICE_UNAVAILABLE, "unavailable_error", &e.to_string())
}
