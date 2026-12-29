use super::*;
use core::prelude::v1::test;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

const DEVICE: DeviceOffer<'static> = DeviceOffer {
    instance: 41,
    major: 1,
    protocol: "test",
    package: "org.example.test",
    class: "diagnostic",
    root: "diagnostics",
};

struct Echo;

impl Transport for Echo {
    const ENDPOINT: Endpoint = Endpoint::Device {
        slot: 1,
        offer: DEVICE,
    };

    fn exchange(
        &self,
        _: &Context,
        op: u64,
        argument: u64,
        data: &mut [u8],
    ) -> Result<u64, Status> {
        if op != 77 {
            return Err(-22);
        }
        data.reverse();
        Ok(argument)
    }
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static COMPLETIONS: AtomicUsize = AtomicUsize::new(0);
static FRAME: Mutex<[u8; domain::OFFER_BYTES + 8]> = Mutex::new([0; domain::OFFER_BYTES + 8]);

extern "C" fn publish(id: u64, interface: u64, handle: u64) -> i32 {
    if id != 7 || handle != id || interface != v1::DEVICE_TRANSPORTS[1] {
        return INVALID;
    }
    ACTIVE.store(true, Relaxed);
    0
}

extern "C" fn release(id: u64, handle: u64) -> i32 {
    if id != 7 || handle != id {
        return INVALID;
    }
    ACTIVE.store(false, Relaxed);
    0
}

extern "C" fn borrow(_: u64, request: u64, len: u32) -> *mut u8 {
    let mut frame = FRAME.lock();
    if request == 99 || len as usize > frame.len() {
        return ptr::null_mut();
    }
    frame.as_mut_ptr()
}

extern "C" fn complete(id: u64, generation: u64, _: u64, status: i32, len: u32) -> i32 {
    if id != 7 || generation != id || (status == 0) != (len >= 8) {
        return -5;
    }
    COMPLETIONS.fetch_add(1, Relaxed);
    status
}

extern "C" fn notify(_: u64, _: u64) -> i32 {
    INVALID
}
extern "C" fn milliseconds() -> u64 {
    123
}
extern "C" fn pin(_: u64, _: u32) -> v1::Pinned {
    v1::Pinned::default()
}

static API: v1::TransportHost = v1::TransportHost {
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

#[test]
fn metadata_is_checked_before_publication() {
    assert_eq!(Endpoint::Boot.interface(), Some(v1::BOOT_TRANSPORT));
    assert_eq!(
        Endpoint::Service { slot: 4 }.interface(),
        Some(v1::DEVICE_TRANSPORTS[4])
    );
    assert_eq!(
        Endpoint::Service {
            slot: v1::DEVICE_TRANSPORTS.len()
        }
        .interface(),
        None
    );
    assert_eq!(
        Endpoint::Device {
            slot: 0,
            offer: DeviceOffer {
                instance: 0,
                ..DEVICE
            }
        }
        .interface(),
        None
    );
}

#[test]
fn lifecycle_checks_generation_borrows_and_completion() {
    // Only this test submits frames. No lock or reference into FRAME
    // is kept while submit owns the host borrow.
    let adapter = Adapter::new(Echo);
    let start = |count| unsafe { adapter.start(7, &API.base, ptr::null(), count) };
    let submit = |r: &v1::Request| unsafe { adapter.submit(7, r) };
    assert_eq!(start(1), INVALID);
    assert_eq!(adapter.stop(7), 0);
    assert_eq!(start(0), 0);
    assert_eq!(start(0), BUSY);
    assert!(ACTIVE.load(Relaxed));
    let mut request = v1::Request {
        generation: 6,
        id: 1,
        buffer: 1,
        operation: 0,
        offset: domain::IDENTIFY_DEVICE,
        length: domain::OFFER_BYTES as u32 + 8,
    };
    assert_eq!(submit(&request), INVALID);
    request.generation = 7;
    request.buffer = 2;
    assert_eq!(submit(&request), INVALID);
    request.buffer = 1;
    request.length = 7;
    assert_eq!(submit(&request), INVALID);
    request.length = domain::MAX_PAYLOAD as u32 + 9;
    assert_eq!(submit(&request), INVALID);
    request.length = domain::OFFER_BYTES as u32 + 8;
    {
        let _busy = adapter.binding.lock();
        assert_eq!(submit(&request), BUSY);
        assert_eq!(adapter.stop(7), BUSY);
    }
    assert_eq!(COMPLETIONS.load(Relaxed), 0);
    assert_eq!(submit(&request), 0);
    {
        let frame = FRAME.lock();
        assert_eq!(u64::from_le_bytes(frame[..8].try_into().unwrap()), 41);
        assert_eq!(DeviceOffer::decode(41, &frame[8..]), Some(DEVICE));
    }
    request.id = 2;
    request.buffer = 2;
    request.length = 11;
    assert_eq!(submit(&request), INVALID);
    request.id = 3;
    request.buffer = 3;
    request.offset = 77;
    FRAME.lock()[8..11].copy_from_slice(b"abc");
    assert_eq!(submit(&request), 0);
    assert_eq!(&FRAME.lock()[8..11], b"cba");
    request.id = 99;
    request.buffer = 99;
    assert_eq!(submit(&request), INVALID);
    assert_eq!(COMPLETIONS.load(Relaxed), 3);
    assert_eq!(adapter.quiesce(7), 0);
    assert_eq!(submit(&request), INVALID);
    assert_eq!(adapter.stop(7), 0);
    assert!(!ACTIVE.load(Relaxed));
    assert_eq!(adapter.stop(7), 0);
}

#[test]
fn failed_publication_allows_cleanup_without_releasing_another_instance() {
    // This host publishes only instance 7. It rejects release for every other ID.
    let adapter = Adapter::new(Echo);
    let start = || unsafe { adapter.start(8, &API.base, ptr::null(), 0) };
    assert_eq!(start(), INVALID);
    assert_eq!(start(), BUSY);
    assert_eq!(adapter.stop(8), 0);
    assert_eq!(start(), INVALID);
    assert_eq!(adapter.stop(8), 0);
}

#[test]
fn typed_service_keeps_the_v1_borrow_and_status_contract() {
    struct Example;
    impl Service for Example {
        const DEVICE: Option<DeviceOffer<'static>> = Some(DEVICE);

        fn handle(&self, _: &Context, request: Request<'_>) -> Result<Response, Error> {
            match request.operation() {
                block::READ => {
                    let sector = request.argument();
                    request.payload().reverse();
                    Ok(Response::value(sector))
                }
                block::WRITE => Err(Error::ReadOnly),
                block::FLUSH => Err(Error::OutcomeUnknown),
                _ => Err(Error::UnsupportedOperation),
            }
        }
    }
    let host = Context { id: 1, api: &API };
    let adapter = Adapter::new(ServiceAdapter::<_, 901>(Example));
    let mut frame = [0; domain::OFFER_BYTES + 8];
    adapter
        .dispatch(&host, domain::IDENTIFY_DEVICE, &mut frame)
        .unwrap();
    assert_eq!(DeviceOffer::decode(41, &frame[8..]), Some(DEVICE));
    frame[..8].copy_from_slice(&99u64.to_le_bytes());
    frame[8..11].copy_from_slice(b"abc");
    adapter
        .dispatch(&host, block::READ.code(), &mut frame[..11])
        .unwrap();
    assert_eq!(&frame[..8], &99u64.to_le_bytes());
    assert_eq!(&frame[8..11], b"cba");
    assert_eq!(adapter.dispatch(&host, 0, &mut frame), Err(INVALID));
    assert_eq!(
        adapter.dispatch(&host, block::WRITE.code(), &mut frame),
        Err(-30)
    );
    assert_eq!(
        adapter.dispatch(&host, block::FLUSH.code(), &mut frame),
        Err(OUTCOME_UNKNOWN)
    );
    assert_eq!(adapter.dispatch(&host, 9000, &mut frame), Err(-95));
    assert_eq!(Response::success().argument(), 0);
    assert_eq!(Error::Busy.status(), BUSY);
}

#[test]
fn operations_leave_room_for_the_largest_v1_frame() {
    const LAST: Operation = Operation::new(Operation::MAX);
    assert_eq!(Operation::try_from(0), Err(Error::InvalidArgument));
    assert_eq!(Operation::try_from(Operation::MAX), Ok(LAST));
    assert_eq!(LAST.code() + 8 + domain::MAX_PAYLOAD as u64, u64::MAX);
    assert_eq!(
        Operation::try_from(Operation::MAX + 1),
        Err(Error::InvalidArgument)
    );
}
