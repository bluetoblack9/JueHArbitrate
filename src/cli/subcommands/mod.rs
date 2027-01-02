use arbitrate_tools::routines::tick::TickOptions;

mod agents;
mod checkpoint;
mod cron;
mod hooks;
mod keys;
mod memory;
mod serve;
mod session;
mod skill;
mod worktree;

pub(crate) enum SubcommandExit {
    Ok,
    Fail(String),
    Exit(i32),
}

impl SubcommandExit {
    fn from_result(result: Result<(), String>) -> Self {
        match result {
            Ok(()) => Self::Ok,
            Err(error) => Self::Fail(error),
        }
    }

    fn into_code_with(self, on_fail: impl FnOnce(String) -> i32) -> i32 {
        match self {
            Self::Ok => 0,
            Self::Fail(error) => on_fail(error),
            Self::Exit(code) => code,
        }
    }
}

pub async fn run(verb: &str, args: &[String]) -> i32 {
    run_with_cron_options(verb, args, None).await
}

pub(crate) async fn run_with_cron_options(
    verb: &str,
    args: &[String],
    options: Option<TickOptions>,
) -> i32 {
    let outcome = match verb {
        "serve" => SubcommandExit::Exit(serve::run(args).await),
        "keys" => keys::run(
            args,
            &mut std::io::stdout().lock(),
            &mut std::io::stderr().lock(),
        ),
        "agents" => {
            let args = args.to_vec();
            SubcommandExit::from_result(
                tokio::task::spawn_blocking(move || {
                    agents::run(
                        &args,
                        &mut std::io::stdout().lock(),
                        &mut std::io::stderr().lock(),
                    )
                })
                .await
                .map_err(|error| format!("subcommand task failed: {error}"))
                .and_then(|result| result),
            )
        }
        "skill" => SubcommandExit::from_result(skill::run(args)),
        "cron" => SubcommandExit::from_result(
            cron::run(
                args,
                &mut std::io::stdout(),
                &mut std::io::stderr(),
                options,
            )
            .await,
        ),
        "hooks" => SubcommandExit::from_result(hooks::run(args).await),
        "worktree" => SubcommandExit::from_result(
            worktree::run(args, &mut std::io::stdout(), &mut std::io::stderr()).await,
        ),
        "session" => SubcommandExit::from_result(session::run(args)),
        "memory" => SubcommandExit::from_result(memory::run(args)),
        "checkpoint" | "undo" | "redo" => SubcommandExit::from_result(checkpoint::run(verb, args)),
        _ => SubcommandExit::Exit(super::stub(verb)),
    };
    outcome.into_code_with(super::fail)
}

pub async fn run_captured(verb: &str, args: &[String]) -> (String, String, Option<String>) {
    match verb {
        "agents" | "skill" | "memory" => {
            let verb = verb.to_owned();
            let args = args.to_vec();
            finish_blocking(tokio::task::spawn_blocking(move || {
                let mut out = Vec::new();
                let mut err = Vec::new();
                let result = match verb.as_str() {
                    "agents" => agents::run(&args, &mut out, &mut err),
                    "skill" => skill::run_with_io(&args, &mut out, &mut err),
                    "memory" => memory::run_with_io(&args, &mut out, &mut err),
                    _ => unreachable!(),
                };
                (out, err, result.err())
            }))
            .await
        }
        "worktree" => {
            let mut out = Vec::new();
            let mut err = Vec::new();
            let result = worktree::run(args, &mut out, &mut err).await;
            (
                String::from_utf8_lossy(&out).into_owned(),
                String::from_utf8_lossy(&err).into_owned(),
                result.err(),
            )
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

/// The storage clock has second resolution, rounding sub-second totals away from zero.
pub fn duration(value: &str) -> Result<i64, String> {
    let nanos = duration_nanos(value)?;
    let magnitude = nanos.unsigned_abs().div_ceil(1_000_000_000) as i64;
    Ok(nanos.signum() * magnitude)
}

/// Parse signed, compound flag durations using exact integer nanoseconds.
fn duration_nanos(value: &str) -> Result<i64, String> {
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
    let max_nanos = i64::MAX as u128 + u128::from(negative);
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
        // Carry from each fractional digit yields the truncated nanoseconds
        // without accumulating an unbounded numerator or rounding the input.
        let frac_part = frac_str.bytes().rev().fold(0, |carry, byte| {
            (u128::from(byte - b'0') * scale + carry) / 10
        });
        total_nanos = total_nanos
            .checked_add(whole_nanos)
            .and_then(|v| v.checked_add(frac_part))
            .ok_or_else(invalid)?;
        if total_nanos > max_nanos {
            return Err(invalid());
        }
    }

    Ok(if negative {
        -(total_nanos as i128) as i64
    } else {
        total_nanos as i64
    })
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

#[test]
fn exact_durations_keep_subsecond_resolution_and_signed_bounds() {
    for (input, nanos) in [
        ("0", 0),
        ("-1ns", -1),
        ("1h30m0.000000001s", 5_400_000_000_001),
        ("0.000000000277777777777777777778h", 1_000),
        ("0.000000000000277777777777777777778h", 1),
        ("168h", 604_800_000_000_000),
        ("9223372036854775807ns", i64::MAX),
        ("-9223372036854775808ns", i64::MIN),
    ] {
        assert_eq!(duration_nanos(input), Ok(nanos));
    }
    assert!(duration_nanos("9223372036854775808ns").is_err());
    assert!(duration_nanos("-9223372036854775809ns").is_err());
    assert!(duration_nanos("7d").is_err());
}

#[test]
fn subcommand_exit_preserves_direct_codes_without_reprinting() {
    let mut printed = Vec::new();
    let code_ok = SubcommandExit::Ok.into_code_with(|msg| {
        printed.push(msg);
        1
    });
    assert_eq!(code_ok, 0);
    assert!(printed.is_empty());

    let code_direct = SubcommandExit::Exit(2).into_code_with(|msg| {
        printed.push(msg);
        1
    });
    assert_eq!(code_direct, 2);
    assert!(printed.is_empty());

    let code_fail = SubcommandExit::Fail("boom".to_owned()).into_code_with(|msg| {
        printed.push(msg);
        1
    });
    assert_eq!(code_fail, 1);
    assert_eq!(printed, vec!["boom"]);
}
