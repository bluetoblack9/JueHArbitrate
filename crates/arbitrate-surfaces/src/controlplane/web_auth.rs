use arbitrate_state::atomic::{ensure_dir_0700, random_bytes_8};
use http::{HeaderMap, HeaderValue, header};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv6Addr};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use subtle::ConstantTimeEq;

const TOKEN_COOKIE: &str = "seek_web_token";
const TOKEN_HEADER: &str = "x-seek-token";
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Credential {
    Param,
    Cookie,
}

pub(super) fn check_addr(addr: &str) -> Result<(), String> {
    if let Some((host, _)) = split_host_port(addr)
        && !allowed_literal(host)
    {
        return Err(format!(
            "web: web_addr {addr:?}: only loopback (localhost, 127.0.0.0/8, ::1) and tailnet CGNAT (100.64.0.0/10) may listen"
        ));
    }
    Ok(())
}

fn split_host_port(value: &str) -> Option<(&str, &str)> {
    if let Some(bracketed) = value.strip_prefix('[') {
        let (host, suffix) = bracketed.split_once(']')?;
        let port = suffix.strip_prefix(':')?;
        return (!host.contains('[') && !port.contains(['[', ']', ':'])).then_some((host, port));
    }
    let (host, port) = value.split_once(':')?;
    (!value.contains(['[', ']']) && !port.contains(':')).then_some((host, port))
}

fn allowed_literal(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }

    match host.parse::<IpAddr>().map(|ip| ip.to_canonical()) {
        Ok(IpAddr::V4(ip)) => {
            let [first, second, ..] = ip.octets();
            ip.is_loopback() || (first == 100 && (64..=127).contains(&second))
        }
        Ok(IpAddr::V6(ip)) => ip.is_loopback(),
        Err(_) => false,
    }
}

pub(super) fn host_allowed(authority: &str) -> bool {
    let host = match split_host_port(authority) {
        Some((host, port))
            if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            host
        }
        Some(_) => return false,
        None => authority
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(authority),
    };
    if authority.starts_with('[') {
        host.parse::<Ipv6Addr>().is_ok() && allowed_literal(host)
    } else {
        !host.contains(':') && allowed_literal(host)
    }
}

pub(super) fn load_token(path: &Path) -> Result<String, String> {
    match read_token(path) {
        Ok(token) => Ok(token),
        Err(err) if err.kind() == io::ErrorKind::NotFound => create_token(path)
            .map_err(|err| format!("web: create token file {}: {err}", path.display())),
        Err(err) => Err(format!("web: read token file {}: {err}", path.display())),
    }
}

fn read_token(path: &Path) -> io::Result<String> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a regular file",
        ));
    }
    let mut file = File::open(path)?;
    let mut contents = String::new();
    file.read_to_string(&mut contents)?;
    let token = contents.trim();
    if token.chars().take(16).count() < 16 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "token is shorter than 16 characters",
        ));
    }
    Ok(token.to_owned())
}

fn create_token(path: &Path) -> io::Result<String> {
    let token = format!(
        "{:016x}{:016x}{:016x}",
        u64::from_be_bytes(random_bytes_8()?),
        u64::from_be_bytes(random_bytes_8()?),
        u64::from_be_bytes(random_bytes_8()?),
    );
    if let Some(parent) = path.parent() {
        ensure_dir_0700(parent)?;
    }
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing token filename"))?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let (temporary, mut file) = loop {
        let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut temporary_name = name.to_os_string();
        temporary_name.push(format!(".{}.{sequence}.tmp", std::process::id()));
        let temporary = path.with_file_name(temporary_name);
        match options.open(&temporary) {
            Ok(file) => break (temporary, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };

    let ready = (|| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(token.as_bytes())?;
        file.sync_all()
    })();
    drop(file);
    // A hard link publishes the fully written file without replacing a concurrent winner.
    let published = ready.and_then(|()| fs::hard_link(&temporary, path));
    let cleanup = fs::remove_file(&temporary);
    match published {
        Ok(()) => cleanup.map(|()| token),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            cleanup?;
            read_token(path)
        }
        Err(err) => Err(err),
    }
}

pub(super) fn auth(headers: &HeaderMap, query_token: &str, token: &str) -> Option<Credential> {
    if !query_token.is_empty() {
        return matches_token(query_token.as_bytes(), token).then_some(Credential::Param);
    }
    if let Some(bearer) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "))
        .filter(|bearer| !bearer.is_empty())
    {
        return matches_token(bearer, token).then_some(Credential::Param);
    }

    let cookie = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(name, value)| {
            if name.trim() != TOKEN_COOKIE {
                return None;
            }
            let value = value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .unwrap_or(value);
            value.bytes().all(cookie_byte).then_some(value)
        })?;
    (!cookie.is_empty() && matches_token(cookie.as_bytes(), &cookie_value(token)))
        .then_some(Credential::Cookie)
}

