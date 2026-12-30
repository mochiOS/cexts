//! x86_64 native Application entry. No System calls or shared private pages.
use crate::{Context, Error, Handler, InitError, protocol::MAX_PAYLOAD};
use core::arch::asm;

const RECEIVE: u64 = 0x4541_0152;
const ACCEPT: u64 = RECEIVE + 1;
const REPLY: u64 = 0x4541_0156;

#[repr(C, align(4096))]
struct Page([u8; MAX_PAYLOAD]);

#[repr(C)]
pub struct Boot {
    magic: u64,
    version: u32,
    size: u32,
    domain: u32,
    vcpu: u32,
    backend: u32,
    role: u32,
}

impl Boot {
    fn call(&self, mut operation: u64, page: *mut u8) -> u64 {
        // SAFETY: boot validation fixes the backend. Only a live, aligned
        // transfer page or null is used for the duration of this VM exit.
        unsafe {
            if self.backend == 1 {
                asm!("vmcall", inout("rax") operation, in("rdi") page, in("rsi") 0u64, in("rdx") 0u64);
            } else {
                asm!("vmmcall", inout("rax") operation, in("rdi") page, in("rsi") 0u64, in("rdx") 0u64);
            }
        }
        operation
    }

    fn accept(&self) -> crate::Result<u64> {
        let status = self.call(ACCEPT, core::ptr::null_mut());
        match status {
            1..=0x7fff_ffff_ffff_ffff => Ok(status),
            0x8000_0000_0000_0001..=0x8000_0000_0000_0007 => {
                Error::decode(status as u16)?;
                Err(Error::OutcomeUnknown)
            }
            _ => Err(Error::OutcomeUnknown),
        }
    }

    pub fn serve(
        &self,
        mut domain: impl Handler,
        limit: usize,
        entropy: Option<&mut dyn FnMut() -> Result<u64, InitError>>,
    ) -> ! {
        if self.magic != u64::from_le_bytes(*b"MNUDOM\0\0")
            || self.version != 14
            || self.size < size_of::<Self>() as u32
            || self.domain != 5
            || self.role != 3
            || self.vcpu != 0
            || !matches!(self.backend, 1 | 2)
        {
            stop();
        }
        let mut input = Page([0; MAX_PAYLOAD]);
        let mut output = Page([0; MAX_PAYLOAD]);
        let mut context = Context::new(limit, entropy);
        loop {
            let word = self.call(RECEIVE, input.0.as_mut_ptr());
            let size = (word >> 32) as usize;
            if size > MAX_PAYLOAD
                || domain
                    .dispatch(
                        &mut context,
                        word as u32 as u64,
                        &input.0[..size],
                        &mut output.0[..size],
                        |_| self.accept(),
                    )
                    .is_err()
                || self.call(REPLY, output.0.as_mut_ptr()) != 0
            {
                domain.revoke();
                stop();
            }
        }
    }
}

/// A fatal guest exit is handled as revocation. Do not print diagnostics.
pub fn stop() -> ! {
    // SAFETY: a failed private guest cannot resume.
    unsafe { asm!("ud2", options(noreturn, nostack)) }
}
