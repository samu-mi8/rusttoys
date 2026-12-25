//! A counting wrapper around the system allocator, for the About window.
//!
//! Every Rust allocation goes through [`Counting`], which forwards to `HeapAlloc` (via
//! `std::alloc::System`) and keeps three relaxed atomic counters: live bytes, the peak
//! of live bytes and the number of allocations made. That is one `lock xadd` per
//! allocation and per free (plus a load, and a rare `fetch_max` when a new peak is
//! reached): a few nanoseconds next to the ~50-100 ns of `HeapAlloc` itself, and no
//! extra memory per block.
//!
//! What it does *not* see: memory Windows and COM allocate for us (GDI bitmaps, WIC and
//! OCR buffers, shell icons, DLLs, thread stacks). That is why the About window shows it
//! next to the process figures rather than instead of them.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

pub struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static GLOBAL: Counting = Counting;

#[inline]
fn grew(by: usize) {
    let now = LIVE.fetch_add(by, Relaxed) + by;
    if now > PEAK.load(Relaxed) {
        PEAK.fetch_max(now, Relaxed);
    }
}

#[inline]
fn shrank(by: usize) {
    LIVE.fetch_sub(by, Relaxed);
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc(layout);
        if !p.is_null() {
            grew(layout.size());
            ALLOCS.fetch_add(1, Relaxed);
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc_zeroed(layout);
        if !p.is_null() {
            grew(layout.size());
            ALLOCS.fetch_add(1, Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
        shrank(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = System.realloc(ptr, layout, new_size);
        if !p.is_null() {
            if new_size >= layout.size() {
                grew(new_size - layout.size());
            } else {
                shrank(layout.size() - new_size);
            }
        }
        p
    }
}

/// A snapshot of the counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Bytes currently allocated by Rust code (requested sizes, without heap overhead).
    pub live: usize,
    /// The most `live` has ever been.
    pub peak: usize,
    /// Allocations made since start-up.
    pub allocs: usize,
}

pub fn stats() -> Stats {
    Stats {
        live: LIVE.load(Relaxed),
        peak: PEAK.load(Relaxed),
        allocs: ALLOCS.load(Relaxed),
    }
}

/// Bytes currently allocated by Rust code.
pub fn live() -> usize {
    LIVE.load(Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_allocations_and_frees() {
        // Other tests allocate in parallel, so only check what a big block must move.
        const N: usize = 64 << 20;
        let before = stats();
        let v = vec![0u8; N];
        let during = stats();
        assert!(during.allocs > before.allocs);
        assert!(during.peak >= N);
        assert!(during.live >= N);
        drop(v);
        assert!(live() < during.live);
    }

    #[test]
    fn realloc_moves_the_counter() {
        let mut v: Vec<u8> = Vec::with_capacity(16);
        v.extend_from_slice(&[1; 16]);
        v.reserve_exact(32 << 20);
        assert!(stats().peak >= (32 << 20));
        v.shrink_to_fit();
        assert_eq!(v.len(), 16);
    }
}