fn matches_token(candidate: &[u8], token: &str) -> bool {
    bool::from(candidate.ct_eq(token.as_bytes()))
}

pub(super) fn write_gate(headers: &HeaderMap, token: &str, tls: bool) -> bool {
    if let Some(value) = headers.get(TOKEN_HEADER).filter(|value| !value.is_empty()) {
        return matches_token(value.as_bytes(), token);
    }
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
    else {
        return false;
    };
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|origin| origin.to_str().ok());
    let scheme = if tls { "https" } else { "http" };
    origin.is_some_and(|origin| origin.eq_ignore_ascii_case(&format!("{scheme}://{host}")))
}

// The browser treats the cookie as opaque. Leave ordinary tokens unchanged and
// reserve the encoding prefix so that two different secrets cannot share a cookie.
fn cookie_value(token: &str) -> std::borrow::Cow<'_, str> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    const PREFIX: &str = "~b64.";
    if token.starts_with(PREFIX)
        || !token
            .bytes()
            .all(|b| cookie_byte(b) && !matches!(b, b' ' | b','))
    {
        format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(token)).into()
    } else {
        token.into()
    }
}

pub(super) fn cookie(token: &str, tls: bool) -> Result<HeaderValue, String> {
    let token = cookie_value(token);
    let secure = if tls { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{TOKEN_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax{secure}"
    ))
    .map_err(|_| "web: invalid token cookie".into())
}

