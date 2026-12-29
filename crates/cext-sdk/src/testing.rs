//! In-process host for synchronous CEXT services. Each test owns its
//! adapter and resources. Only the V1 callbacks need thread-local access.
use crate::{
    Adapter, DeviceOffer, Error, Grant, Operation, Response, Service, Status, Transport, domain, v1,
};
use core::{cell::RefCell, ptr};
use std::{rc::Rc, vec::Vec};

/// A single failure at the next matching step. Unused injections fail the test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Refuse publication after service initialization.
    Publish,
    /// Fail the next page reservation, including during initialization.
    Pin,
    /// Reject the request before calling the adapter.
    Transport,
    /// Present a different connection generation.
    StaleGeneration,
    /// Refuse to lend the request frame.
    Borrow,
    /// Lose the completion after dispatch. The service may have changed state.
    Timeout,
    /// Fail publication release and isolate this instance.
    Release,
}

/// Implemented by the service attribute, including its const initializer.
#[doc(hidden)]
pub trait Definition: Service {
    type Transport: Transport;
    fn create() -> Self::Transport;
}

const INSTANCE: u64 = 1;
const PAGE_LIMIT: usize = 256;

#[repr(C, align(4096))]
struct Page([u8; 4096]);

struct Frame {
    id: u64,
    bytes: Vec<u8>,
    borrowed: bool,
    completion: Option<(Status, u32)>,
}

#[derive(Default)]
struct State {
    faults: Vec<Fault>,
    published: bool,
    now: u64,
    pages: Vec<Vec<Page>>,
    frame: Option<Frame>,
}

impl State {
    fn take(&mut self, fault: Fault) -> bool {
        let Some(index) = self.faults.iter().position(|f| *f == fault) else {
            return false;
        };
        self.faults.remove(index);
        true
    }

    fn pin(&mut self, count: usize) -> Option<v1::Pinned> {
        let used = self.pages.iter().map(Vec::len).sum::<usize>();
        if self.take(Fault::Pin) || count == 0 || count > PAGE_LIMIT - used {
            return None;
        }
        let mut pages = Vec::new();
        pages.try_reserve_exact(count).ok()?;
        pages.resize_with(count, || Page([0; 4096]));
        let mapped = pages.as_mut_ptr() as u64;
        self.pages.push(pages);
        // Synthetic bus addresses are never submitted to hardware.
        Some(v1::Pinned {
            mapped,
            device: ((used + 1) * 4096) as u64,
        })
    }
}

type Shared = Rc<RefCell<State>>;

