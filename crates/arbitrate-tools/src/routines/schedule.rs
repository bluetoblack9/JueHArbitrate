//! Pure-std UTC schedule expression parsing and evaluation (`@every`, aliases, 5-field cron).

use arbitrate_state::atomic::civil_from_unix_secs;

use super::RoutineError;

/// Minimum allowed `@every` interval in seconds (1 minute).
pub const MIN_SCHEDULE_SECS: i64 = 60;

const NANOS_PER_SEC: u128 = 1_000_000_000;
const MIN_SCHEDULE_NANOS: u128 = (MIN_SCHEDULE_SECS as u128) * NANOS_PER_SEC;
const MAX_CRON_SEARCH_MINUTES: usize = 366 * 24 * 60 * 4;

/// Parsed 5-field cron bitmask expression (`minute hour day-of-month month day-of-week`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpr {
    pub minute: u64,
    pub hour: u64,
    pub day_of_month: u64,
    pub month: u64,
    pub day_of_week: u64,
}

impl CronExpr {
    /// Returns the next UTC Unix timestamp strictly after `after_unix_secs` matching all 5 fields.
    pub fn next(&self, after_unix_secs: i64) -> Option<i64> {
        if self.minute == 0
            || self.hour == 0
            || self.day_of_month == 0
            || self.month == 0
            || self.day_of_week == 0
        {
            return None;
        }
        let rem = after_unix_secs.rem_euclid(60);
        let mut t = after_unix_secs.checked_sub(rem)?.checked_add(60)?;
        for _ in 0..MAX_CRON_SEARCH_MINUTES {
            if self.matches_utc(t) {
                return Some(t);
            }
            t = t.checked_add(60)?;
        }
        None
    }

    fn matches_utc(&self, unix_secs: i64) -> bool {
        let (_year, month, day, hour, minute, _second) = civil_from_unix_secs(unix_secs);
        let days = i128::from(unix_secs).div_euclid(86_400);
        // 1970-01-01 was Thursday (4), with 0 = Sunday .. 6 = Saturday.
        let weekday = (days + 4).rem_euclid(7) as u32;
        has_bit(self.minute, minute)
            && has_bit(self.hour, hour)
            && has_bit(self.day_of_month, day)
            && has_bit(self.month, month)
            && has_bit(self.day_of_week, weekday)
    }
}

/// Parsed schedule expression (`@every <duration>`, alias, or 5-field cron).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Schedule {
    raw: String,
    every_secs: Option<i64>,
    cron: Option<CronExpr>,
}

