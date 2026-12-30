//! Canonical fixed-width values. No native layout or padding crosses the boundary.
use super::{Error, Result};
use sha2::{Digest, Sha256};

pub struct Schema(Sha256);

impl Schema {
    pub fn new(id: &str, version: u16, methods: u32) -> Self {
        let mut schema = Self(Sha256::new().chain_update(b"mochiOS.protected.v1"));
        schema.name(id);
        schema.0.update(version.to_le_bytes());
        schema.number(methods);
        schema
    }

    pub fn method(&mut self, id: u32, mutable: bool, args: u32) {
        self.number(id);
        self.0.update([mutable as u8]);
        self.number(args);
    }

    pub fn name(&mut self, name: &str) {
        self.number(name.len() as u32);
        self.0.update(name.as_bytes());
    }

    pub fn number(&mut self, number: u32) {
        self.0.update(number.to_le_bytes());
    }
    pub fn finish(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}

pub trait Wire: Sized {
    const SIZE: usize;
    fn describe(schema: &mut Schema);
    fn read(input: &mut &[u8]) -> Result<Self>;
    fn write(&self, output: &mut &mut [u8]) -> Result<()>;
}

pub fn take<'a>(input: &mut &'a [u8], size: usize) -> Result<&'a [u8]> {
    let (data, rest) = input.split_at_checked(size).ok_or(Error::InvalidArgument)?;
    *input = rest;
    Ok(data)
}

pub fn reserve<'a>(output: &mut &'a mut [u8], size: usize) -> Result<&'a mut [u8]> {
    let (data, rest) = core::mem::take(output)
        .split_at_mut_checked(size)
        .ok_or(Error::InvalidArgument)?;
    *output = rest;
    Ok(data)
}

pub fn padding(input: &[u8]) -> Result<()> {
    if input.iter().any(|b| *b != 0) {
        return Err(Error::InvalidArgument);
    }
    Ok(())
}

macro_rules! integer {
    ($($t:ty),*) => {$(
        impl Wire for $t {
            const SIZE: usize = size_of::<Self>();
            fn describe(schema: &mut Schema) { schema.name(stringify!($t)); }
            fn read(input: &mut &[u8]) -> Result<Self> {
                Ok(Self::from_le_bytes(take(input, Self::SIZE)?.try_into().map_err(|_| Error::InvalidArgument)?))
            }
            fn write(&self, output: &mut &mut [u8]) -> Result<()> {
                reserve(output, Self::SIZE)?.copy_from_slice(&self.to_le_bytes());
                Ok(())
            }
        }
    )*};
}
integer!(u8, u16, u32, u64, u128, i8, i16, i32, i64, i128);

impl Wire for () {
    const SIZE: usize = 0;
    fn describe(schema: &mut Schema) {
        schema.name("()");
    }
    fn read(_: &mut &[u8]) -> Result<Self> {
        Ok(())
    }
    fn write(&self, _: &mut &mut [u8]) -> Result<()> {
        Ok(())
    }
}

impl Wire for bool {
    const SIZE: usize = 1;
    fn describe(schema: &mut Schema) {
        schema.name("bool");
    }
    fn read(input: &mut &[u8]) -> Result<Self> {
        match u8::read(input)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::InvalidArgument),
        }
    }
    fn write(&self, output: &mut &mut [u8]) -> Result<()> {
        (*self as u8).write(output)
    }
}

impl<const N: usize> Wire for [u8; N] {
    const SIZE: usize = N;
    fn describe(schema: &mut Schema) {
        schema.name("bytes");
        schema.number(N as u32);
    }
    fn read(input: &mut &[u8]) -> Result<Self> {
        take(input, N)?
            .try_into()
            .map_err(|_| Error::InvalidArgument)
    }
    fn write(&self, output: &mut &mut [u8]) -> Result<()> {
        reserve(output, N)?.copy_from_slice(self);
        Ok(())
    }
}

impl<T: Wire> Wire for Option<T> {
    const SIZE: usize = 1 + T::SIZE;
    fn describe(schema: &mut Schema) {
        schema.name("Option");
        T::describe(schema);
    }
    fn read(input: &mut &[u8]) -> Result<Self> {
        if bool::read(input)? {
            return T::read(input).map(Some);
        }
        padding(take(input, T::SIZE)?)?;
        Ok(None)
    }
    fn write(&self, output: &mut &mut [u8]) -> Result<()> {
        self.is_some().write(output)?;
        match self {
            Some(value) => value.write(output)?,
            None => reserve(output, T::SIZE)?.fill(0),
        }
        Ok(())
    }
}

pub use crate::protocol::MAX_PAYLOAD;
pub fn boxed(link: impl crate::Transport + 'static) -> alloc::boxed::Box<dyn crate::Transport> {
    alloc::boxed::Box::new(link)
}
