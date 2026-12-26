//! Network policy for the whole panel, including upgrade handshakes and SSE.
//! Trust only the socket peer. A reverse proxy must authenticate its own clients.
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::{AppError, AppResult};
use axum::{
    extract::{ConnectInfo, MatchedPath, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};

const LAN_CACHE_TTL: Duration = Duration::from_secs(2);
const LAN_MISS_REFRESH_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ipv4Subnet {
    network: u32,
    mask: u32,
}

impl Ipv4Subnet {
    fn prefix_mask(prefix: u32) -> u32 {
        if prefix == 0 {
            0
        } else {
            !0u32 << (32 - prefix)
        }
    }

    #[cfg(any(unix, test))]
    fn from_connected_private_lan(ip: Ipv4Addr, mask: Ipv4Addr) -> Option<Self> {
        let mask_bits = u32::from(mask);
        let prefix = mask_bits.leading_ones();
        if !(8..=31).contains(&prefix) || Self::prefix_mask(prefix) != mask_bits {
            return None;
        }
        let network = u32::from(ip) & mask_bits;
        let broadcast = network | !mask_bits;
        if !is_contained_in_private_lan(Ipv4Addr::from(network), Ipv4Addr::from(broadcast)) {
            return None;
        }
        Some(Self {
            network,
            mask: mask_bits,
        })
    }

    fn parse_explicit(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if let Some((ip_part, prefix_part)) = trimmed.split_once('/') {
            let ip: Ipv4Addr = ip_part.trim().parse().ok()?;
            let prefix: u32 = prefix_part.trim().parse().ok()?;
            if !(1..=32).contains(&prefix) {
                return None;
            }
            if ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
                return None;
            }
            let mask = Self::prefix_mask(prefix);
            let network = u32::from(ip) & mask;
            if network == 0 {
                return None;
            }
            return Some(Self { network, mask });
        }

        let ip: Ipv4Addr = trimmed.parse().ok()?;
        if ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
            return None;
        }
        Some(Self {
            network: u32::from(ip),
            mask: u32::MAX,
        })
    }

    fn contains(self, ip: Ipv4Addr) -> bool {
        if ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
            return false;
        }
        (u32::from(ip) & self.mask) == self.network
    }

    fn is_loopback_only(self) -> bool {
        let network = Ipv4Addr::from(self.network);
        let broadcast = Ipv4Addr::from(self.network | !self.mask);
        network.is_loopback() && broadcast.is_loopback()
    }
}

#[cfg(any(unix, test))]
fn is_contained_in_private_lan(first: Ipv4Addr, last: Ipv4Addr) -> bool {
    let a = first.octets();
    let b = last.octets();
    let in_10 = a[0] == 10 && b[0] == 10;
    let in_172 =
        a[0] == 172 && b[0] == 172 && (16..=31).contains(&a[1]) && (16..=31).contains(&b[1]);
    let in_192 = a[0] == 192 && a[1] == 168 && b[0] == 192 && b[1] == 168;
    let in_link_local = a[0] == 169 && a[1] == 254 && b[0] == 169 && b[1] == 254;
    in_10 || in_172 || in_192 || in_link_local
}

#[derive(Default)]
struct ConnectedLanCache {
    refreshed_at: Option<Instant>,
    subnets: Vec<Ipv4Subnet>,
}

#[derive(Clone)]
enum ClientPolicy {
    LoopbackOnly,
    ConnectedLans {
        cache: Arc<Mutex<ConnectedLanCache>>,
        resolver: fn() -> Vec<Ipv4Subnet>,
    },
    Explicit(Vec<Ipv4Subnet>),
}

#[derive(Clone)]
pub(crate) struct PanelAccess {
    policy: ClientPolicy,
    proxy_origin: Option<String>,
}

impl Default for PanelAccess {
    fn default() -> Self {
        if cfg!(windows) {
            Self::loopback_only()
        } else {
            Self::connected_lans()
        }
    }
}

impl PanelAccess {
    pub(crate) fn loopback_only() -> Self {
        Self {
            policy: ClientPolicy::LoopbackOnly,
            proxy_origin: None,
        }
    }

    fn connected_lans() -> Self {
        Self::connected_lans_with_resolver(query_connected_private_lan_subnets)
    }

    fn connected_lans_with_resolver(resolver: fn() -> Vec<Ipv4Subnet>) -> Self {
        Self {
            policy: ClientPolicy::ConnectedLans {
                cache: Arc::new(Mutex::new(ConnectedLanCache::default())),
                resolver,
            },
            proxy_origin: None,
        }
    }