impl Schedule {
    /// Parses a schedule string (`@hourly`, `@daily`, `@midnight`, `@weekly`, `@every <dur>`,
    /// or 5-field cron).
    pub fn parse(raw: &str) -> Result<Self, RoutineError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(RoutineError::InvalidSchedule(
                "routines: empty schedule; try `@every 5m` / `@hourly` / `@daily` / `@weekly` or a 5-field cron expression".into(),
            ));
        }

        if let Some(secs) = alias_interval_secs(trimmed) {
            return Ok(Self {
                raw: trimmed.to_owned(),
                every_secs: Some(secs),
                cron: None,
            });
        }

        if let Some(rest) = trimmed.strip_prefix("@every ") {
            let dur_str = rest.trim();
            let nanos = parse_go_duration_nanos(dur_str).map_err(|msg| {
                RoutineError::InvalidSchedule(format!(
                    "routines: bad @every duration {trimmed:?}: {msg} (use Go syntax: 30s, 5m, 2h30m, 24h)"
                ))
            })?;
            if nanos < MIN_SCHEDULE_NANOS {
                return Err(RoutineError::InvalidSchedule(format!(
                    "routines: schedule {trimmed:?} resolves below floor; minimum is 1m0s"
                )));
            }
            if nanos % NANOS_PER_SEC != 0 {
                return Err(RoutineError::InvalidSchedule(format!(
                    "routines: schedule {trimmed:?} must be a whole number of seconds (sub-second remainders are not supported)"
                )));
            }
            let secs = i64::try_from(nanos / NANOS_PER_SEC).map_err(|_| {
                RoutineError::InvalidSchedule(format!(
                    "routines: schedule {trimmed:?} duration overflows i64 seconds"
                ))
            })?;
            return Ok(Self {
                raw: trimmed.to_owned(),
                every_secs: Some(secs),
                cron: None,
            });
        }

        if !trimmed.starts_with('@') {
            let field_count = trimmed.split_whitespace().count();
            if field_count > 1 {
                let cron = parse_cron_expr(trimmed).map_err(|msg| {
                    RoutineError::InvalidSchedule(format!(
                        "routines: {msg}; try `@every <duration>` instead, or check field syntax (*/N, N-M, N-M/S, comma lists)"
                    ))
                })?;
                return Ok(Self {
                    raw: trimmed.to_owned(),
                    every_secs: None,
                    cron: Some(cron),
                });
            }
        }

        Err(RoutineError::InvalidSchedule(format!(
            "routines: unknown schedule {trimmed:?}; try `@every 5m` / `@hourly` / `@daily` / `@weekly` or a 5-field cron expression"
        )))
    }

    /// Returns the next fire timestamp (UTC Unix seconds) strictly after `after_unix_secs`.
    pub fn next(&self, after_unix_secs: i64) -> Option<i64> {
        if let Some(cron) = &self.cron {
            return cron.next(after_unix_secs);
        }
        let every = self.every_secs?;
        if every <= 0 {
            return None;
        }
        after_unix_secs.checked_add(every)
    }

    pub fn is_zero(&self) -> bool {
        self.every_secs.is_none() && self.cron.is_none() && self.raw.is_empty()
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    pub fn every_secs(&self) -> Option<i64> {
        self.every_secs
    }

    pub fn cron(&self) -> Option<&CronExpr> {
        self.cron.as_ref()
    }
}

/// Formats a non-negative whole-second duration in Go `time.Duration.String()` form
/// (e.g. `60 -> "1m0s"`, `90 -> "1m30s"`, `300 -> "5m0s"`, `3600 -> "1h0m0s"`).
pub fn format_go_duration_secs(secs: i64) -> String {
    if secs <= 0 {
        return "0s".into();
    }
    let hours = secs / 3_600;
    let mins = (secs % 3_600) / 60;
    let rem_secs = secs % 60;
    if hours > 0 {
        format!("{hours}h{mins}m{rem_secs}s")
    } else if mins > 0 {
        format!("{mins}m{rem_secs}s")
    } else {
        format!("{rem_secs}s")
    }
}

fn alias_interval_secs(s: &str) -> Option<i64> {
    match s {
        "@hourly" => Some(3_600),
        "@daily" | "@midnight" => Some(86_400),
        "@weekly" => Some(7 * 86_400),
        _ => None,
    }
}

fn has_bit(mask: u64, n: u32) -> bool {
    n < 64 && ((mask >> n) & 1) == 1
}

