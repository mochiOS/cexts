#![no_std]
#![no_main]

use mochi_cext_sdk::{
    self as cext, Context, DeviceOffer, Error, Operation, Request, Response, Service,
};

const ECHO: Operation = Operation::new(77);

#[cext::service(id = "org.mochios.test.echo", version = 1)]
struct Echo;

impl Service for Echo {
    const DEVICE: Option<DeviceOffer<'static>> = Some(DeviceOffer {
        instance: 1,
        package: "org.mochios.test.echo",
        class: "diagnostic",
        protocol: "org.mochios.echo",
        major: 1,
        root: "diagnostics",
    });

    fn handle(&self, _: &Context, request: Request<'_>) -> Result<Response, Error> {
        match request.operation() {
            ECHO => {
                let argument = request.argument();
                request.payload().reverse();
                Ok(Response::value(argument))
            }
            _ => Err(Error::UnsupportedOperation),
        }
    }
}
