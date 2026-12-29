#![cfg(feature = "host-test")]

use cext::{Context, Error, Fault, Grant, Operation, Request, Response, Service, TestHost};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const INCREMENT: Operation = Operation::new(1);
const NOW: Operation = Operation::new(2);
const PIN: Operation = Operation::new(3);

#[cext::service(id = "org.example.counter", version = 1, init = Counter(AtomicU64::new(0)))]
struct Counter(AtomicU64);

impl Service for Counter {
    fn start(&self, _: &Context, grants: &[Grant]) -> Result<(), Error> {
        if let [grant] = grants {
            self.0.store(grant.handle, Relaxed);
        }
        Ok(())
    }

    fn handle(&self, ctx: &Context, request: Request<'_>) -> Result<Response, Error> {
        let value = match request.operation() {
            INCREMENT => {
                request.payload().fill(42);
                self.0.fetch_add(1, Relaxed)
            }
            NOW => ctx.milliseconds(),
            PIN => {
                ctx.pin(request.argument() as u32)
                    .ok_or(Error::OutOfMemory)?
                    .device
            }
            _ => return Err(Error::UnsupportedOperation),
        };
        Ok(Response::value(value))
    }
}

#[cext::test]
fn failures_before_dispatch_do_not_touch_the_service(host: &mut TestHost<Counter>) {
    for (fault, error) in [
        (Fault::Transport, Error::Io),
        (Fault::StaleGeneration, Error::InvalidArgument),
        (Fault::Borrow, Error::InvalidArgument),
    ] {
        host.inject(fault);
        assert_eq!(host.call(INCREMENT, 0, &mut []), Err(error));
    }
    assert_eq!(host.call(INCREMENT, 0, &mut []), Ok(Response::value(0)));
}

#[cext::test]
fn timeout_preserves_caller_bytes_but_does_not_undo_the_operation(host: &mut TestHost<Counter>) {
    let mut bytes = [0; 3];
    host.inject(Fault::Timeout);
    assert_eq!(
        host.call(INCREMENT, 0, &mut bytes),
        Err(Error::OutcomeUnknown)
    );
    assert_eq!(bytes, [0; 3]);
    assert_eq!(host.call(INCREMENT, 0, &mut bytes), Ok(Response::value(1)));
    assert_eq!(bytes, [42; 3]);
}

#[cext::test]
fn grants_and_clock_belong_to_one_instance(host: &mut TestHost<Counter>) -> Result<(), Error> {
    host.start(&[Grant {
        interface: 7,
        handle: 41,
    }])?;
    host.advance(12);
    assert_eq!(host.call(INCREMENT, 0, &mut [])?.argument(), 41);
    let mut other = TestHost::<Counter>::new();
    assert_eq!(other.call(INCREMENT, 0, &mut [])?, Response::value(0));
    assert_eq!(other.call(NOW, 0, &mut [])?, Response::value(0));
    drop(other);
    assert_eq!(host.call(NOW, 0, &mut [])?, Response::value(12));
    Ok(())
}

#[cext::test]
fn pin_failures_are_local_and_bounded(host: &mut TestHost<Counter>) {
    host.inject(Fault::Pin);
    assert_eq!(host.call(PIN, 1, &mut []), Err(Error::OutOfMemory));
    assert_eq!(host.call(PIN, 1, &mut []), Ok(Response::value(4096)));
    assert_eq!(host.call(PIN, 256, &mut []), Err(Error::OutOfMemory));
}

#[cext::test]
fn partial_start_is_cleaned_up(host: &mut TestHost<Counter>) {
    host.inject(Fault::Publish);
    assert_eq!(host.start(&[]), Err(Error::AccessDenied));
    assert_eq!(host.call(NOW, 0, &mut []), Err(Error::Busy));
    assert!(!host.is_isolated());
    assert_eq!(host.stop(), Err(Error::InvalidArgument));
}

#[cext::test]
fn release_failure_is_terminal(host: &mut TestHost<Counter>) -> Result<(), Error> {
    host.start(&[])?;
    assert_eq!(host.start(&[]), Err(Error::Busy));
    host.quiesce()?;
    assert_eq!(host.call(NOW, 0, &mut []), Err(Error::Busy));
    host.inject(Fault::Release);
    assert_eq!(host.stop(), Err(Error::Busy));
    assert!(host.is_isolated());
    assert_eq!(host.stop(), Err(Error::Busy));
    assert_eq!(host.call(NOW, 0, &mut []), Err(Error::Busy));
    Ok(())
}

#[cext::test]
#[should_panic(expected = "unused faults")]
fn unused_injections_fail_the_test(host: &mut TestHost<Counter>) {
    host.inject(Fault::Timeout);
}

#[cext::test]
#[should_panic(expected = "unused faults")]
fn manually_created_hosts_check_unused_faults(_: &mut TestHost<Counter>) {
    let mut other = TestHost::<Counter>::new();
    other.inject(Fault::Pin);
}

#[cext::service(id = "org.example.draining", version = 1)]
struct Draining;

impl Service for Draining {
    fn handle(&self, _: &Context, _: Request<'_>) -> Result<Response, Error> {
        Ok(Response::success())
    }

    fn quiesce(&self, _: &Context) -> Result<(), Error> {
        Err(Error::Io)
    }

    fn stop(&self, _: &Context) -> Result<(), Error> {
        panic!("must not stop a service that failed to quiesce")
    }
}

#[cext::test]
fn stop_quiesces_before_release(host: &mut TestHost<Draining>) {
    host.start(&[]).unwrap();
    assert_eq!(host.stop(), Err(Error::Io));
    assert!(host.is_isolated());
    assert_eq!(host.stop(), Err(Error::Busy));
}

fn run(host: &mut TestHost<Counter>) -> Result<Response, Error> {
    host.call(INCREMENT, 0, &mut [])
}

#[cext::test]
fn test_body_can_call_a_helper_named_run(host: &mut TestHost<Counter>) {
    assert_eq!(run(host), Ok(Response::value(0)));
}
