//! A necessary (not sufficient) test for unanchored -i searches. Each
//! alternative must contain one of at most two three-byte sequences.
use super::{NativeMatcher, ascii_fold_only};
use std::arch::x86_64::*;

#[derive(Clone, Copy)]
pub(super) struct Filter {
    a: [u8; 3],
    b: [u8; 3],
}

impl Filter {
    pub(super) fn new(literals: &[Vec<u8>], preferred: Option<u8>) -> Option<Self> {
        if !is_x86_feature_detected!("avx2")
            || literals.len() > 16
            || literals.iter().any(|s| s.len() > 128)
        {
            return None;
        }
        let mut valid = [None; 128];
        let mut safe = |s: &[u8]| {
            s.iter().all(|&b| {
                b.is_ascii_digit()
                    || (b.is_ascii_alphabetic()
                        && *valid[usize::from(b)].get_or_insert_with(|| ascii_fold_only(b)))
            })
        };
        let mut first = None;
        let mut second = None;
        for literal in literals {
            // A Unicode fold (e.g. s -> ſ) can change the byte count. Never
            // put such a letter in the filter, even in a neighbouring lane.
            let tri = literal
                .windows(3)
                .find(|s| Some(s[0].to_ascii_lowercase()) == preferred && safe(s))
                .or_else(|| literal.windows(3).find(|s| safe(s)))?;
            let tri = [tri[0], tri[1], tri[2]].map(|b| b.to_ascii_lowercase());
            if tri == *first.get_or_insert(tri) {
                continue;
            }
            if tri != *second.get_or_insert(tri) {
                return None;
            }
        }
        let a = first?;
        Some(Self {
            a,
            b: second.unwrap_or(a),
        })
    }

    pub(super) fn first(self, w: &[u8]) -> Option<usize> {
        // SAFETY: construction requires runtime AVX2 support.
        unsafe {
            if self.a == self.b {
                self.next::<false>(w)
            } else {
                self.next::<true>(w)
            }
        }
    }

    pub(super) fn can_skip(self, w: &[u8], max_len: usize, matcher: &NativeMatcher) -> bool {
        if w.len() < 256 {
            return false;
        }
        let mut start = 0;
        // Cap verification work on repetitive input. A positive probe goes
        // back through the ordinary path for full-window binary handling.
        for attempt in 0..128 {
            let offset = self.first(&w[start..]);
            let Some(offset) = offset else { return true };
            let i = start + offset;
            // Avoid repeated verifier calls for dense candidates. A cheap
            // fallback after four hits in the first KiB also bounds costs
            // for short files containing a common prefix.
            if w[i] == 0 || (attempt == 3 && i < 1024) {
                return false;
            }
            let end = w.len().min(i + max_len);
            if matcher.contains_literal_window(&w[i.saturating_sub(max_len)..end]) {
                return false;
            }
            start = i + 1;
        }
        false
    }

    // Keep calls to the verifier out of the loop so that the pattern bytes
    // stay in vector registers. Every returned offset is a NUL or a candidate.
    #[target_feature(enable = "avx2")]
    unsafe fn next<const DUAL: bool>(self, w: &[u8]) -> Option<usize> {
        let [a, b, c] = self.a.map(|b| _mm256_set1_epi8(b as i8));
        let [d, e, f] = self.b.map(|b| _mm256_set1_epi8(b as i8));
        let fold = _mm256_set1_epi8(32);
        let mut i = 0;
        while i + 34 <= w.len() {
            // SAFETY: the three unaligned loads access i..i+34, all in w.
            let (x, y, z) = unsafe {
                let p = w.as_ptr().add(i);
                (
                    _mm256_loadu_si256(p.cast()),
                    _mm256_loadu_si256(p.add(1).cast()),
                    _mm256_loadu_si256(p.add(2).cast()),
                )
            };
            let nul = _mm256_cmpeq_epi8(x, _mm256_setzero_si256());
            // OR also maps some control bytes to digits. This is safe: the
            // exact matcher checks every candidate before it can be emitted.
            let x = _mm256_or_si256(x, fold);
            let y = _mm256_or_si256(y, fold);
            let z = _mm256_or_si256(z, fold);
            let left = _mm256_and_si256(
                _mm256_cmpeq_epi8(x, a),
                _mm256_and_si256(_mm256_cmpeq_epi8(y, b), _mm256_cmpeq_epi8(z, c)),
            );
            let candidates = if DUAL {
                let right = _mm256_and_si256(
                    _mm256_cmpeq_epi8(x, d),
                    _mm256_and_si256(_mm256_cmpeq_epi8(y, e), _mm256_cmpeq_epi8(z, f)),
                );
                _mm256_or_si256(left, right)
            } else {
                left
            };
            let mask = _mm256_movemask_epi8(_mm256_or_si256(nul, candidates)) as u32;
            if mask != 0 {
                return Some(i + mask.trailing_zeros() as usize);
            }
            i += 32;
        }
        let tail = &w[i..];
        if let Some(j) = tail.windows(3).position(|s| {
            s[0] == 0
                || s.eq_ignore_ascii_case(&self.a)
                || (DUAL && s.eq_ignore_ascii_case(&self.b))
        }) {
            return Some(i + j);
        }
        // Last two bytes cannot begin a triple but may still contain NUL.
        let last = w.len().saturating_sub(2);
        w[last..].iter().position(|&b| b == 0).map(|j| last + j)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_matcher::MatcherOptions;

    #[test]
    fn single_and_dual_filters_cover_vector_edges_and_short_tails() {
        if !is_x86_feature_detected!("avx2") {
            return;
        }
        for b in [*b"abc", *b"xyz"] {
            let filter = Filter { a: *b"abc", b };
            for len in 0..=100 {
                let mut bytes = vec![b'!'; len];
                assert_eq!(filter.first(&bytes), None);
                for hit in [b"\0".as_slice(), b"AbC", b"xYz"] {
                    for end in hit.len()..=len {
                        let at = end - hit.len();
                        bytes[at..end].copy_from_slice(hit);
                        let found = hit != b"xYz" || b == *b"xyz";
                        assert_eq!(
                            filter.first(&bytes),
                            found.then_some(at),
                            "len={len}, at={at}"
                        );
                        bytes[at..end].fill(b'!');
                    }
                }
            }
        }
    }

    #[test]
    fn filter_never_discards_a_hit_or_nul_at_any_alignment() {
        let matcher = NativeMatcher::build(
            "sqlite3|xq02kelvin",
            MatcherOptions {
                ignore_case: true,
                ..Default::default()
            },
        )
        .unwrap();
        if !is_x86_feature_detected!("avx2") {
            return;
        }
        let mut input = vec![b'q'; 319];
        assert!(matcher.can_skip_window(&input));
        for hit in ["\0", "SQLite3", "ſqLite3", "XQ02Kelvin"] {
            for i in 0..=input.len() - hit.len() {
                let at = i..i + hit.len();
                input[at.clone()].copy_from_slice(hit.as_bytes());
                assert!(!matcher.can_skip_window(&input), "{hit:?} at {i}");
                input[at].fill(b'!');
            }
        }
        // Closely spaced false positives must fall back to the full matcher.
        let dense = b"qli".repeat(256);
        assert!(!matcher.can_skip_window(&dense));
        assert!(!matcher.contains_literal_window(&dense));
    }

    #[test]
    fn requires_a_safe_triple_in_every_branch() {
        for pattern in ["skY", "so", "foo|so", "one|two|three"] {
            let literals: Vec<_> = pattern.split('|').map(|s| s.as_bytes().to_vec()).collect();
            assert!(Filter::new(&literals, None).is_none());
        }
    }
}
