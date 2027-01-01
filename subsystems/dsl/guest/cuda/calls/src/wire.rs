//! How a call's arguments and what it gives back lie in memory: words of 8 bytes, each argument
//! in the order of the function's signature.
//!
//! - a value is one word, or its own bytes when it is longer;
//! - what a pointer points at is a word that says whether there is anything, then its bytes
//!   filled up to whole words. An array says how many elements it has in that word (one more, so
//!   an empty array differs from no array).
//!
//! What a function writes goes over with what it holds now, so whatever the function leaves
//! alone comes back as it was.

/// How many bytes `len` bytes take.
pub const fn padded(len: usize) -> usize {
    len.next_multiple_of(8)
}

/// Writes arguments, or what a call gives back.
#[derive(Default)]
pub struct Writer {
    pub bytes: Vec<u8>,
}

impl Writer {
    pub fn word(&mut self, word: u64) {
        self.bytes.extend_from_slice(&word.to_le_bytes());
    }

    pub fn put(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
        self.bytes.resize(padded(self.bytes.len()), 0);
    }

    /// Bytes with their length.
    pub fn sized(&mut self, bytes: &[u8]) {
        self.word(bytes.len() as u64);
        self.put(bytes);
    }

    /// `len` bytes at `from`, which may hold nothing in particular yet.
    ///
    /// # Safety
    ///
    /// `from` can be read for `len` bytes.
    pub unsafe fn put_raw(&mut self, from: *const u8, len: usize) {
        let at = self.bytes.len();
        self.bytes.resize(at + padded(len), 0);
        // SAFETY: the caller's word for `from`, and room made just now.
        unsafe { std::ptr::copy_nonoverlapping(from, self.bytes.as_mut_ptr().add(at), len) };
    }

    /// `count` elements of `size` bytes at `from`, or that there are none for null.
    ///
    /// # Safety
    ///
    /// `from` is null or can be read for that many.
    pub unsafe fn pointed(&mut self, from: *const u8, count: usize, size: usize) {
        if from.is_null() {
            return self.word(0);
        }
        self.word(count as u64 + 1);
        // SAFETY: the caller's contract.
        unsafe { self.put_raw(from, count.saturating_mul(size)) };
    }

    /// `size` bytes at `from`, or for a number that the device has (`there`) its address alone.
    ///
    /// # Safety
    ///
    /// `from` is null, or can be read for that many when it is not the device's.
    pub unsafe fn scalar(&mut self, from: *const u8, there: bool, size: usize) {
        if there {
            self.word(0);
            self.word(from as u64);
        } else {
            // SAFETY: the caller's contract.
            unsafe { self.pointed(from, 1, size) };
            if from.is_null() {
                self.word(0);
            }
        }
    }

    /// As [`Writer::scalar`], of a kind that the other side finds out from another argument: how long it is
    /// goes with it.
    ///
    /// # Safety
    ///
    /// As for [`Writer::scalar`].
    pub unsafe fn typed(&mut self, from: *const u8, there: bool, size: usize) {
        if there || from.is_null() {
            self.word(0);
            self.word(from as u64);
        } else {
            // SAFETY: the caller's contract.
            unsafe { self.pointed(from, size, 1) };
        }
    }

    /// One number whose kind only the library knows, of at most 8 bytes: as many as may be read where
    /// it is. A number is aligned to its size, so all of it is among them.
    ///
    /// # Safety
    ///
    /// `from` is null or has a number, aligned as its kind is.
    pub unsafe fn number(&mut self, from: *const u8) {
        if from.is_null() {
            return self.word(0);
        }
        let mut whole = [0; 8];
        let len = 1 << (from as usize).trailing_zeros().min(3);
        // SAFETY: as many bytes as the address is aligned to are on one page, which has the number.
        unsafe { std::ptr::copy_nonoverlapping(from, whole.as_mut_ptr(), len) };
        self.word(whole.len() as u64 + 1);
        self.put(&whole);
    }