/// Parses a strictly positive Go duration string into exact nanoseconds (`u128`).
fn parse_go_duration_nanos(input: &str) -> Result<u128, String> {
    if input.is_empty() {
        return Err("empty duration".into());
    }
    if input.starts_with('-') {
        return Err("negative duration not allowed".into());
    }
    let mut rest = input.strip_prefix('+').unwrap_or(input);
    if rest.is_empty() {
        return Err("empty duration".into());
    }
    if rest == "0" {
        return Ok(0);
    }

    let mut total: u128 = 0;
    while !rest.is_empty() {
        // Parse integer part and optional decimal fraction without floating-point rounding.
        let int_end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        let int_str = &rest[..int_end];
        rest = &rest[int_end..];

        let mut frac_str = "";
        if let Some(after_dot) = rest.strip_prefix('.') {
            let frac_end = after_dot
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(after_dot.len());
            frac_str = &after_dot[..frac_end];
            rest = &after_dot[frac_end..];
        }

        if int_str.is_empty() && frac_str.is_empty() {
            return Err(format!("invalid duration near {rest:?}"));
        }

        let unit_end = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        let unit = &rest[..unit_end];
        rest = &rest[unit_end..];
        if unit.is_empty() {
            return Err("missing unit in duration".into());
        }

        let unit_nanos: u128 = match unit {
            "ns" => 1,
            "us" | "µs" | "μs" => 1_000,
            "ms" => 1_000_000,
            "s" => NANOS_PER_SEC,
            "m" => 60 * NANOS_PER_SEC,
            "h" => 3_600 * NANOS_PER_SEC,
            _ => return Err(format!("unknown unit {unit:?}")),
        };

        let int_val: u128 = if int_str.is_empty() {
            0
        } else {
            int_str
                .parse::<u128>()
                .map_err(|_| format!("duration integer overflow: {int_str}"))?
        };
        let int_part = int_val
            .checked_mul(unit_nanos)
            .ok_or_else(|| "duration overflow".to_owned())?;
        total = total
            .checked_add(int_part)
            .ok_or_else(|| "duration overflow".to_owned())?;

        if !frac_str.is_empty() {
            // Exact base-10 fractional scaling: cap scale at 10^18 (well beyond nanosecond
            // precision for `h` = 3.6e12 ns) so long trailing decimals never overflow u128.
            const MAX_FRAC_SCALE: u128 = 1_000_000_000_000_000_000;
            let mut scale: u128 = 1;
            let mut frac_num: u128 = 0;
            for b in frac_str.bytes() {
                let d = u128::from(b - b'0');
                if scale < MAX_FRAC_SCALE {
                    scale *= 10;
                    frac_num = frac_num * 10 + d;
                } else {
                    break;
                }
            }
            let prod = frac_num
                .checked_mul(unit_nanos)
                .ok_or_else(|| "duration fractional overflow".to_owned())?;
            let frac_nanos = prod / scale;
            total = total
                .checked_add(frac_nanos)
                .ok_or_else(|| "duration overflow".to_owned())?;
        }
    }
    Ok(total)
}

fn parse_cron_expr(raw: &str) -> Result<CronExpr, String> {
    let fields: Vec<&str> = raw.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(format!(
            "cron expression must have 5 fields (minute hour day-of-month month day-of-week), got {}",
            fields.len()
        ));
    }

    let minute = parse_cron_field(fields[0], 0, 59, None)
        .map_err(|e| format!("bad minute field {:?}: {e}", fields[0]))?;
    let hour = parse_cron_field(fields[1], 0, 23, None)
        .map_err(|e| format!("bad hour field {:?}: {e}", fields[1]))?;
    let day_of_month = parse_cron_field(fields[2], 1, 31, None)
        .map_err(|e| format!("bad day-of-month field {:?}: {e}", fields[2]))?;
    let month = parse_cron_field(fields[3], 1, 12, Some(month_name))
        .map_err(|e| format!("bad month field {:?}: {e}", fields[3]))?;
    let day_of_week = parse_cron_field(fields[4], 0, 6, Some(weekday_name))
        .map_err(|e| format!("bad day-of-week field {:?}: {e}", fields[4]))?;

    Ok(CronExpr {
        minute,
        hour,
        day_of_month,
        month,
        day_of_week,
    })
}

fn month_name(lower: &str) -> Option<u32> {
    match lower {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

fn weekday_name(lower: &str) -> Option<u32> {
    match lower {
        "sun" => Some(0),
        "mon" => Some(1),
        "tue" => Some(2),
        "wed" => Some(3),
        "thu" => Some(4),
        "fri" => Some(5),
        "sat" => Some(6),
        _ => None,
    }
}

type NameLookup = fn(&str) -> Option<u32>;

fn parse_cron_field(
    field: &str,
    min: u32,
    max: u32,
    names: Option<NameLookup>,
) -> Result<u64, String> {
    let mut mask: u64 = 0;
    for part in field.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err("empty field part".into());
        }
        mask |= parse_cron_item(part, min, max, names)?;
    }
    if mask == 0 {
        return Err("no valid values in field".into());
    }
    Ok(mask)
}

