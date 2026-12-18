//! Health (docs/specs/app-map.md section 2.7): `over` when a measured number is over its limit, `near` at 85% of a limit, `ok`
//! otherwise, `unbudgeted` when no limit is set. A limit nothing measured is left out, never passed as over or under.
use super::{Health, Limits, Measured};

/// Percent of a limit at which a part is `near`.
pub const NEAR_PCT: u64 = 85;

/// The health of a part with these code numbers, limits and measured numbers.
pub fn health_of(lines: u64, files: u64, deps: u64, budget: Option<&Limits>, measured: Option<&Measured>) -> Health {
    let Some(b) = budget else { return Health::Unbudgeted };
    let m = measured.cloned().unwrap_or_default();
    let pairs = [
        (b.lines, Some(lines)),
        (b.files, Some(files)),
        (b.deps, Some(deps)),
        (b.cpu_pct, m.cpu_pct),
        (b.mem_mb, m.mem_mb),
        (b.gpu_pct, m.gpu_pct),
        (b.vram_mb, m.vram_mb),
        (b.kb, m.kb),
    ];
    if pairs.iter().all(|(limit, _)| limit.is_none()) {
        return Health::Unbudgeted;
    }
    let mut near = false;
    for (limit, actual) in pairs {
        let (Some(limit), Some(actual)) = (limit, actual) else {
            continue;
        };
        if actual > limit {
            return Health::Over;
        }
        if actual * 100 >= limit * NEAR_PCT {
            near = true;
        }
    }
    if near { Health::Near } else { Health::Ok }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lim(lines: u64) -> Limits {
        Limits {
            lines: Some(lines),
            ..Default::default()
        }
    }

    #[test]
    fn no_limit_is_unbudgeted_and_an_empty_limit_is_too() {
        assert_eq!(health_of(10, 1, 0, None, None), Health::Unbudgeted);
        assert_eq!(health_of(10, 1, 0, Some(&Limits::default()), None), Health::Unbudgeted);
    }

    #[test]
    fn over_near_and_ok_by_the_85_percent_line() {
        assert_eq!(health_of(100, 1, 0, Some(&lim(100)), None), Health::Near);
        assert_eq!(health_of(101, 1, 0, Some(&lim(100)), None), Health::Over);
        assert_eq!(health_of(84, 1, 0, Some(&lim(100)), None), Health::Ok);
        assert_eq!(health_of(85, 1, 0, Some(&lim(100)), None), Health::Near);
    }

    #[test]
    fn a_limit_nothing_measured_is_ignored_and_a_measured_one_counts() {
        let b = Limits {
            lines: Some(1000),
            mem_mb: Some(512),
            ..Default::default()
        };
        assert_eq!(health_of(10, 1, 0, Some(&b), None), Health::Ok);
        let m = Measured {
            mem_mb: Some(600),
            ..Default::default()
        };
        assert_eq!(health_of(10, 1, 0, Some(&b), Some(&m)), Health::Over);
        let m = Measured {
            mem_mb: Some(450),
            ..Default::default()
        };
        assert_eq!(health_of(10, 1, 0, Some(&b), Some(&m)), Health::Near);
    }

    #[test]
    fn files_and_deps_limits_count_the_code_numbers() {
        let b = Limits {
            deps: Some(5),
            ..Default::default()
        };
        assert_eq!(health_of(1, 1, 6, Some(&b), None), Health::Over);
    }
}
