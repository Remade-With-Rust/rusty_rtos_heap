//! Exact rv32 rows for every heap in this package.
//!
//! The geometry that ships on a 32-bit part is `LINK = 8`, so that is what
//! every `heap_4` / `heap_5` row but one uses; `w_mix` keeps the oracle's
//! `LINK = 16` in view so a win for one width cannot hide a loss for the other.
//!
//! Each allocator is reached through ONE out-of-line function per operation,
//! the way a firmware reaches it (`pvPortMalloc`, `vPortFree`), so the row
//! counts the boundary a caller pays and not a copy inlined into a loop here.
#![no_std]
#![no_main]
extern crate alloc;
use panic_halt as _;
use riscv as _;
mod galloc;
mod rig;
use core::hint::black_box;
use rig::{pass, row};
use rusty_rtos_heap_core::heap3::{Handle, Heap3};
use rusty_rtos_heap_core::heap4::{Block, Heap4, Region};
use rusty_rtos_heap_core::rtos_core::error::Result;
use rusty_rtos_heap_core::{Heap1, Heap5, Pool, Slot};

const OPS: u32 = if cfg!(feature = "tiny") { 300 } else { 20_000 };
const REPS: u32 = if cfg!(feature = "tiny") { 4 } else { 200 };

/// A cheap order-sensitive tally (FNV-1a over words): two instructions, so the
/// harness stays a small part of a row, and a repeated value does not cancel.
#[inline(always)]
fn mix(h: u32, v: u32) -> u32 {
    (h ^ v).wrapping_mul(0x0100_0193)
}
fn code(r: Result<()>) -> u32 {
    match r {
        Ok(()) => 0,
        Err(e) => 1 + e as u32,
    }
}

struct Lcg(u32);
impl Lcg {
    #[inline(always)]
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        self.0
    }
}

/// The handle surface, out of line.
trait Heap {
    fn take(&mut self, n: usize) -> Option<Block>;
    fn give(&mut self, b: Block) -> Result<()>;
    fn left(&self) -> u32;
}
macro_rules! heap {
    ($t:ty) => {
        impl Heap for $t {
            #[inline(never)]
            fn take(&mut self, n: usize) -> Option<Block> {
                self.alloc(n)
            }
            #[inline(never)]
            fn give(&mut self, b: Block) -> Result<()> {
                self.free(b)
            }
            #[inline(always)]
            fn left(&self) -> u32 {
                mix(
                    self.free_bytes() as u32,
                    self.minimum_ever_free_bytes() as u32,
                )
            }
        }
    };
}
type H4 = Heap4<12288, 8, 8>;
type H4L = Heap4<65536, 8, 8>;
type Wide = Heap4<8192, 8, 16>;
type Capi = Heap4<8192, 8, 8>;
type Fw = Heap4<196_608, 8, 8>;
type H5 = Heap5<16384, 8, 8>;
type H5S = Heap5<1024, 8, 8>;
heap!(H4);
heap!(H4L);
heap!(Wide);
heap!(H5);

/// The differential's workload: 48 slots, 1..=600 bytes, one LCG.
fn slots48<H: Heap>(heap: &mut H, max: u32) -> u64 {
    let mut held: [Option<Block>; 48] = [None; 48];
    let mut rng = Lcg(12345);
    let mut h = 0u32;
    for _ in 0..OPS {
        let r = rng.next();
        let cell = &mut held[(r % 48) as usize];
        if let Some(b) = cell.take() {
            h = mix(h, code(heap.give(b)));
        } else {
            *cell = heap.take((1 + (r / 48) % max) as usize);
            h = mix(h, cell.map_or(u32::MAX, |b| b.offset() as u32));
        }
        h = mix(h, heap.left());
    }
    u64::from(h)
}

