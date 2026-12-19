use std::net::{IpAddr, Ipv6Addr};

use reqwest::Url;

use crate::settings::NetworkProxy;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyMode {
    System,
    Manual,
    Direct,
    RequireSystem,
}

pub fn proxy_mode(settings: &NetworkProxy) -> ProxyMode {
    match settings.mode.as_str() {
        "manual" => ProxyMode::Manual,
        "direct" => ProxyMode::Direct,
        "requireSystem" => ProxyMode::RequireSystem,
        "system" => ProxyMode::System,
        "" if settings.enabled => ProxyMode::Manual,
        "" => ProxyMode::System,
        // An unrecognized explicit mode could be a stricter policy from a later version.
        _ => ProxyMode::RequireSystem,
    }
}

pub fn is_loopback(target: &Url) -> bool {
    let Some(host) = target.host_str() else { return false };
    let host = host.trim_matches(['[', ']']).trim_end_matches('.');
    host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| match ip {
            IpAddr::V4(ip) => ip.is_loopback(),
            IpAddr::V6(ip) => ip == Ipv6Addr::LOCALHOST || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback()),
        })
}

pub fn manual_proxy(settings: &NetworkProxy) -> Option<Url> {
    let host = settings.host.trim();
    if host.is_empty() || settings.port == 0 || host.contains(['/', '\\', '@', '?', '#', '%']) {
        return None;
    }
    let scheme = match settings.scheme.as_str() {
        "" | "http" => "http",
        "socks5" => "socks5",
        _ => return None,
    };
    let bare = host.trim_matches(['[', ']']);
    let host = if bare.contains(':') {
        format!("[{}]", bare.parse::<Ipv6Addr>().ok()?)
    } else {
        host.to_owned()
    };
    parse_proxy(&format!("{scheme}://{host}:{}", settings.port), scheme)
}

fn parse_proxy(value: &str, default_scheme: &str) -> Option<Url> {
    let value = value.trim();
    if value.is_empty() || value.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return None;
    }
    let address = if value.contains("://") { value.to_owned() } else { format!("{default_scheme}://{value}") };
    let url = Url::parse(&address).ok()?;
    if !matches!(url.scheme(), "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h")
        || url.host().is_none() || url.port() == Some(0) || !matches!(url.path(), "" | "/")
        || url.query().is_some() || url.fragment().is_some()
    {
        return None;
    }
    Some(url)
}

#[derive(Default)]
struct SystemProxy {
    http: Option<Url>,
    https: Option<Url>,
    bypass: String,
}

impl SystemProxy {
    fn read() -> Self {
        let registry = windows_proxy::read();
        let env = |name: &str| std::env::var(name).or_else(|_| std::env::var(name.to_ascii_lowercase())).ok();
        // Retain reqwest's environment convention, including its CGI restriction for HTTP_PROXY.
        let http = std::env::var_os("REQUEST_METHOD").is_none().then(|| env("HTTP_PROXY")).flatten();
        Self::from_settings(http.as_deref(), env("HTTPS_PROXY").as_deref(), env("ALL_PROXY").as_deref(),
            env("NO_PROXY").as_deref(), &registry.0, &registry.1)
    }

    fn from_settings(http: Option<&str>, https: Option<&str>, all: Option<&str>, no: Option<&str>, server: &str, overrides: &str) -> Self {
        let all = all.and_then(|value| parse_proxy(value, "http"));
        Self {
            http: http.and_then(|value| parse_proxy(value, "http")).or_else(|| all.clone()).or_else(|| registry_route(server, "http")),
            https: https.and_then(|value| parse_proxy(value, "http")).or(all).or_else(|| registry_route(server, "https")),
            bypass: no.filter(|value| !value.trim().is_empty()).unwrap_or(overrides).to_owned(),
        }
    }

    fn route(&self, target: &Url, required: bool) -> ProxyRoute {
        if !self.bypass.split([',', ';']).any(|rule| bypasses(target, rule.trim())) {
            let proxy = match target.scheme() { "http" => &self.http, "https" => &self.https, _ => return ProxyRoute::Blocked };
            if let Some(proxy) = proxy {
                let mut proxy = proxy.clone();
                if required {
                    // Resolve public destinations at the SOCKS proxy under the stricter policy.
                    let remote_scheme = match proxy.scheme() { "socks4" => Some("socks4a"), "socks5" => Some("socks5h"), _ => None };
                    if let Some(scheme) = remote_scheme {
                        if proxy.set_scheme(scheme).is_err() { return ProxyRoute::Blocked }
                    }
                }
                return ProxyRoute::Proxy(proxy);
            }
        }
        if required { ProxyRoute::Blocked } else { ProxyRoute::Direct }
    }
}

