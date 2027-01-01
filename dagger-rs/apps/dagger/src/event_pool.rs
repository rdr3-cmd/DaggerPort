//! 64-bit event and lock pool allocators replacing the title's 32-bit sign-extended
//! bit-mask allocators (`title+0x55D43A0` for 40 batch-wait events and
//! `title+0xAD5DB0` for 16 locks).
//!
//! The title rotates a 32-bit `0xFFFFFFFE` mask and sign-extends it (`rol edx, cl;
//! movsxd rdx, edx`), which:
//! 1. Clears bits 32..63 whenever slot 31 is allocated (permanently leaking events 32..39).
//! 2. Clears the wrong bit for slots >= 32 (two job batches share one wait event).
//! 3. Returns out-of-bounds slot 64 when exhausted, letting a batch be discarded/reused
//!    while worker threads are still reading its memory (0xC0000005 worker crashes after
//!    long sessions or heavy frame hitches).
//!
//! `DAGGER_EVENT_POOL_GUARD=0` disables this guard.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed};
use std::time::Duration;

use crate::title_code::{self, Site};

#[rustfmt::skip]
const TAKE_EVENT: Site = Site {
    at: 0x55D_43A0,
    bytes: &[
        0x48, 0x8B, 0x05, 0x59, 0x1B, 0xA1, 0x04, // mov rax, [title+9FE5F00h]
        0xF3, 0x48, 0x0F, 0xBC, 0xC8, // tzcnt rcx, rax
        0xBA, 0xFE, 0xFF, 0xFF, 0xFF, // mov edx, 0FFFFFFFEh
        0xD3, 0xC2, // rol edx, cl
        0x48, 0x63, 0xD2, // movsxd rdx, edx
        0x48, 0x21, 0xC2, // and rdx, rax
        0xF0, 0x48, 0x0F, 0xB1, 0x15, 0x3E, 0x1B, 0xA1, 0x04, // lock cmpxchg [title+9FE5F00h], rdx
        0x75, 0xE3, // jne to tzcnt
        0x48, 0x8D, 0x05, 0xF5, 0x17, 0xA1, 0x04, // lea rax, [title+9FE5BC0h]
        0x48, 0x8D, 0x04, 0xC8, // lea rax, [rax+rcx*8]
        0xC3, // ret
    ],
};

#[rustfmt::skip]
const TAKE_LOCK: Site = Site {
    at: 0xAD_5DB0,
    bytes: &[
        0x48, 0x8B, 0x05, 0x51, 0x01, 0x51, 0x09, // mov rax, [title+9FE5F08h]
        0xF3, 0x48, 0x0F, 0xBC, 0xC8, // tzcnt rcx, rax
        0xBA, 0xFE, 0xFF, 0xFF, 0xFF, // mov edx, 0FFFFFFFEh
        0xD3, 0xC2, // rol edx, cl
        0x48, 0x63, 0xD2, // movsxd rdx, edx
        0x48, 0x21, 0xC2, // and rdx, rax
        0xF0, 0x48, 0x0F, 0xB1, 0x15, 0x36, 0x01, 0x51, 0x09, // lock cmpxchg [title+9FE5F08h], rdx
        0x75, 0xE3, // jne to tzcnt
        0xC1, 0xE1, 0x05, // shl ecx, 5
        0x48, 0x8D, 0x05, 0xE2, 0xFD, 0x50, 0x09, // lea rax, [title+9FE5BC0h]
        0x48, 0x8D, 0x84, 0x01, 0x40, 0x01, 0x00, 0x00, // lea rax, [rcx+rax+140h]
        0xC3, // ret
    ],
};

const FIRST: usize = 7;

struct Pool {
    free: usize,
    first: usize,
    bytes: usize,
    places: u32,
}

const EVENTS: Pool = Pool { free: 0x9FE_5F00, first: 0x9FE_5BC0, bytes: 8, places: 40 };
const LOCKS: Pool = Pool { free: 0x9FE_5F08, first: 0x9FE_5D00, bytes: 0x20, places: 16 };
const _: () = assert!(EVENTS.first + EVENTS.bytes * EVENTS.places as usize == LOCKS.first);
const _: () = assert!(LOCKS.first + LOCKS.bytes * LOCKS.places as usize == EVENTS.free);

static BASE: AtomicUsize = AtomicUsize::new(0);
static SAID: AtomicBool = AtomicBool::new(false);

fn take(free: &AtomicU64, places: u32) -> usize {
    let ours = (1u64 << places) - 1;
    let mut waits = 0u32;
    let mut now = free.load(Acquire);
    loop {
        if now & ours == 0 {
            wait(waits);
            waits = waits.saturating_add(1);
            now = free.load(Acquire);
            continue;
        }
        let place = (now & ours).trailing_zeros();
        match free.compare_exchange_weak(now, now & !(1u64 << place), AcqRel, Acquire) {
            Ok(_) => return place as usize,
            Err(other) => now = other,
        }
    }
}

fn wait(waits: u32) {
    match waits {
        0..64 => std::hint::spin_loop(),
        64..1024 => std::thread::yield_now(),
        _ => {
            if !SAID.swap(true, Relaxed) {
                tracing::warn!("event pool: all pool slots busy; thread waited safely instead of overflowing");
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Pool {
    fn take(&self) -> usize {
        let base = BASE.load(Relaxed);
        // SAFETY: aligned 64-bit bitmask in mapped image; title frees slots with 64-bit `lock or`.
        let free = unsafe { AtomicU64::from_ptr((base + self.free) as *mut u64) };
        base + self.first + take(free, self.places) * self.bytes
    }
}

extern "system" fn take_event() -> usize {
    EVENTS.take()
}

extern "system" fn take_lock() -> usize {
    LOCKS.take()
}

/// # Safety
/// `base` is a mapped retail 1.0.2.1 image, called once before title execution starts.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: caller contract.
    unsafe { title_code::compare(base, &[&TAKE_EVENT, &TAKE_LOCK]) }?;
    BASE.store(base, Relaxed);
    for (site, ours) in [(&TAKE_EVENT, take_event as *const () as usize), (&TAKE_LOCK, take_lock as *const () as usize)] {
        // SAFETY: whole function verified above; ABI identical; no title thread active yet.
        unsafe { dagger_loader::replace(base + site.at, &site.bytes[..FIRST], ours) }
            .map_err(|e| format!("title+{:#x}: {e}", site.at))?;
    }
    Ok(())
}

/// Installs the 64-bit event/lock pool guard before title execution begins.
pub fn install(blake3_hex: &str, base: usize) {
    title_code::guard(
        blake3_hex,
        "DAGGER_EVENT_POOL_GUARD",
        "event pool",
        "concurrent batch waits can leak or overflow slots",
        // SAFETY: mapped image before title threads start.
        || unsafe { place(base) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering::SeqCst;

    fn full(pool: &Pool) -> u64 {
        (1 << pool.places) - 1
    }

    #[test]
    fn takes_every_64bit_slot_without_corrupting_upper_bits() {
        for pool in [&EVENTS, &LOCKS] {
            let free = AtomicU64::new(full(pool));
            let taken: Vec<usize> = (0..pool.places).map(|_| take(&free, pool.places)).collect();
            assert_eq!(taken, (0..pool.places as usize).collect::<Vec<_>>());
            assert_eq!(free.load(SeqCst), 0);
        }
    }
}
