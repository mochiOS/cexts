#![cfg_attr(not(test), no_std, no_main)]

use cext::{Context, DeviceOffer, Error, Operation, Request, Response, Service};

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

#[cext::test]
fn echo(host: &mut cext::TestHost<Echo>) {
    let mut data = *b"mochi";
    let reply = host.call(ECHO, 42, &mut data).unwrap();
    assert_eq!(reply.argument(), 42);
    assert_eq!(&data, b"ihcom");
}

#[cext::test]
fn request_limits(host: &mut cext::TestHost<Echo>) {
    use cext::domain::MAX_PAYLOAD;
    assert!(host.call(ECHO, 0, &mut [0; MAX_PAYLOAD]).is_ok());
    assert_eq!(
        host.call(ECHO, 0, &mut [0; MAX_PAYLOAD + 1]),
        Err(Error::InvalidArgument)
    );
}

#[cext::test]
fn lost_reply(host: &mut cext::TestHost<Echo>) {
    let mut data = *b"mochi";
    host.inject(cext::Fault::Timeout);
    assert_eq!(host.call(ECHO, 42, &mut data), Err(Error::OutcomeUnknown));
    assert_eq!(&data, b"mochi");
}
