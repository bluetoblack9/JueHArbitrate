use super::UpgradeError;

fn current_token(current: &str) -> &str {
    let value = current.trim();
    value
        .strip_prefix("arbitrate ")
        .unwrap_or(value)
        .split([' ', '·', '\t'])
        .next()
        .unwrap_or_default()
}

fn development(s: &str) -> bool {
    matches!(s, "" | "dev" | "unknown" | "(devel)")
        || s.strip_prefix('v').unwrap_or(s).starts_with("0.0.0-")
}

pub(super) fn is_dev(current: &str, release: bool) -> bool {
    !release || development(current_token(current))
}

fn identifiers(value: &str, pre: bool) -> bool {
    value.split('.').all(|part| {
        !part.is_empty()
            && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !(pre
                && part.len() > 1
                && part.starts_with('0')
                && part.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn parse(value: &str) -> Option<([u64; 3], &str)> {
    let base = match value.split_once('+') {
        Some((base, build)) if identifiers(build, false) => base,
        Some(_) => return None,
        None => value,
    };
    let (numbers, pre) = match base.split_once('-') {
        Some((nums, pre)) if identifiers(pre, true) => (nums, pre),
        Some(_) => return None,
        None => (base, ""),
    };
    let mut parts = numbers.split('.');
    let mut core = [0; 3];
    for number in &mut core {
        let s = parts.next()?;
        if (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *number = s.parse().ok()?;
    }
    parts.next().is_none().then_some((core, pre))
}

pub(super) fn parse_tag(tag: &str) -> Result<&str, UpgradeError> {
    let value = tag.strip_prefix('v').unwrap_or(tag);
    parse(value)
        .map(|_| value)
        .ok_or_else(|| UpgradeError::Verification("invalid release tag".into()))
}

pub(super) fn newer(current: &str, tag: &str) -> Result<bool, UpgradeError> {
    let key = |s: &str| {
        parse(s.strip_prefix('v').unwrap_or(s))
            .map(|(core, pre)| (core, pre.is_empty(), pre.to_owned()))
            .ok_or_else(|| UpgradeError::Verification("invalid version".into()))
    };
    let target = key(tag)?;
    let token = current_token(current);
    Ok(development(token) || key(token)? < target)
}
