use protected::{Context, Error, Handler, InitError, PrivateBytes, Transfer, Transport, Wire};
use std::{cell::Cell, rc::Rc};

mod api {
    #[protected::interface(id = "org.example.deck", version = 1)]
    pub trait Deck {
        #[call(1)]
        fn draw(&mut self) -> Option<u8>;
        #[call(2)]
        fn remaining(&self) -> u8;
    }
}

mod guest {
    use super::{Context, InitError, PrivateBytes, api::Deck};

    struct ShuffledDeck {
        cards: PrivateBytes,
        left: u8,
    }

    #[protected::entry(Deck)]
    fn open(cx: &mut Context) -> Result<ShuffledDeck, InitError> {
        let mut cards = cx.zeroed(64 * 1024)?;
        for (n, card) in cards.as_mut_slice()[..52].iter_mut().enumerate() {
            *card = n as u8;
        }
        cx.shuffle(&mut cards.as_mut_slice()[..52])?;
        Ok(ShuffledDeck { cards, left: 52 })
    }

    impl Deck for ShuffledDeck {
        fn draw(&mut self) -> Option<u8> {
            self.left = self.left.checked_sub(1)?;
            Some(self.cards.as_slice()[self.left as usize])
        }

        fn remaining(&self) -> u8 {
            self.left
        }
    }
}

use api::{Deck, DeckClient};

#[protected::interface(id = "org.example.deck", version = 1)]
trait Reordered {
    #[call(2)]
    fn count(&self) -> u8;
    #[call(1)]
    fn next(&mut self) -> Option<u8>;
}

#[derive(Wire, Debug, PartialEq)]
struct Record {
    ok: bool,
    data: [u8; 3],
}

#[derive(Wire, Debug, PartialEq)]
enum Choice {
    #[tag(19)]
    Value(Record),
    #[tag(0)]
    Empty,
}

#[protected::interface(id = "org.example.choice", version = 1)]
trait Choose {
    #[call(2)]
    fn choose(&mut self, slot: u16, old: Option<Choice>) -> Choice;
}

#[test]
fn schema_and_public_values() {
    let contract = <dyn Deck>::contract();
    assert_eq!(contract, <dyn Reordered>::contract());
    assert_eq!(contract.maximum, 58);
    let hex: String = contract.digest.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        hex,
        "c8fc547ba51ab7e4630c60c58f9530697aa0578fe82e4a293bcb326bf0b60f6a"
    );
    let mut data = [0xff; 8];
    for value in [
        Choice::Value(Record {
            ok: true,
            data: [9; 3],
        }),
        Choice::Empty,
    ] {
        value.write(&mut data.as_mut_slice()).unwrap();
        assert_eq!(Choice::read(&mut data.as_slice()), Ok(value));
    }
    assert_eq!(data, [0; 8]);
    for invalid in [
        [1, 0, 0, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 1, 0, 0, 0],
        [19, 0, 0, 0, 2, 0, 0, 0],
    ] {
        assert!(Choice::read(&mut invalid.as_slice()).is_err());
    }
    assert!(<dyn Choose>::__validate(2, &[0; 10]).is_err());
    assert!(<dyn Choose>::__validate(2, &[0; 11]).is_ok());
    assert!(Option::<u8>::read(&mut &[0, 1][..]).is_err());
}

#[test]
fn bounded_initialization() {
    let mut cx = Context::new(16, None);
    assert!(cx.zeroed(0).is_err());
    assert!(cx.zeroed(usize::MAX).is_err());
    assert_eq!(cx.zeroed(16).unwrap().as_slice(), &[0; 16]);
    assert!(cx.zeroed(1).is_err());
    assert!(cx.shuffle(&mut [0, 1]).is_err());
    assert!(matches!(DeckClient::open(), Err(Error::Unavailable)));
}

#[derive(Default)]
struct Probe {
    sends: Cell<u32>,
    draws: Cell<u32>,
    fault: Cell<Option<Fault>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Fault {
    Busy,
    Lost,
    Corrupt,
    NoEntropy,
    Panic,
}

struct Link<T> {
    domain: T,
    limit: usize,
    probe: Rc<Probe>,
}

impl<T: Handler> Transport for Link<T> {
    fn maximum(&self) -> usize {
        self.limit
    }