/// `pvPortMalloc` / `vPortFree` as the C ABI spells them.
#[inline(never)]
fn c_malloc(h: &mut Capi, n: usize) -> *mut u8 {
    match h.alloc(n).map(|b| b.offset()) {
        Some(o) => h
            .address_of(o)
            .map_or(core::ptr::null_mut(), |p| p.as_ptr()),
        None => core::ptr::null_mut(),
    }
}
#[inline(never)]
fn c_free(h: &mut Capi, p: *mut u8) -> u32 {
    if p.is_null() {
        return 77;
    }
    h.offset_of(p).map_or(78, |o| code(h.free_raw(o)))
}
/// `malloc` / `free` as the Wi-Fi firmware's bridge spells them.
#[inline(never)]
fn fw_malloc(h: &mut Fw, n: usize) -> Option<(u64, *mut u8)> {
    let b = h.alloc(n.checked_add(16)?)?;
    let base = h.address_of(b.offset())?;
    Some((b.offset(), base.as_ptr()))
}
#[inline(never)]
fn fw_free(h: &mut Fw, o: u32) -> u32 {
    code(h.free_raw(u64::from(o)))
}

#[inline(never)]
fn shape4(h: &H4L) -> (usize, usize) {
    h.free_list_shape()
}
#[inline(never)]
fn h5_new(r: &[Region]) -> Result<H5S> {
    H5S::new(r)
}

type P = Pool<64, 48>;
#[inline(never)]
fn p_take(p: &mut P) -> Option<Slot> {
    p.alloc()
}
#[inline(never)]
fn p_give(p: &mut P, s: Slot) -> Result<()> {
    p.free(s)
}
#[inline(never)]
fn p_read(p: &P, s: Slot) -> Result<&[u8; 64]> {
    p.bytes(s)
}
#[inline(never)]
fn p_write(p: &mut P, s: Slot) -> Result<&mut [u8; 64]> {
    p.bytes_mut(s)
}

type H1 = Heap1<32768, 8>;
/// Room for every request the two fill rows make, so none is refused.
type H1Big = Heap1<1_048_576, 8>;
#[inline(never)]
fn h1b_take(h: &mut H1Big, n: usize) -> Option<u64> {
    h.alloc(n)
}
#[inline(never)]
fn h1_take(h: &mut H1, n: usize) -> Option<u64> {
    h.alloc(n)
}
#[inline(never)]
fn h1_bytes(h: &mut H1, o: u64, n: usize) -> Result<&mut [u8]> {
    h.bytes_mut(o, n)
}
#[inline(never)]
fn h1_addr(h: &mut H1, o: u64) -> Option<core::ptr::NonNull<u8>> {
    h.address_of(o)
}

#[inline(never)]
fn h3_take(h: &mut Heap3, n: usize) -> Option<Handle> {
    h.alloc(n)
}
#[inline(never)]
fn h3_give(h: &mut Heap3, x: Handle) -> Result<()> {
    h.free(x)
}
#[inline(never)]
fn h3_bytes(h: &mut Heap3, x: Handle) -> Result<&mut [u8]> {
    h.bytes_mut(x)
}