fn parse_cron_item(
    item: &str,
    min: u32,
    max: u32,
    names: Option<NameLookup>,
) -> Result<u64, String> {
    if item == "*" {
        return Ok(cron_step(min, max, 1));
    }

    let lower = item.to_ascii_lowercase();
    if let Some(lookup) = names {
        if let Some(v) = lookup(&lower) {
            if v < min || v > max {
                return Err(format!("name value {v} out of range [{min}-{max}]"));
            }
            return Ok(1u64 << v);
        }
        if lower.contains('-')
            && !lower.contains('/')
            && let Ok(mask) = parse_cron_name_range(&lower, lookup, min, max)
        {
            return Ok(mask);
        }
    }

    if let Some(step_str) = item.strip_prefix("*/") {
        let step = step_str
            .parse::<u32>()
            .ok()
            .filter(|&s| s > 0)
            .ok_or_else(|| format!("bad step {step_str:?}"))?;
        return Ok(cron_step(min, max, step));
    }

    if let Some((range_part, step_str)) = item.split_once('/') {
        let step = step_str
            .parse::<u32>()
            .ok()
            .filter(|&s| s > 0)
            .ok_or_else(|| format!("bad step {step_str:?}"))?;
        let range_mask = if let Some(lookup) = names {
            parse_cron_name_range(&range_part.to_ascii_lowercase(), lookup, min, max)
                .or_else(|_| parse_cron_range(range_part, min, max))?
        } else {
            parse_cron_range(range_part, min, max)?
        };
        return Ok(apply_step(range_mask, step as usize));
    }

    if item.contains('-') {
        return parse_cron_range(item, min, max);
    }

    let v = item
        .parse::<u32>()
        .map_err(|_| format!("bad value {item:?}"))?;
    if v < min || v > max {
        return Err(format!("value {v} out of range [{min}-{max}]"));
    }
    Ok(1u64 << v)
}

fn parse_cron_name_range(
    lower: &str,
    lookup: NameLookup,
    min: u32,
    max: u32,
) -> Result<u64, String> {
    let (a, b) = lower
        .split_once('-')
        .ok_or_else(|| "not a name range".to_owned())?;
    let mut lo = lookup(a).ok_or_else(|| format!("unknown name {a:?}"))?;
    let mut hi = lookup(b).ok_or_else(|| format!("unknown name {b:?}"))?;
    if lo < min || lo > max || hi < min || hi > max {
        return Err(format!("name range {lo}-{hi} out of bounds [{min}-{max}]"));
    }
    if lo > hi {
        std::mem::swap(&mut lo, &mut hi);
    }
    let mut mask = 0u64;
    for i in lo..=hi {
        mask |= 1u64 << i;
    }
    Ok(mask)
}

fn parse_cron_range(s: &str, min: u32, max: u32) -> Result<u64, String> {
    let (a, b) = s
        .split_once('-')
        .ok_or_else(|| format!("bad range {s:?}"))?;
    let lo = a
        .parse::<u32>()
        .map_err(|_| format!("bad range start {a:?}"))?;
    let hi = b
        .parse::<u32>()
        .map_err(|_| format!("bad range end {b:?}"))?;
    if lo < min || hi > max || lo > hi {
        return Err(format!("range {lo}-{hi} out of bounds [{min}-{max}]"));
    }
    let mut mask = 0u64;
    for i in lo..=hi {
        mask |= 1u64 << i;
    }
    Ok(mask)
}

fn cron_step(min: u32, max: u32, step: u32) -> u64 {
    let mut mask = 0u64;
    let mut i = min;
    while i <= max {
        mask |= 1u64 << i;
        match i.checked_add(step) {
            Some(next) => i = next,
            None => break,
        }
    }
    mask
}

fn apply_step(mask: u64, step: usize) -> u64 {
    let mut result = 0u64;
    let mut idx = 0usize;
    for bit in 0..64u32 {
        if ((mask >> bit) & 1) == 1 {
            if idx.is_multiple_of(step) {
                result |= 1u64 << bit;
            }
            idx += 1;
        }
    }
    result
}