    /// A string with the zero at its end.
    ///
    /// # Safety
    ///
    /// `from` is null or begins a string that ends.
    pub unsafe fn text(&mut self, from: *const u8) {
        if from.is_null() {
            return self.word(0);
        }
        // SAFETY: the caller's contract.
        let text = unsafe { std::ffi::CStr::from_ptr(from.cast()) }.to_bytes_with_nul();
        // SAFETY: a slice's own bytes.
        unsafe { self.pointed(text.as_ptr(), text.len(), 1) };
    }
}

/// Something that came does not hold together: whoever sent it is not the other half of this
/// library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

/// Reads what a [`Writer`] wrote.
pub struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    pub fn word(&mut self) -> Result<u64, Malformed> {
        let (word, rest) = self.bytes.split_first_chunk::<8>().ok_or(Malformed)?;
        self.bytes = rest;
        Ok(u64::from_le_bytes(*word))
    }

    pub fn take(&mut self, len: usize) -> Result<&'a [u8], Malformed> {
        let whole = len.checked_next_multiple_of(8).ok_or(Malformed)?;
        if whole > self.bytes.len() {
            return Err(Malformed);
        }
        let (taken, rest) = self.bytes.split_at(whole);
        self.bytes = rest;
        Ok(&taken[..len])
    }

    pub fn sized(&mut self) -> Result<&'a [u8], Malformed> {
        let len = self.word()?;
        self.take(usize::try_from(len).map_err(|_| Malformed)?)
    }

    /// What [`Writer::pointed`] wrote of elements of `size` bytes, in memory of this process's
    /// own, aligned for any of them. [`Pointed::holds`] says whether it is what the function is
    /// told of, which may come after it.
    pub fn pointed(&mut self, size: usize) -> Result<Pointed, Malformed> {
        let told = self.word()?;
        if told == 0 {
            return Ok(Pointed(None));
        }
        let count = usize::try_from(told - 1).map_err(|_| Malformed)?;
        let len = count.checked_mul(size).ok_or(Malformed)?;
        let bytes = self.take(len)?;
        let mut words = vec![Room([0; 8]); len.div_ceil(size_of::<Room>()).max(1)];
        // SAFETY: as much room as holds the bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), words.as_mut_ptr().cast(), len);
        }
        Ok(Pointed(Some(There { words, len, count })))
    }

    /// What [`Writer::scalar`] wrote.
    pub fn scalar(&mut self, size: usize) -> Result<Scalar, Malformed> {
        let here = self.pointed(size)?;
        here.holds(1)?;
        let there = match here.0 {
            Some(_) => 0,
            None => self.word()?,
        };
        Ok(Scalar { here, there })
    }

    /// What [`Writer::typed`] wrote. [`Typed::holds`] says whether it is as long as its kind.
    pub fn typed(&mut self) -> Result<Typed, Malformed> {
        let here = self.pointed(1)?;
        let there = match here.0 {
            Some(_) => 0,
            None => self.word()?,
        };
        Ok(Typed(Scalar { here, there }))
    }

    /// What [`Writer::number`] wrote.
    pub fn number(&mut self) -> Result<Pointed, Malformed> {
        let number = self.pointed(1)?;
        number.holds(8)?;
        Ok(number)
    }

    /// What [`Writer::text`] wrote, which has its end.
    pub fn text(&mut self) -> Result<Pointed, Malformed> {
        let text = self.pointed(1)?;
        match text.bytes() {
            Some(bytes) if bytes.last() != Some(&0) => Err(Malformed),
            _ => Ok(text),
        }
    }

    /// Puts what came for `count` elements of `size` bytes back where the caller asked for them.
    ///
    /// # Safety
    ///
    /// `to` is null, as it was for the writer, or can be written for that many.
    pub unsafe fn give(&mut self, to: *mut u8, count: usize, size: usize) -> Result<(), Malformed> {
        if to.is_null() {
            return Ok(());
        }
        let bytes = self.take(count.checked_mul(size).ok_or(Malformed)?)?;
        // SAFETY: the caller's contract.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len()) };
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// What is left to read.
    pub fn rest(&self) -> &'a [u8] {
        self.bytes
    }
}

