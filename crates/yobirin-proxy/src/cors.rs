//! CORS。
//!
//! pot はストリーミングのとき、Tauri の WebView の `fetch` で送るので、ブラウザと同じ CORS の
//! 制限を受ける（ストリーミングしないときは Tauri の HTTP 機能で送るので Origin が付かない）。
//! どのサイトからでも使えるようにはせず、pot（Tauri）のオリジンだけを許可する。

use http::{header, HeaderValue, Request, Response, StatusCode};

use crate::{full, ProxyBody};

/// 許可するオリジン（Tauri v1 の WebView のオリジン）
const ALLOWED: &[&str] = &["tauri://localhost", "https://tauri.localhost", "http://tauri.localhost"];

fn allowed(origin: &HeaderValue) -> bool {
    origin.to_str().map(|o| ALLOWED.iter().any(|a| a.eq_ignore_ascii_case(o))).unwrap_or(false)
}

/// プリフライト（OPTIONS）への応答。
pub fn preflight<B>(req: &Request<B>) -> Response<ProxyBody> {
    let mut b = Response::builder().status(StatusCode::NO_CONTENT);
    if req.headers().get(header::ORIGIN).is_some_and(allowed) {
        let headers = req
            .headers()
            .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
            .cloned()
            .unwrap_or_else(|| HeaderValue::from_static("content-type, authorization"));
        b = b
            .header(header::ACCESS_CONTROL_ALLOW_METHODS, "GET, POST, OPTIONS")
            .header(header::ACCESS_CONTROL_ALLOW_HEADERS, headers)
            .header(header::ACCESS_CONTROL_MAX_AGE, "86400");
    }
    b.body(full(bytes::Bytes::new())).expect("response")
}

/// 許可したオリジンからの依頼なら、応答に CORS のヘッダーを付ける。
pub fn decorate(resp: &mut Response<ProxyBody>, origin: Option<&HeaderValue>) {
    if let Some(o) = origin.filter(|o| allowed(o)) {
        let h = resp.headers_mut();
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, o.clone());
        h.append(header::VARY, HeaderValue::from_static("origin"));
    }
}
