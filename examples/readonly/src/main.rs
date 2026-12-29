#![cfg_attr(not(test), no_std, no_main)]

//! One synthetic read-only sector for the built-in PlugKit block driver.
use cext::{Context, DeviceOffer, Error, Request, Response, Service, block};

#[cext::service(id = "org.mochios.test.readonly", version = 1)]
struct ReadOnly;

impl Service for ReadOnly {
    const DEVICE: Option<DeviceOffer<'static>> = Some(DeviceOffer {
        instance: 2,
        package: "org.mochios.storage.block",
        class: "block",
        protocol: "org.mochios.block",
        major: 1,
        root: "storage",
    });

    fn handle(&self, _: &Context, request: Request<'_>) -> Result<Response, Error> {
        let op = request.operation();
        let sector = request.argument();
        let data = request.payload();
        match (op, sector, data.len()) {
            (block::INFO, 0, 0) => Ok(Response::value(block::READ_ONLY | 1)),
            (block::ORIGIN, 0, 0) => Ok(Response::success()),
            (block::READ, 0, 512) => {
                data.fill(0);
                data[..8].copy_from_slice(b"PlugKit2");
                Ok(Response::success())
            }
            (block::WRITE | block::FLUSH, _, _) => Err(Error::ReadOnly),
            _ => Err(Error::InvalidArgument),
        }
    }
}

#[cext::test]
fn identify(host: &mut cext::TestHost<ReadOnly>) -> Result<(), Error> {
    let mut bytes = [0; cext::domain::OFFER_BYTES];
    assert_eq!(host.identify(&mut bytes)?, ReadOnly::DEVICE.unwrap());
    Ok(())
}

#[cext::test]
fn sector(host: &mut cext::TestHost<ReadOnly>) -> Result<(), Error> {
    let mut bytes = [0xff; 512];
    host.call(block::READ, 0, &mut bytes)?;
    assert_eq!(&bytes[..8], b"PlugKit2");
    assert!(bytes[8..].iter().all(|&b| b == 0));
    assert_eq!(
        host.call(block::READ, 1, &mut bytes),
        Err(Error::InvalidArgument)
    );
    assert_eq!(host.call(block::WRITE, 0, &mut bytes), Err(Error::ReadOnly));
    Ok(())
}
