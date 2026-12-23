use super::*;

pub(super) fn text(p: &Path) -> Res<&str> {
    p.to_str()
        .ok_or_else(|| "unrepresentable worktree path".into())
}
pub(super) fn line(bytes: &[u8]) -> Res<&str> {
    let line = std::str::from_utf8(bytes).map_err(err)?;
    let line = line.strip_suffix('\n').unwrap_or(line);
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.is_empty() || line.contains(['\n', '\r', '\0']) {
        return Err("expected a single Git output line".into());
    }
    Ok(line)
}
pub(super) fn oid(bytes: &[u8]) -> Res<&str> {
    let id = line(bytes)?;
    if !matches!(id.len(), 40 | 64) || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid Git object id".into());
    }
    Ok(id)
}
pub(super) fn missing(path: &Path) -> Res<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(err(e)),
    }
}

/// Resolve existing ancestors even if the project has never created its state root.
pub(super) fn canonical(path: &Path) -> Res<PathBuf> {
    let mut current = std::path::absolute(path).map_err(err)?;
    let mut tail = Vec::new();
    loop {
        match canonical_project_root(&current) {
            Ok(mut abs) => {
                abs.extend(tail.into_iter().rev());
                return Ok(abs);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && missing(&current)? => {
                tail.push(
                    current
                        .file_name()
                        .ok_or("invalid worktree path")?
                        .to_owned(),
                );
                current.pop();
            }
            Err(e) => return Err(err(e)),
        }
    }
}

/// IDs encode UTC seconds. Round-trip the calendar to reject impossible dates.
pub(super) fn timestamp(name: &str, width: usize) -> Option<i64> {
    if !name.is_ascii()
        || name.len() != 16 + width
        || name.as_bytes()[8] != b'-'
        || name.as_bytes()[15] != b'-'
        || !name[16..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return None;
    }
    let n = |a, b| name[a..b].parse::<i64>().ok();
    let (year, month, day) = (n(0, 4)?, n(4, 6)?, n(6, 8)?);
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let y = year.rem_euclid(400);
    let m = if month > 2 { month - 3 } else { month + 9 };
    let days = era * 146097 + y * 365 + y / 4 - y / 100 + (153 * m + 2) / 5 + day - 1 - 719468;
    let secs = days * 86400 + n(9, 11)? * 3600 + n(11, 13)? * 60 + n(13, 15)?;
    (atomic::format_compact_utc(secs).ok()? == name[..15]).then_some(secs)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Entry {
    pub path: PathBuf,
    pub head: String,
    pub branch: String,
    pub locked: bool,
    pub prunable: bool,
}

pub(super) fn entries(bytes: &[u8]) -> Res<Vec<Entry>> {
    let mut rows = Vec::new();
    if !bytes.is_empty() && bytes.last() != Some(&0) {
        return Err("truncated worktree list".into());
    }
    let mut fields = bytes.split(|b| *b == 0).peekable();
    while let Some(field) = fields.next() {
        if field.is_empty() {
            continue;
        }
        let path = std::str::from_utf8(field)
            .map_err(err)?
            .strip_prefix("worktree ")
            .ok_or("missing worktree path")?;
        let path = Path::new(path);
        if !path.is_absolute() {
            return Err("non-absolute git worktree path".into());
        }
        let mut row = Entry {
            path: canonical(path)?,
            ..Entry::default()
        };
        let mut detached = false;
        let mut bare = false;
        for f in fields.by_ref() {
            if f.is_empty() {
                break;
            }
            let f = std::str::from_utf8(f).map_err(err)?;
            if let Some(head) = f.strip_prefix("HEAD ") {
                row.head = oid(head.as_bytes())?.into();
            } else if let Some(branch) = f.strip_prefix("branch refs/heads/") {
                row.branch = branch.into();
            } else if f == "detached" {
                detached = true;
            } else if f == "bare" {
                bare = true;
            } else if f == "locked" || f.starts_with("locked ") {
                row.locked = true;
            } else if f == "prunable" || f.starts_with("prunable ") {
                row.prunable = true;
            } else {
                return Err("invalid worktree list field".into());
            }
        }
        if !bare && (row.head.is_empty() || row.branch.is_empty() != detached) {
            return Err("incomplete worktree entry".into());
        }
        rows.push(row);
    }
    Ok(rows)
}

pub(super) fn changes(bytes: &[u8]) -> Res<usize> {
    if bytes.is_empty() {
        return Ok(0);
    }
    if bytes.last() != Some(&0) {
        return Err("truncated git status".into());
    }
    let mut items = bytes[..bytes.len() - 1].split(|b| *b == 0);
    let mut count = 0;
    while let Some(row) = items.next() {
        if row.len() < 4 || row[2] != b' ' {
            return Err("malformed git status".into());
        }
        if row[..2].iter().any(|b| matches!(b, b'R' | b'C'))
            && items.next().is_none_or(<[u8]>::is_empty)
        {
            return Err("truncated git rename".into());
        }
        count += 1;
    }
    Ok(count)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_age_and_porcelain_records() {
        assert_eq!(timestamp("19700101-000000-abcdef", 6), Some(0));
        assert!(timestamp("20250229-000000-abcdef", 6).is_none());
        assert!(timestamp("20240229-000000-abcdef", 6).is_some());
        assert!(timestamp("20240229-000000-Abcdef", 6).is_none());
        assert_eq!(changes(b"R  new\0old\0?? b\nc\0").unwrap(), 2);
        assert!(changes(b"R  new\0").is_err());
        assert!(entries(b"worktree broken").is_err());
    }
}
