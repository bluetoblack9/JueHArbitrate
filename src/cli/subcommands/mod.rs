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

/// Parse signed, compound flag durations. The storage clock has second resolution.
pub fn duration(value: &str) -> Result<i64, String> {
    let invalid = || format!("invalid duration {value:?}");
    let mut input = value.strip_prefix(['-', '+']).unwrap_or(value);
    if input == "0" {
        return Ok(0);
    }
    if input.is_empty() {
        return Err(invalid());
    }
    let mut seconds = 0.0;
    while !input.is_empty() {
        let pos = input
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .ok_or_else(invalid)?;
        let amount = input[..pos].parse::<f64>().map_err(|_| invalid())?;
        let units = &input[pos..];
        let (unit, scale) = [
            ("ns", 1e-9),
            ("us", 1e-6),
            ("µs", 1e-6),
            ("μs", 1e-6),
            ("ms", 0.001),
            ("s", 1.),
            ("m", 60.),
            ("h", 3600.),
        ]
        .into_iter()
        .find(|(unit, _)| units.starts_with(unit))
        .ok_or_else(invalid)?;
        input = &units[unit.len()..];
        seconds += amount * scale;
    }
    if seconds > i64::MAX as f64 / 1e9 {
        return Err(invalid());
    }
    let rounded = seconds.ceil() as i64;
    Ok(if value.starts_with('-') {
        -rounded
    } else {
        rounded
    })
}

#[test]
fn durations_accept_compound_units_not_bare_integers() {
    assert_eq!(duration("1h30m").unwrap(), 5400);
    assert_eq!(duration("-1.5m").unwrap(), -90);
    assert_eq!(duration("0").unwrap(), 0);
    assert!(duration("42").is_err());
    assert!(duration("1d").is_err());
}
