//! 上流の応答本文を、届いた順にそのまま流す本文。
//! 最後まで流し終えるか、途中で切れる（drop される）まで Lease を持ち、その後で返す。

use bytes::Bytes;
use http::StatusCode;
use http_body::{Body, Frame, SizeHint};
use hyper::body::Incoming;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use yobirin_core::upstream::{Lease, Upstream};

use crate::BoxError;

/// 依頼ごとに 1 行出すログの材料（SPEC 3.10）。
pub struct ReqLog {
    pub path: String,
    pub received_path: String,
    pub model: String,
    pub target: String,
    pub form: String,
    pub stream: bool,
    pub waited_for_load: Duration,
    pub started: Instant,
    pub log_bodies: bool,
}

pub struct LeaseBody {
    inner: Incoming,
    lease: Option<Lease>,
    upstream: Arc<dyn Upstream>,
    log: ReqLog,
    status: StatusCode,
    first_byte: Option<Duration>,
    bytes: usize,
    captured: Vec<u8>,
}

impl LeaseBody {
    pub fn new(inner: Incoming, lease: Lease, upstream: Arc<dyn Upstream>, log: ReqLog, status: StatusCode) -> Self {
        Self { inner, lease: Some(lease), upstream, log, status, first_byte: None, bytes: 0, captured: Vec::new() }
    }

    fn finish(&mut self, outcome: &str) {
        let Some(lease) = self.lease.take() else { return };
        let l = &self.log;
        tracing::info!(
            path = %l.path,
            received = %l.received_path,
            model = %l.model,
            target = %l.target,
            form = %l.form,
            stream = l.stream,
            status = self.status.as_u16(),
            load_wait_ms = l.waited_for_load.as_millis() as u64,
            first_byte_ms = self.first_byte.map(|d| d.as_millis() as u64),
            total_ms = l.started.elapsed().as_millis() as u64,
            bytes = self.bytes,
            outcome,
            "依頼"
        );
        if l.log_bodies && !self.captured.is_empty() {
            tracing::info!(body = %String::from_utf8_lossy(&self.captured), "上流の応答");
        }
        if outcome == "upstream_error" {
            self.upstream.report_failure(lease);
        } else {
            drop(lease); // 枠を返す
        }
    }
}

impl Body for LeaseBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = &mut *self;
        match Pin::new(&mut this.inner).poll_frame(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(d) = frame.data_ref() {
                    if this.first_byte.is_none() {
                        this.first_byte = Some(this.log.started.elapsed());
                    }
                    this.bytes += d.len();
                    if this.log.log_bodies && this.captured.len() < 64 * 1024 {
                        this.captured.extend_from_slice(d);
                    }
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(e))) => {
                tracing::error!(error = %e, "上流からの応答が途中で切れました");
                this.finish("upstream_error");
                Poll::Ready(Some(Err(Box::new(e))))
            }
            Poll::Ready(None) => {
                this.finish("ok");
                Poll::Ready(None)
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for LeaseBody {
    fn drop(&mut self) {
        // hyper は本文を読み終えると（Content-Length の分を送り終えると）終わりの合図を待たずに drop する。
        // 読み終えていないのに drop された＝利用者側の接続が切れた
        let outcome = if self.inner.is_end_stream() { "ok" } else { "client_disconnected" };
        self.finish(outcome);
    }
}
