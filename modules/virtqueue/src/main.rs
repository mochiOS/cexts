#![no_std]
#![no_main]

use cext::{Context, Endpoint, Status, Transport};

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
            Err(cext::BUSY)
        } else {
            Ok(())
        }
    }
}

cext::export_transport!(Virtqueue, Virtqueue);