fn registry_route(server: &str, scheme: &str) -> Option<Url> {
    if !server.contains('=') {
        return parse_proxy(server, "http");
    }
    let find = |key: &str, default_scheme| {
        server.split(';').filter_map(|entry| entry.split_once('=')).find_map(|(name, value)| {
            if name.trim().eq_ignore_ascii_case(key) { parse_proxy(value, default_scheme) } else { None }
        })
    };
    find(scheme, "http").or_else(|| find("socks", "socks5"))
}

fn bypasses(target: &Url, rule: &str) -> bool {
    if rule.is_empty() { return false }
    let host = target.host_str().unwrap_or_default().trim_matches(['[', ']']).trim_end_matches('.');
    let ip = host.parse::<IpAddr>().ok();
    if rule == "*" || (rule.eq_ignore_ascii_case("<local>") && ip.is_none() && !host.contains('.')) {
        return true;
    }
    if let Some((address, prefix)) = rule.split_once('/') {
        let Ok(prefix) = prefix.parse::<u32>() else { return false };
        return match (ip, address.parse::<IpAddr>().ok()) {
            (Some(IpAddr::V4(host)), Some(IpAddr::V4(net))) if prefix <= 32 => {
                prefix == 0 || u32::from(host) >> (32 - prefix) == u32::from(net) >> (32 - prefix)
            }
            (Some(IpAddr::V6(host)), Some(IpAddr::V6(net))) if prefix <= 128 => {
                prefix == 0 || u128::from(host) >> (128 - prefix) == u128::from(net) >> (128 - prefix)
            }
            _ => false,
        };
    }
    let (rule, port) = rule.rsplit_once(':').filter(|(left, _)| !left.contains(':') || left.ends_with(']'))
        .and_then(|(left, port)| port.parse::<u16>().ok().map(|port| (left, Some(port)))).unwrap_or((rule, None));
    if port.is_some() && port != target.port_or_known_default() { return false }
    let rule = rule.trim_matches(['[', ']']).trim_end_matches('.');
    if let (Some(host), Ok(address)) = (ip, rule.parse::<IpAddr>()) { return host == address }
    let host = host.to_ascii_lowercase();
    let rule = rule.to_ascii_lowercase();
    if rule.contains('*') {
        // Windows ProxyOverride permits wildcards in IP octets and names.
        let mut pieces = rule.split('*');
        let leading = pieces.next().unwrap_or_default();
        let Some(mut rest) = host.strip_prefix(leading) else { return false };
        let trailing = pieces.next_back().unwrap_or_default();
        let Some(trimmed) = rest.strip_suffix(trailing) else { return false };
        rest = trimmed;
        return pieces.all(|piece| rest.split_once(piece).is_some_and(|(_, remaining)| { rest = remaining; true }));
    }
    let rule = rule.trim_start_matches('.');
    host == rule || host.strip_suffix(rule).is_some_and(|prefix| prefix.ends_with('.'))
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProxyRoute {
    Direct,
    Proxy(Url),
    Blocked,
}

/// Route a specific destination, including the local exception shared by providers and the updater.
pub fn proxy_route(settings: &NetworkProxy, target: &Url) -> ProxyRoute {
    route_with(settings, target, SystemProxy::read)
}

pub(super) fn client_routes(settings: NetworkProxy) -> impl Fn(&Url) -> ProxyRoute {
    let mode = proxy_mode(&settings);
    let system = matches!(mode, ProxyMode::System | ProxyMode::RequireSystem).then(SystemProxy::read);
    move |target| {
        let Some(system) = &system else { return proxy_route(&settings, target) };
        if is_loopback(target) { return ProxyRoute::Direct }
        let required = mode == ProxyMode::RequireSystem;
        let route = system.route(target, required);
        // Keep authorization and the connector on the same proxy. If it changes under a required
        // client, wait for its caller to build a new client rather than switching mid-request.
        if required && matches!(route, ProxyRoute::Proxy(_)) && route != SystemProxy::read().route(target, true) {
            return ProxyRoute::Blocked;
        }
        route
    }
}

fn route_with(settings: &NetworkProxy, target: &Url, system: impl FnOnce() -> SystemProxy) -> ProxyRoute {
    if is_loopback(target) { return ProxyRoute::Direct }
    match proxy_mode(settings) {
        ProxyMode::Direct => ProxyRoute::Direct,
        ProxyMode::Manual => manual_proxy(settings).map_or(ProxyRoute::Blocked, ProxyRoute::Proxy),
        ProxyMode::System => system().route(target, false),
        ProxyMode::RequireSystem => system().route(target, true),
    }
}

pub fn system_proxy_available() -> bool {
    let system = SystemProxy::read();
    system.http.is_some() || system.https.is_some()
}

/// Env changes for CLIs started by Pulse. An error must prevent a child launch.
pub fn configure_proxy_environment(command: &mut tokio::process::Command, settings: &NetworkProxy) -> Result<(), ProxyUnavailable> {
    let environment = helper_proxy(settings, SystemProxy::read)?;
    if let Some(environment) = environment {
        for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "http_proxy", "https_proxy", "all_proxy", "no_proxy"] {
            command.env_remove(key);
        }
        command.envs(environment);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProxyUnavailable;

fn helper_proxy(settings: &NetworkProxy, system: impl FnOnce() -> SystemProxy) -> Result<Option<Vec<(&'static str, String)>>, ProxyUnavailable> {
    let mut environment = Vec::new();
    match proxy_mode(settings) {
        ProxyMode::System => return Ok(None),
        ProxyMode::Direct => return Ok(Some(environment)),
        ProxyMode::Manual => {
            let proxy = manual_proxy(settings).ok_or(ProxyUnavailable)?;
            if proxy.scheme() == "socks5" {
                environment.push(("ALL_PROXY", proxy.to_string()));
            } else {
                environment.extend([("HTTP_PROXY", proxy.to_string()), ("HTTPS_PROXY", proxy.to_string())]);
            }
        }
        ProxyMode::RequireSystem => {
            let system = system();
            let https = system.https.ok_or(ProxyUnavailable)?;
            environment.push(("HTTP_PROXY", system.http.as_ref().unwrap_or(&https).to_string()));
            environment.push(("HTTPS_PROXY", https.to_string()));
        }
    }
    environment.push(("NO_PROXY", "localhost,127.0.0.1,127.0.0.0/8,::1,.localhost".into()));
    Ok(Some(environment))
}

#[cfg(windows)]
mod windows_proxy {
    use std::ffi::c_void;
    use windows::core::{w, PCWSTR};

    // Same Internet Settings values and RegGetValueW API as the Windows shell.
    const HKCU: isize = 0x8000_0001_u32 as i32 as isize;
    const SETTINGS: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings");
    const REG_SZ: u32 = 0x0000_0002;
    const REG_DWORD: u32 = 0x0000_0010;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(key: isize, subkey: PCWSTR, value: PCWSTR, flags: u32, kind: *mut u32, data: *mut c_void, size: *mut u32) -> i32;
    }

    fn value(name: PCWSTR, flags: u32, bytes: &mut [u8]) -> Option<usize> {
        let mut size = bytes.len() as u32;
        let status = unsafe { RegGetValueW(HKCU, SETTINGS, name, flags, std::ptr::null_mut(), bytes.as_mut_ptr().cast(), &mut size) };
        (status == 0 && size as usize <= bytes.len()).then_some(size as usize)
    }

    fn text(name: PCWSTR) -> String {
        let mut bytes = [0; 8192];
        let Some(size) = value(name, REG_SZ, &mut bytes) else { return String::new() };
        let wide: Vec<_> = bytes[..size].chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).take_while(|code| *code != 0).collect();
        String::from_utf16(&wide).unwrap_or_default()
    }

    pub(super) fn read() -> (String, String) {
        let mut enabled = [0; 4];
        if value(w!("ProxyEnable"), REG_DWORD, &mut enabled) == Some(4) && u32::from_le_bytes(enabled) != 0 {
            (text(w!("ProxyServer")), text(w!("ProxyOverride")))
        } else {
            (String::new(), String::new())
        }
    }
}

