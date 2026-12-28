#![no_std]
#![no_main]

use mochi_cext_abi::v1::{self, Extension, Grant, Host, Instance, Request, Status, TransportHost};
use spin::Once;

mod queue;

struct Binding {
    id: Instance,
    api: &'static TransportHost,
}

static HOST: Once<Binding> = Once::new();

fn host() -> Result<&'static Binding, Status> {
    HOST.get().ok_or(-6)
}

unsafe extern "C" fn start(id: Instance, api: *const Host, _: *const Grant, count: u32) -> Status {
    let Some(base) = (unsafe { api.as_ref() }) else {
        return -22;
    };
    if count != 0 || base.abi != v1::ABI || usize::from(base.size) < size_of::<TransportHost>() {
        return -22;
    }
    // SAFETY: the V1 host table lives for the entire boot. The size above
    // includes all the transport callbacks used by this adapter.
    let api = unsafe { &*api.cast::<TransportHost>() };
    if HOST.call_once(|| Binding { id, api }).id != id {
        return -16;
    }
    (api.base.publish)(id, v1::BOOT_TRANSPORT, id)
}

unsafe extern "C" fn submit(id: Instance, request: *const Request) -> Status {
    let (Ok(host), Some(r)) = (host(), unsafe { request.as_ref() }) else {
        return -22;
    };
    if host.id != id || r.generation != id || r.id != r.buffer || r.operation != 0 {
        return -22;
    }
    let pointer = (host.api.borrow)(id, r.id, r.length);
    if pointer.is_null() {
        return -22;
    }
    // SAFETY: the host serializes this connection and lends exactly length
    // bytes until submit returns. No descriptor refers to the borrowed frame.
    let bytes = unsafe { core::slice::from_raw_parts_mut(pointer, r.length as usize) };
    let (status, length) = match queue::exchange(r.offset, bytes) {
        Ok(()) => (0, r.length),
        Err(status) => (status, 0),
    };
    (host.api.base.complete)(id, id, r.id, status, length)
}

extern "C" fn cancel(_: Instance, _: u64) -> Status {
    -16
}
extern "C" fn quiesce(_: Instance) -> Status {
    0
}
extern "C" fn stop(id: Instance) -> Status {
    // The firmware owns legacy PCI reset. Retain the pinned queue if it
    // cannot prove DMA has stopped.
    if queue::active() {
        return -16;
    }
    host().map_or(-6, |host| (host.api.base.release)(id, id))
}

static EXTENSION: Extension = Extension {
    abi: v1::ABI,
    size: Extension::SIZE,
    reserved: 0,
    start,
    submit,
    cancel,
    quiesce,
    stop,
};

#[unsafe(no_mangle)]
pub extern "C" fn mcx_entry_v1() -> *const Extension {
    &EXTENSION
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