/// Numbers that a function takes by a pointer: the program's, in this process, or the device's.
#[derive(Debug)]
pub struct Scalar {
    here: Pointed,
    there: u64,
}

impl Scalar {
    /// The pointer to give the function.
    pub fn as_ptr<T>(&mut self) -> *mut T {
        match self.here.0 {
            Some(_) => self.here.as_ptr(),
            None => self.there as usize as *mut T,
        }
    }

    /// Writes the program's back. The device has its own.
    pub fn give(&self, to: &mut Writer) {
        self.here.give(to);
    }
}

/// A [`Scalar`] of a kind that another argument says.
#[derive(Debug)]
pub struct Typed(Scalar);

impl Typed {
    /// Whether it is as long as its kind is, or not here at all.
    pub fn holds(&self, size: Option<usize>) -> Result<(), Malformed> {
        match (&self.0.here.0, size) {
            (None, _) => Ok(()),
            (Some(here), Some(size)) if here.len == size => Ok(()),
            _ => Err(Malformed),
        }
    }

    /// The pointer to give the function.
    pub fn as_ptr<T>(&mut self) -> *mut T {
        self.0.as_ptr()
    }

    /// Writes the program's back.
    pub fn give(&self, to: &mut Writer) {
        self.0.give(to);
    }
}

/// What a pointer of the guest's points at, in this process.
#[derive(Debug)]
pub struct Pointed(Option<There>);

/// Aligned for anything a function asks of its arguments: the most is a tensor's description.
#[repr(C, align(64))]
#[derive(Clone, Copy, Debug)]
struct Room([u64; 8]);

#[derive(Debug)]
struct There {
    words: Vec<Room>,
    len: usize,
    count: usize,
}

impl Pointed {
    /// The pointer to give the function: null when the guest's was.
    pub fn as_ptr<T>(&mut self) -> *mut T {
        match &mut self.0 {
            Some(there) => there.words.as_mut_ptr().cast(),
            None => std::ptr::null_mut(),
        }
    }

    pub fn bytes(&self) -> Option<&[u8]> {
        self.0.as_ref().map(|there| {
            // SAFETY: the words hold at least that many bytes.
            unsafe { std::slice::from_raw_parts(there.words.as_ptr().cast(), there.len) }
        })
    }

    pub fn bytes_mut(&mut self) -> Option<&mut [u8]> {
        self.0.as_mut().map(|there| {
            // SAFETY: as above, and nobody else has them.
            unsafe { std::slice::from_raw_parts_mut(there.words.as_mut_ptr().cast(), there.len) }
        })
    }

    /// Whether a function that is told of `count` elements finds them here, or null.
    pub fn holds(&self, count: usize) -> Result<(), Malformed> {
        match &self.0 {
            Some(there) if there.count != count => Err(Malformed),
            _ => Ok(()),
        }
    }

    /// The one number of 4 or 8 bytes it is, and 0 for null.
    pub fn number(&self) -> usize {
        match self.bytes() {
            Some(&[a, b, c, d]) => u32::from_le_bytes([a, b, c, d]) as usize,
            _ => self.words().next().unwrap_or_default() as usize,
        }
    }

