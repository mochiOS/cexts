//! Typed requests for synchronous, allocation-free services.
use crate::{Context, DeviceOffer, Endpoint, Grant, Status, Transport, domain};
use core::num::NonZeroU64;

/// Zero belongs to connection negotiation and never reaches a service.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Operation(NonZeroU64);

impl Operation {
    /// The V1 offset plus the eight-byte argument and payload must fit in u64.
    pub const MAX: u64 = u64::MAX - (8 + domain::MAX_PAYLOAD as u64);

    /// Define a protocol constant. Use `try_from` for untrusted input.
    pub const fn new(code: u64) -> Self {
        Self::checked(code).expect("operation outside the V1 range")
    }

    const fn checked(code: u64) -> Option<Self> {
        match NonZeroU64::new(code) {
            Some(value) if code <= Self::MAX => Some(Self(value)),
            _ => None,
        }
    }

    pub const fn code(self) -> u64 {
        self.0.get()
    }
}

impl TryFrom<u64> for Operation {
    type Error = Error;

    fn try_from(code: u64) -> Result<Self, Error> {
        Self::checked(code).ok_or(Error::InvalidArgument)
    }
}

/// Status values used on the V1 transport boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i32)]
#[non_exhaustive]
pub enum Error {
    InvalidArgument = -22,
    UnsupportedOperation = -95,
    Busy = crate::BUSY,
    ReadOnly = -30,
    AccessDenied = -13,
    NotFound = -2,
    NoDevice = -6,
    OutOfMemory = -12,
    Io = -5,
    /// The peer may already have applied the request. Do not retry blindly.
    OutcomeUnknown = crate::OUTCOME_UNKNOWN,
}

impl Error {
    pub const fn status(self) -> Status {
        self as Status
    }
}

pub struct Request<'a> {
    operation: Operation,
    argument: u64,
    payload: &'a mut [u8],
}

impl<'a> Request<'a> {
    pub fn new(operation: Operation, argument: u64, payload: &'a mut [u8]) -> Self {
        Self {
            operation,
            argument,
            payload,
        }
    }

    pub fn operation(&self) -> Operation {
        self.operation
    }

    pub fn argument(&self) -> u64 {
        self.argument
    }

    /// Transfer the exclusive frame borrow to the handler.
    pub fn payload(self) -> &'a mut [u8] {
        self.payload
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Response(u64);

impl Response {
    pub const fn success() -> Self {
        Self(0)
    }

    pub const fn value(value: u64) -> Self {
        Self(value)
    }

    pub const fn argument(self) -> u64 {
        self.0
    }
}

pub trait Service: Sync {
    /// Set this only for devices discovered by PlugKit.
    const DEVICE: Option<DeviceOffer<'static>> = None;

    fn start(&self, _: &Context, grants: &[Grant]) -> Result<(), Error> {
        if grants.is_empty() {
            Ok(())
        } else {
            Err(Error::InvalidArgument)
        }
    }

    fn handle(&self, host: &Context, request: Request<'_>) -> Result<Response, Error>;

    fn quiesce(&self, _: &Context) -> Result<(), Error> {
        Ok(())
    }

    fn stop(&self, _: &Context) -> Result<(), Error> {
        Ok(())
    }
}

/// Implementation detail of the service attribute.
#[doc(hidden)]
pub struct ServiceAdapter<S, const INTERFACE: u64>(pub S);

impl<S: Service, const INTERFACE: u64> Transport for ServiceAdapter<S, INTERFACE> {
    const ENDPOINT: Endpoint = Endpoint::Published {
        interface: INTERFACE,
        offer: S::DEVICE,
    };

    fn start(&self, host: &Context, grants: &[Grant]) -> Result<(), Status> {
        self.0.start(host, grants).map_err(Error::status)
    }

    fn exchange(
        &self,
        host: &Context,
        op: u64,
        argument: u64,
        payload: &mut [u8],
    ) -> Result<u64, Status> {
        let operation = Operation::try_from(op).map_err(Error::status)?;
        let request = Request::new(operation, argument, payload);
        self.0
            .handle(host, request)
            .map(Response::argument)
            .map_err(Error::status)
    }

    fn quiesce(&self, host: &Context) -> Result<(), Status> {
        self.0.quiesce(host).map_err(Error::status)
    }

    fn stop(&self, host: &Context) -> Result<(), Status> {
        self.0.stop(host).map_err(Error::status)
    }
}

/// Operations on a storage.block.v1 connection.
pub mod block {
    use super::{Operation, domain::block as wire};

    pub const INFO: Operation = Operation::new(wire::INFO);
    pub const ORIGIN: Operation = Operation::new(wire::ORIGIN);
    pub const READ: Operation = Operation::new(wire::READ);
    pub const WRITE: Operation = Operation::new(wire::WRITE);
    pub const FLUSH: Operation = Operation::new(wire::FLUSH);
    pub const READ_ONLY: u64 = wire::READ_ONLY;
}
