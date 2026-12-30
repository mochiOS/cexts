use crate::wire::{self, Wire};
pub use mochi_cext_abi::domain::MAX_PAYLOAD;

pub type Result<T> = core::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Error {
    Denied = 1,
    Revoked,
    InvalidArgument,
    LimitExceeded,
    Incompatible,
    Unavailable,
    Busy,
    InitFailed,
    OutcomeUnknown,
}

impl Error {
    pub fn decode(code: u16) -> Result<()> {
        use Error::*;
        Err(match code {
            0 => return Ok(()),
            1 => Denied,
            2 => Revoked,
            3 => InvalidArgument,
            4 => LimitExceeded,
            5 => Incompatible,
            6 => Unavailable,
            7 => Busy,
            8 => InitFailed,
            _ => OutcomeUnknown,
        })
    }
}

pub const OPEN: u64 = 1;
pub const CALL: u64 = 2;
pub const CLOSE: u64 = 3;
pub const HEADER: usize = 24;
pub const OPEN_DATA: usize = 34;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Contract {
    pub id: &'static str,
    pub version: u16,
    pub digest: [u8; 32],
    pub maximum: usize,
    pub methods: &'static [(u32, u16, u16)],
}

impl Contract {
    /// Policy included in the signed IPM image. Only listed methods are allowed.
    pub fn policy(
        &self,
        limits: &[(u32, u32)],
        input: u64,
        output: u64,
    ) -> Result<alloc::vec::Vec<u8>> {
        if !(1..=32).contains(&limits.len()) || self.maximum > MAX_PAYLOAD {
            return Err(Error::InvalidArgument);
        }
        let mut bytes = alloc::vec![0; 56 + 12 * limits.len()];
        let mut out = bytes.as_mut_slice();
        self.digest.write(&mut out)?;
        self.version.write(&mut out)?;
        (self.maximum as u16).write(&mut out)?;
        1u32.write(&mut out)?;
        input.write(&mut out)?;
        output.write(&mut out)?;
        let mut previous = 0;
        for &(id, calls) in limits {
            let &(_, read, write) = self
                .methods
                .iter()
                .find(|m| m.0 == id)
                .ok_or(Error::Denied)?;
            if id <= previous || calls == 0 {
                return Err(Error::InvalidArgument);
            }
            previous = id;
            id.write(&mut out)?;
            calls.write(&mut out)?;
            read.write(&mut out)?;
            write.write(&mut out)?;
        }
        Ok(bytes)
    }

    pub fn encode(&self, mut body: &mut [u8]) -> Result<()> {
        self.version.write(&mut body)?;
        self.digest.write(&mut body)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Identity {
    pub session: u64,
    pub sequence: u64,
    pub method: u32,
}

impl Identity {
    pub fn read(mut bytes: &[u8]) -> Result<(Self, u16, &[u8])> {
        let id = Self {
            session: u64::read(&mut bytes)?,
            sequence: u64::read(&mut bytes)?,
            method: u32::read(&mut bytes)?,
        };
        let size = u16::read(&mut bytes)? as usize;
        let status = u16::read(&mut bytes)?;
        let data = wire::take(&mut bytes, size)?;
        wire::padding(bytes)?;
        Ok((id, status, data))
    }

    pub fn frame(self, mut bytes: &mut [u8], size: usize, status: u16) -> Result<&mut [u8]> {
        bytes.fill(0);
        self.session.write(&mut bytes)?;
        self.sequence.write(&mut bytes)?;
        self.method.write(&mut bytes)?;
        (size as u16).write(&mut bytes)?;
        status.write(&mut bytes)?;
        wire::reserve(&mut bytes, size)
    }
}
