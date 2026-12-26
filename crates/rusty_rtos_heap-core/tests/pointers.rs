//! What `address_of` answers with is good for the whole allocation.
//!
//! An offset says where a block is. A pointer says that and also, under Rust's
//! aliasing rules, how much may be reached through it: one taken from a
//! `&mut u8` is good for that byte alone, whatever address it holds. A caller
//! of a heap writes as many bytes as it asked for, so `Heap1::address_of`,
//! which did take it from one byte, handed out undefined behaviour.
//!
//! **Only Miri can fail these for that.** Compiled, the write lands where it
//! should either way, and `cargo test` checks no more than that it does. CI
//! runs this file both ways:
//!
//! ```text
//! cargo +nightly miri test -p rusty_rtos_heap-core --test pointers
//! ```
//!
//! It holds the one `unsafe` block in the repository, listed in `UNSAFE.md`:
//! the crate has none, and a pointer cannot be written through without one.

#![allow(clippy::expect_used, clippy::panic)]

use core::ptr::NonNull;
use rusty_rtos_heap_core::{Heap1, Heap4, Heap5, Region};

const ALIGN: usize = 8;
const LINK: usize = 8;

/// Write all `len` bytes at `at`, as the caller who asked for them does.
#[allow(unsafe_code)]
fn fill(at: NonNull<u8>, len: usize, value: u8) {
    // SAFETY: every caller passes the address of an allocation of at least
    // `len` bytes, in a heap it owns and does not touch until this returns.
    // That the pointer may be used for all of them is what is under test.
    unsafe { at.write_bytes(value, len) }
}

#[test]
fn heap_1_gives_a_pointer_to_the_whole_allocation() {
    let mut heap: Heap1<512, ALIGN> = Heap1::new();
    let first = heap.alloc(64).expect("room for 64 bytes");
    let second = heap.alloc(40).expect("room for 40 bytes");
    for (offset, len, value) in [(first, 64, 0xA5), (second, 40, 0x5A)] {
        fill(heap.address_of(offset).expect("ours"), len, value);
    }
    for (offset, len, value) in [(first, 64, 0xA5), (second, 40, 0x5A)] {
        let bytes = heap.bytes_mut(offset, len).expect("ours");
        assert!(bytes.iter().all(|byte| *byte == value), "{len} bytes");
    }
}

/// The headers sit between the blocks, so a write that is the right size in
/// the right place leaves a heap that still takes both of them back.
#[test]
fn heap_4_gives_a_pointer_to_the_whole_allocation() {
    let mut heap: Heap4<512, ALIGN, LINK> = Heap4::new();
    let blocks = [64, 40].map(|len| (heap.alloc(len).expect("room"), len));
    for (block, len) in blocks {
        fill(heap.address_of(block.offset()).expect("ours"), len, 0xFF);
    }
    for (block, _) in blocks {
        assert_eq!(heap.free(block), Ok(()));
    }
    assert_eq!(heap.free_list_shape().0, 1, "whole again");
}

#[test]
fn heap_5_gives_a_pointer_to_the_whole_allocation() {
    let regions = [Region::new(0, 128), Region::new(256, 256)];
    let mut heap: Heap5<512, ALIGN, LINK> = Heap5::new(&regions).expect("two regions");
    let blocks = [112, 200].map(|len| (heap.alloc(len).expect("room"), len));
    for (block, len) in blocks {
        fill(heap.address_of(block.offset()).expect("ours"), len, 0xFF);
    }
    for (block, _) in blocks {
        assert_eq!(heap.free(block), Ok(()));
    }
    assert_eq!(heap.free_list_shape().0, 2, "one block a region");
}
