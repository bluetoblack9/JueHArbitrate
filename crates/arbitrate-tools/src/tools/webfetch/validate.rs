use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use reqwest::Url;

use super::{Failure, WebFetchOptions};

const DEFAULT_PORTS: &[u16] = &[80, 443, 8080, 8443];

pub(super) struct Destination {
    pub url: Url,
    pub host: String,
    pub literal: Option<IpAddr>,
    pub port: u16,
}

pub(super) fn parse_url(raw: &str) -> Result<Url, Failure> {
    if has_credentials(raw) {
        return Err(Failure::new("invalid url", "URL credentials are forbidden"));
    }
    Url::parse(raw).map_err(|err| Failure::new("invalid url", err.to_string()))
}

pub(super) fn redirect_url(base: &Url, location: &str) -> Result<Url, Failure> {
    if has_credentials(location) {
        return Err(Failure::new("invalid url", "redirect contains credentials"));
    }
    base.join(location)
        .map_err(|error| Failure::new("invalid url", format!("invalid redirect: {error}")))
}

fn has_credentials(raw: &str) -> bool {
    let authority = raw
        .trim()
        .strip_prefix("//")
        .or_else(|| raw.split_once("://").map(|(_, rest)| rest));
    authority.is_some_and(|rest| {
        rest.split(['/', '\\', '?', '#'])
            .next()
            .is_some_and(|s| s.contains('@'))
    })
}

pub(super) fn validate(mut url: Url, options: &WebFetchOptions) -> Result<Destination, Failure> {
    match url.scheme() {
        "https" => {}
        "http" if options.allow_http => {}
        _ => {
            return Err(Failure::new(
                "blocked scheme",
                "HTTPS required unless HTTP has been explicitly enabled",
            ));
        }
    }

    if !url.username().is_empty() || url.password().is_some() {
        return Err(Failure::new("invalid url", "URL credentials are forbidden"));
    }
    let raw_host = url
        .host_str()
        .ok_or_else(|| Failure::new("invalid url", "missing host"))?;
    let host = raw_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let normalized = host.trim_end_matches('.');
    if normalized.eq_ignore_ascii_case("localhost")
        || normalized.to_ascii_lowercase().ends_with(".localhost")
        || normalized.is_empty()
    {
        return Err(Failure::new(
            "blocked target",
            "local hostnames are forbidden",
        ));
    }
    let port = url
        .port_or_known_default()
        .ok_or_else(|| Failure::new("invalid url", "missing port"))?;
    if port == 0
        || !options
            .allowed_ports
            .as_deref()
            .unwrap_or(DEFAULT_PORTS)
            .contains(&port)
    {
        return Err(Failure::new(
            "blocked port",
            format!("port {port} is not allowed"),
        ));
    }
    let literal = host.parse::<IpAddr>().ok();
    if let Some(ip) = literal
        && !public_ip(ip)
    {
        return Err(Failure::new(
            "blocked target",
            "address is outside public unicast ranges",
        ));
    }
    url.set_fragment(None);
    Ok(Destination {
        url,
        host,
        literal,
        port,
    })
}

pub(super) fn validate_addresses(addrs: &[SocketAddr], port: u16) -> Result<(), Failure> {
    if addrs.is_empty() {
        return Err(Failure::new(
            "blocked target",
            "resolver returned no addresses",
        ));
    }
    if addrs.iter().any(|addr| {
        addr.port() != port
            || !public_ip(addr.ip())
            || matches!(addr, SocketAddr::V6(addr) if addr.scope_id() != 0)
    }) {
        return Err(Failure::new(
            "blocked target",
            "resolver returned a non-public address",
        ));
    }
    Ok(())
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => public_v6(v6),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_documentation()
        && !matches!(
            (a, b, c),
            (0 | 224..=255, _, _)
                | (100, 64..=127, _)
                | (192, 0, 0)
                | (192, 88, 99)
                | (198, 18 | 19, _)
        )
}

fn public_v6(ip: Ipv6Addr) -> bool {
    // Restrict connections to native global unicast. Mapped, NAT64, and
    // transition addresses can otherwise carry an embedded private endpoint.
    let [first, second, _, _, _, _, _, _] = ip.segments();
    (0x2000..=0x3fff).contains(&first)
        && !matches!(
            (first, second),
            (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _) | (0x3fff, 0..=0xfff)
        )
}