    fn exchange(&mut self, op: u64, body: &mut [u8]) -> Result<(), Transfer> {
        let p = &self.probe;
        let fault = p.fault.take();
        p.sends.set(p.sends.get() + 1);
        if fault == Some(Fault::Busy) {
            return Err(Transfer::BusyBeforeSend);
        }
        if op == 1 {
            assert_eq!(body.len() + mochi_cext_abi::domain::HEADER, 98);
        }
        let snapshot = body.to_vec();
        let mut random = || match fault {
            Some(Fault::Panic) => panic!("init"),
            Some(Fault::NoEntropy) => Err(InitError),
            _ => Ok(u64::MAX),
        };
        let mut cx = Context::new(65536, Some(&mut random));
        self.domain
            .dispatch(&mut cx, op, &snapshot, body, |req| {
                if req.method == 1 {
                    if p.draws.get() != 0 {
                        return Err(Error::LimitExceeded);
                    }
                    p.draws.set(1);
                }
                Ok(73)
            })
            .map_err(|_| Transfer::Unknown)?;
        if body[22] != 0 {
            assert!(body[24..].iter().all(|b| *b == 0));
        }
        match fault {
            Some(Fault::Lost) => Err(Transfer::Unknown),
            Some(Fault::Corrupt) => {
                body[16] ^= 1;
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

fn link(p: &Rc<Probe>, limit: usize) -> impl Transport + 'static {
    Link {
        domain: guest::domain(),
        limit,
        probe: p.clone(),
    }
}

#[test]
fn one_draw_then_denial_does_not_advance_sequence() {
    let p = Rc::new(Probe::default());
    assert!(matches!(
        DeckClient::connect(link(&p, 57)),
        Err(Error::Incompatible)
    ));
    assert_eq!(p.sends.get(), 0);
    let mut deck = DeckClient::connect(link(&p, 58)).unwrap();
    p.fault.set(Some(Fault::Busy));
    assert_eq!(deck.draw(), Err(Error::Busy));
    assert_eq!(deck.remaining(), Ok(52));
    assert!(deck.draw().unwrap().is_some());
    assert_eq!(deck.draw(), Err(Error::LimitExceeded));
    assert_eq!(deck.remaining(), Ok(51));
    deck.close().unwrap();
    assert_eq!(p.sends.get(), 7);
}

#[test]
fn ambiguous_results_and_close_never_retry() {
    for fault in [Fault::Lost, Fault::Corrupt, Fault::Busy] {
        for close in [false, true] {
            if !close && fault == Fault::Busy {
                continue;
            }
            let p = Rc::new(Probe::default());
            let mut deck = DeckClient::connect(link(&p, 58)).unwrap();
            p.fault.set(Some(fault));
            if close {
                assert_eq!(
                    deck.close(),
                    Err(if fault == Fault::Busy {
                        Error::Busy
                    } else {
                        Error::OutcomeUnknown
                    })
                );
            } else {
                assert_eq!(deck.draw(), Err(Error::OutcomeUnknown));
                assert_eq!(deck.remaining(), Err(Error::Revoked));
                assert_eq!(p.draws.get(), 1);
                drop(deck);
            }
            assert_eq!(p.sends.get(), 2);
        }
    }
}

#[test]
fn accepted_initialization_is_never_repeated() {
    for fault in [Fault::Panic, Fault::NoEntropy] {
        let mut domain = guest::domain();
        let mut data = [0; 58];
        data[20] = 34;
        domain.contract().encode(&mut data[24..]).unwrap();
        let mut reply = [0xaa; 58];
        let mut entropy = || {
            if fault == Fault::Panic {
                panic!("init")
            } else {
                Err(InitError)
            }
        };
        let mut cx = Context::new(65536, Some(&mut entropy));
        let first = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            domain
                .dispatch(&mut cx, 1, &data, &mut reply, |_| Ok(42))
                .unwrap();
        }));
        assert_eq!(first.is_err(), fault == Fault::Panic);
        if first.is_ok() {
            assert_eq!(reply[22], 8);
        }
        domain
            .dispatch(&mut cx, 1, &data, &mut reply, |_| unreachable!())
            .unwrap();
        assert_eq!(reply[22], 2);
        assert_eq!(&reply[24..], &[0; 34]);
    }
}

#[cext::service(id = "org.example.public", version = 1)]
struct Public;
impl cext::Service for Public {
    fn handle(
        &self,
        _: &cext::Context,
        call: cext::Request<'_>,
    ) -> Result<cext::Response, cext::Error> {
        assert_eq!(call.argument(), 0);
        call.payload().fill(0);
        Ok(cext::Response::value(0))
    }
}

#[cext::test]
fn cext_failure_does_not_publish_partial_data(host: &mut cext::TestHost<Public>) {
    for fault in [cext::Fault::Transport, cext::Fault::Timeout] {
        let mut bytes = [7; 58];
        host.inject(fault);
        assert!(host.call(cext::Operation::new(1), 0, &mut bytes).is_err());
        assert_eq!(bytes, [7; 58]);
    }
}