std::thread_local! {
    static ACTIVE: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

struct Scope(Option<Shared>);

impl Scope {
    fn enter(state: &Shared) -> Self {
        Self(ACTIVE.replace(Some(Rc::clone(state))))
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        ACTIVE.set(self.0.take());
    }
}

fn current<T>(fallback: T, run: impl FnOnce(&mut State) -> T) -> T {
    ACTIVE.with_borrow(|active| match active {
        Some(state) => run(&mut state.borrow_mut()),
        None => fallback,
    })
}

extern "C" fn publish(id: u64, interface: u64, handle: u64) -> Status {
    current(crate::INVALID, |state| {
        if id != INSTANCE || handle != id || interface == 0 || state.published {
            return crate::INVALID;
        }
        if state.take(Fault::Publish) {
            return Error::AccessDenied.status();
        }
        state.published = true;
        0
    })
}

extern "C" fn release(id: u64, handle: u64) -> Status {
    current(crate::INVALID, |state| {
        if id != INSTANCE || handle != id || !state.published {
            return crate::INVALID;
        }
        if state.take(Fault::Release) {
            return crate::BUSY;
        }
        state.published = false;
        0
    })
}

extern "C" fn borrow(id: u64, request: u64, length: u32) -> *mut u8 {
    current(ptr::null_mut(), |state| {
        if id != INSTANCE || !state.published || state.take(Fault::Borrow) {
            return ptr::null_mut();
        }
        let Some(frame) = state.frame.as_mut() else {
            return ptr::null_mut();
        };
        if frame.id != request || frame.borrowed || frame.bytes.len() != length as usize {
            return ptr::null_mut();
        }
        frame.borrowed = true;
        frame.bytes.as_mut_ptr()
    })
}

extern "C" fn complete(
    id: u64,
    generation: u64,
    request: u64,
    status: Status,
    length: u32,
) -> Status {
    current(crate::INVALID, |state| {
        if id != INSTANCE || generation != id {
            return crate::INVALID;
        }
        let Some(frame) = state.frame.as_mut() else {
            return crate::INVALID;
        };
        if frame.id != request || !frame.borrowed || frame.completion.is_some() {
            return crate::INVALID;
        }
        frame.completion = Some((status, length));
        0
    })
}

extern "C" fn milliseconds() -> u64 {
    current(0, |state| state.now)
}

extern "C" fn pin(id: u64, count: u32) -> v1::Pinned {
    if id != INSTANCE {
        return v1::Pinned::default();
    }
    current(None, |state| state.pin(count as usize)).unwrap_or_default()
}

extern "C" fn notify(_: u64, _: u64) -> Status {
    Error::UnsupportedOperation.status()
}

static HOST: v1::TransportHost = v1::TransportHost {
    base: v1::Host {
        abi: v1::ABI,
        size: size_of::<v1::TransportHost>() as u16,
        reserved: 0,
        publish,
        complete,
        notify,
        release,
    },
    borrow,
    milliseconds,
    pin,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    New,
    Running,
    Draining,
    Stopped,
    Isolated,
}

fn check(status: Status) -> Result<(), Error> {
    if status == 0 {
        return Ok(());
    }
    use Error::*;
    let known = [
        InvalidArgument,
        UnsupportedOperation,
        Busy,
        ReadOnly,
        AccessDenied,
        NotFound,
        NoDevice,
        OutOfMemory,
        Io,
        OutcomeUnknown,
    ];
    Err(known
        .into_iter()
        .find(|error| error.status() == status)
        .unwrap_or(OutcomeUnknown))
}

/// A fresh service, started on its first call unless explicitly started with grants.
pub struct TestHost<S: Definition> {
    adapter: Adapter<S::Transport>,
    state: Shared,
    phase: Phase,
    sequence: u64,
}

impl<S: Definition> Default for TestHost<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S: Definition> TestHost<S> {
    pub fn new() -> Self {
        Self {
            adapter: Adapter::new(S::create()),
            state: Shared::default(),
            phase: Phase::New,
            sequence: 0,
        }
    }

    pub fn inject(&mut self, fault: Fault) {
        self.state.borrow_mut().faults.push(fault);
    }

    /// Advance the virtual clock returned by Context::milliseconds.
    pub fn advance(&mut self, milliseconds: u64) {
        let mut state = self.state.borrow_mut();
        state.now = state.now.saturating_add(milliseconds);
    }

    pub fn start(&mut self, grants: &[Grant]) -> Result<(), Error> {
        if self.phase != Phase::New {
            return Err(Error::Busy);
        }
        let count = u32::try_from(grants.len()).map_err(|_| Error::InvalidArgument)?;
        let _scope = Scope::enter(&self.state);
        // SAFETY: HOST is static and grants remain readable for the entire call.
        let status = unsafe {
            self.adapter
                .start(INSTANCE, &HOST.base, grants.as_ptr(), count)
        };
        if let Err(error) = check(status) {
            // The V1 runtime cleans up a partial start without quiescing it.
            let _ = self.finish_stop();
            return Err(error);
        }
        self.phase = Phase::Running;
        Ok(())
    }

    pub fn identify<'a>(
        &mut self,
        bytes: &'a mut [u8; domain::OFFER_BYTES],
    ) -> Result<DeviceOffer<'a>, Error> {
        let reply = self.call(Operation::new(domain::IDENTIFY_DEVICE), 0, bytes)?;
        DeviceOffer::decode(reply.argument(), bytes).ok_or(Error::InvalidArgument)
    }

    /// Copy the reply back only after a matching successful completion.
    pub fn call(
        &mut self,
        op: Operation,
        argument: u64,
        payload: &mut [u8],
    ) -> Result<Response, Error> {
        if payload.len() > domain::MAX_PAYLOAD {
            return Err(Error::InvalidArgument);
        }
        if self.phase == Phase::New {
            self.start(&[])?;
        }
        if self.phase != Phase::Running {
            return Err(Error::Busy);
        }
        let _scope = Scope::enter(&self.state);
        let mut state = self.state.borrow_mut();
        if state.take(Fault::Transport) {
            return Err(Error::Io);
        }
        self.sequence = self.sequence.checked_add(1).ok_or(Error::Busy)?;
        let generation = if state.take(Fault::StaleGeneration) {
            INSTANCE + 1
        } else {
            INSTANCE
        };
        let mut bytes = Vec::from(argument.to_le_bytes());
        bytes.extend_from_slice(payload);
        let request = v1::Request {
            id: self.sequence,
            generation,
            buffer: self.sequence,
            offset: op.code(),
            length: bytes.len() as u32,
            operation: 0,
        };
        state.frame = Some(Frame {
            id: request.id,
            bytes,
            borrowed: false,
            completion: None,
        });
        drop(state);

        // SAFETY: borrow lends the frame once. Its allocation remains live and
        // untouched by the host until the synchronous adapter returns.
        let status = unsafe { self.adapter.submit(INSTANCE, &request) };
        let mut state = self.state.borrow_mut();
        let frame = state.frame.take().ok_or(Error::OutcomeUnknown)?;
        check(status)?;
        if state.take(Fault::Timeout) {
            return Err(Error::OutcomeUnknown);
        }
        let (status, length) = frame.completion.ok_or(Error::OutcomeUnknown)?;
        check(status)?;
        if request.length != length {
            return Err(Error::OutcomeUnknown);
        }
        payload.copy_from_slice(&frame.bytes[8..]);
        Ok(Response::value(u64::from_le_bytes(
            frame.bytes[..8].try_into().unwrap(),
        )))
    }

    /// Failed shutdown is terminal, just as in the V1 runtime.
    pub fn is_isolated(&self) -> bool {
        self.phase == Phase::Isolated
    }

    pub fn quiesce(&mut self) -> Result<(), Error> {
        if self.phase != Phase::Running {
            return Err(Error::Busy);
        }
        let _scope = Scope::enter(&self.state);
        self.phase = Phase::Isolated;
        check(self.adapter.quiesce(INSTANCE))?;
        self.phase = Phase::Draining;
        Ok(())
    }

    pub fn stop(&mut self) -> Result<(), Error> {
        match self.phase {
            Phase::Running => self.quiesce()?,
            Phase::Draining => {}
            Phase::Isolated => return Err(Error::Busy),
            Phase::New | Phase::Stopped => return Err(Error::InvalidArgument),
        }
        let _scope = Scope::enter(&self.state);
        self.finish_stop()
    }

    fn finish_stop(&mut self) -> Result<(), Error> {
        self.phase = Phase::Isolated;
        check(self.adapter.stop(INSTANCE))?;
        self.phase = Phase::Stopped;
        Ok(())
    }
}

impl<S: Definition> Drop for TestHost<S> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        if matches!(self.phase, Phase::Running | Phase::Draining) {
            self.stop().expect("service did not stop");
        }
        let state = self.state.borrow();
        assert!(
            self.is_isolated() || !state.published,
            "service remained published"
        );
        assert!(state.faults.is_empty(), "unused faults: {:?}", state.faults);
    }
}
