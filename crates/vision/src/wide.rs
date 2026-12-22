//! Loops over many pixels, compiled twice: once for every x86-64 processor and once for those
//! with AVX2 (all from the last ten years), which work on twice as many values at a time. Both
//! come from the same source, so they give the same results.

/// Wraps a function so that it runs its AVX2 build where the processor has it. Whatever it
/// calls in its loops must be `#[inline(always)]` to be part of that build.
macro_rules! wide {
    ($(#[$attr:meta])* $vis:vis fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? $body:block) => {
        $(#[$attr])*
        $vis fn $name($($arg: $ty),*) $(-> $ret)? {
            #[inline(always)]
            fn body($($arg: $ty),*) $(-> $ret)? $body
            #[cfg(target_arch = "x86_64")]
            {
                #[target_feature(enable = "avx2")]
                fn avx2($($arg: $ty),*) $(-> $ret)? {
                    body($($arg),*)
                }
                if std::arch::is_x86_feature_detected!("avx2") {
                    // SAFETY: only reached on a processor that has AVX2.
                    return unsafe { avx2($($arg),*) };
                }
            }
            body($($arg),*)
        }
    };
}

pub(crate) use wide;

/// A pixel's four bytes as one number: blue lowest, the unused byte on top.
#[inline(always)]
pub(crate) fn word(p: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*p)
}

/// The sum of a pixel's three channels (0–765).
#[inline(always)]
pub(crate) fn light(p: u32) -> u32 {
    (p & 0xff) + (p >> 8 & 0xff) + (p >> 16 & 0xff)
}

wide! {
    /// Add one to the count of every pixel of a row whose three channels are all 2 or less.
    /// The counts are as wide as the pixels, so that as many of both are worked on at a time.
    pub(crate) fn count_black(row: &[u8], counts: &mut [u32]) {
        for (p, n) in row.as_chunks::<4>().0.iter().zip(counts) {
            let v = word(p);
            // Per byte: adding 125 to its low seven bits reaches the top bit from 3 up.
            *n += ((((v & 0x7f_7f7f) + 0x7d_7d7d) | v) & 0x80_8080 == 0) as u32;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_is_two_or_less_in_every_channel() {
        for v in 0..=255u8 {
            for channel in 0..3 {
                let mut p = [1u8, 0, 2, 200];
                p[channel] = v;
                let mut n = [0u32];
                count_black(&p, &mut n);
                assert_eq!(n[0] == 1, v <= 2, "channel {channel} at {v}");
            }
        }
    }
}
