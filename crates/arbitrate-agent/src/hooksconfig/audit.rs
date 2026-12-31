use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::Arc;

use arbitrate_core::paths::Paths;
use arbitrate_state::atomic;
use serde::{Deserialize, Serialize};

use super::Event;
use super::private::{ensure_parent, open_private};

const VERSION: u32 = 1;
const BROWSE_LINE_LIMIT: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub session_id: String,
    pub event: Event,
    pub hook: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tool: String,
    pub exit_code: i32,
    pub denied: bool,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub injected_bytes: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditRow {
    pub schema_version: u32,
    pub ts: i64,
    #[serde(flatten)]
    pub entry: AuditEntry,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AuditQuery<'a> {
    pub since: Option<i64>,
    pub tool: Option<&'a str>,
    pub denied_only: bool,
    pub limit: usize,
}

/// Opens files only for individual operations and releases each handle on return.
#[derive(Clone)]
pub struct AuditLog {
    path: PathBuf,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl AuditLog {
    pub fn for_session(paths: &Paths, save: bool) -> Option<Self> {
        save.then(|| Self::with_clock(paths, atomic::unix_now_secs))
    }

    pub fn with_clock(paths: &Paths, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        Self {
            path: paths.hooks_audit_log(),
            clock: Arc::new(clock),
        }
    }

    pub fn append(&self, entry: AuditEntry) -> io::Result<()> {
        let mut line = serde_json::to_vec(&AuditRow {
            schema_version: VERSION,
            ts: (self.clock)(),
            entry,
        })?;
        line.push(b'\n');
        ensure_parent(&self.path)?;
        let mut file = open_private(&self.path)?;
        file.lock()?;
        let length = file.seek(SeekFrom::End(0))?;
        if length > 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            if last != [b'\n'] {
                return Err(invalid_audit("unterminated audit row"));
            }
        }
        if let Err(err) = file.write_all(&line) {
            if let Err(rollback) = file.set_len(length) {
                return Err(io::Error::other(format!(
                    "append failed: {err}; rollback failed: {rollback}"
                )));
            }
            return Err(err);
        }
        Ok(())
    }

    pub fn read(&self) -> io::Result<Vec<AuditRow>> {
        let Some(mut reader) = self.open_reader()? else {
            return Ok(Vec::new());
        };
        let mut bytes = Vec::new();
        let mut rows = Vec::new();
        while reader.read_until(b'\n', &mut bytes)? != 0 {
            let number = rows.len() + 1;
            if bytes.last() != Some(&b'\n') {
                return Err(invalid_audit(format!(
                    "audit line {number} is unterminated"
                )));
            }
            let row: AuditRow = serde_json::from_slice(&bytes)
                .map_err(|err| invalid_audit(format!("audit line {number}: {err}")))?;
            if row.schema_version != VERSION {
                return Err(invalid_audit(format!(
                    "audit line {number}: unsupported version {}",
                    row.schema_version
                )));
            }
            rows.push(row);
            bytes.clear();
        }
        Ok(rows)
    }

    /// Visits browsable rows in file order with the shared audit file lock held.
    /// Corrupt or partial rows are skipped. Invalid schema versions and
    /// overlong lines fail the scan.
    pub fn browse(&self, mut visit: impl FnMut(AuditRow)) -> io::Result<()> {
        let Some(mut reader) = self.open_reader()? else {
            return Ok(());
        };
        let mut bytes = Vec::new();
        let mut number = 0;
        while reader
            .by_ref()
            .take(BROWSE_LINE_LIMIT as u64)
            .read_until(b'\n', &mut bytes)?
            != 0
        {
            number += 1;
            if bytes.len() == BROWSE_LINE_LIMIT && bytes.last() != Some(&b'\n') {
                return Err(invalid_audit(format!(
                    "audit line {number}: exceeds {BROWSE_LINE_LIMIT}-byte scanner buffer"
                )));
            }
            if let Some(row) = browse_row(&bytes, number)? {
                visit(row);
            }
            bytes.clear();
        }
        Ok(())
    }

    fn open_reader(&self) -> io::Result<Option<BufReader<File>>> {
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        file.lock_shared()?;
        Ok(Some(BufReader::new(file)))
    }

    pub fn query(&self, query: AuditQuery<'_>) -> io::Result<Vec<AuditRow>> {
        let mut rows = self.read()?;
        rows.retain(|row| {
            query.since.is_none_or(|since| row.ts >= since)
                && query.tool.is_none_or(|tool| row.entry.tool == tool)
                && (!query.denied_only || row.entry.denied)
        });
        if query.limit != 0 {
            rows.drain(..rows.len().saturating_sub(query.limit));
        }
        rows.sort_by_key(|row| Reverse(row.ts));
        Ok(rows)
    }

    /// Averages over the last `limit` rows of the complete log. Zero uses all rows.
    pub fn average_duration(&self, limit: usize) -> io::Result<BTreeMap<String, f64>> {
        let rows = self.read()?;
        let start = if limit == 0 {
            0
        } else {
            rows.len().saturating_sub(limit)
        };
        let mut totals = BTreeMap::new();
        for row in &rows[start..] {
            let (duration, count) = totals
                .entry(row.entry.hook.clone())
                .or_insert((0_u128, 0_usize));
            *duration += u128::from(row.entry.duration_ms);
            *count += 1;
        }
        Ok(totals
            .into_iter()
            .map(|(hook, (duration, count))| (hook, duration as f64 / count as f64))
            .collect())
    }
}

fn browse_row(bytes: &[u8], number: usize) -> io::Result<Option<AuditRow>> {
    match serde_json::from_slice::<AuditRow>(bytes) {
        Ok(row) if row.schema_version == VERSION => Ok(Some(row)),
        Ok(row) => Err(invalid_audit(format!(
            "audit line {number}: unsupported version {}",
            row.schema_version
        ))),
        Err(_) => {
            // Check the schema independently of required payload fields. A
            // recognized row with a damaged payload may still be skipped.
            if let Ok(fields) =
                serde_json::from_slice::<BTreeMap<String, Box<serde_json::value::RawValue>>>(bytes)
                && fields
                    .get("schema_version")
                    .and_then(|raw| serde_json::from_str::<u32>(raw.get()).ok())
                    != Some(VERSION)
            {
                return Err(invalid_audit(format!(
                    "audit line {number}: missing or unsupported schema_version"
                )));
            }
            Ok(None)
        }
    }
}

fn invalid_audit(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