fn cookie_byte(byte: u8) -> bool {
    matches!(byte, b' '..=b'~') && !matches!(byte, b'"' | b';' | b'\\')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Barrier;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "arbitrate-web-auth-{}-{:016x}",
                std::process::id(),
                u64::from_ne_bytes(arbitrate_state::atomic::random_bytes_8().unwrap())
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn bind_checks_scope_before_port_syntax() {
        for addr in [
            "LOCALHOST:0",
            "127.255.255.255:0",
            "[::1]:0",
            "[::ffff:127.0.0.1]:0",
            "[::ffff:100.127.255.255]:0",
            "100.64.0.0:0",
            "100.127.255.255:0",
            "127.0.0.1:bad-port",
            "bad-address",
        ] {
            assert!(check_addr(addr).is_ok(), "{addr}");
        }
        for addr in [
            ":0",
            "0.0.0.0:0",
            "[::]:0",
            "[::ffff:192.168.0.1]:0",
            "100.63.255.255:0",
            "100.128.0.0:0",
            "192.168.0.1:0",
            "8.8.8.8:0",
            "example.org:bad-port",
        ] {
            let error = check_addr(addr).unwrap_err();
            assert!(error.contains(addr));
            assert!(error.contains("100.64.0.0/10"));
        }
    }

    #[test]
    fn host_requires_allowed_literal_in_http_authority() {
        for host in [
            "localhost",
            "LOCALHOST:8123",
            "127.0.0.1",
            "[::1]",
            "[::1]:1234",
            "[::ffff:100.64.0.1]:42",
            "100.127.255.255:1",
        ] {
            assert!(host_allowed(host), "{host}");
        }
        for host in [
            "",
            "localhost.",
            "attacker.example",
            "127.0.0.1.evil.example:8790",
            "127.0.0.1:bad",
            "localhost:123@evil.example",
            "192.168.1.5:8790",
            "100.63.255.255:8790",
            "100.128.0.0:8790",
            "[::1]:80:80",
        ] {
            assert!(!host_allowed(host), "{host}");
        }
    }

    #[test]
    fn concurrent_first_start_reads_one_fully_published_token() {
        let fixture = Fixture::new();
        let path = fixture.0.join("serve").join("web.token");
        let barrier = Barrier::new(8);
        let tokens = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        load_token(&path).unwrap()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<Vec<_>>()
        });
        let token = std::fs::read_to_string(&path).unwrap();
        assert_eq!(token.len(), 48);
        assert!(
            token
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        );
        assert!(tokens.iter().all(|candidate| candidate == &token));
        assert_eq!(load_token(&path).unwrap(), token);
        let dir = path.parent().unwrap();
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn existing_tokens_trim_or_fail_without_modifying_the_file() {
        let fixture = Fixture::new();
        let path = fixture.0.join("web.token");
        let valid = b" \tabcdefghijklmnop\r\n";
        std::fs::write(&path, valid).unwrap();
        assert_eq!(load_token(&path).unwrap(), "abcdefghijklmnop");
        assert_eq!(std::fs::read(&path).unwrap(), valid);
        for invalid in [b"short\n".as_slice(), b"abcdefghijklmnop\xff"] {
            std::fs::write(&path, invalid).unwrap();
            assert!(load_token(&path).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), invalid);
        }

        let dir = fixture.0.join("directory");
        std::fs::create_dir(&dir).unwrap();
        assert!(load_token(&dir).is_err());
        assert!(dir.is_dir());
        assert!(load_token(&path.join("token")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn dangling_symlink_is_preserved_and_its_target_stays_missing() {
        let fixture = Fixture::new();
        let missing = fixture.0.join("missing");
        let path = fixture.0.join("web.token");
        std::os::unix::fs::symlink(&missing, &path).unwrap();
        assert!(load_token(&path).is_err());
        assert_eq!(std::fs::read_link(&path).unwrap(), missing);
        assert!(!missing.exists());
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 1);
    }

    const TOKEN: &str = "abcdefghijklmnop";

    #[test]
    fn first_nonempty_credential_determines_authentication() {
        let mut headers = http::HeaderMap::new();
        headers.insert(
            http::header::COOKIE,
            http::HeaderValue::from_static(
                "seek_web_token_ignored=wrong; seek_web_token=abcdefghijklmnop",
            ),
        );
        assert_eq!(auth(&headers, "", TOKEN), Some(Credential::Cookie));
        assert_eq!(auth(&headers, "wrong", TOKEN), None);

        headers.insert(
            http::header::AUTHORIZATION,
            http::HeaderValue::from_static("Bearer wrong"),
        );
        assert_eq!(auth(&headers, "", TOKEN), None);
        assert_eq!(auth(&headers, TOKEN, TOKEN), Some(Credential::Param));

        headers.insert(
            http::header::AUTHORIZATION,
            http::HeaderValue::from_static("Bearer abcdefghijklmnop"),
        );
        assert_eq!(auth(&headers, "", TOKEN), Some(Credential::Param));
        headers.insert(
            http::header::AUTHORIZATION,
            http::HeaderValue::from_static("bearer abcdefghijklmnop"),
        );
        assert_eq!(auth(&headers, "", TOKEN), Some(Credential::Cookie));

        headers.remove(http::header::AUTHORIZATION);
        headers.insert(
            http::header::COOKIE,
            http::HeaderValue::from_static("seek_web_token_ignored=abcdefghijklmnop"),
        );
        assert_eq!(auth(&headers, "", TOKEN), None);
        headers.insert(
            http::header::COOKIE,
            http::HeaderValue::from_static("seek_web_token=wrong; seek_web_token=abcdefghijklmnop"),
        );
        assert_eq!(auth(&headers, "", TOKEN), None);
    }

    #[test]
    fn cookie_write_gate_uses_header_before_exact_origin() {
        let mut headers = http::HeaderMap::new();
        headers.insert(
            http::header::HOST,
            http::HeaderValue::from_static("LOCALHOST:8790"),
        );
        assert!(!write_gate(&headers, TOKEN, false));
        headers.insert(
            http::header::ORIGIN,
            http::HeaderValue::from_static("http://localhost"),
        );
        assert!(!write_gate(&headers, TOKEN, false));
        headers.insert(
            http::header::ORIGIN,
            http::HeaderValue::from_static("http://localhost:8790"),
        );
        assert!(write_gate(&headers, TOKEN, false));
        assert!(!write_gate(&headers, TOKEN, true));
        headers.insert("x-seek-token", http::HeaderValue::from_static("wrong"));
        assert!(!write_gate(&headers, TOKEN, false));
        headers.insert("x-seek-token", http::HeaderValue::from_static(TOKEN));
        assert!(write_gate(&headers, TOKEN, true));
        assert_eq!(auth(&headers, "", TOKEN), None);
    }

    #[test]
    fn exchange_cookie_is_host_only_session_scoped_and_tls_sensitive() {
        assert_eq!(
            cookie(TOKEN, false).unwrap(),
            "seek_web_token=abcdefghijklmnop; Path=/; HttpOnly; SameSite=Lax"
        );
        assert_eq!(
            cookie(TOKEN, true).unwrap(),
            "seek_web_token=abcdefghijklmnop; Path=/; HttpOnly; SameSite=Lax; Secure"
        );
        let unsafe_token = "abcdefghijklmnop; invalid";
        let encoded = cookie(unsafe_token, false).unwrap();
        assert!(!encoded.to_str().unwrap().contains(unsafe_token));
        let opaque = cookie_value(unsafe_token);
        assert_ne!(opaque, cookie_value(&opaque));
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, encoded);
        assert_eq!(auth(&headers, "", unsafe_token), Some(Credential::Cookie));
        assert_eq!(auth(&headers, "", &opaque), None);
        assert_eq!(auth(&HeaderMap::new(), &opaque, unsafe_token), None);
    }
}
