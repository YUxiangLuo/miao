//! Network policy for the whole panel, including upgrade handshakes and SSE.
//! Trust only the socket peer. A reverse proxy must authenticate its own clients.
use std::net::{Ipv4Addr, SocketAddr};

use crate::error::{AppError, AppResult};
use axum::{
    extract::{ConnectInfo, MatchedPath, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};

#[derive(Clone, Default)]
pub(crate) struct PanelAccess {
    clients: Vec<Ipv4Addr>,
    proxy_origin: Option<String>,
}

impl PanelAccess {
    pub(crate) fn load() -> AppResult<Self> {
        if cfg!(windows) {
            return Ok(Self::default());
        }
        let env = |name| {
            std::env::var_os(name)
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        Self::parse(&env("HARBOR_PANEL_CLIENTS"), &env("HARBOR_PANEL_ORIGIN"))
    }

    fn parse(clients: &str, origin: &str) -> AppResult<Self> {
        let mut access = Self::default();
        if !clients.trim().is_empty() {
            for value in clients.split(',') {
                let ip = value.trim().parse::<Ipv4Addr>().ok()
                    .filter(|ip| !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast())
                    .ok_or_else(|| AppError::message("HARBOR_PANEL_CLIENTS requires comma-separated management IPv4 addresses"))?;
                access.clients.push(ip);
            }
        }
        if !origin.is_empty() {
            let url = url::Url::parse(origin)
                .ok()
                .filter(|url| {
                    url.scheme() == "https" && url.origin().ascii_serialization() == origin
                })
                .ok_or_else(|| {
                    AppError::message(
                        "HARBOR_PANEL_ORIGIN requires an HTTPS origin without a trailing slash",
                    )
                })?;
            access.proxy_origin = Some(url.origin().ascii_serialization());
        }
        Ok(access)
    }

    pub(crate) fn bind(&self, port: u16) -> SocketAddr {
        let ip = if self.clients.is_empty() {
            Ipv4Addr::LOCALHOST
        } else {
            Ipv4Addr::UNSPECIFIED
        };
        SocketAddr::from((ip, port))
    }

    fn allows(&self, peer: SocketAddr, headers: &HeaderMap) -> bool {
        if !peer.ip().is_loopback() && !self.clients.iter().any(|client| *client == peer.ip()) {
            return false;
        }
        let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
            return false;
        };
        // Only IP literals, localhost or the explicitly configured reverse proxy.
        // Bind the browser origin to the Host even for GET streams and WebSockets.
        let proxy = self
            .proxy_origin
            .as_deref()
            .filter(|base| base.strip_prefix("https://") == Some(host));
        if proxy.is_none() {
            let Ok(authority) = host.parse::<axum::http::uri::Authority>() else {
                return false;
            };
            if !authority.host().eq_ignore_ascii_case("localhost")
                && authority.host().parse::<Ipv4Addr>().is_err()
            {
                return false;
            }
        }
        if headers
            .get("sec-fetch-site")
            .is_some_and(|s| s == "cross-site" || s == "same-site")
        {
            return false;
        }
        let mut origins = headers.get_all(header::ORIGIN).iter();
        let Some(origin) = origins.next() else {
            return true;
        };
        if origins.next().is_some() {
            return false;
        }
        match proxy {
            Some(base) => origin == base,
            None => origin.as_bytes() == format!("http://{host}").as_bytes(),
        }
    }
}

pub(crate) async fn enforce(
    State(access): State<PanelAccess>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    // The matched template never contains query strings, names or request bodies.
    let route = request.extensions().get::<MatchedPath>().cloned();
    let operation = route.as_ref().map_or("unmatched", |path| path.as_str());
    let method = request.method().clone();
    if !access.allows(peer, request.headers()) {
        tracing::warn!(client = %peer.ip(), %operation, status = 403, "Panel access denied");
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut response = next.run(request).await;
    if !method.is_safe() && route.is_some() {
        tracing::info!(client = %peer.ip(), %method, %operation, status = response.status().as_u16(), "Panel operation");
    }
    response.headers_mut().insert(
        header::X_FRAME_OPTIONS,
        header::HeaderValue::from_static("DENY"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, middleware, routing::get, Router};
    use tower::ServiceExt;

    #[test]
    fn local_default_and_explicit_management_hosts() {
        let local = PanelAccess::default();
        assert!(local.bind(6161).ip().is_loopback());
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "localhost:6161".parse().unwrap());
        let peer = "192.0.2.12:3210".parse().unwrap();
        headers.insert("x-forwarded-for", "127.0.0.1".parse().unwrap());
        assert!(!local.allows(peer, &headers));
        let allowed =
            PanelAccess::parse("192.0.2.12, 192.0.2.14", "https://panel.example").unwrap();
        assert!(allowed.allows(peer, &headers));
        assert!(!allowed.allows("192.0.2.13:3210".parse().unwrap(), &headers));
        headers.insert(header::HOST, "panel.example".parse().unwrap());
        headers.insert(header::ORIGIN, "https://panel.example".parse().unwrap());
        assert!(allowed.allows(peer, &headers));
        headers.insert(header::ORIGIN, "http://panel.example".parse().unwrap());
        assert!(!allowed.allows(peer, &headers));
        assert!(PanelAccess::parse("0.0.0.0", "").is_err());
        assert!(PanelAccess::parse("", "https://proxy.example/path").is_err());
    }

    #[tokio::test]
    async fn denies_untrusted_sources_and_browser_origins_on_all_transports() {
        let app = Router::new()
            .route("/{*path}", get(|| async { "ok" }).post(|| async { "ok" }))
            .layer(middleware::from_fn_with_state(
                PanelAccess::default(),
                enforce,
            ));
        for (path, method) in [
            ("/api/ai/events", "GET"),
            ("/api/clash/traffic", "GET"),
            ("/api/ai/approvals", "POST"),
            ("/api/status", "GET"),
        ] {
            for (ip, origin, code) in [
                ("127.0.0.1:42", "http://localhost:6161", 200),
                ("127.0.0.1:42", "http://localhost:7878", 403),
                ("192.0.2.12:42", "http://localhost:6161", 403),
            ] {
                let request = Request::builder()
                    .method(method)
                    .uri(path)
                    .header("host", "localhost:6161")
                    .header("origin", origin)
                    .extension(ConnectInfo(ip.parse::<SocketAddr>().unwrap()))
                    .body(Body::empty())
                    .unwrap();
                assert_eq!(app.clone().oneshot(request).await.unwrap().status(), code);
            }
        }
    }
}
