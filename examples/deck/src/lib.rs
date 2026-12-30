#![no_std]

#[protected::interface(id = "org.example.deck", version = 1)]
pub trait Deck {
    #[call(1)]
    fn draw(&mut self) -> Option<u8>;

    #[call(2)]
    fn remaining(&self) -> u8;
}