    pub(crate) fn load() -> AppResult<Self> {
        if cfg!(windows) {
            return Ok(Self::loopback_only());
        }
        let env = |name| {
            std::env::var_os(name)
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        Self::parse(&env("HARBOR_PANEL_CLIENTS"), &env("HARBOR_PANEL_ORIGIN"))
    }

    fn parse(clients: &str, origin: &str) -> AppResult<Self> {
        let trimmed_clients = clients.trim();
        let policy = if trimmed_clients.is_empty() {
            ClientPolicy::ConnectedLans {
                cache: Arc::new(Mutex::new(ConnectedLanCache::default())),
                resolver: query_connected_private_lan_subnets,
            }
        } else if trimmed_clients.eq_ignore_ascii_case("local")
            || trimmed_clients.eq_ignore_ascii_case("loopback")
        {
            ClientPolicy::LoopbackOnly
        } else {
            let mut explicit = Vec::new();
            for value in trimmed_clients.split(',') {
                let subnet = Ipv4Subnet::parse_explicit(value).ok_or_else(|| {
                    AppError::message(
                        "HARBOR_PANEL_CLIENTS requires 'local', or comma-separated IPv4 addresses/CIDRs",
                    )
                })?;
                explicit.push(subnet);
            }
            ClientPolicy::Explicit(explicit)
        };

        let proxy_origin = if origin.is_empty() {
            None
        } else {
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
            Some(url.origin().ascii_serialization())
        };

        Ok(Self {
            policy,
            proxy_origin,
        })
    }

    pub(crate) fn bind(&self, port: u16) -> SocketAddr {
        let ip = match &self.policy {
            ClientPolicy::LoopbackOnly => Ipv4Addr::LOCALHOST,
            ClientPolicy::ConnectedLans { .. } => Ipv4Addr::UNSPECIFIED,
            ClientPolicy::Explicit(entries)
                if entries.iter().all(|entry| entry.is_loopback_only()) =>
            {
                Ipv4Addr::LOCALHOST
            }
            ClientPolicy::Explicit(_) => Ipv4Addr::UNSPECIFIED,
        };
        SocketAddr::from((ip, port))
    }

    fn peer_allowed(&self, peer_ip: IpAddr) -> bool {
        if peer_ip.is_loopback() {
            return true;
        }
        let Some(peer_v4) = peer_ipv4(peer_ip) else {
            return false;
        };
        match &self.policy {
            ClientPolicy::LoopbackOnly => false,
            ClientPolicy::Explicit(entries) => entries.iter().any(|entry| entry.contains(peer_v4)),
            ClientPolicy::ConnectedLans { cache, resolver } => {
                let now = Instant::now();
                let mut guard = cache
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let expired = guard
                    .refreshed_at
                    .is_none_or(|ts| now.saturating_duration_since(ts) >= LAN_CACHE_TTL);
                if expired {
                    guard.subnets = resolver();
                    guard.refreshed_at = Some(now);
                }
                if guard.subnets.iter().any(|subnet| subnet.contains(peer_v4)) {
                    return true;
                }
                // Refresh promptly when a new LAN interface attaches mid-run,
                // rate-limited so rejected-IP floods cannot hammer getifaddrs.
                let can_refresh_on_miss = guard.refreshed_at.is_none_or(|ts| {
                    now.saturating_duration_since(ts) >= LAN_MISS_REFRESH_INTERVAL
                });
                if can_refresh_on_miss {
                    guard.subnets = resolver();
                    guard.refreshed_at = Some(now);
                    return guard.subnets.iter().any(|subnet| subnet.contains(peer_v4));
                }
                false
            }
        }
    }

    fn allows(&self, peer: SocketAddr, headers: &HeaderMap) -> bool {
        if !self.peer_allowed(peer.ip()) {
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

fn peer_ipv4(ip: IpAddr) -> Option<Ipv4Addr> {
    match ip {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(v6) => v6.to_ipv4_mapped(),
    }
}

#[cfg(unix)]
fn query_connected_private_lan_subnets() -> Vec<Ipv4Subnet> {
    use std::ffi::CStr;

    struct IfAddrsGuard(*mut libc::ifaddrs);
    impl Drop for IfAddrsGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { libc::freeifaddrs(self.0) };
            }
        }
    }

    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut head) } != 0 || head.is_null() {
        return Vec::new();
    }
    let _guard = IfAddrsGuard(head);

    let mut subnets = Vec::new();
    let mut current = head;
    while !current.is_null() {
        let ifa = unsafe { &*current };
        current = ifa.ifa_next;

        let flags = ifa.ifa_flags as i32;
        if (flags & libc::IFF_UP) == 0
            || (flags & libc::IFF_LOOPBACK) != 0
            || (flags & libc::IFF_POINTOPOINT) != 0
        {
            continue;
        }

        if !ifa.ifa_name.is_null() {
            if let Ok(name) = unsafe { CStr::from_ptr(ifa.ifa_name) }.to_str() {
                if name == "sing-tun" {
                    continue;
                }
            }
        }

        if ifa.ifa_addr.is_null() || ifa.ifa_netmask.is_null() {
            continue;
        }
        let addr_family = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
        let mask_family = i32::from(unsafe { (*ifa.ifa_netmask).sa_family });
        if addr_family != libc::AF_INET || mask_family != libc::AF_INET {
            continue;
        }

        let sin_addr =
            unsafe { std::ptr::read_unaligned(ifa.ifa_addr.cast::<libc::sockaddr_in>()) };
        let sin_mask =
            unsafe { std::ptr::read_unaligned(ifa.ifa_netmask.cast::<libc::sockaddr_in>()) };
        let ip = Ipv4Addr::from(u32::from_be(sin_addr.sin_addr.s_addr));
        let mask = Ipv4Addr::from(u32::from_be(sin_mask.sin_addr.s_addr));

        if let Some(subnet) = Ipv4Subnet::from_connected_private_lan(ip, mask) {
            if !subnets.contains(&subnet) {
                subnets.push(subnet);
            }
        }
    }
    subnets
}

