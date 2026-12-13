use std::arch::x86_64::*;

#[target_feature(enable = "avx2,popcnt")]
pub(super) unsafe fn skip(bytes: &[u8], mut count: u64) -> Result<usize, u64> {
    let lf = _mm256_set1_epi8(b'\n' as i8);
    let mut offset = 0;
    let (chunks, tail) = bytes.as_chunks::<128>();
    for chunk in chunks {
        let mut masks = [0u32; 4];
        for (i, mask) in masks.iter_mut().enumerate() {
            // SAFETY: four consecutive 32-byte loads fit in this 128-byte chunk.
            let v = unsafe { _mm256_loadu_si256(chunk.as_ptr().add(i * 32).cast()) };
            *mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, lf)) as u32;
        }
        let n = masks.iter().map(|x| x.count_ones()).sum::<u32>() as u64;
        if n >= count {
            for mut mask in masks {
                let lines = u64::from(mask.count_ones());
                if lines >= count {
                    for _ in 1..count {
                        mask &= mask - 1;
                    }
                    return Ok(offset + mask.trailing_zeros() as usize + 1);
                }
                offset += 32;
                count -= lines;
            }
            unreachable!();
        }
        count -= n;
        offset += 128;
    }
    for i in memchr::memchr_iter(b'\n', tail) {
        count -= 1;
        if count == 0 {
            return Ok(offset + i + 1);
        }
    }
    Err(count)
}
