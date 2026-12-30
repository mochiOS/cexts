#![no_std]

//! Synchronous public calls to a separately launched protected Application.
//! The System can read and originate every request and response.
//!
//! Invalid contracts fail when the interface is defined.
//! ```compile_fail
//! #[protected::interface(id="example", version=1)]
//! pub trait Duplicate {
//!     #[call(1)] fn a(&self);
//!     #[call(1)] fn b(&self);
//! }
//! ```
//! ```compile_fail
//! #[protected::interface(id="example", version=1)]
//! pub trait Reserved { #[call(2)] fn close(&self); }
//! ```
//! ```compile_fail
//! #[protected::interface(id="example", version=1)]
//! pub trait Pointer { #[call(1)] fn put(&mut self, data: *const u8); }
//! ```
//! ```compile_fail
//! #[protected::interface(id="example", version=1)]
//! pub trait Huge { #[call(1)] fn put(&mut self, data: [u8; 4073]); }
//! ```
//! ```compile_fail
//! #[protected::interface(id="example", version=1)]
//! pub trait Missing { fn read(&self) -> usize; }
//! ```
extern crate alloc;

mod client;
mod domain;
mod memory;
mod protocol;
#[doc(hidden)]
pub mod wire;

pub use client::{Client, Connector, Transfer, Transport, install};
pub use domain::{Domain, Handler, Request};
pub use memory::{Context, InitError, PrivateBytes};
pub use mochi_cext_macros::{Wire, entry, interface};
pub use protocol::{Contract, Error, Result};
pub use wire::Wire;

#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub mod guest;

/// Bind the single inherited SEND endpoint supplied by the launch service.
#[macro_export]
macro_rules! bind {
    ($platform:ident) => {{
        struct Endpoint($platform::domain::Connection);
        impl $crate::Transport for Endpoint {
            fn maximum(&self) -> usize {
                self.0.maximum()
            }
            fn exchange(
                &mut self,
                operation: u64,
                body: &mut [u8],
            ) -> core::result::Result<(), $crate::Transfer> {
                match self.0.exchange(operation, 0, body) {
                    Ok(0) => Ok(()),
                    _ => Err($crate::Transfer::Unknown),
                }
            }
        }
        $crate::install(|_| {
            let handle = $platform::handle::inherited($platform::domain::PROTECTED)
                .map_err(|_| $crate::Error::Unavailable)?;
            let link = $platform::domain::Connection::connect(handle)
                .map_err(|_| $crate::Error::Unavailable)?;
            Ok($crate::wire::boxed(Endpoint(link)))
        })
    }};
}
