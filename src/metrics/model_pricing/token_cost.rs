use super::{EMBEDDED_SNAPSHOT, ModelPricing, catalog};
use crate::model::token_usage::{Counts, Entry, Key};
use sha2::{Digest, Sha256};
use std::io::{self, ErrorKind};
use std::sync::OnceLock;

pub(crate) fn catalog_id() -> Key {
    static ID: OnceLock<Key> = OnceLock::new();
    *ID.get_or_init(|| Sha256::digest(EMBEDDED_SNAPSHOT.as_bytes()).into())
}

pub(crate) fn micro_usd(entry: &Entry) -> io::Result<Option<i64>> {
    // Avoid growing the display cache for each distinct transcript model.
    catalog()
        .pricing_for(&entry.model)
        .map(|rate| estimate(entry.counts, rate))
        .transpose()
}

pub(crate) fn estimate(counts: Counts, rate: &ModelPricing) -> io::Result<i64> {
    // USD per million tokens is micro-USD per token. Preserve all six
    // decimals of the embedded rates, then round half up once per entry.
    const SCALE: u128 = 1_000_000;
    let invalid = || io::Error::new(ErrorKind::InvalidData, "token price out of range");
    let mut sum = 0u128;
    for (tokens, price) in [
        (counts.input, rate.input),
        (counts.cache_read, rate.cache_read),
        (counts.cache_write, rate.cache_write),
        (counts.output, rate.output),
    ] {
        let scaled = (price * SCALE as f64).round();
        if !price.is_finite()
            || price < 0.0
            || scaled >= u64::MAX as f64
            || scaled / SCALE as f64 != price
        {
            return Err(invalid());
        }
        let contribution = u128::from(tokens) * u128::from(scaled as u64);
        sum = sum.checked_add(contribution).ok_or_else(invalid)?;
    }
    let rounded = sum.checked_add(SCALE / 2).ok_or_else(invalid)? / SCALE;
    i64::try_from(rounded).map_err(|_| invalid())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_prices_are_exact_and_round_once_per_entry() {
        for rate in catalog().entries.values() {
            assert_eq!(estimate(Counts::default(), rate).unwrap(), 0);
        }
        let rate = ModelPricing {
            input: 0.25,
            output: 0.25,
            cache_read: 0.0,
            cache_write: 0.0,
        };
        let mut counts = Counts {
            input: 1,
            ..Default::default()
        };
        assert_eq!(estimate(counts, &rate).unwrap(), 0);
        counts.output = 1;
        assert_eq!(estimate(counts, &rate).unwrap(), 1);
        counts.input = u64::MAX;
        counts.output = u64::MAX;
        assert!(estimate(counts, &rate).is_err());
    }
}