#[cfg(not(unix))]
fn query_connected_private_lan_subnets() -> Vec<Ipv4Subnet> {
    Vec::new()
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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    fn sample_connected_lans() -> Vec<Ipv4Subnet> {
        vec![
            Ipv4Subnet::from_connected_private_lan(
                Ipv4Addr::new(192, 168, 8, 1),
                Ipv4Addr::new(255, 255, 255, 0),
            )
            .unwrap(),
            Ipv4Subnet::from_connected_private_lan(
                Ipv4Addr::new(10, 20, 0, 1),
                Ipv4Addr::new(255, 255, 0, 0),
            )
            .unwrap(),
        ]
    }

    #[test]
    fn connected_lan_subnet_filter_excludes_public_wan_and_oversized_masks() {
        assert!(Ipv4Subnet::from_connected_private_lan(
            Ipv4Addr::new(192, 168, 8, 1),
            Ipv4Addr::new(255, 255, 255, 0),
        )
        .is_some());
        assert!(Ipv4Subnet::from_connected_private_lan(
            Ipv4Addr::new(172, 16, 4, 1),
            Ipv4Addr::new(255, 255, 240, 0),
        )
        .is_some());
        assert!(Ipv4Subnet::from_connected_private_lan(
            Ipv4Addr::new(169, 254, 10, 1),
            Ipv4Addr::new(255, 255, 0, 0),
        )
        .is_some());
        // Public WAN subnet must never be accepted.
        assert!(Ipv4Subnet::from_connected_private_lan(
            Ipv4Addr::new(203, 0, 113, 5),
            Ipv4Addr::new(255, 255, 255, 0),
        )
        .is_none());
        // Carrier-grade NAT (100.64.0.0/10) often used on ISP WAN links must not be auto-allowed.
        assert!(Ipv4Subnet::from_connected_private_lan(
            Ipv4Addr::new(100, 64, 1, 2),
            Ipv4Addr::new(255, 255, 255, 0),
        )
        .is_none());
        // Misconfigured wide mask that spills out of 192.168.0.0/16 must be rejected.
        assert!(Ipv4Subnet::from_connected_private_lan(
            Ipv4Addr::new(192, 168, 1, 1),
            Ipv4Addr::new(255, 0, 0, 0),
        )
        .is_none());
        // /32 host routes and /0 catch-alls must be rejected.
        assert!(Ipv4Subnet::from_connected_private_lan(
            Ipv4Addr::new(192, 168, 1, 1),
            Ipv4Addr::new(255, 255, 255, 255),
        )
        .is_none());
        assert!(Ipv4Subnet::from_connected_private_lan(
            Ipv4Addr::new(10, 0, 0, 1),
            Ipv4Addr::new(0, 0, 0, 0),
        )
        .is_none());
    }

    #[test]
    fn connected_lans_allow_attached_subnets_and_deny_unattached_or_wan_peers() {
        let lan_access = PanelAccess::connected_lans_with_resolver(sample_connected_lans);
        assert_eq!(lan_access.bind(6161).ip(), Ipv4Addr::UNSPECIFIED);

        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "192.168.8.1:6161".parse().unwrap());
        headers.insert(header::ORIGIN, "http://192.168.8.1:6161".parse().unwrap());

        assert!(lan_access.allows("127.0.0.1:4200".parse().unwrap(), &headers));
        assert!(lan_access.allows("192.168.8.42:4200".parse().unwrap(), &headers));
        assert!(lan_access.allows("[::ffff:192.168.8.42]:4200".parse().unwrap(), &headers));
        assert!(lan_access.allows("10.20.3.4:4200".parse().unwrap(), &headers));

        // Private IP on an unattached subnet & public WAN IP are both rejected.
        assert!(!lan_access.allows("192.168.99.5:4200".parse().unwrap(), &headers));
        assert!(!lan_access.allows("10.99.0.5:4200".parse().unwrap(), &headers));
        assert!(!lan_access.allows("192.0.2.12:4200".parse().unwrap(), &headers));

        // Cross-origin CSRF from an allowed LAN peer is still blocked.
        let mut cross_origin = headers.clone();
        cross_origin.insert(header::ORIGIN, "http://evil.example".parse().unwrap());
        assert!(!lan_access.allows("192.168.8.42:4200".parse().unwrap(), &cross_origin));
    }

    #[test]
    fn connected_lans_picks_up_newly_attached_interface_dynamically() {
        static STAGE: AtomicUsize = AtomicUsize::new(0);
        fn dynamic_resolver() -> Vec<Ipv4Subnet> {
            if STAGE.load(Ordering::SeqCst) == 0 {
                vec![Ipv4Subnet::from_connected_private_lan(
                    Ipv4Addr::new(192, 168, 8, 1),
                    Ipv4Addr::new(255, 255, 255, 0),
                )
                .unwrap()]
            } else {
                sample_connected_lans()
            }
        }

        STAGE.store(0, Ordering::SeqCst);
        let access = PanelAccess::connected_lans_with_resolver(dynamic_resolver);
        assert!(access.peer_allowed(IpAddr::V4(Ipv4Addr::new(192, 168, 8, 9))));
        assert!(!access.peer_allowed(IpAddr::V4(Ipv4Addr::new(10, 20, 1, 9))));

        STAGE.store(1, Ordering::SeqCst);
        if let ClientPolicy::ConnectedLans { cache, .. } = &access.policy {
            cache.lock().unwrap().refreshed_at =
                Some(Instant::now() - LAN_MISS_REFRESH_INTERVAL - Duration::from_millis(10));
        }
        assert!(access.peer_allowed(IpAddr::V4(Ipv4Addr::new(10, 20, 1, 9))));
    }

    #[test]
    fn default_platform_binding_and_explicit_overrides() {
        let default_access = PanelAccess::default();
        if cfg!(windows) {
            assert!(default_access.bind(6161).ip().is_loopback());
        } else {
            assert_eq!(default_access.bind(6161).ip(), Ipv4Addr::UNSPECIFIED);
        }

        let local = PanelAccess::parse("local", "").unwrap();
        assert!(local.bind(6161).ip().is_loopback());
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "localhost:6161".parse().unwrap());
        let peer = "192.0.2.12:3210".parse().unwrap();
        headers.insert("x-forwarded-for", "127.0.0.1".parse().unwrap());
        assert!(!local.allows(peer, &headers));

        let loopback_ip = PanelAccess::parse("127.0.0.1", "").unwrap();
        assert!(loopback_ip.bind(6161).ip().is_loopback());

        let allowed =
            PanelAccess::parse("192.0.2.12, 192.168.50.0/24", "https://panel.example").unwrap();
        assert_eq!(allowed.bind(6161).ip(), Ipv4Addr::UNSPECIFIED);
        assert!(allowed.allows(peer, &headers));
        assert!(allowed.allows("192.168.50.99:3210".parse().unwrap(), &headers));
        assert!(!allowed.allows("192.0.2.13:3210".parse().unwrap(), &headers));

        headers.insert(header::HOST, "panel.example".parse().unwrap());
        headers.insert(header::ORIGIN, "https://panel.example".parse().unwrap());
        assert!(allowed.allows(peer, &headers));
        headers.insert(header::ORIGIN, "http://panel.example".parse().unwrap());
        assert!(!allowed.allows(peer, &headers));

        assert!(PanelAccess::parse("0.0.0.0", "").is_err());
        assert!(PanelAccess::parse("0.0.0.0/0", "").is_err());
        assert!(PanelAccess::parse("", "https://proxy.example/path").is_err());
    }

    #[tokio::test]
    async fn denies_untrusted_sources_and_browser_origins_on_all_transports() {
        let app = Router::new()
            .route("/{*path}", get(|| async { "ok" }).post(|| async { "ok" }))
            .layer(middleware::from_fn_with_state(
                PanelAccess::loopback_only(),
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
