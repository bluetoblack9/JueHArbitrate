mod checkpoint;
mod hooks;
mod memory;
mod session;
mod skill;

pub async fn run(verb: &str, args: &[String]) -> i32 {
    let result = match verb {
        "skill" => skill::run(args),
        "hooks" => hooks::run(args).await,
        "session" => session::run(args),
        "memory" => memory::run(args),
        "checkpoint" | "undo" | "redo" => checkpoint::run(verb, args),
        _ => return super::stub(verb),
    };
    result.map_or_else(super::fail, |()| 0)
}

pub async fn run_captured(verb: &str, args: &[String]) -> (String, String, Option<String>) {
    match verb {
        "skill" | "memory" => {
            let verb = verb.to_owned();
            let args = args.to_vec();
            finish_blocking(tokio::task::spawn_blocking(move || {
                let mut out = Vec::new();
                let mut err = Vec::new();
                let result = match verb.as_str() {
                    "skill" => skill::run_with_io(&args, &mut out, &mut err),
                    "memory" => memory::run_with_io(&args, &mut out, &mut err),
                    _ => unreachable!(),
                };
                (out, err, result.err())
            }))
            .await
        }
        "hooks" => {
            let is_async = matches!(
                args.first().map(String::as_str),
                Some("list" | "ls" | "check")
            );
            if is_async {
                let mut out = Vec::new();
                let mut err = Vec::new();
                let result = hooks::run_with_io(args, &mut out, &mut err).await;
                (
                    String::from_utf8_lossy(&out).into_owned(),
                    String::from_utf8_lossy(&err).into_owned(),
                    result.err(),
                )
            } else {
                let args = args.to_vec();
                finish_blocking(tokio::task::spawn_blocking(move || {
                    let mut out = Vec::new();
                    let mut err = Vec::new();
                    let result = hooks::run_sync_with_io(&args, &mut out, &mut err);
                    (out, err, result.err())
                }))
                .await
            }
        }
        _ => (
            String::new(),
            String::new(),
            Some(format!("unsupported subcommand {verb:?}")),
        ),
    }
}

async fn finish_blocking(
    handle: tokio::task::JoinHandle<(Vec<u8>, Vec<u8>, Option<String>)>,
) -> (String, String, Option<String>) {
    match handle.await {
        Ok((out, err, error)) => (
            String::from_utf8_lossy(&out).into_owned(),
            String::from_utf8_lossy(&err).into_owned(),
            error,
        ),
        Err(error) => (
            String::new(),
            String::new(),
            Some(format!("subcommand task failed: {error}")),
        ),
    }
}

/// Parse signed, compound flag durations using exact integer nanoseconds.
/// The storage clock has second resolution, rounding sub-second totals away from zero.
pub fn duration(value: &str) -> Result<i64, String> {
    const MAX_NANOS: u128 = i64::MAX as u128;
    const UNITS: [(&str, u128); 8] = [
        ("ns", 1),
        ("us", 1_000),
        ("µs", 1_000),
        ("μs", 1_000),
        ("ms", 1_000_000),
        ("s", 1_000_000_000),
        ("m", 60 * 1_000_000_000),
        ("h", 3600 * 1_000_000_000),
    ];

    let invalid = || format!("invalid duration {value:?}");
    let negative = value.starts_with('-');
    let mut input = value.strip_prefix(['-', '+']).unwrap_or(value);
    if input == "0" {
        return Ok(0);
    }
    if input.is_empty() {
        return Err(invalid());
    }

    let mut total_nanos: u128 = 0;
    while !input.is_empty() {
        let pos = input
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .ok_or_else(invalid)?;
        let number = &input[..pos];
        if number.is_empty() || number == "." {
            return Err(invalid());
        }
        let (int_str, frac_str) = match number.split_once('.') {
            Some((i, f)) => {
                if f.contains('.') {
                    return Err(invalid());
                }
                (i, f)
            }
            None => (number, ""),
        };
        let int_part: u128 = if int_str.is_empty() {
            0
        } else {
            int_str.parse().map_err(|_| invalid())?
        };
        let units = &input[pos..];
        let (unit, scale) = UNITS
            .into_iter()
            .find(|(unit, _)| units.starts_with(unit))
            .ok_or_else(invalid)?;
        input = &units[unit.len()..];

        let whole_nanos = int_part.checked_mul(scale).ok_or_else(invalid)?;
        let mut frac_nanos: u128 = 0;
        let mut frac_scale: u128 = 1;
        let mut overflow = false;
        for byte in frac_str.bytes() {
            let digit = u128::from(byte - b'0');
            if !overflow {
                if let Some(next_scale) = frac_scale.checked_mul(10)
                    && next_scale <= 1_000_000_000_000_000_000
                {
                    frac_nanos = frac_nanos * 10 + digit;
                    frac_scale = next_scale;
                } else {
                    overflow = true;
                }
            }
        }
        let frac_part = if frac_nanos == 0 {
            0
        } else {
            // Exact integer division matching Go's fractional-nanosecond truncation.
            frac_nanos.checked_mul(scale).ok_or_else(invalid)? / frac_scale
        };
        total_nanos = total_nanos
            .checked_add(whole_nanos)
            .and_then(|v| v.checked_add(frac_part))
            .ok_or_else(invalid)?;
        if total_nanos > MAX_NANOS {
            return Err(invalid());
        }
    }

    let rounded = if total_nanos == 0 {
        0
    } else {
        ((total_nanos - 1) / 1_000_000_000 + 1) as i64
    };
    Ok(if negative { -rounded } else { rounded })
}

#[test]
fn durations_accept_compound_units_not_bare_integers() {
    assert_eq!(duration("1h30m").unwrap(), 5400);
    assert_eq!(duration("-1.5m").unwrap(), -90);
    assert_eq!(duration("1.1m").unwrap(), 66);
    assert_eq!(duration("1.1h").unwrap(), 3960);
    assert_eq!(duration("0.1m0.2m").unwrap(), 18);
    assert_eq!(duration("1ns").unwrap(), 1);
    assert_eq!(duration("0").unwrap(), 0);
    assert!(duration(".").is_err());
    assert!(duration("42").is_err());
    assert!(duration("1d").is_err());
}
