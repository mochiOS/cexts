use crate::{Context, InitError, protocol::*};

#[derive(Clone, Copy, Debug)]
pub struct Request {
    pub operation: u64,
    pub session: u64,
    pub sequence: u64,
    pub method: u32,
    pub input: usize,
    pub output: usize,
}

pub trait Handler {
    fn contract(&self) -> Contract;
    fn revoke(&mut self);
    /// Both buffers belong to the protected VM. Only a separate publication
    /// decision may make the completed reply visible to the System.
    fn dispatch(
        &mut self,
        cx: &mut Context,
        operation: u64,
        snapshot: &[u8],
        reply: &mut [u8],
        accept: impl FnOnce(Request) -> Result<u64>,
    ) -> Result<()>;
}

pub struct Domain<S> {
    contract: Contract,
    init: fn(&mut Context) -> core::result::Result<S, InitError>,
    method: fn(u32, &[u8]) -> Result<usize>,
    invoke: fn(&mut S, u32, &[u8], &mut [u8]) -> Result<()>,
    state: Option<S>,
    session: u64,
    next: u64,
    terminal: bool,
}

impl<S> Domain<S> {
    pub fn new(
        contract: Contract,
        init: fn(&mut Context) -> core::result::Result<S, InitError>,
        method: fn(u32, &[u8]) -> Result<usize>,
        invoke: fn(&mut S, u32, &[u8], &mut [u8]) -> Result<()>,
    ) -> Self {
        Self {
            contract,
            init,
            method,
            invoke,
            state: None,
            session: 0,
            next: 0,
            terminal: false,
        }
    }

    fn validate(&self, operation: u64, id: Identity, data: &[u8]) -> Result<usize> {
        if self.terminal {
            return Err(Error::Revoked);
        }
        if operation == OPEN {
            if self.state.is_some() || id != Identity::default() {
                return Err(Error::Denied);
            }
            let mut expected = [0; OPEN_DATA];
            self.contract.encode(&mut expected)?;
            if data != expected {
                return Err(Error::Incompatible);
            }
            return Ok(0);
        }
        if self.state.is_none()
            || self.session != id.session
            || id.sequence != self.next
            || self.next == u64::MAX
        {
            return Err(Error::Denied);
        }
        match operation {
            CALL if id.method != 0 => (self.method)(id.method, data),
            CLOSE if id.method == 0 && data.is_empty() => Ok(0),
            _ => Err(Error::InvalidArgument),
        }
    }
}

impl<S> Handler for Domain<S> {
    fn contract(&self) -> Contract {
        self.contract
    }
    fn revoke(&mut self) {
        self.terminal = true;
        self.state = None;
    }

    fn dispatch(
        &mut self,
        cx: &mut Context,
        operation: u64,
        snapshot: &[u8],
        reply: &mut [u8],
        accept: impl FnOnce(Request) -> Result<u64>,
    ) -> Result<()> {
        reply.fill(0);
        if snapshot.len() != reply.len() || snapshot.len() > self.contract.maximum.min(MAX_PAYLOAD)
        {
            return Err(Error::InvalidArgument);
        }
        let (mut id, status, data) = Identity::read(snapshot)?;
        let approval = (|| {
            if status != 0 {
                return Err(Error::InvalidArgument);
            }
            let output = self.validate(operation, id, data)?;
            if snapshot.len() != HEADER + output.max(data.len()) {
                return Err(Error::InvalidArgument);
            }
            let session = accept(Request {
                operation,
                session: id.session,
                sequence: id.sequence,
                method: id.method,
                input: data.len(),
                output,
            })?;
            Ok((session, output))
        })();
        let (session, output) = match approval {
            Ok(permit) => permit,
            Err(Error::OutcomeUnknown | Error::InitFailed) => {
                self.revoke();
                return Err(Error::OutcomeUnknown);
            }
            Err(error) => {
                if error == Error::Revoked {
                    self.revoke();
                }
                id.frame(reply, 0, error as u16)?;
                return Ok(());
            }
        };

        // Reserve before executing any developer code, including initialization.
        self.terminal = true;
        if session == 0 || (operation != OPEN && session != self.session) {
            self.revoke();
            return Err(Error::OutcomeUnknown);
        }
        self.next += 1;
        match operation {
            OPEN => {
                let Ok(state) = (self.init)(cx) else {
                    id.frame(reply, 0, Error::InitFailed as u16)?;
                    return Ok(());
                };
                self.state = Some(state);
                self.session = session;
                id.session = session;
                id.frame(reply, 0, 0)?;
            }
            CALL => {
                let out = id.frame(reply, output, 0)?;
                let state = self.state.as_mut().ok_or(Error::OutcomeUnknown)?;
                if (self.invoke)(state, id.method, data, out).is_err() {
                    reply.fill(0);
                    self.revoke();
                    return Err(Error::OutcomeUnknown);
                }
            }
            _ => {
                self.revoke();
                id.frame(reply, 0, 0)?;
                return Ok(());
            }
        }
        self.terminal = false;
        Ok(())
    }
}