fn heap4_rows() {
    // Handles, the differential's shape.
    let mut h = H4::new();
    row("h4_mix", || slots48(&mut h, 600));

    // The other shape: one size, taken and given straight back. The first
    // free block fits, every free coalesces.
    let mut h = H4::new();
    row("h4_pair", || {
        let mut t = 0;
        for i in 0..OPS {
            let b = h.take(black_box(24 + (i as usize & 7)));
            t = mix(t, b.map_or(1, |b| b.offset() as u32));
            t = mix(t, b.map_or(1, |b| code(h.give(b))));
        }
        u64::from(mix(t, h.left()))
    });

    // A long free list: 200 holes too small for the request, so the alloc
    // walks them all and so does the free that puts the block back.
    let mut h = H4L::new();
    let mut keep: [Option<Block>; 400] = [None; 400];
    for k in keep.iter_mut() {
        *k = h.take(56);
    }
    for k in keep.iter_mut().step_by(2) {
        if let Some(b) = k.take() {
            let _ = h.give(b);
        }
    }
    row("h4_walk", || {
        let mut t = 0;
        for i in 0..OPS / 20 {
            let b = h.take(black_box(200 + (i as usize & 63)));
            t = mix(t, b.map_or(1, |b| b.offset() as u32));
            t = mix(t, b.map_or(1, |b| code(h.give(b))));
        }
        u64::from(mix(t, h.left()))
    });
    // The same list, filled and emptied from the middle: no coalescing on one
    // side, exact fits, no split.
    row("h4_exact", || {
        let mut t = 0;
        for _ in 0..OPS / 100 {
            let mut got: [Option<Block>; 16] = [None; 16];
            for g in got.iter_mut() {
                *g = h.take(black_box(56));
                t = mix(t, g.map_or(1, |b| b.offset() as u32));
            }
            for g in got.iter().rev().flatten() {
                t = mix(t, code(h.give(*g)));
            }
        }
        u64::from(mix(t, h.left()))
    });
    row("st_long", || {
        let mut t = 0;
        for _ in 0..REPS {
            let (n, big) = shape4(black_box(&h));
            t = mix(mix(t, n as u32), big as u32);
        }
        u64::from(t)
    });
    let mut one = H4L::new();
    let _ = one.take(8);
    row("st_short", || {
        let mut t = 0;
        for _ in 0..OPS {
            let (n, big) = shape4(black_box(&one));
            t = mix(mix(t, n as u32), big as u32);
        }
        u64::from(t)
    });

    // Refusals: zero, past the top, more than is free, a hole that does not
    // exist, a double free and a stale handle.
    let mut h = H4::new();
    let a = h.take(64);
    let _pin = h.take(64);
    if let Some(a) = a {
        let _ = h.give(a);
    }
    let live = h.take(64);
    row("h4_refuse", || {
        let mut t = 0;
        for _ in 0..OPS / 4 {
            for n in [0usize, usize::MAX, 0x8000_0000, 12_280, 12_100] {
                t = mix(t, h.take(black_box(n)).is_none() as u32);
            }
            if let (Some(a), Some(l)) = (a, live) {
                t = mix(t, code(h.give(black_box(a))));
                t = mix(t, l.offset() as u32);
            }
        }
        u64::from(mix(t, h.left()))
    });

    let mut h = Wide::new();
    row("w_mix", || slots48(&mut h, 600));
}

fn address_rows() {
    let mut h = Capi::new();
    let base = c_malloc(&mut h, 1) as u32;
    let _ = c_free(&mut h, base as *mut u8);
    row("c_mix", || {
        let mut held = [core::ptr::null_mut::<u8>(); 48];
        let mut rng = Lcg(12345);
        let mut t = 0;
        for _ in 0..OPS {
            let r = rng.next();
            let cell = &mut held[(r % 48) as usize];
            if cell.is_null() {
                *cell = c_malloc(&mut h, (1 + (r / 48) % 600) as usize);
                // Relative to the arena, and NULL stays NULL: an anchor must
                // not move because the linker put the arena somewhere else.
                t = mix(t, if cell.is_null() { 1 } else { *cell as u32 - base });
            } else {
                t = mix(t, c_free(&mut h, *cell));
                *cell = core::ptr::null_mut();
            }
        }
        for p in held {
            let _ = c_free(&mut h, p);
        }
        u64::from(mix(t, h.free_bytes() as u32))
    });
    let p = c_malloc(&mut h, 40);
    row("c_refuse", || {
        let mut t = 0;
        for _ in 0..OPS / 4 {
            t = mix(t, c_free(&mut h, black_box(core::ptr::null_mut())));
            t = mix(t, c_free(&mut h, black_box(p.wrapping_sub(4096))));
            t = mix(t, c_free(&mut h, black_box(p.wrapping_add(65536))));
            t = mix(t, c_free(&mut h, black_box(p.wrapping_add(3))));
            t = mix(t, c_free(&mut h, black_box(p.wrapping_add(1024))));
        }
        u64::from(t)
    });

    let mut h = Fw::new();
    row("fw_mix", || {
        let mut held = [0u32; 256];
        let mut rng = Lcg(99);
        let mut t = 0;
        for _ in 0..OPS {
            let r = rng.next() >> 7;
            let cell = &mut held[(r % 256) as usize];
            if *cell == 0 {
                if let Some((o, _)) = fw_malloc(&mut h, (1 + (r >> 8) % 1600) as usize) {
                    *cell = o as u32;
                }
                t = mix(t, *cell);
            } else {
                t = mix(t, fw_free(&mut h, *cell));
                *cell = 0;
            }
        }
        u64::from(mix(t, h.free_bytes() as u32))
    });
}

