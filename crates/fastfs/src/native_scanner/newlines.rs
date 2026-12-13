//! Count skipped lines without constructing line records. The streaming
//! scanner can also check a candidate skip for binary data in the same pass.
use memchr::{memchr, memchr_iter};
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

pub(super) fn count(bytes: &[u8]) -> u64 {
    #[cfg(target_arch = "x86_64")]
    if bytes.len() >= 128 && is_x86_feature_detected!("avx2") && is_x86_feature_detected!("popcnt")
    {
        // SAFETY: both target features were checked above.
        return unsafe { count_avx2(bytes) };
    }
    memchr_iter(b'\n', bytes).count() as u64
}

pub(super) fn count_text(bytes: &[u8]) -> Option<u64> {
    #[cfg(target_arch = "x86_64")]
    if bytes.len() >= 1024 && is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 was checked above.
        return unsafe { count_text_avx2(bytes) };
    }
    memchr(0, bytes).is_none().then(|| count(bytes))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,popcnt")]
unsafe fn count_avx2(bytes: &[u8]) -> u64 {
    let lf = _mm256_set1_epi8(10);
    let (chunks, tail) = bytes.as_chunks::<128>();
    let mut total = 0;
    for chunk in chunks {
        for block in chunk.as_chunks::<32>().0 {
            // SAFETY: each block contains exactly 32 bytes.
            let v = unsafe { _mm256_loadu_si256(block.as_ptr().cast()) };
            let mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, lf));
            total += u64::from(mask.count_ones());
        }
    }
    total + memchr_iter(b'\n', tail).count() as u64
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn count_text_avx2(bytes: &[u8]) -> Option<u64> {
    let lf = _mm256_set1_epi8(10);
    let zero = _mm256_setzero_si256();
    let mut total = zero;
    let (chunks, tail) = bytes.as_chunks::<128>();
    // Each byte counter receives at most 255 increments before widening,
    // even for input consisting entirely of newlines.
    for group in chunks.chunks(255) {
        let mut sums = [zero; 4];
        let mut mins = [_mm256_set1_epi8(-1); 4];
        for chunk in group {
            for (i, block) in chunk.as_chunks::<32>().0.iter().enumerate() {
                // SAFETY: each block contains exactly 32 bytes.
                let v = unsafe { _mm256_loadu_si256(block.as_ptr().cast()) };
                sums[i] = _mm256_sub_epi8(sums[i], _mm256_cmpeq_epi8(v, lf));
                mins[i] = _mm256_min_epu8(mins[i], v);
            }
        }
        let min = _mm256_min_epu8(
            _mm256_min_epu8(mins[0], mins[1]),
            _mm256_min_epu8(mins[2], mins[3]),
        );
        if _mm256_movemask_epi8(_mm256_cmpeq_epi8(min, zero)) != 0 {
            return None;
        }
        for sum in sums {
            total = _mm256_add_epi64(total, _mm256_sad_epu8(sum, zero));
        }
    }
    if memchr(0, tail).is_some() {
        return None;
    }
    // SAFETY: all 256 bits are initialized, and every u64 pattern is valid.
    let lanes: [u64; 4] = unsafe { std::mem::transmute(total) };
    Some(lanes.iter().sum::<u64>() + memchr_iter(b'\n', tail).count() as u64)
}

#[cfg(test)]
mod tests {
    use super::{count, count_text};

    #[test]
    fn counts_match_scalar_at_vector_and_accumulator_boundaries() {
        let mut input = vec![b'\n'; 131_073];
        for stride in [1, 7, 129] {
            input.fill(0xff);
            for byte in input.iter_mut().step_by(stride) {
                *byte = b'\n';
            }
            for len in [
                0, 1, 31, 127, 128, 129, 1023, 1024, 1025, 32639, 32640, 32641, 65536, 131072,
            ] {
                let bytes = &input[1..1 + len];
                let expected = bytes.iter().filter(|&&b| b == b'\n').count() as u64;
                assert_eq!(count(bytes), expected);
                assert_eq!(count_text(bytes), Some(expected));
            }
        }
    }

    #[test]
    fn detects_nul_in_each_lane_group_and_tail() {
        let mut bytes = vec![b'\n'; 65_537];
        for at in (0..128).chain([1024, 32639, 32640, 65280, 65535, 65536]) {
            bytes[at] = 0;
            assert_eq!(count_text(&bytes), None, "at {at}");
            assert_eq!(count(&bytes), bytes.len() as u64 - 1);
            bytes[at] = b'\n';
        }
    }
}
