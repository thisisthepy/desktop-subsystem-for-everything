//! What a program tells cuDNN of a tensor, a filter, a convolution or an activation, as it goes to the
//! host with each call that uses it. Only the numbers of it are known here; what they mean is the host
//! library's to say.

/// What is described.
pub const TENSOR: u32 = 1;
pub const FILTER: u32 = 2;
pub const CONVOLUTION: u32 = 3;
pub const ACTIVATION: u32 = 4;

/// What was said of it, a bit each: the thing itself, and of a convolution its groups and its kind of
/// mathematics, which have functions of their own.
pub const SELF: u32 = 1;
pub const GROUPS: u32 = 2;
pub const MATH: u32 = 4;

/// `CUDNN_DIM_MAX`.
pub const DIMENSIONS: usize = 8;

/// The places of the numbers. A list has [`DIMENSIONS`] of them.
///
/// Of a tensor: the data's type, how many dimensions, those, and the strides. Of a filter: the same,
/// with the format in place of the strides' first. Of a convolution: the numbers' type, how many
/// dimensions, the padding, the strides, the dilation, and then the mode, the groups and the
/// mathematics. Of an activation: the mode, what becomes of no number, and the coefficient's halves.
pub const TYPE: usize = 0;
pub const COUNT: usize = 1;
pub const FIRST: usize = 2;
pub const SECOND: usize = FIRST + DIMENSIONS;
pub const THIRD: usize = SECOND + DIMENSIONS;
pub const MODE: usize = THIRD + DIMENSIONS;
pub const GROUP_COUNT: usize = MODE + 1;
pub const MATH_TYPE: usize = MODE + 2;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Description {
    pub kind: u32,
    pub said: u32,
    pub numbers: [i32; 30],
}

impl Description {
    pub const LEN: usize = 128;

    pub fn new(kind: u32) -> Self {
        Self {
            kind,
            ..Self::default()
        }
    }

    pub fn to_bytes(&self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        let first = [self.kind as i32, self.said as i32];
        for (to, number) in bytes
            .chunks_exact_mut(4)
            .zip(first.iter().chain(&self.numbers))
        {
            to.copy_from_slice(&number.to_le_bytes());
        }
        bytes
    }

    /// What was sent, or none for what is no description.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; Self::LEN] = bytes.try_into().ok()?;
        let mut numbers =
            (bytes.chunks_exact(4)).map(|one| i32::from_le_bytes([one[0], one[1], one[2], one[3]]));
        let mut this = Self::new(numbers.next()? as u32);
        this.said = numbers.next()? as u32;
        for (to, number) in this.numbers.iter_mut().zip(numbers) {
            *to = number;
        }
        // The host's library reads as many of a list as this says.
        let listed = this.kind != ACTIVATION && this.said & SELF != 0;
        let fits = usize::try_from(this.numbers[COUNT]).is_ok_and(|count| count <= DIMENSIONS);
        ((TENSOR..=ACTIVATION).contains(&this.kind) && (fits || !listed)).then_some(this)
    }

    /// The list at `at`, as many as there are dimensions.
    pub fn list(&self, at: usize) -> &[i32] {
        let count = usize::try_from(self.numbers[COUNT]).unwrap_or_default();
        &self.numbers[at..at + count.min(DIMENSIONS)]
    }
}

/// `cudnnBackendAttributeType_t`, those whose elements are more than numbers.
pub const OF_HANDLE: u32 = 0;
pub const OF_POINTER: u32 = 6;
pub const OF_DESCRIPTOR: u32 = 15;

/// How many bytes an element of an attribute of `kind` has, and none for a kind that is not known.
pub fn size_of_kind(kind: u32) -> Option<usize> {
    /// The last kind of cuDNN 9.
    const LAST: u32 = 29;
    Some(match kind {
        // A handle, a number of 64 bits, a double, an address, a descriptor.
        OF_HANDLE | 3 | 5 | OF_POINTER | OF_DESCRIPTOR => 8,
        // A truth, and a character.
        2 | 24 => 1,
        // A fraction: two numbers of 64 bits.
        26 => 16,
        // The others are numbers of 32 bits, or one name of several.
        0..=LAST => 4,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr8_a_description_goes_over_whole_and_one_with_too_many_dimensions_does_not() {
        let mut tensor = Description::new(TENSOR);
        tensor.said = SELF;
        tensor.numbers[COUNT] = 2;
        tensor.numbers[FIRST..FIRST + 2].copy_from_slice(&[3, -4]);
        tensor.numbers[29] = 7;
        let bytes = tensor.to_bytes();
        assert_eq!(Description::from_bytes(&bytes), Some(tensor));
        assert_eq!(tensor.list(FIRST), [3, -4]);
        for count in [9, -1] {
            tensor.numbers[COUNT] = count;
            assert_eq!(Description::from_bytes(&tensor.to_bytes()), None);
        }
        assert_eq!(Description::from_bytes(&bytes[8..]), None);
        assert_eq!(Description::from_bytes(&[0; 128]), None);
        assert_eq!([size_of_kind(26), size_of_kind(30)], [Some(16), None]);
    }
}