fn heap5_rows() {
    let good = [
        Region::new(0, 200),
        Region::new(203, 301),
        Region::new(520, 240),
        Region::new(800, 224),
    ];
    row("h5_new4", || {
        let mut t = 0;
        for _ in 0..REPS {
            t = mix(
                t,
                h5_new(black_box(&good)).map_or(1, |h| h.free_bytes() as u32),
            );
        }
        u64::from(t)
    });
    row("h5_new1", || {
        let mut t = 0;
        for _ in 0..REPS {
            t = mix(
                t,
                h5_new(black_box(&good[..1])).map_or(1, |h| h.free_bytes() as u32),
            );
        }
        u64::from(t)
    });
    row("h5_bad", || {
        let swapped = [good[1], good[0]];
        let past = [good[0], Region::new(900, 200)];
        let mut t = 0;
        for _ in 0..REPS {
            for r in [&swapped[..], &past[..], &[]] {
                t = mix(t, h5_new(black_box(r)).map_or_else(|e| e as u32, |_| 99));
            }
        }
        u64::from(t)
    });
    let regions = [
        Region::new(0, 3000),
        Region::new(4096, 5000),
        Region::new(10240, 6000),
    ];
    if let Ok(mut h) = H5::new(&regions) {
        row("h5_mix", || slots48(&mut h, 900));
    }
}

fn pool_rows() {
    let mut p = P::new();
    row("pool_mix", || {
        let mut held: [Option<Slot>; 64] = [None; 64];
        let mut rng = Lcg(7);
        let mut t = 0;
        for _ in 0..OPS {
            let cell = &mut held[(rng.next() >> 9) as usize % 64];
            if let Some(s) = cell.take() {
                t = mix(t, code(p_give(&mut p, s)));
            } else {
                *cell = p_take(&mut p);
                t = mix(
                    t,
                    cell.map_or(99, |s| u32::from(s.index()) ^ s.generation()),
                );
            }
        }
        u64::from(mix(t, p.available() as u32))
    });
    let mut p = P::new();
    row("pool_burst", || {
        let mut t = 0;
        for _ in 0..OPS / 50 {
            let mut held: [Option<Slot>; 50] = [None; 50];
            for c in held.iter_mut() {
                *c = p_take(&mut p);
                t = mix(t, c.map_or(99, |s| u32::from(s.index())));
            }
            for s in held.iter().flatten() {
                t = mix(t, code(p_give(&mut p, *s)));
            }
        }
        u64::from(mix(t, p.frees()))
    });
    let mut p = P::new();
    let stale = p_take(&mut p);
    if let Some(s) = stale {
        let _ = p_give(&mut p, s);
    }
    let live = p_take(&mut p);
    row("pool_bytes", || {
        let mut t = 0;
        if let (Some(live), Some(stale)) = (live, stale) {
            for i in 0..OPS {
                if let Ok(b) = p_write(&mut p, black_box(live)) {
                    b[(i % 64) as usize] = i as u8;
                }
                t = mix(
                    t,
                    p_read(&p, black_box(live)).map_or(300, |b| u32::from(b[7])),
                );
                t = mix(
                    t,
                    p_read(&p, black_box(stale)).map_or(300, |b| u32::from(b[7])),
                );
            }
        }
        u64::from(t)
    });
    row("pool_refuse", || {
        let mut t = 0;
        if let Some(stale) = stale {
            for _ in 0..OPS {
                t = mix(t, code(p_give(&mut p, black_box(stale))));
            }
        }
        u64::from(mix(t, p.available() as u32))
    });
}

