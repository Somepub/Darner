//! Hash internal addresses for tables that hold only Darner-owned keys.
//!
//! The GPU path asks these tables tens of thousands of times a frame, so
//! hashing an address should stay small and avoid randomized state.

#[derive(Default)]
pub(crate) struct AddressHash(u64);

impl std::hash::Hasher for AddressHash {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_usize(usize::from(byte));
        }
    }

    fn write_usize(&mut self, value: usize) {
        let hash = (self.0.rotate_left(5) ^ value as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = hash ^ (hash >> 32);
    }

    fn write_u64(&mut self, value: u64) {
        self.write_usize(value as usize);
    }

    fn write_u32(&mut self, value: u32) {
        self.write_usize(value as usize);
    }
}
