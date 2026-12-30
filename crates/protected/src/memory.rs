use alloc::vec::Vec;
use zeroize::Zeroize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InitError;

/// Private initialization budget. The loader supplies the signed limit and
/// an entropy source independent of the System, if available.
pub struct Context<'a> {
    remaining: usize,
    entropy: Option<&'a mut dyn FnMut() -> Result<u64, InitError>>,
}

impl<'a> Context<'a> {
    pub fn new(
        limit: usize,
        entropy: Option<&'a mut dyn FnMut() -> Result<u64, InitError>>,
    ) -> Self {
        Self {
            remaining: limit,
            entropy,
        }
    }

    pub fn zeroed(&mut self, bytes: usize) -> Result<PrivateBytes, InitError> {
        let remaining = self
            .remaining
            .checked_sub(bytes)
            .filter(|_| bytes != 0)
            .ok_or(InitError)?;
        let mut data = Vec::new();
        data.try_reserve_exact(bytes).map_err(|_| InitError)?;
        data.resize(bytes, 0);
        self.remaining = remaining;
        Ok(PrivateBytes(data))
    }

    pub fn shuffle<T>(&mut self, items: &mut [T]) -> Result<(), InitError> {
        let next = self.entropy.as_mut().ok_or(InitError)?;
        for i in (1..items.len()).rev() {
            let bound = i as u64 + 1;
            let threshold = bound.wrapping_neg() % bound;
            let mut sample = next()?;
            let mut retries = 32;
            while sample < threshold {
                if retries == 0 {
                    return Err(InitError);
                }
                retries -= 1;
                sample = next()?;
            }
            items.swap(i, (sample % bound) as usize);
        }
        Ok(())
    }
}

pub struct PrivateBytes(Vec<u8>);

impl PrivateBytes {
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

impl Drop for PrivateBytes {
    fn drop(&mut self) {
        self.0.as_mut_slice().zeroize();
    }
}