    /// The elements, each a word: handles, addresses and sizes.
    pub fn words(&self) -> impl Iterator<Item = u64> + '_ {
        self.bytes()
            .unwrap_or_default()
            .chunks_exact(8)
            .map(|word| u64::from_le_bytes(word.try_into().unwrap_or_default()))
    }

    /// Writes it back, for the guest's own memory.
    pub fn give(&self, to: &mut Writer) {
        if let Some(bytes) = self.bytes() {
            to.put(bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr8_what_a_call_points_at_goes_over_and_comes_back() {
        let mut writer = Writer::default();
        let given = [1u32, 2, 3];
        writer.word(9);
        // SAFETY: three elements, and none.
        unsafe {
            writer.pointed(given.as_ptr().cast(), 3, 4);
            writer.pointed(std::ptr::null(), 3, 4);
        }
        writer.sized(b"kernel");
        let mut reader = Reader::new(&writer.bytes);
        assert_eq!(reader.word(), Ok(9));
        let mut there = reader.pointed(4).unwrap();
        there.holds(3).unwrap();
        assert_eq!(there.bytes().unwrap()[4], 2);
        there.bytes_mut().unwrap()[4] = 20;
        assert!(reader.pointed(4).unwrap().as_ptr::<u8>().is_null());
        assert_eq!(reader.sized(), Ok(&b"kernel"[..]));
        assert!(reader.is_empty());

        let mut back = Writer::default();
        there.give(&mut back);
        let mut got = [0u32; 3];
        // SAFETY: room for three.
        unsafe { Reader::new(&back.bytes).give(got.as_mut_ptr().cast(), 3, 4) }.unwrap();
        assert_eq!(got, [1, 20, 3]);
    }

    #[test]
    fn lfr8_a_number_of_an_unknown_kind_goes_over_whole() {
        #[repr(align(8))]
        struct Numbers([f32; 2]);
        let numbers = Numbers([1.5, 2.5]);
        let double = 0.1f64;
        let mut writer = Writer::default();
        // SAFETY: numbers, and none.
        unsafe {
            writer.number((&raw const numbers.0[0]).cast());
            writer.number((&raw const numbers.0[1]).cast());
            writer.number((&raw const double).cast());
            writer.number(std::ptr::null());
        }
        let mut reader = Reader::new(&writer.bytes);
        let mut next = || reader.number().unwrap().bytes().map(<[u8]>::to_vec);
        assert_eq!(next().unwrap()[..4], 1.5f32.to_le_bytes());
        // Only what is its own: the next bytes may be on a page that is not there.
        assert_eq!(next().unwrap(), [2.5f32.to_le_bytes(), [0; 4]].concat());
        assert_eq!(next().unwrap(), double.to_le_bytes());
        assert_eq!(next(), None);
    }

    #[test]
    fn lfr8_a_number_of_a_kind_that_is_said_elsewhere_is_as_long_as_that() {
        let mut writer = Writer::default();
        let double = 0.5f64;
        // SAFETY: a number, an address that is only sent, and none.
        unsafe {
            writer.typed((&raw const double).cast(), false, 8);
            writer.typed(0x7000 as *const u8, true, 0);
            writer.typed(std::ptr::null(), false, 8);
        }
        let mut reader = Reader::new(&writer.bytes);
        let mut here = reader.typed().unwrap();
        here.holds(Some(8)).unwrap();
        assert_eq!(
            (here.holds(Some(4)), here.holds(None)),
            (Err(Malformed), Err(Malformed))
        );
        // SAFETY: the number that came.
        assert_eq!(unsafe { here.as_ptr::<f64>().read() }, 0.5);
        let mut there = reader.typed().unwrap();
        there.holds(None).unwrap();
        assert_eq!(there.as_ptr::<u8>() as usize, 0x7000);
        assert!(reader.typed().unwrap().as_ptr::<u8>().is_null() && reader.is_empty());
    }

    #[test]
    fn lfr8_a_count_that_is_not_the_arrays_is_refused() {
        let mut writer = Writer::default();
        // SAFETY: two elements.
        unsafe { writer.pointed([1u64, 2].as_ptr().cast(), 2, 8) };
        let there = Reader::new(&writer.bytes).pointed(8).unwrap();
        assert!(there.holds(2).is_ok() && there.holds(3).is_err());
        assert!(Reader::new(&writer.bytes[..8]).pointed(8).is_err());
        assert!(Reader::new(&[]).word().is_err());
    }
}
