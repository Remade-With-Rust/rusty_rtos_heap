//! The platform allocator `heap_3` rows run over: power-of-two classes, each
//! a LIFO list. It is part of the harness, so it is small and its cost per
//! call does not depend on the crate under test.
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;

const POOL: usize = 1 << 20;
#[repr(align(16))]
struct Arena(UnsafeCell<[u8; POOL]>);
struct State {
    next: usize,
    free: [*mut u8; 24],
}
pub struct Classes(Arena, UnsafeCell<State>);
// SAFETY: one hart, no interrupts are enabled, and no allocation nests.
unsafe impl Sync for Classes {}

#[global_allocator]
static GLOBAL: Classes = Classes(
    Arena(UnsafeCell::new([0; POOL])),
    UnsafeCell::new(State {
        next: 0,
        free: [core::ptr::null_mut(); 24],
    }),
);

fn class(size: usize) -> usize {
    size.max(16).next_power_of_two().trailing_zeros() as usize
}

// SAFETY: a block is `1 << class` bytes, at least the layout's size, 16-aligned,
// and is on a free list only between `dealloc` and the next `alloc` of its class.
unsafe impl GlobalAlloc for Classes {
    #[inline(never)]
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let c = class(l.size());
        let s = &mut *self.1.get();
        if c >= 24 || l.align() > 16 {
            return core::ptr::null_mut();
        }
        let head = s.free[c];
        if !head.is_null() {
            s.free[c] = head.cast::<*mut u8>().read();
            return head;
        }
        if s.next + (1 << c) > POOL {
            return core::ptr::null_mut();
        }
        let p = self.0 .0.get().cast::<u8>().add(s.next);
        s.next += 1 << c;
        p
    }
    #[inline(never)]
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        let c = class(l.size());
        let s = &mut *self.1.get();
        p.cast::<*mut u8>().write(s.free[c]);
        s.free[c] = p;
    }
}
