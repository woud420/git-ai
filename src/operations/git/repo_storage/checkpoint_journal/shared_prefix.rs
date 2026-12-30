use super::sha256_hex;
use sha2::{Digest, Sha256};

const BLOCK: usize = 4096;
const LIMIT: usize = 64 * 1024;

/// One anchor version for the duration of a single verification pass.
/// Every byte is read from the original file. Only an exact prefix match
/// allows continuing the standard SHA-256 calculation from a saved state.
#[derive(Default)]
pub(super) struct SharedPrefix {
    anchor: Vec<u8>,
    cached: Option<(usize, Sha256)>,
}

impl SharedPrefix {
    pub(super) fn digest(&mut self, bytes: Vec<u8>) -> String {
        // Skip the comparison and caching overhead for small blobs.
        if bytes.len() < BLOCK * 2 {
            return sha256_hex(&bytes);
        }

        let (anchor, _) = self.anchor.as_chunks::<BLOCK>();
        let (current, _) = bytes.as_chunks::<BLOCK>();
        let shared = anchor
            .iter()
            .zip(current)
            .take_while(|(a, b)| a == b)
            .count()
            * BLOCK;
        if shared == 0 {
            let result = sha256_hex(&bytes);
            self.cached = None;
            self.anchor = if bytes.capacity() <= LIMIT {
                bytes
            } else {
                bytes[..bytes.len().min(LIMIT)].to_vec()
            };
            return result;
        }

        let (prefix, tail) = bytes.split_at(shared);
        // The state is valid only for this anchor and the exact number of matching bytes.
        let mut hasher = match &self.cached {
            Some((len, state)) if *len == shared => state.clone(),
            _ => {
                let mut state = Sha256::new();
                state.update(prefix);
                self.cached = Some((shared, state.clone()));
                state
            }
        };
        hasher.update(tail);
        crate::hex::encode(&hasher.finalize())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_digests_across_version_and_length_changes() {
        let mut shared = SharedPrefix::default();
        let mut check = |bytes: Vec<u8>| {
            let expected = sha256_hex(&bytes);
            assert_eq!(shared.digest(bytes), expected);
            assert!(shared.anchor.capacity() <= LIMIT);
        };
        for n in [
            0,
            1,
            BLOCK,
            2 * BLOCK - 1,
            2 * BLOCK,
            2 * BLOCK + 1,
            LIMIT - 1,
            LIMIT,
            LIMIT + 1,
            LIMIT * 3,
        ] {
            let original = vec![0xa5; n];
            check(original.clone());
            for i in [
                n.saturating_sub(1),
                n / 2,
                BLOCK,
                0,
                LIMIT - 1,
                2 * BLOCK - 1,
                BLOCK - 1,
            ] {
                if i < n {
                    let mut other = original.clone();
                    other[i] ^= 1;
                    check(other);
                    check(original.clone());
                }
            }
        }
    }

    #[test]
    fn cached_prefix_tracks_changes_in_the_first_differing_block() {
        let mut shared = SharedPrefix::default();
        shared.digest(vec![0; LIMIT]);
        for (value, offset) in [
            (1, LIMIT - 1),
            (2, LIMIT - 1),
            (3, BLOCK + 1),
            (4, LIMIT - 1),
        ] {
            let mut bytes = vec![0; LIMIT];
            bytes[offset] = value;
            let expected = sha256_hex(&bytes);
            assert_eq!(shared.digest(bytes), expected);
            let (cached_len, _) = shared.cached.as_ref().unwrap();
            assert_eq!(*cached_len, offset / BLOCK * BLOCK);
        }
    }

    #[test]
    fn changing_the_anchor_invalidates_even_a_same_length_match() {
        let mut shared = SharedPrefix::default();
        for value in [0x11, 0x22, 0x11] {
            for suffix in 0..4 {
                let mut bytes = vec![value; LIMIT];
                bytes[LIMIT - 1] = suffix;
                let expected = sha256_hex(&bytes);
                assert_eq!(shared.digest(bytes), expected);
            }
        }
    }
}
