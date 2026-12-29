#![no_std]

//! Synchronous CEXT V1 transports. The host lends one frame per submission.
//! Device metadata describes a candidate for PlugKit; it grants no authority.

mod service;

#[cfg(feature = "host-test")]
extern crate std;
#[cfg(feature = "host-test")]
pub mod testing;
#[cfg(feature = "host-test")]
pub use testing::{Fault, TestHost};

pub use domain::DeviceOffer;
pub use mochi_cext_abi::{domain, v1};
pub use mochi_cext_macros::{service, test};
#[doc(hidden)]
pub use service::ServiceAdapter;
pub use service::{Error, Operation, Request, Response, Service, block};
use spin::Mutex;
pub use v1::{Grant, Instance, OUTCOME_UNKNOWN, Status};

const INVALID: Status = -22;
pub const BUSY: Status = -16;

#[derive(Clone, Copy)]
pub enum Endpoint {
    Boot,
    Device {
        slot: usize,
        offer: DeviceOffer<'static>,
    },
    #[doc(hidden)]
    Published {
        interface: u64,
        offer: Option<DeviceOffer<'static>>,
    },
    /// A private protocol without PlugKit driver discovery.
    Service {
        slot: usize,
    },
}

impl Endpoint {
    fn interface(self) -> Option<u64> {
        let slot = match self {
            Self::Boot => return Some(v1::BOOT_TRANSPORT),
            Self::Device { slot, offer } => {
                offer.encode()?;
                slot
            }
            Self::Published { interface, offer } => {
                if let Some(offer) = offer {
                    offer.encode()?;
                }
                return Some(interface);
            }
            Self::Service { slot } => slot,
        };
        v1::DEVICE_TRANSPORTS.get(slot).copied()
    }
}

/// The host owns all pinned pages for the lifetime of this boot.
pub struct Context {
    id: Instance,
    api: &'static v1::TransportHost,
}

impl Context {
    pub fn instance(&self) -> Instance {
        self.id
    }

    pub fn milliseconds(&self) -> u64 {
        (self.api.milliseconds)()
    }

    pub fn pin(&self, pages: u32) -> Option<v1::Pinned> {
        let memory = (self.api.pin)(self.id, pages);
        (memory.mapped != 0 && memory.device != 0).then_some(memory)
    }
}

pub trait Transport: Sync {
    const ENDPOINT: Endpoint;

    /// Grants can only be inspected during start. Retain their opaque IDs if needed.
    fn start(&self, _host: &Context, grants: &[Grant]) -> Result<(), Status> {
        if grants.is_empty() {
            Ok(())
        } else {
            Err(INVALID)
        }
    }

    /// The result replaces the argument word. The payload is borrowed in place.
    fn exchange(
        &self,
        host: &Context,
        operation: u64,
        argument: u64,
        payload: &mut [u8],
    ) -> Result<u64, Status>;

    fn quiesce(&self, _host: &Context) -> Result<(), Status> {
        Ok(())
    }

    /// Also called after a partial start. Return BUSY while resources remain in use.
    fn stop(&self, _host: &Context) -> Result<(), Status> {
        Ok(())
    }
}

struct Binding {
    host: Context,
    published: bool,
    closing: bool,
}

#[doc(hidden)]
pub struct Adapter<T> {
    transport: T,
    binding: Mutex<Option<Binding>>,
}

fn failure(status: Status) -> Status {
    if status == 0 { INVALID } else { status }
}

impl<T: Transport> Adapter<T> {
    pub const fn new(transport: T) -> Self {
        Self {
            transport,
            binding: Mutex::new(None),
        }
    }

    /// # Safety
    /// The V1 host table must remain valid until stop. The grants must be
    /// readable for count entries for the duration of this call.
    pub unsafe fn start(
        &self,
        id: Instance,
        api: *const v1::Host,
        grants: *const Grant,
        count: u32,
    ) -> Status {
        let Some(base) = (unsafe { api.as_ref() }) else {
            return INVALID;
        };
        if id == 0
            || base.abi != v1::ABI
            || base.reserved != 0
            || usize::from(base.size) < size_of::<v1::TransportHost>()
            || count as usize > v1::MAX_INTERFACES
        {
            return INVALID;
        }
        let grants = if count == 0 {
            &[]
        } else if grants.is_null() {
            return INVALID;
        } else {
            // SAFETY: the host supplies count contiguous entries for start.
            unsafe { core::slice::from_raw_parts(grants, count as usize) }
        };
        let Some(interface) = T::ENDPOINT.interface() else {
            return INVALID;
        };
        let Some(mut state) = self.binding.try_lock() else {
            return BUSY;
        };
        if state.is_some() {
            return BUSY;
        }
        // SAFETY: V1 transports append callbacks after the checked base prefix.
        let api = unsafe { &*api.cast::<v1::TransportHost>() };
        let binding = state.insert(Binding {
            host: Context { id, api },
            published: false,
            closing: false,
        });
        if let Err(status) = self.transport.start(&binding.host, grants) {
            return failure(status);
        }
        let status = (base.publish)(id, interface, id);
        binding.published = status == 0;
        status
    }

