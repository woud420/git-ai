//! Numeric overrides read from environment variables.
//!
//! Every call reads the environment again. An unset, non-Unicode or unparsable
//! variable yields `None`, so the caller's default applies.

use std::str::FromStr;

/// The parsed value of `name`. Zero is a valid override.
pub(crate) fn parsed<T: FromStr>(name: &str) -> Option<T> {
    parse(&std::env::var(name).ok()?)
}

/// The parsed value of `name`, ignoring zero and negative values.
pub(crate) fn positive<T: FromStr + PartialOrd + Default>(name: &str) -> Option<T> {
    keep_positive(parsed(name))
}

fn parse<T: FromStr>(raw: &str) -> Option<T> {
    raw.parse().ok()
}

fn keep_positive<T: PartialOrd + Default>(value: Option<T>) -> Option<T> {
    value.filter(|value| *value > T::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_positive<T: FromStr + PartialOrd + Default>(raw: &str) -> Option<T> {
        keep_positive(parse(raw))
    }

    #[test]
    fn unset_variable_yields_no_override() {
        const UNSET: &str = "GIT_AI_TEST_ENV_OVERRIDE_NEVER_SET";
        assert_eq!(parsed::<u64>(UNSET), None);
        assert_eq!(positive::<u64>(UNSET), None);
    }

    #[test]
    fn unparsable_values_yield_no_override() {
        for raw in [
            "",
            " ",
            "abc",
            "1.5",
            " 5",
            "5 ",
            "5s",
            "18446744073709551616",
        ] {
            assert_eq!(parse::<u64>(raw), None, "parsed {raw:?}");
            assert_eq!(parse_positive::<u64>(raw), None, "positive {raw:?}");
        }
    }

    #[test]
    fn zero_is_an_override_only_when_not_required_positive() {
        assert_eq!(parse::<u64>("0"), Some(0));
        assert_eq!(parse_positive::<u64>("0"), None);
        assert_eq!(parse_positive::<i32>("0"), None);
    }

    #[test]
    fn negative_values_are_never_positive_overrides() {
        assert_eq!(parse::<u64>("-1"), None);
        assert_eq!(parse::<i32>("-1"), Some(-1));
        assert_eq!(parse_positive::<u64>("-1"), None);
        assert_eq!(parse_positive::<i32>("-1"), None);
    }

    #[test]
    fn valid_values_are_returned_unchanged() {
        assert_eq!(parse::<u64>("3600"), Some(3600));
        assert_eq!(parse_positive::<usize>("1"), Some(1));
        assert_eq!(parse_positive::<i32>("+7"), Some(7));
        assert_eq!(
            parse_positive::<u64>("18446744073709551615"),
            Some(u64::MAX)
        );
    }
}
