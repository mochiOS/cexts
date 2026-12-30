use crate::{Wire, protocol::*};
use alloc::{boxed::Box, vec::Vec};
use core::{cell::RefCell, cmp::max};
use spin::Mutex;

pub enum Transfer {
    BusyBeforeSend,
    Unknown,
}

/// A connection already bound to one launch endpoint. The outer argument is zero.
pub trait Transport {
    fn maximum(&self) -> usize;
    fn exchange(&mut self, operation: u64, body: &mut [u8]) -> core::result::Result<(), Transfer>;
}

pub type Connector = fn(Contract) -> Result<Box<dyn Transport>>;
static CONNECTOR: Mutex<Option<Connector>> = Mutex::new(None);

pub fn install(connect: Connector) -> Result<()> {
    let mut slot = CONNECTOR.lock();
    if slot.is_some() {
        return Err(Error::Busy);
    }
    *slot = Some(connect);
    Ok(())
}

pub struct Client(RefCell<Session>);

struct Session {
    link: Box<dyn Transport>,
    buffer: Vec<u8>,
    session: u64,
    next: Option<u64>,
}

impl Client {
    pub fn open(contract: Contract) -> Result<Self> {
        let connect = (*CONNECTOR.lock()).ok_or(Error::Unavailable)?;
        Self::connect(contract, connect(contract)?)
    }

    pub fn connect(contract: Contract, link: Box<dyn Transport>) -> Result<Self> {
        if contract.maximum < HEADER + OPEN_DATA
            || contract.maximum > link.maximum().min(MAX_PAYLOAD)
        {
            return Err(Error::Incompatible);
        }
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(contract.maximum)
            .map_err(|_| Error::Unavailable)?;
        buffer.resize(contract.maximum, 0);
        let mut session = Session {
            link,
            buffer,
            session: 0,
            next: Some(0),
        };
        session.send::<()>(OPEN, 0, OPEN_DATA, |out| contract.encode(out))?;
        Ok(Self(RefCell::new(session)))
    }

    pub fn call<T: Wire>(
        &self,
        method: u32,
        size: usize,
        encode: impl FnOnce(&mut [u8]) -> Result<()>,
    ) -> Result<T> {
        self.0
            .try_borrow_mut()
            .map_err(|_| Error::Busy)?
            .send(CALL, method, size, encode)
    }

    pub fn close(mut self) -> Result<()> {
        self.0.get_mut().close()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let inner = self.0.get_mut();
        if inner.next.is_some() {
            let _ = inner.close();
        }
    }
}

impl Session {
    fn close(&mut self) -> Result<()> {
        let result = self.send(CLOSE, 0, 0, |_| Ok(()));
        self.next = None;
        result
    }

    fn send<T: Wire>(
        &mut self,
        operation: u64,
        method: u32,
        size: usize,
        encode: impl FnOnce(&mut [u8]) -> Result<()>,
    ) -> Result<T> {
        let sequence = self.next.ok_or(Error::Revoked)?;
        let next = sequence.checked_add(1).ok_or(Error::LimitExceeded)?;
        let id = Identity {
            session: self.session,
            method,
            sequence,
        };
        let length = HEADER
            .checked_add(max(size, T::SIZE))
            .ok_or(Error::InvalidArgument)?;
        let frame = self
            .buffer
            .get_mut(..length)
            .ok_or(Error::InvalidArgument)?;
        encode(id.frame(frame, size, 0)?)?;

        // An abort, malformed response or lost reply must never trigger a retry from Drop.
        self.next = None;
        match self.link.exchange(operation, frame) {
            Err(Transfer::BusyBeforeSend) => {
                self.next = Some(sequence);
                return Err(Error::Busy);
            }
            Err(Transfer::Unknown) => return Err(Error::OutcomeUnknown),
            Ok(()) => {}
        }
        let (reply, status, mut body) = Identity::read(frame).map_err(|_| Error::OutcomeUnknown)?;
        if operation == OPEN && status == 0 {
            if reply.session == 0 || reply.sequence != 0 || reply.method != 0 {
                return Err(Error::OutcomeUnknown);
            }
            self.session = reply.session;
        } else if reply != id {
            return Err(Error::OutcomeUnknown);
        }
        if let Err(error) = Error::decode(status) {
            if !body.is_empty() || (error == Error::InitFailed && operation != OPEN) {
                return Err(Error::OutcomeUnknown);
            }
            if !matches!(
                error,
                Error::Revoked | Error::InitFailed | Error::OutcomeUnknown
            ) {
                self.next = Some(sequence);
            }
            return Err(error);
        }
        if body.len() != T::SIZE {
            return Err(Error::OutcomeUnknown);
        }
        let result = T::read(&mut body).map_err(|_| Error::OutcomeUnknown)?;
        if !body.is_empty() {
            return Err(Error::OutcomeUnknown);
        }
        self.next = Some(next);
        Ok(result)
    }
}