    /// # Safety
    /// The request is readable for this call. A successful host borrow lends
    /// exactly request.length exclusive bytes until submit returns.
    pub unsafe fn submit(&self, id: Instance, request: *const v1::Request) -> Status {
        let Some(r) = (unsafe { request.as_ref() }) else {
            return INVALID;
        };
        let Some(state) = self.binding.try_lock() else {
            return BUSY;
        };
        let Some(binding) = state.as_ref() else {
            return INVALID;
        };
        let host = &binding.host;
        if !binding.published
            || binding.closing
            || host.id != id
            || r.generation != id
            || r.id == 0
            || r.id != r.buffer
            || r.operation != 0
            || !(8..=domain::MAX_PAYLOAD + 8).contains(&(r.length as usize))
        {
            return INVALID;
        }
        let pointer = (host.api.borrow)(id, r.id, r.length);
        if pointer.is_null() {
            return INVALID;
        }
        // SAFETY: serialized by binding; neither the callback nor the SDK
        // can keep a safe reference into the host frame after this call.
        let frame = unsafe { core::slice::from_raw_parts_mut(pointer, r.length as usize) };
        let (status, length) = match self.dispatch(host, r.offset, frame) {
            Ok(()) => (0, r.length),
            Err(error) => (failure(error), 0),
        };
        (host.api.base.complete)(id, id, r.id, status, length)
    }

    fn dispatch(&self, host: &Context, op: u64, frame: &mut [u8]) -> Result<(), Status> {
        let (word, payload) = frame.split_at_mut_checked(8).ok_or(INVALID)?;
        let argument = u64::from_le_bytes(word[..].try_into().map_err(|_| INVALID)?);
        let result = match T::ENDPOINT {
            Endpoint::Device { offer, .. }
            | Endpoint::Published {
                offer: Some(offer), ..
            } if op == domain::IDENTIFY_DEVICE => {
                if argument != 0 || payload.len() != domain::OFFER_BYTES {
                    return Err(INVALID);
                }
                payload.copy_from_slice(&offer.encode().ok_or(INVALID)?);
                offer.instance
            }
            _ => self.transport.exchange(host, op, argument, payload)?,
        };
        word.copy_from_slice(&result.to_le_bytes());
        Ok(())
    }

    pub fn quiesce(&self, id: Instance) -> Status {
        let Some(mut state) = self.binding.try_lock() else {
            return BUSY;
        };
        let Some(binding) = state.as_mut().filter(|b| b.host.id == id) else {
            return INVALID;
        };
        binding.closing = true;
        self.transport
            .quiesce(&binding.host)
            .map_or_else(failure, |_| 0)
    }

    pub fn stop(&self, id: Instance) -> Status {
        let Some(mut state) = self.binding.try_lock() else {
            return BUSY;
        };
        // A rejected start may have acquired nothing.
        let Some(binding) = state.as_mut().filter(|b| b.host.id == id) else {
            return 0;
        };
        binding.closing = true;
        if let Err(status) = self.transport.stop(&binding.host) {
            return failure(status);
        }
        if binding.published {
            let status = (binding.host.api.base.release)(id, id);
            if status != 0 {
                return status;
            }
        }
        *state = None;
        0
    }
}

/// Export one synchronous transport per image. The entry descriptor and
/// adapter have static storage; only the C ABI crosses the module boundary.
#[macro_export]
macro_rules! export_transport {
    ($ty:ty, $value:expr) => {
        static ADAPTER: $crate::Adapter<$ty> = $crate::Adapter::new($value);

        unsafe extern "C" fn start(
            id: u64,
            host: *const $crate::v1::Host,
            grants: *const $crate::Grant,
            count: u32,
        ) -> i32 {
            unsafe { ADAPTER.start(id, host, grants, count) }
        }
        unsafe extern "C" fn submit(id: u64, request: *const $crate::v1::Request) -> i32 {
            unsafe { ADAPTER.submit(id, request) }
        }
        extern "C" fn cancel(_: u64, _: u64) -> i32 {
            $crate::BUSY
        }
        extern "C" fn quiesce(id: u64) -> i32 {
            ADAPTER.quiesce(id)
        }
        extern "C" fn stop(id: u64) -> i32 {
            ADAPTER.stop(id)
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn mcx_entry_v1() -> *const $crate::v1::Extension {
            static OPS: $crate::v1::Extension = $crate::v1::Extension {
                abi: $crate::v1::ABI,
                size: $crate::v1::Extension::SIZE,
                reserved: 0,
                start,
                submit,
                cancel,
                quiesce,
                stop,
            };
            &OPS
        }
        #[panic_handler]
        fn panic(_: &core::panic::PanicInfo) -> ! {
            loop {
                core::hint::spin_loop();
            }
        }
    };
}

#[cfg(test)]
mod tests;
