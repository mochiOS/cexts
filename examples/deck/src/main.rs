#![cfg_attr(target_os = "none", no_std, no_main)]

use protected_deck::Deck;

#[cfg(not(target_os = "none"))]
fn main() {
    let path = std::env::args_os().nth(1).expect("output policy path");
    let policy = <dyn Deck>::contract()
        .policy(&[(1, 1), (2, 2)], 0, 4)
        .unwrap();
    std::fs::write(path, policy).unwrap();
}

#[cfg(target_os = "none")]
mod guest {
    use super::Deck;
    use core::alloc::{GlobalAlloc, Layout};
    use core::arch::{global_asm, x86_64};
    use core::sync::atomic::{AtomicBool, Ordering};
    use protected::{
        Context, InitError, PrivateBytes,
        guest::{Boot, stop},
    };

    struct ShuffledDeck {
        cards: PrivateBytes,
        left: u8,
    }

    #[protected::entry(Deck)]
    fn open(cx: &mut Context) -> Result<ShuffledDeck, InitError> {
        let mut cards = cx.zeroed(65536)?;
        for (i, card) in cards.as_mut_slice()[..52].iter_mut().enumerate() {
            *card = i as u8;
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

    fn entropy() -> Result<u64, InitError> {
        if x86_64::__cpuid(1).ecx & (1 << 30) == 0 {
            return Err(InitError);
        }
        let mut value = 0;
        for _ in 0..10 {
            // SAFETY: CPUID reports RDRAND support.
            if unsafe { x86_64::_rdrand64_step(&mut value) } == 1 {
                return Ok(value);
            }
        }
        Err(InitError)
    }

    // The signed example allows exactly one allocation over its entire life.
    struct Arena(AtomicBool);
    #[repr(align(4096))]
    struct Storage([u8; 65536]);
    static mut STORAGE: Storage = Storage([0; 65536]);

    // SAFETY: a successful allocation gets the sole aligned block permanently.
    unsafe impl GlobalAlloc for Arena {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if layout.size() > 65536
                || layout.align() > 4096
                || self.0.swap(true, Ordering::Relaxed)
            {
                return core::ptr::null_mut();
            }
            unsafe { (&raw mut STORAGE.0).cast() }
        }
        unsafe fn dealloc(&self, _: *mut u8, _: Layout) {}
    }

    #[global_allocator]
    static ARENA: Arena = Arena(AtomicBool::new(false));

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo) -> ! {
        stop()
    }

    global_asm!(".global domain_entry", "domain_entry:", "and rsp, -16", "call {entry}", "ud2", entry = sym run);
    extern "C" fn run(info: &Boot) -> ! {
        info.serve(domain(), 65536, Some(&mut entropy))
    }
}
