#![no_std]
#![no_main]

use mochi_cext_sdk::{self as sdk, Context, Endpoint, Status, Transport};

mod queue;

struct Virtqueue;

impl Transport for Virtqueue {
    const ENDPOINT: Endpoint = Endpoint::Boot;

    fn exchange(
        &self,
        host: &Context,
        op: u64,
        argument: u64,
        bytes: &mut [u8],
    ) -> Result<u64, Status> {
        queue::exchange(host, op, argument, bytes)
    }

    fn stop(&self, _: &Context) -> Result<(), Status> {
        // Firmware owns PCI reset. Keep the image pinned while DMA may be active.
        if queue::active() {
            Err(sdk::BUSY)
        } else {
            Ok(())
        }
    }
}

sdk::export_transport!(Virtqueue, Virtqueue);