fn heap1_rows() {
    let mut h = H1Big::new();
    row("h1_even", || {
        let mut t = 0;
        for i in 0..OPS as usize {
            t = mix(
                t,
                h1b_take(&mut h, black_box(8 + (i & 7) * 8)).map_or(1, |o| o as u32),
            );
        }
        u64::from(mix(t, h.free_bytes() as u32))
    });
    let mut h = H1Big::new();
    row("h1_odd", || {
        let mut t = 0;
        for i in 0..OPS as usize {
            t = mix(
                t,
                h1b_take(&mut h, black_box(1 + (i & 63))).map_or(1, |o| o as u32),
            );
        }
        u64::from(mix(t, h.allocations() as u32))
    });
    let mut h = H1::new();
    while h1_take(&mut h, 1024).is_some() {}
    row("h1_refuse", || {
        let mut t = 0;
        for _ in 0..OPS / 4 {
            for n in [0usize, 4096, usize::MAX, usize::MAX - 7, 1021] {
                t = mix(t, h1_take(&mut h, black_box(n)).is_none() as u32);
            }
        }
        u64::from(mix(t, h.next_free_byte() as u32))
    });
    row("h1_bytes", || {
        let mut t = 0;
        let base = h1_addr(&mut h, 0).map_or(0, |p| p.as_ptr() as u32);
        for i in 0..OPS {
            let o = u64::from(i) & 0x7ff8;
            t = mix(
                t,
                h1_bytes(&mut h, black_box(o), black_box(64)).map_or(1, |b| b.len() as u32),
            );
            t = mix(
                t,
                h1_addr(&mut h, black_box(o)).map_or(1, |p| p.as_ptr() as u32 - base),
            );
        }
        t = mix(t, h1_bytes(&mut h, black_box(1 << 40), 1).is_err() as u32);
        t = mix(t, h1_addr(&mut h, black_box(1 << 40)).is_none() as u32);
        u64::from(mix(
            t,
            h1_bytes(&mut h, black_box(32760), black_box(9)).is_err() as u32,
        ))
    });
}

fn heap3_rows() {
    let mut h = Heap3::new();
    row("h3_mix", || {
        let mut held: [Option<Handle>; 48] = [None; 48];
        let mut rng = Lcg(12345);
        let mut t = 0;
        for _ in 0..OPS / 2 {
            let r = rng.next();
            let cell = &mut held[(r % 48) as usize];
            if let Some(x) = cell.take() {
                t = mix(t, code(h3_give(&mut h, x)));
            } else {
                *cell = h3_take(&mut h, (1 + (r / 48) % 100) as usize);
                t = mix(t, cell.map_or(1, |x| x.slot() ^ x.generation()));
            }
        }
        for x in held.iter_mut() {
            if let Some(x) = x.take() {
                t = mix(t, code(h3_give(&mut h, x)));
            }
        }
        u64::from(mix(t, h.live_bytes() as u32))
    });
    // 300 long-lived allocations, then churn above them: the slot search has
    // to pass every live one. A hole low down is then taken first.
    let mut h = Heap3::new();
    let mut base: [Option<Handle>; 300] = [None; 300];
    for b in base.iter_mut() {
        *b = h3_take(&mut h, 8);
    }
    row("h3_many", || {
        let mut t = 0;
        for i in 0..OPS / 20 {
            let x = h3_take(&mut h, 16);
            t = mix(t, x.map_or(1, |x| x.slot()));
            if i & 15 == 0 {
                if let Some(b) = base[(i as usize * 7) % 300].take() {
                    t = mix(t, code(h3_give(&mut h, b)));
                    base[(i as usize * 7) % 300] = h3_take(&mut h, 8);
                }
            }
            t = mix(t, x.map_or(1, |x| code(h3_give(&mut h, x))));
        }
        u64::from(mix(t, h.live_allocations() as u32))
    });
    row("h3_bytes", || {
        let mut t = 0;
        for i in 0..OPS {
            if let Some(b) = base[i as usize % 300] {
                t = mix(
                    t,
                    h3_bytes(&mut h, black_box(b)).map_or(1, |b| b.len() as u32),
                );
            }
        }
        u64::from(t)
    });
    row("h3_stats", || {
        let mut t = 0;
        for _ in 0..REPS {
            t = mix(t, black_box(&h).live_allocations() as u32);
        }
        u64::from(t)
    });
}

#[riscv_rt::entry]
fn main() -> ! {
    heap4_rows();
    address_rows();
    heap5_rows();
    pool_rows();
    heap1_rows();
    heap3_rows();
    pass()
}