#[cfg(not(windows))]
mod windows_proxy {
    pub(super) fn read() -> (String, String) { (String::new(), String::new()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(mode: &str) -> NetworkProxy {
        NetworkProxy { mode: mode.into(), ..NetworkProxy::default() }
    }

    fn url(value: &str) -> Url { Url::parse(value).unwrap() }

    #[test]
    fn proxy_mode_migrates_legacy_manual_and_respects_explicit_modes() {
        let mut proxy = settings("");
        assert_eq!(proxy_mode(&proxy), ProxyMode::System);
        proxy.enabled = true;
        assert_eq!(proxy_mode(&proxy), ProxyMode::Manual);
        for (mode, expected) in [("system", ProxyMode::System), ("direct", ProxyMode::Direct),
            ("manual", ProxyMode::Manual), ("requireSystem", ProxyMode::RequireSystem), ("unknown", ProxyMode::RequireSystem)] {
            proxy.mode = mode.into();
            assert_eq!(proxy_mode(&proxy), expected);
        }
    }

    #[test]
    fn proxy_modes_keep_loopback_local_and_refuse_missing_or_bypassed_external_routes() {
        let required = settings("requireSystem");
        for host in ["127.5.0.1", "localhost", "dev.localhost", "[::1]", "[::ffff:127.0.0.1]"] {
            let target = url(&format!("http://{host}:1234"));
            for mode in ["manual", "direct", "system", "requireSystem"] {
                assert_eq!(route_with(&settings(mode), &target, || panic!("loopback is direct")), ProxyRoute::Direct);
            }
        }
        let target = url("https://127.example.com/");
        assert_eq!(route_with(&required, &target, SystemProxy::default), ProxyRoute::Blocked);
        let bypass = || SystemProxy::from_settings(None, Some("localhost:8080"), None, Some(".example.com"), "", "");
        assert_eq!(route_with(&required, &target, bypass), ProxyRoute::Blocked);
        assert_eq!(route_with(&settings("system"), &target, bypass), ProxyRoute::Direct);
        assert_eq!(route_with(&settings("direct"), &target, || panic!("no system lookup")), ProxyRoute::Direct);
    }

    #[test]
    fn proxy_routes_use_environment_and_registry_per_destination() {
        let system = SystemProxy::from_settings(None, Some("env.test:8888"), None, None,
            "http=registry.test:7897;https=secure.test:7898;socks=socks.test:1080", "<local>;*.internal;10.*;172.16.0.0/12");
        assert_eq!(system.route(&url("https://public.test/"), true), ProxyRoute::Proxy(url("http://env.test:8888/")));
        assert_eq!(system.route(&url("http://public.test/"), true), ProxyRoute::Proxy(url("http://registry.test:7897/")));
        for host in ["printer", "service.internal", "10.1.2.3", "172.26.4.5"] {
            let target = url(&format!("https://{host}/"));
            assert_eq!(system.route(&target, true), ProxyRoute::Blocked);
            assert_eq!(system.route(&target, false), ProxyRoute::Direct);
        }
        let only_http = SystemProxy::from_settings(None, None, None, None, "http=local.test:8080", "");
        assert_eq!(only_http.route(&url("https://public.test/"), true), ProxyRoute::Blocked);
        let socks = SystemProxy::from_settings(None, None, None, None, "socks=[::1]:1080", "");
        assert_eq!(socks.route(&url("https://public.test/"), true), ProxyRoute::Proxy(url("socks5h://[::1]:1080")));
    }

    #[test]
    fn proxy_helper_environment_clears_inherited_values_and_validates_manual_endpoints() {
        let proxy = NetworkProxy { mode: "manual".into(), scheme: "socks5".into(), host: "::1".into(), port: 1080, ..NetworkProxy::default() };
        let vars = helper_proxy(&proxy, SystemProxy::default).unwrap().unwrap();
        assert_eq!(vars[0], ("ALL_PROXY", "socks5://[::1]:1080".into()));
        assert!(vars[1].1.contains("localhost"));
        for host in ["", "bad.example/path", "proxy.example@other.example", "invalid:address"] {
            assert!(manual_proxy(&NetworkProxy { host: host.into(), ..proxy.clone() }).is_none());
        }
        assert_eq!(helper_proxy(&settings("requireSystem"), SystemProxy::default), Err(ProxyUnavailable));
        assert_eq!(helper_proxy(&settings("system"), SystemProxy::default), Ok(None));
        assert_eq!(helper_proxy(&settings("direct"), SystemProxy::default), Ok(Some(vec![])));
        let mut command = tokio::process::Command::new("unused");
        configure_proxy_environment(&mut command, &settings("direct")).unwrap();
        for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"] {
            assert!(command.as_std().get_envs().any(|(name, value)| name == key && value.is_none()));
        }
    }
}
