use super::{Entry, SECS_PER_DAY};

pub const DEFAULT_HALF_LIFE_SECS: i64 = 30 * SECS_PER_DAY;
pub const STALENESS_THRESHOLD: f64 = 0.5;
pub const ARCHIVE_THRESHOLD: f64 = 0.1;
pub const ARCHIVE_STALE_PERSISTENCE_SECS: i64 = 60 * SECS_PER_DAY;
pub const GRACE_PERIOD_SECS: i64 = 7 * SECS_PER_DAY;
pub const AUTO_SOURCED_GRACE_PERIOD_SECS: i64 = 30 * SECS_PER_DAY;
pub const AUTO_PROMOTE_OBSERVATIONS: u64 = 3;
pub const AUTO_PROMOTE_RECALLS: u64 = 3;
pub const ENV_HALF_LIFE_DAYS: &str = "SEEK_MEMORY_HALFLIFE_DAYS";
pub const GC_ARCHIVE_REASON: &str = "decay-gc";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcReport {
    pub examined: usize,
    pub skipped: usize,
    pub marked_stale: usize,
    pub unmarked_stale: usize,
    pub archived: usize,
    pub half_life_secs: i64,
}

pub(super) fn effective_half_life(secs: i64) -> i64 {
    if secs > 0 {
        secs
    } else {
        DEFAULT_HALF_LIFE_SECS
    }
}

pub fn score(entry: &Entry, now: i64, half_life_secs: i64) -> f64 {
    let last_active = entry
        .last_recalled_at
        .max(entry.updated_at)
        .max(entry.created_at);
    let age = (i128::from(now) - i128::from(last_active)).max(0);
    let decay = (-(age as f64) / effective_half_life(half_life_secs) as f64).exp();
    (entry.recall_count as f64 + 1.0) * decay
}

pub fn half_life_from_str(val: Option<&str>) -> i64 {
    val.and_then(|val| val.parse::<f64>().ok())
        .map(|days| days * SECS_PER_DAY as f64)
        .filter(|secs| (1.0..i64::MAX as f64).contains(secs))
        .map_or(DEFAULT_HALF_LIFE_SECS, |secs| secs as i64)
}

pub fn half_life_from_env() -> i64 {
    half_life_from_str(std::env::var(ENV_HALF_LIFE_DAYS).ok().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_matches_prd_calibration_points() {
        let now = 100 * SECS_PER_DAY;
        for (recall_count, age_days, min, max, stale) in [
            (5, 7, 4.5, 5.0, false),
            (1, 60, 0.20, 0.35, true),
            (5, 60, 0.70, 0.95, false),
            (1, 90, 0.05, 0.20, true),
        ] {
            let entry = Entry {
                recall_count,
                created_at: now - age_days * SECS_PER_DAY,
                ..Entry::new("calibration", "", "")
            };
            let result = score(&entry, now, DEFAULT_HALF_LIFE_SECS);
            assert!(
                (min..=max).contains(&result),
                "score {result} for {age_days} days"
            );
            assert_eq!(result < STALENESS_THRESHOLD, stale);
        }
    }

    #[test]
    fn score_uses_latest_activity_and_handles_full_epoch_range() {
        let entry = Entry {
            created_at: 1,
            updated_at: 2,
            last_recalled_at: 3,
            recall_count: 2,
            ..Entry::new("recent", "", "")
        };
        assert_eq!(score(&entry, 2, 0), 3.0);
        assert_eq!(score(&entry, 3, -1), 3.0);
        let expected = score(&entry, SECS_PER_DAY, DEFAULT_HALF_LIFE_SECS);
        assert_eq!(score(&entry, SECS_PER_DAY, -42), expected);

        let ancient = Entry {
            created_at: i64::MIN,
            updated_at: i64::MIN,
            last_recalled_at: i64::MIN,
            ..Entry::new("old", "", "")
        };
        let result = score(&ancient, i64::MAX, i64::MAX);
        assert!(
            (0.135..0.136).contains(&result),
            "score {result} across signed epoch range"
        );
    }

    #[test]
    fn half_life_parses_fractional_days_and_rejects_unusable_values() {
        assert_eq!(half_life_from_str(Some("1.5")), 129_600);
        assert_eq!(half_life_from_str(Some("2")), 172_800);
        for invalid in [
            None,
            Some(""),
            Some("0"),
            Some("-2"),
            Some("NaN"),
            Some("inf"),
            Some("1e300"),
            Some("1e-20"),
            Some("bad"),
        ] {
            assert_eq!(half_life_from_str(invalid), 2_592_000, "{invalid:?}");
        }
    }
}
