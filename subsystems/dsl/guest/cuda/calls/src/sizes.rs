//! How long a number is that a program gives by a pointer without a kind of its own, which both sides
//! have to know.

/// `cudaDataType`: complex kinds and the bytes of one part, by NVIDIA's list.
///
/// None for one this list does not have. Its length is not guessed.
pub fn of_data(kind: u32) -> Option<usize> {
    Some(match kind {
        // R_32F, R_64F, R_16F, R_8I, and the same as complex numbers.
        0 => 4,
        1 => 8,
        2 => 2,
        3 => 1,
        4 => 8,
        5 => 16,
        6 => 4,
        7 => 2,
        // R_8U, C_8U, R_32I, C_32I, R_32U, C_32U, R_16BF, C_16BF.
        8 => 1,
        9 => 2,
        10 => 4,
        11 => 8,
        12 => 4,
        13 => 8,
        14 => 2,
        15 => 4,
        // R_64I, C_64I, R_64U, C_64U, and the two of 8 bits with a point.
        24 => 8,
        25 => 16,
        26 => 8,
        27 => 16,
        28 | 29 => 1,
        _ => return None,
    })
}

fn is_complex(kind: u32) -> bool {
    matches!(kind, 4..=7 | 9 | 11 | 13 | 15 | 25 | 27)
}

/// How long alpha and beta are of a product that is computed as `compute`, `cublasComputeType_t`,
/// into numbers of `kind`.
pub fn of_scale(compute: u32, kind: u32) -> Option<usize> {
    let part = match compute {
        // 16F and 16F_PEDANTIC.
        64 | 65 => 2,
        // 32F, 32F_PEDANTIC, those with FAST, 32I and 32I_PEDANTIC.
        68 | 69 | 72..=75 | 77 => 4,
        // 64F and 64F_PEDANTIC.
        70 | 71 => 8,
        _ => return None,
    };
    Some(if is_complex(kind) { part * 2 } else { part })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr8_alpha_and_beta_are_as_long_as_the_product_is_computed() {
        const F16: u32 = 2;
        const F32: u32 = 0;
        const C32: u32 = 4;
        // Half numbers computed as whole ones have whole factors.
        assert_eq!(of_scale(68, F16), Some(4));
        assert_eq!(of_scale(64, F16), Some(2));
        assert_eq!(of_scale(77, F32), Some(4));
        assert_eq!(of_scale(68, C32), Some(8));
        assert_eq!(of_scale(70, 5), Some(16));
        assert_eq!((of_scale(1, F32), of_data(99)), (None, None));
    }
}
