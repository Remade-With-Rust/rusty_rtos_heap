//! `heap_4` remade: first fit with coalescing, byte for byte.
//!
//! The C original is `FreeRTOS-Kernel/portable/MemMang/heap_4.c`, and this
//! is a transcription of its algorithm rather than a re-design. Every
//! decision it makes — which free block is chosen, whether that block is
//! split, where the remainder lands in the address-ordered free list,
//! which neighbours coalesce on a free — is reproduced here so that the
//! two can be **diffed against each other** on the same request sequence.
//!
//! # Offsets, not pointers
//!
//! The C stores each block's header *inside* the block and threads the
//! free list through raw pointers. This crate is `forbid(unsafe)` and the
//! family's rule is that handles are indices, so the arena is a byte array
//! and every link is an **offset into it**. The header is written into the
//! block exactly where the C writes it — two machine words at the block's
//! own address — so the arithmetic, the split points and the coalescing
//! tests are the same arithmetic, and the offsets this returns are the
//! offsets the C returns.
//!
//! That is what makes the differential possible: a pointer is not
//! comparable across two programs, and an offset is.
//!
//! # The geometry is the C's, and it is explicit
//!
//! `LINK` and `ALIGN` are the const parameters because `sizeof(
//! BlockLink_t )` and `portBYTE_ALIGNMENT` are what set the block
//! granularity, the minimum block size and the split threshold. The oracle
//! runs on x86-64 with `portBYTE_ALIGNMENT` 8, so it is `Heap4<N, 8, 16>`
//! that reproduces it. Naming them rather than hard-coding 16 is what lets
//! the same code be diffed against a 32-bit build later.
//!
//! # What it is not
//!
//! It does not hand out pointers, so it does not implement
//! `rusty_rtos_core::heap::Heap` on its own. That seam takes a
//! `NonNull<u8>`, and turning an offset into one is the job of the crate
//! that owns the storage. This is the allocator; that is the binding.

use core::mem::size_of;

use rusty_rtos_core::error::{Error, Result};

use crate::arena::Arena;

const fn align_up(value: usize, align: usize) -> usize {
    let mask = align.saturating_sub(1);
    value.saturating_add(mask) & !mask
}

/// An eight-byte size word from the arena, in a register of `bits` bits.
///
/// On a 64-bit host this is the word. A 32-bit part modelling the 16-byte
/// header has 32 bits more than its sizes need, and [`size_in_arena`] puts the
/// size's complement in them. A word whose halves do not answer each other is
/// then somebody's data or a corrupt size, and it is no size: not an allocated
/// block's, which both frees would believe, and not one a free block can be
/// taken from. The complement and not a copy, because data is so often one
/// value over and over, all ones included.
///
/// The width is an argument so that the case only a 32-bit part has can be
/// tested on the host that runs the tests.
#[allow(clippy::cast_possible_truncation, reason = "the halves of a word")]
const fn size_in_register(word: u64, bits: u32) -> u64 {
    let (high, low) = ((word >> u32::BITS) as u32, word as u32);
    if bits > u32::BITS {
        word
    } else if high == !low {
        low as u64
    } else {
        0
    }
}

/// The inverse: the word [`size_in_register`] reads back as `raw`.
const fn size_in_arena(raw: u64, bits: u32) -> u64 {
    if bits > u32::BITS {
        raw
    } else {
        !raw << u32::BITS | raw
    }
}

/// What [`Heap4::alloc`] answers with: where the block is, and **which**
/// allocation it was.
///
/// # Why this is not just an offset
///
/// `heap_4.c` hands back a `void *` and takes it back in `vPortFree`, and it
/// protects that round trip with three checks: the block must carry the
/// allocated bit, its link must be null, and — with
/// `configENABLE_HEAP_PROTECTOR` — free-list pointers are XORed with a random
/// canary so a corrupted one is not a usable address.
///
/// **Two of those three do not transfer, and the third does not need to.**
/// This heap holds bounds-checked offsets in a crate that is
/// `#![forbid(unsafe_code)]`: a corrupted offset is a wrong answer, never a
/// write to an address an attacker chose. Transcribing the canary would be
/// carrying a mitigation across to a bug class the representation already
/// removed.
///
/// What does survive the change of representation is the failure the canary
/// was never aimed at: **freeing a block that has since been reallocated**.
/// The allocated bit cannot see it — the block IS allocated, just not to you —
/// and an offset alone cannot distinguish the allocation you were given from
/// the one living there now. So the offset carries a generation, which is the
/// same answer `rusty_rtos_core::Handle` already gives for the same question
/// everywhere else in this family.
///
/// Eight bytes, `Copy`, and the offset is still available for anyone who needs
/// the raw number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    offset: u32,
    generation: u32,
}

impl Block {
    /// The user offset into the arena, which is what `heap_4.c`'s `void *`
    /// stands for here.
    #[must_use]
    pub const fn offset(self) -> u64 {
        self.offset as u64
    }

    /// Which allocation this was. Monotonic per heap.
    #[must_use]
    pub const fn generation(self) -> u32 {
        self.generation
    }
}

/// One region of a `heap_5` heap: where it starts in the arena, and how big.
///
/// `HeapRegion_t` in the C, over offsets rather than a pointer. The space
/// between two regions is a real gap that no allocation crosses — which is
/// enforced by arithmetic rather than by a check, since coalescing is an
/// address comparison and a gap makes it false.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    /// Where the region starts, as an offset into the arena.
    pub start: usize,
    /// How many bytes it covers.
    pub size: usize,
}

impl Region {
    /// A region at `start` covering `size` bytes.
    #[must_use]
    pub const fn new(start: usize, size: usize) -> Self {
        Self { start, size }
    }
}

/// `heap_4.c` over an `N`-byte arena — and, initialised with
/// [`Heap4::define_regions`], `heap_5.c` over several.
///
/// * `ALIGN` is `portBYTE_ALIGNMENT`.
/// * `LINK` is `sizeof( BlockLink_t )` — one pointer plus one `size_t`.
///
/// The two C files share `pvPortMalloc`, `vPortFree` and
/// `prvInsertBlockIntoFreeList` almost line for line and differ only in
/// initialisation, so there is one free list here and two ways to lay it out.
///
/// `repr(C)`, so the bookkeeping comes first and the arena after it. Left to
/// itself the compiler puts the arena first, and every field is then past the
/// reach of a load's 12-bit offset: two instructions to form an address in
/// every call, on RISC-V and Thumb both. In this order the fields are at 0 to
/// 32 and the arena is a small constant that folds into each header access.
#[derive(Debug)]
#[repr(C)]
pub struct Heap4<const N: usize, const ALIGN: usize, const LINK: usize> {
    /// `xStart.pxNextFreeBlock`. `xStart` itself is a static outside the
    /// arena in the C, so it is a field here and never an offset — which
    /// also makes its coalescing test false by construction, exactly as an
    /// arbitrary static address makes it false there.
    start_next: usize,
    /// The offset of `pxEnd`, which *is* in the arena.
    end: usize,
    /// `xFreeBytesRemaining`.
    free_bytes: usize,
    /// `xMinimumEverFreeBytesRemaining`.
    minimum_ever_free: usize,
    /// `xNumberOfSuccessfulAllocations`.
    allocations: usize,
    /// `xNumberOfSuccessfulFrees`.
    frees: usize,
    /// The highest link `alloc` takes from a block without a second look:
    /// `end` in a single arena, and 0 where there are several regions, whose
    /// blocks all get one. It is what lets a heap with no gaps in it pay
    /// nothing for them.
    plain_end: usize,
    /// Whether `prvHeapInit` has run. The C tests `pxEnd == NULL`.
    initialised: bool,
    /// How many region markers the C would have taken off its list by now.
    /// See [`Self::FOLDED`]. Only the count of free blocks reads it.
    folded: u16,
    /// The generation the next allocation is stamped with.
    ///
    /// Monotonic and never reused, so a [`Block`] from an earlier allocation
    /// at the same offset cannot match the one living there now. It wraps
    /// after 2^32 allocations, which is the one case a stale handle could
    /// collide; at the 20,000 operations the differential runs that is not a
    /// near thing, and a heap that reaches it has other problems.
    next_generation: u32,
    /// The arena. Block headers live inside it, where the C puts them. LAST:
    /// see the `repr` above.
    store: Arena<N>,
}

impl<const N: usize, const ALIGN: usize, const LINK: usize> Heap4<N, ALIGN, LINK> {
    /// `xHeapStructSize`: the header, rounded up to the alignment.
    pub const STRUCT_SIZE: usize = align_up(LINK, ALIGN);

    /// The width of ONE stored header word, in bytes.
    ///
    /// `heap_4.c` stores a `BlockLink_t` -- one pointer and one `size_t` --
    /// so its word is the target's pointer width, and `LINK` is
    /// `sizeof( BlockLink_t )`. This file used to store two `u64`s whatever
    /// `LINK` said, which is correct only for a 64-bit target and silently
    /// wrong for every other: with `LINK = 8` the header occupied sixteen
    /// bytes while `STRUCT_SIZE` claimed eight, so `alloc` handed the caller
    /// a payload starting ON the size word and the caller's first write
    /// destroyed the block's own length. See
    /// `the_payload_begins_after_the_header_it_follows`, which is that
    /// defect written as an assertion.
    const WORD: usize = Self::STRUCT_SIZE / 2;
    /// Whether a stored word is four bytes rather than eight.
    ///
    /// A `const`, so the branches it guards are resolved when the type is
    /// monomorphised and neither path costs a test at run time.
    const NARROW: bool = Self::WORD == size_of::<u32>();
    /// `heapBLOCK_ALLOCATED_BITMASK`: the top bit of the stored size word.
    /// Which bit that IS depends on how wide the word is.
    ///
    /// A register here is a `usize`, so for the eight-byte word it is the top
    /// bit of THAT: bit 63 on the oracle's host, and bit 31 where a 32-bit part
    /// is asked to model the wide geometry: see [`size_in_register`].
    const ALLOCATED_BIT: usize = if Self::NARROW {
        1 << 31
    } else {
        1 << (usize::BITS - 1)
    };
    /// The "no such block" link -- an all-ones stored word, which no offset
    /// into a region of `N` can equal.
    const NONE: usize = if Self::NARROW {
        u32::MAX as usize
    } else {
        usize::MAX
    };
    /// The low offset bits no header has set: headers start on `ALIGN`, and a
    /// word load only cares about the bits below the word.
    const MISALIGNED: usize = ALIGN.saturating_sub(1) & Self::WORD.saturating_sub(1);
    /// The low bit of a link TO an earlier region's end marker, and of no
    /// other link: what it points at has a gap behind it.
    ///
    /// It is in the link and not in the marker because then it looks after
    /// itself. Whatever moves the link along the list moves the bit with it;
    /// a header's address has its low bits cleared before it is used, so the
    /// walks follow it as they follow any other; and an odd address is never
    /// where a block ends, so nothing coalesces with a marker, in either
    /// direction, without a test for one.
    ///
    /// 0 on an alignment under 4, which has not got the bits. No 32-bit or
    /// 64-bit port has one; such a heap absorbs its markers as the C does.
    const MARKER: usize = if Self::MISALIGNED >= 3 { 1 } else { 0 };
    /// The bit beside it, once a block has been freed against the marker. The
    /// C folds the marker into that block and never sees it again, so this is
    /// what keeps the count of free blocks the C's.
    const FOLDED: usize = Self::MARKER << 1;
    /// What of a size word is size: not the allocated bit, and not the bits
    /// every size has clear, which only a corrupt one can have set.
    const SIZE: usize = !(Self::ALLOCATED_BIT | ALIGN.saturating_sub(1));
    /// The geometry must be one this file can actually store.
    ///
    /// `STRUCT_SIZE` is what `alloc` adds to reach the payload and
    /// `2 * WORD` is what the header physically occupies; they are the same
    /// number by construction here, and this refuses at COMPILE TIME any
    /// `LINK`/`ALIGN` pair that would make them differ.
    const GEOMETRY_FITS: () = assert!(
        Self::STRUCT_SIZE == 2 * size_of::<u32>() || Self::STRUCT_SIZE == 2 * size_of::<u64>(),
        "a heap_4 header is one pointer plus one size_t; LINK aligned to ALIGN must be 8 (32-bit) or 16 (64-bit)"
    );
    /// `heapMINIMUM_BLOCK_SIZE`: twice the header. A remainder must be
    /// **strictly greater** than this to be worth splitting off.
    pub const MINIMUM_BLOCK_SIZE: usize = Self::STRUCT_SIZE.saturating_mul(2);

    /// The largest request whose block size stays clear of the allocated bit:
    /// the header and the rounding, taken off the bit itself.
    const MAXIMUM_REQUEST: usize = Self::ALLOCATED_BIT
        .saturating_sub(1)
        .saturating_sub(Self::STRUCT_SIZE)
        .saturating_sub(ALIGN.saturating_sub(1));

    /// An uninitialised arena. `prvHeapInit` runs on the first allocation,
    /// as it does in the C.
    #[must_use]
    pub const fn new() -> Self {
        // Force the geometry assertion; a const item is only evaluated
        // where it is used, so an unused one would refuse nothing.
        let () = Self::GEOMETRY_FITS;
        Self {
            store: Arena([0; N]),
            start_next: Self::NONE,
            end: Self::NONE,
            plain_end: 0,
            folded: 0,
            next_generation: 1,
            free_bytes: 0,
            minimum_ever_free: 0,
            allocations: 0,
            frees: 0,
            initialised: false,
        }
    }

    // ---- the header, read and written where the C keeps it -------------
    //
    // Offsets and sizes are `usize` in registers and `WORD` bytes in the
    // arena. They used to be `u64` in both, which is one register on the
    // oracle's host and a register PAIR on every part this ships to: each
    // add was an add, a compare and a carry, and each comparison was two.
    // `usize` is what the C holds them in (`size_t`, and a pointer).

    /// An offset as an index into the arena, for a write.
    ///
    /// The `debug_assert` is the invariant under test rather than in a
    /// comment, and the `.get(..)` every caller performs on the result is the
    /// second line: an offset past the arena is refused there.
    fn index_of(offset: usize) -> usize {
        debug_assert!(
            offset <= N,
            "an offset past the arena reached index_of; the caller failed to bound it"
        );
        Self::on_word(offset)
    }

    /// An offset, on its word.
    fn on_word(offset: usize) -> usize {
        // Every header starts on `ALIGN`, so this clears bits that are already
        // clear -- and it is what lets the compiler KNOW that. Without it a
        // stored word is four byte loads, three shifts and three ors on a part
        // that does not do misaligned loads; with it, one `lw`.
        offset & !Self::MISALIGNED
    }

    /// An offset, on its block's boundary.
    fn on_block(offset: usize) -> usize {
        offset & !ALIGN.saturating_sub(1)
    }

    /// A stored eight-byte link as a register.
    ///
    /// Exact where `usize` is eight bytes. Where it is four, nothing this file
    /// stores has a high half, so a word that does is corrupt: it becomes the
    /// all-ones word, which is past any arena, rather than being cut down to
    /// something that might land in one.
    fn narrowed_link(word: u64) -> usize {
        usize::try_from(word).unwrap_or(usize::MAX)
    }

    /// Both words of one header, in ONE bounds-checked read.
    ///
    /// The free-list walk asks every block for its size and then its next
    /// pointer, which as two separate accessors is two ranges, two checks and
    /// two copies for one header that is contiguous in memory. Reading it once
    /// per visit is the same move the kernel's list work made, and for the
    /// same reason: the work removed is not the load, it is everything wrapped
    /// around the load.
    ///
    /// The stored width follows [`Heap4::WORD`]. [`Heap4::NARROW`] is a
    /// `const`, so only one arm survives monomorphisation -- the branch is
    /// not paid for at run time.
    ///
    /// `None` is a header that is not inside the arena: a link that has walked
    /// past `pxEnd`, or one that was overwritten.
    fn header(&self, offset: usize) -> Option<(usize, usize)> {
        let rest = self.store.0.get(Self::on_word(offset)..)?;
        if Self::NARROW {
            let bytes = rest.first_chunk::<{ 2 * size_of::<u32>() }>()?;
            let next = bytes.first_chunk::<{ size_of::<u32>() }>()?;
            let size = bytes.last_chunk::<{ size_of::<u32>() }>()?;
            Some((
                u32::from_ne_bytes(*next) as usize,
                u32::from_ne_bytes(*size) as usize,
            ))
        } else {
            let bytes = rest.first_chunk::<{ 2 * size_of::<u64>() }>()?;
            let next = bytes.first_chunk::<{ size_of::<u64>() }>()?;
            let size = bytes.last_chunk::<{ size_of::<u64>() }>()?;
            Some((
                Self::narrowed_link(u64::from_ne_bytes(*next)),
                size_in_register(u64::from_ne_bytes(*size), usize::BITS) as usize,
            ))
        }
    }

    /// [`Self::header`] of an offset the caller has already bounded.
    fn header_of(&self, offset: usize) -> (usize, usize) {
        let base = Self::index_of(offset);
        let Some(rest) = self.store.0.get(base..) else {
            return (0, 0);
        };
        if Self::NARROW {
            let Some(bytes) = rest.first_chunk::<{ 2 * size_of::<u32>() }>() else {
                return (0, 0);
            };
            let Some(next) = bytes.first_chunk::<{ size_of::<u32>() }>() else {
                return (0, 0);
            };
            let Some(size) = bytes.last_chunk::<{ size_of::<u32>() }>() else {
                return (0, 0);
            };
            (
                u32::from_ne_bytes(*next) as usize,
                u32::from_ne_bytes(*size) as usize,
            )
        } else {
            let Some(bytes) = rest.first_chunk::<{ 2 * size_of::<u64>() }>() else {
                return (0, 0);
            };
            let Some(next) = bytes.first_chunk::<{ size_of::<u64>() }>() else {
                return (0, 0);
            };
            let Some(size) = bytes.last_chunk::<{ size_of::<u64>() }>() else {
                return (0, 0);
            };
            (
                Self::narrowed_link(u64::from_ne_bytes(*next)),
                size_in_register(u64::from_ne_bytes(*size), usize::BITS) as usize,
            )
        }
    }

    fn read_word(&self, offset: usize, word: usize) -> usize {
        let (next, size) = self.header_of(offset);
        if word == 0 { next } else { size }
    }

    /// Write both words of one header, in one bounds path.
    ///
    /// See [`Heap4::header_of`] for why this is worth a function of its own:
    /// what it removes is not the store, it is the offset conversion, the
    /// range and the chunk split that each single-word write repeats.
    fn set_header(&mut self, offset: usize, next: usize, size: usize) {
        let base = Self::index_of(offset);
        let Some(rest) = self.store.0.get_mut(base..) else {
            return;
        };
        if Self::NARROW {
            let Some(header) = rest.first_chunk_mut::<{ 2 * size_of::<u32>() }>() else {
                return;
            };
            #[allow(clippy::cast_possible_truncation)]
            let (next, size) = (next as u32, size as u32);
            if let Some(slot) = header.first_chunk_mut::<{ size_of::<u32>() }>() {
                *slot = next.to_ne_bytes();
            }
            if let Some(slot) = header.last_chunk_mut::<{ size_of::<u32>() }>() {
                *slot = size.to_ne_bytes();
            }
        } else {
            let Some(header) = rest.first_chunk_mut::<{ 2 * size_of::<u64>() }>() else {
                return;
            };
            if let Some(slot) = header.first_chunk_mut::<{ size_of::<u64>() }>() {
                *slot = (next as u64).to_ne_bytes();
            }
            if let Some(slot) = header.last_chunk_mut::<{ size_of::<u64>() }>() {
                *slot = size_in_arena(size as u64, usize::BITS).to_ne_bytes();
            }
        }
    }

    fn write_word(&mut self, offset: usize, word: usize, value: usize) {
        let base = Self::index_of(offset);
        let Some(rest) = self.store.0.get_mut(base..) else {
            return;
        };
        if Self::NARROW {
            let Some(header) = rest.first_chunk_mut::<{ 2 * size_of::<u32>() }>() else {
                return;
            };
            #[allow(clippy::cast_possible_truncation)]
            let bytes = (value as u32).to_ne_bytes();
            if word == 0 {
                if let Some(slot) = header.first_chunk_mut::<{ size_of::<u32>() }>() {
                    *slot = bytes;
                }
            } else if let Some(slot) = header.last_chunk_mut::<{ size_of::<u32>() }>() {
                *slot = bytes;
            }
        } else {
            let Some(header) = rest.first_chunk_mut::<{ 2 * size_of::<u64>() }>() else {
                return;
            };
            let value = value as u64;
            let bytes = if word == 0 {
                value
            } else {
                size_in_arena(value, usize::BITS)
            }
            .to_ne_bytes();
            if word == 0 {
                if let Some(slot) = header.first_chunk_mut::<{ size_of::<u64>() }>() {
                    *slot = bytes;
                }
            } else if let Some(slot) = header.last_chunk_mut::<{ size_of::<u64>() }>() {
                *slot = bytes;
            }
        }
    }

    /// `pxBlock->pxNextFreeBlock`.
    fn next_of(&self, offset: usize) -> usize {
        self.read_word(offset, 0)
    }

    fn set_next(&mut self, offset: usize, value: usize) {
        self.write_word(offset, 0, value);
    }

    fn set_raw_size(&mut self, offset: usize, value: usize) {
        self.write_word(offset, 1, value);
    }

    /// Point what pointed at the chosen block at `value`, answering what it
    /// used to point at -- which is the chosen block.
    ///
    /// `behind` is one word past the start of the block that pointed at it, and
    /// 0 when that was `xStart`. An offset with a word taken off it is still
    /// known to be inside the arena, so this makes no range check, where a
    /// `NONE` for `xStart` costs one.
    ///
    /// The C reads the block back the same way, out of `pxPreviousBlock`. It
    /// costs a load beside a store to the same word, and it buys an offset the
    /// compiler has just seen come out of an aligned header: writing the block
    /// through the walk's own cursor instead makes the last header store of
    /// every allocation eight byte stores.
    fn relink(&mut self, behind: usize, value: usize) -> usize {
        match behind.checked_sub(Self::WORD) {
            None => core::mem::replace(&mut self.start_next, value),
            Some(iterator) => {
                let old = self.next_of(iterator);
                self.set_next(iterator, value);
                old
            }
        }
    }

    /// The second look: with several regions, whether the block `alloc` has
    /// stopped on may be used, by its link `after` and by the link to it, which
    /// is at `behind` as for [`Self::relink`].
    fn may_pass(&self, behind: usize, after: usize) -> bool {
        let to = match behind.checked_sub(Self::WORD) {
            None => self.start_next,
            Some(iterator) => self.next_of(iterator),
        };
        after <= self.end && to & Self::MARKER == 0
    }

    // ---- prvHeapInit ---------------------------------------------------

    /// `prvHeapInit`. Idempotent, and called lazily exactly where the C
    /// calls it: inside the first `pvPortMalloc`.
    fn init(&mut self) {
        if self.initialised {
            return;
        }
        self.initialised = true;

        // The C aligns the start address and takes the loss out of the
        // total. Offset 0 of this arena stands for the aligned base, so
        // the alignment is the caller's to arrange and the loss is zero
        // here — which is why the differential's C side declares its own
        // `ucHeap` with `configAPPLICATION_ALLOCATED_HEAP` and aligns it.
        let total = N;
        let start_address = 0usize;

        // `uxEndAddress = uxStartAddress + xTotalHeapSize - xHeapStructSize`,
        // then aligned DOWN.
        let raw_end = total.saturating_sub(Self::STRUCT_SIZE);
        let mask = ALIGN.saturating_sub(1);
        let end = raw_end & !mask;

        self.end = end;
        self.plain_end = end;
        self.set_raw_size(end, 0);
        self.set_next(end, Self::NONE);

        // One free block covering everything up to `pxEnd`.
        let first_size = end.saturating_sub(start_address);
        self.set_raw_size(start_address, first_size);
        self.set_next(start_address, end);
        self.start_next = start_address;

        self.free_bytes = first_size;
        self.minimum_ever_free = first_size;
    }

    // ---- vPortDefineHeapRegions ----------------------------------------

    /// `vPortDefineHeapRegions`, which is `heap_5.c`'s initialiser.
    ///
    /// Each region becomes a free block covering it, plus an end marker at its
    /// top; the previous region's marker is then pointed at the next region's
    /// block, so one address-ordered free list threads all of them. That is
    /// exactly what the C does with pointers, over offsets instead, but for one
    /// thing: a link to an earlier region's marker says that is what it is.
    ///
    /// # The gaps have to be real
    ///
    /// Regions are sub-ranges of this arena, and the space BETWEEN them must
    /// be left alone. That is not bookkeeping: coalescing in
    /// [`Self::free`] is an address comparison, and what
    /// stops two regions merging into one is that the first one's end is not
    /// the second one's start. Declare regions that abut and they will
    /// coalesce, correctly, because then they are one region.
    ///
    /// # Errors
    ///
    /// * [`Error::Busy`] — already initialised. The C is blunter:
    ///   `configASSERT( pxEnd == NULL )` under the comment "Can only call
    ///   once!".
    /// * [`Error::InvalidArgument`] — no regions, a region that does not fit
    ///   the arena, one too small to hold a block's header and its own end
    ///   marker, or regions that overlap or are **out of address order**.
    ///
    /// That last one is the C's behaviour and not a convenience of ours:
    ///
    /// ```c
    /// /* Check blocks are passed in with increasing start addresses. */
    /// configASSERT( ( size_t ) xAddress > ( size_t ) pxEnd );
    /// ```
    ///
    /// It does **not** sort them. The plan for this work assumed it did, and
    /// assumed a transcription that expected sorted input would be the bug;
    /// the C says the opposite, so accepting unsorted regions would be the
    /// bug. Reading the source settled it, which is the whole reason the
    /// oracle is pinned.
    pub fn define_regions(&mut self, regions: &[Region]) -> Result<()> {
        if self.initialised {
            return Err(Error::Busy);
        }
        if regions.is_empty() {
            return Err(Error::InvalidArgument);
        }

        let mask = ALIGN.saturating_sub(1);
        // The last region's block and marker.
        let mut previous: Option<(usize, usize)> = None;
        let mut total = 0usize;

        for region in regions {
            // A region must fit. Checked first, on the caller's own numbers,
            // because everything after it is then arithmetic inside the arena.
            let top = match region.start.checked_add(region.size) {
                Some(top) if top <= N => top,
                _ => return Err(Error::InvalidArgument),
            };

            // `xAddress` aligned UP. The C takes what that cost out of
            // `xTotalRegionSize`, which is to say the top does not move.
            let start = region.start.wrapping_add(mask) & !mask;

            // The end marker sits at the top, aligned DOWN, so it ends at or
            // below `top` and needs no second check against the arena.
            let end = top.saturating_sub(Self::STRUCT_SIZE) & !mask;

            // And it must have room for a block AND its marker. A region too
            // small for the marker has `end` at 0, which no `start` is under.
            if end <= start {
                return Err(Error::InvalidArgument);
            }
            // A block is at least its header: a smaller one would have it
            // written over the marker. Both ends are on `ALIGN`, so with a
            // header no wider than that the test above has already said so,
            // and that is the geometry that ships.
            let block_size = end.wrapping_sub(start);
            if Self::STRUCT_SIZE > ALIGN && block_size < Self::STRUCT_SIZE {
                return Err(Error::InvalidArgument);
            }

            // Increasing start addresses, which the C asserts rather than
            // sorts -- and past the previous marker, not merely past where it
            // starts: laying a block out on it would overwrite it. Wrapping:
            // a marker ends inside the arena.
            if let Some((_, previous)) = previous {
                if start < previous.wrapping_add(Self::STRUCT_SIZE) {
                    return Err(Error::InvalidArgument);
                }
            }

            self.set_raw_size(end, 0);
            self.set_next(end, Self::NONE);

            self.set_raw_size(start, block_size);
            self.set_next(start, end);

            match previous {
                // `xStart.pxNextFreeBlock = xAlignedHeap` for the first region.
                None => self.start_next = start,
                // Otherwise the PREVIOUS region's marker points at this block,
                // which is what threads the regions into one list.
                Some((block, marker)) => {
                    self.set_next(marker, start);
                    self.set_next(block, marker | Self::MARKER);
                }
            }

            // Wrapping: each block starts past the end of the one before, so
            // together they are no more than the arena.
            total = total.wrapping_add(block_size);
            previous = Some((start, end));
            self.end = end;
        }

        // `configASSERT( xTotalHeapSize )`.
        if total == 0 {
            return Err(Error::InvalidArgument);
        }

        self.initialised = true;
        self.plain_end = if regions.len() == 1 { self.end } else { 0 };
        self.free_bytes = total;
        self.minimum_ever_free = total;
        Ok(())
    }

    // ---- pvPortMalloc --------------------------------------------------

    /// `pvPortMalloc`, answering the offset of the **user** bytes — the
    /// address the C returns, which is the block plus its header.
    ///
    /// `None` is the C's `NULL`.
    pub fn alloc(&mut self, wanted: usize) -> Option<Block> {
        // Three of the C's refusals in one comparison: a request for nothing,
        // one whose size overflows on the way to a block size, and one that
        // reaches the allocated bit (`heapBLOCK_SIZE_IS_VALID`).
        if wanted.wrapping_sub(1) >= Self::MAXIMUM_REQUEST {
            return None;
        }
        // `xWantedSize += xHeapStructSize`, then round up to the alignment.
        // Neither step can wrap: `MAXIMUM_REQUEST` is what is left of the top
        // bit once both have been taken off it.
        let mask = ALIGN.saturating_sub(1);
        let size = wanted.wrapping_add(Self::STRUCT_SIZE).wrapping_add(mask) & !mask;

        self.init();

        if size > self.free_bytes {
            return None;
        }

        // Walk the address-ordered free list for the first block that fits.
        //
        // `behind` is one WORD past the start of the block the walk last left,
        // and 0 while there is none: `xStart`. The next link has to reach it,
        // so it is both the bound and what `relink` needs, in one register.
        let mut behind = 0usize;
        let mut block = Self::on_word(self.start_next);
        let (after, raw) = loop {
            // Two tests a node, and they are the two that stop: is this
            // header inside the arena, and is the block large enough. The
            // list ends at `pxEnd`, whose size is 0 and whose link is `NONE`,
            // so walking past it fails the RANGE check -- the same check, and
            // the same `None`, that a link pointing out of the arena gets.
            // The allocated bit is not masked off here: a free block has it
            // clear, so one that does not is a corrupt size, refused below.
            let (next, raw) = self.header(block)?;
            if raw >= size {
                break (next, raw);
            }
            // The list goes up the arena. A link that does not is corrupt, and
            // following it is a walk that never ends -- and so is one into
            // this block's own first word, which clearing the low bits turns
            // back into this block. A whole word up is past both. Wrapping:
            // the header was inside the arena.
            behind = block.wrapping_add(Self::WORD);
            if next < behind {
                return None;
            }
            block = Self::on_word(next);
        };
        // The list is in address order and ends at `pxEnd`, so what follows a
        // free block on it is above the block, not above `pxEnd`, and not
        // inside the block. That is three comparisons, and between them they
        // refuse `pxEnd` itself, which is a marker; an allocated block, whose
        // bit makes its size more than any room; a size that runs past the
        // arena; and a link that unlinking this block would otherwise hand on
        // to the one behind it.
        //
        // With regions, what follows the last free block of one is its marker,
        // so a wrong size does not reach the gap. The marker is on the list as
        // well, and has the gap behind it, and its size is a word like any
        // other: `may_pass` refuses it by the link that led to it.
        //
        // All of this holds a size to a link. Where both words of a header are
        // wrong there is nothing here to hold either to.
        if raw > after.wrapping_sub(block)
            || after <= block
            || (after > self.plain_end && !self.may_pass(behind, after))
        {
            return None;
        }

        let user = block.saturating_add(Self::STRUCT_SIZE);

        // Split only when the remainder is STRICTLY larger than the
        // minimum — an equal remainder is left attached, which is the line
        // that decides how fragmented the heap gets. The walk stopped on
        // `raw >= size`, so this subtraction does not wrap.
        let remainder = raw.wrapping_sub(size);
        // Unlinking and splitting both write the link behind `block`, and the
        // split's answer wins: one link, one answer, one store.
        let (taken, rest) = if remainder > Self::MINIMUM_BLOCK_SIZE {
            let new_block = block.saturating_add(size);
            // The remainder takes the chosen block's place in the list, and
            // its successor is `after`, which the walk broke with.
            self.set_header(new_block, after, remainder);
            (size, new_block)
        } else {
            (raw, after)
        };
        let chosen = self.relink(behind, rest);

        // Wrapping: the chosen block came out of the free list, so its
        // size is part of this total -- and `alloc` refused anything larger
        // than the total before it started walking.
        self.free_bytes = self.free_bytes.wrapping_sub(taken);
        if self.free_bytes < self.minimum_ever_free {
            self.minimum_ever_free = self.free_bytes;
        }

        // `heapALLOCATE_BLOCK`, and then the link word.
        //
        // The C writes NULL there and `vPortFree` asserts on it. We write the
        // GENERATION instead, which costs nothing: the store happens either
        // way, and an allocated block's link is dead space in both designs.
        // The allocated bit still distinguishes a live block from a free one,
        // so the free path checks that first and never mistakes a free
        // block's next pointer for a generation.
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1);
        self.set_header(chosen, generation as usize, taken | Self::ALLOCATED_BIT);
        // Wrapping, as `xNumberOfSuccessfulAllocations++` does: a `usize`
        // counting allocations cannot reach its top, and saturating spent a
        // conditional move on every one that happens to guard the one that
        // does not.
        self.allocations = self.allocations.wrapping_add(1);
        Some(Block {
            offset: u32::try_from(user).unwrap_or(u32::MAX),
            generation,
        })
    }

    // ---- vPortFree -----------------------------------------------------

    /// `vPortFree`, taking the [`Block`] [`Heap4::alloc`] answered.
    ///
    /// # Why this reports instead of ignoring
    ///
    /// The C `configASSERT`s its checks and then does nothing, so a release
    /// build silently ignores a bad free. This returned `()` and did the same,
    /// which is worse than the C rather than equal to it: the C at least
    /// stops in a debug build, and a caller here had no way to learn anything
    /// at all. A silent no-op on a double free is a bug that erases its own
    /// evidence.
    ///
    /// Nothing is corrupted either way — that is what `forbid(unsafe_code)`
    /// and bounds-checked offsets buy. What changes is that the caller can
    /// now tell.
    ///
    /// # Errors
    ///
    /// * [`Error::InvalidArgument`] — an offset this allocator could not have
    ///   handed out: before the first block, past the arena, or not on an
    ///   alignment boundary. That last one catches an INTERIOR offset, which
    ///   `heapVALIDATE_BLOCK_POINTER` does not: the C only range-checks, so a
    ///   pointer into the middle of a live block passes it and then reads a
    ///   header out of user data.
    /// * [`Error::Gone`] — the block is not allocated (a double free, or an
    ///   offset that was never allocated), or it has been reallocated since
    ///   this [`Block`] was handed out.
    /// * [`Error::NotActive`] — the free list is corrupt: a link in it does not
    ///   go up the arena. Nothing has been changed, and the block is still
    ///   allocated.
    pub fn free(&mut self, block: Block) -> Result<()> {
        // One read serves both checks: the allocated bit is in the size
        // word and the generation in the link word, and those are the two
        // halves of one header.
        let (link, stored, raw) = self.block_behind(block.offset as usize)?;
        // The allocated bit FIRST: a free block's link word holds a next
        // pointer, and TREATING that as a generation is how this check would
        // fool itself. Having read it costs nothing; acting on it before the
        // bit has passed is what would.
        if (raw & Self::ALLOCATED_BIT) == 0 {
            return Err(Error::Gone);
        }
        if stored != block.generation as usize {
            return Err(Error::Gone);
        }
        self.free_at(link, raw)
    }

    /// `heapVALIDATE_BLOCK_POINTER`, and then the part it does not do: the
    /// header behind a user offset, as `(block, link, raw size)`.
    ///
    /// Three refusals, one range check. An offset too small to have a header
    /// behind it wraps to the top of the range, and no arena reaches there, so
    /// the check that refuses an offset past the arena refuses it too.
    ///
    /// A block start is always aligned, so an offset that is not cannot name
    /// one -- which catches an INTERIOR offset before the header it points at,
    /// which is somebody's data, is believed. The low bits are tested on the
    /// offset the caller gave and cleared on the one that is used: testing the
    /// cleared one instead (`block != link`) makes the compiler substitute the
    /// uncleared one back, and read the header a byte at a time.
    fn block_behind(&self, user: usize) -> Result<(usize, usize, usize)> {
        let link = user.wrapping_sub(Self::STRUCT_SIZE);
        let block = Self::on_block(link);
        let (stored, raw) = self.header(block).ok_or(Error::InvalidArgument)?;
        // `ALIGN` is a const generic, so nothing stops a caller instantiating
        // it at 0. There is then no alignment to be on, and every free is
        // refused.
        if link & ALIGN.saturating_sub(1) != 0 || ALIGN == 0 {
            return Err(Error::InvalidArgument);
        }
        Ok((block, stored, raw))
    }

    /// `vPortFree`, taking a bare offset — **the protection an address can
    /// carry, which is `heap_4.c`'s and no more.**
    ///
    /// [`Self::free`] refuses a stale handle because a [`Block`] carries the
    /// generation it was handed out under. A C caller has no [`Block`]:
    /// `vPortFree( void * )` takes an address and nothing else, which is
    /// exactly why `heap_4.c` can manage only the allocated-bit check itself.
    /// So the C ABI uses this, and gets what FreeRTOS gets.
    ///
    /// That is a real difference and worth naming rather than blurring: a
    /// double free is caught here, and a free of a REALLOCATED block is not,
    /// because an address alone cannot distinguish the allocation you were
    /// given from the one living there now. A Rust caller should use
    /// [`Self::free`] and be told; a C caller cannot be, and the limit is the
    /// C's type, not this heap's.
    ///
    /// # Errors
    ///
    /// * [`Error::InvalidArgument`] — an offset this allocator could not have
    ///   handed out: before the first block, past the arena, or not on an
    ///   alignment boundary.
    /// * [`Error::Gone`] — the block is not allocated, which is a double free
    ///   or an offset that was never allocated.
    /// * [`Error::NotActive`] — the free list is corrupt, as [`Self::free`].
    pub fn free_raw(&mut self, offset: u64) -> Result<()> {
        // An address this target cannot hold is not one this heap handed out,
        // so the narrowing is one of the range checks.
        let user = usize::try_from(offset).map_err(|_| Error::InvalidArgument)?;
        let (link, _, raw) = self.block_behind(user)?;
        if (raw & Self::ALLOCATED_BIT) == 0 {
            return Err(Error::Gone);
        }
        self.free_at(link, raw)
    }

    /// The part of `vPortFree` after the checks, shared by both entry points.
    /// `raw` is the size word the checks read, allocated bit and all.
    ///
    /// `prvInsertBlockIntoFreeList` is in here: an address-ordered insert that
    /// coalesces with the block before and the block after. Both decisions are
    /// made in registers and the surviving block's header is written once, at
    /// the end, instead of once per decision.
    ///
    /// # Errors
    ///
    /// [`Error::NotActive`] when the free list is corrupt, with nothing
    /// changed.
    fn free_at(&mut self, block: usize, raw: usize) -> Result<()> {
        // `heapFREE_BLOCK`.
        let size = raw & Self::SIZE;
        // Wrapping: this counts bytes of an arena of `N`, so it cannot
        // pass the top of a `usize`.
        self.free_bytes = self.free_bytes.wrapping_add(size);
        // Wrapping; see `alloc`.
        self.frees = self.frees.wrapping_add(1);

        // Walk to the position, which is the address order the whole
        // design rests on. `next` is carried rather than re-read.
        let mut previous = Self::NONE;
        let mut next = self.start_next;
        while next < block {
            previous = next;
            next = self.header_of(next).0;
            // As `alloc`: a link that does not go up the arena is corrupt.
            // The counts go back: nothing has happened. Taking them after the
            // walk instead costs four instructions on every good free.
            if next <= previous {
                self.free_bytes = self.free_bytes.wrapping_sub(size);
                self.frees = self.frees.wrapping_sub(1);
                return Err(Error::NotActive);
            }
        }

        let mut insert = block;
        let mut insert_size = size;
        if previous == Self::NONE {
            // `xStart` is not in the arena, so there is nothing to merge with.
            self.start_next = block;
        } else {
            // Onto its block boundary again, where it already is. The walk's
            // own copy of this address leaves the loop without its alignment,
            // and the header behind it would be read a byte at a time.
            let link = previous;
            let previous = Self::on_block(previous);
            let before = self.header_of(previous).1 & Self::SIZE;
            // The link and not the address it is of: to a marker it is odd, and
            // there is a gap between, whatever the marker's size says.
            // Wrapping: a link under `block` and a size under the allocated bit.
            if link.wrapping_add(before) == block {
                // The block BEFORE ends exactly here: it grows, and the header
                // this block had is dead. It is still read by the next free
                // that names it, so its allocated bit has to go.
                self.set_raw_size(block, size);
                insert = previous;
                insert_size = before.saturating_add(size);
            } else {
                self.set_next(previous, block);
            }
        }

        // Coalesce with the block AFTER, unless that block is `pxEnd`,
        // which is a marker and must not be absorbed.
        //
        // As a difference, which is exact: the walk stopped on `next >= block`
        // and `insert` is at or below `block`, so it cannot wrap whatever the
        // headers say, where the sum of two sizes read out of them could.
        //
        // An earlier region's marker is not absorbed either, and there the C
        // differs: its marker has no size, so folding it in only makes the
        // block's link the next region's first block. Which block an `alloc`
        // takes is the same both ways, but nothing on the C's list then says
        // where the region ends. The link to a marker is odd, so the difference
        // is one too many, and all there is to do is count it.
        let room = next.wrapping_sub(insert);
        if room == insert_size {
            if next != self.end {
                if let Some((after, following)) = self.header(next) {
                    next = after;
                    insert_size = insert_size.saturating_add(following & Self::SIZE);
                }
            }
        } else if Self::MARKER != 0 && room == insert_size | Self::MARKER {
            self.fold(insert, next, insert_size);
            return Ok(());
        }
        self.set_header(insert, next, insert_size);
        Ok(())
    }

    /// The end of a free against a region's marker, for the first time: the
    /// header the free was about to write, with the marker counted out.
    #[cold]
    #[inline(never)]
    fn fold(&mut self, block: usize, marker: usize, size: usize) {
        self.folded = self.folded.saturating_add(1);
        self.set_header(block, marker | Self::FOLDED, size);
    }

    // ---- the binding: offsets out, pointers in -------------------------

    /// The address of an offset this heap returned.
    ///
    /// The allocator speaks offsets because an offset is comparable across
    /// two programs and a pointer is not, which is what made the K4
    /// differential against `heap_4.c` possible at all. A C ABI speaks
    /// pointers. This is the one place the two meet, and it lives here
    /// because `store` is private and should stay so — the module docs
    /// call this "the binding" and put it in whatever owns the storage.
    ///
    /// Bounds-checked: an offset outside the arena answers `None` rather
    /// than forming a pointer that is not in it.
    pub fn address_of(&mut self, offset: u64) -> Option<core::ptr::NonNull<u8>> {
        let index = usize::try_from(offset).ok()?;
        if index >= N {
            return None;
        }
        // Through the slice that starts there, so the pointer is good for the
        // block and everything after it, and is non-null because it came from
        // a reference rather than because it was tested.
        let rest = self.store.0.get_mut(index..)?;
        Some(core::ptr::NonNull::from(rest).cast())
    }

    /// The inverse, for `free`: the offset of a pointer this heap handed
    /// out, or `None` if it did not come from this arena.
    ///
    /// A pointer from somewhere else is the caller's bug, and answering
    /// `None` makes it a refusal rather than a corrupted free list.
    #[must_use]
    pub fn offset_of(&self, pointer: *const u8) -> Option<u64> {
        let base = self.store.0.as_ptr() as usize;
        // One comparison for both ends. An address below the base wraps to at
        // least `2^BITS - base`, and the arena lies below `2^BITS`, so that is
        // `N` or more: too low and too high are the same answer.
        let offset = (pointer as usize).wrapping_sub(base);
        if offset >= N {
            return None;
        }
        u64::try_from(offset).ok()
    }

    // ---- the reporting the C exposes -----------------------------------

    /// `xPortGetFreeHeapSize`.
    #[must_use]
    pub const fn free_bytes(&self) -> usize {
        self.free_bytes
    }

    /// `xPortGetMinimumEverFreeHeapSize`.
    #[must_use]
    pub const fn minimum_ever_free_bytes(&self) -> usize {
        self.minimum_ever_free
    }

    /// `xNumberOfSuccessfulAllocations`.
    #[must_use]
    pub const fn allocations(&self) -> usize {
        self.allocations
    }

    /// `xNumberOfSuccessfulFrees`.
    #[must_use]
    pub const fn frees(&self) -> usize {
        self.frees
    }

    /// How many blocks the free list holds, and the largest of them —
    /// `vPortGetHeapStats`' two interesting fields, and the pair that says
    /// how fragmented the arena is when `free_bytes` alone cannot.
    #[must_use]
    pub fn free_list_shape(&self) -> (usize, usize) {
        let mut count = 0usize;
        let mut largest = 0usize;
        let mut block = self.start_next;
        // The walk `alloc` makes: one read a header, stopping at the marker or
        // at a link that is not in the arena.
        while block != self.end {
            let Some((next, raw)) = self.header(block) else {
                break;
            };
            // A free block has the bit clear, so one that does not is where a
            // corrupt list stops meaning anything -- and testing the bit is
            // cheaper than masking it off every size.
            if (raw & Self::ALLOCATED_BIT) != 0 {
                break;
            }
            count = count.wrapping_add(1);
            largest = largest.max(raw);
            // As `alloc`: a link that does not go up the arena is corrupt.
            if next <= block {
                break;
            }
            block = next;
        }
        // A marker is on the C's list until a block is freed against it, and
        // is counted there until then. It stays on this one.
        if self.folded != 0 {
            count = count.saturating_sub(usize::from(self.folded));
        }
        (count, largest)
    }
}

/// The footprint identity, checked ON EVERY TARGET the gate builds.
///
/// A `Heap4` costs its arena plus a FIXED bookkeeping block — the free
/// counters, the two sentinels and the init flag — and nothing that grows
/// with `N`. A host test can print the bytes but cannot prove this for a
/// 32-bit target, because `size_of` there answers about the host's
/// pointers. A `const` assertion can: it is evaluated by the compiler for
/// whichever target is being built, so `kairos check`'s four bare-metal
/// rungs verify it on ARMv7-M, ARMv8-M and both RISC-V profiles.
///
/// Expressed as an identity rather than a literal because the literal
/// differs by pointer width, and a number that has to be edited per target
/// is a number that stops being checked.
const _: () = {
    let small = size_of::<Heap4<1024, 8, 8>>() - 1024;
    let large = size_of::<Heap4<8192, 8, 8>>() - 8192;
    assert!(
        small == large,
        "heap_4's bookkeeping grew with the arena: it is not fixed overhead"
    );
};

const _: () = {
    let thirty_two = Heap4::<1024, 8, 8>::STRUCT_SIZE;
    let sixty_four = Heap4::<1024, 8, 16>::STRUCT_SIZE;
    // The header is one pointer plus one `size_t`, so the 64-bit geometry
    // costs exactly twice the 32-bit one — and the minimum block, which is
    // twice the header, moves with it. This is the line a firmware sizing
    // an arena needs, and it is asserted rather than described.
    assert!(sixty_four == thirty_two * 2);
    assert!(Heap4::<1024, 8, 8>::MINIMUM_BLOCK_SIZE == thirty_two * 2);
    assert!(Heap4::<1024, 8, 16>::MINIMUM_BLOCK_SIZE == sixty_four * 2);
};

impl<const N: usize, const ALIGN: usize, const LINK: usize> Default for Heap4<N, ALIGN, LINK> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    reason = "a test asserts; the crate's deny-by-default is for library code"
)]
mod protector_tests {
    //! The refusals that need a FORGED offset.
    //!
    //! [`Block`] has no public constructor, deliberately: inventing one is the
    //! bug the generation exists to catch. These live here, where the fields
    //! are in scope, rather than widening the real API so an integration test
    //! can reach them. The cases a caller could reach with a real handle --
    //! double free, freeing a reallocated block -- are in `tests/protector.rs`.

    use super::{Block, Heap4};
    use rusty_rtos_core::error::Error;

    const TOTAL: usize = 8192;
    const ALIGN: usize = 8;
    const LINK: usize = 8;

    type Heap = Heap4<TOTAL, ALIGN, LINK>;

    /// A handle no honest caller could hold.
    const fn forged(offset: u64, generation: u32) -> Block {
        Block {
            offset: offset as u32,
            generation,
        }
    }

    /// The payload must begin AFTER the header it follows.
    ///
    /// `STRUCT_SIZE` is what `alloc` adds to a block's offset to reach the
    /// user's, and `2 * WORD` is what the header physically occupies. This
    /// file used to store two `u64`s whatever `LINK` said, so at `LINK = 8`
    /// -- `sizeof( BlockLink_t )` on every 32-bit target FreeRTOS runs on,
    /// and the geometry THIS MODULE is declared with -- the header took
    /// sixteen bytes while `STRUCT_SIZE` claimed eight. The payload began ON
    /// the size word, so the caller's first write destroyed the block's own
    /// length. Written as an assertion it read:
    ///
    /// ```text
    /// the payload starts at 8 but the header this block owns runs to 16;
    /// the caller's first write lands on the size word at 8
    /// ```
    #[test]
    fn the_payload_begins_after_the_header_it_follows() {
        let mut heap = Heap::new();
        let block = heap.alloc(8).expect("room for 8 bytes");
        let user = block.offset();
        let chosen = user - Heap::STRUCT_SIZE as u64;
        let header_ends = chosen + 2 * Heap::WORD as u64;

        assert!(
            user >= header_ends,
            "the payload starts at {user} but the header this block owns              runs to {header_ends}; the caller's first write lands on the              size word at {}",
            chosen + Heap::WORD as u64,
        );
        assert_eq!(Heap::WORD, 4, "a LINK of 8 stores 32-bit words");
    }

    /// The narrow header round-trips under churn.
    ///
    /// The arithmetic above proves the payload clears the header; this
    /// proves the header SURVIVES, which is the other half. Under the old
    /// fixed-width store every 8-byte header write also wrote the eight
    /// bytes after it, so a neighbour's link or length was overwritten and
    /// the arena could not coalesce back to one block.
    #[test]
    fn the_narrow_header_survives_a_full_cycle() {
        let mut heap = Heap::new();
        // `heap_4` builds its free list lazily, as `prvHeapInit` does on the
        // first `pvPortMalloc`, so the arena reads zero free until something
        // has been asked of it. Take the baseline after that, not before.
        let first = heap.alloc(24).expect("the arena had room");
        heap.free(first).expect("freed");
        let before = heap.free_bytes();
        let mut held = [None; 24];
        for cell in &mut held {
            *cell = heap.alloc(24);
            assert!(cell.is_some(), "the arena had room");
        }
        // Give them back out of order, so coalescing runs in both
        // directions rather than just unwinding the allocations.
        for i in (0..held.len()).step_by(2) {
            let slot = held.get_mut(i).and_then(Option::take).expect("held");
            assert_eq!(heap.free(slot), Ok(()));
        }
        for cell in &mut held {
            if let Some(slot) = cell.take() {
                assert_eq!(heap.free(slot), Ok(()));
            }
        }
        assert_eq!(heap.free_bytes(), before, "every byte came back");
        assert_eq!(
            heap.free_list_shape().0,
            1,
            "the arena coalesced back to a single block"
        );
    }

    /// The largest request, and the first one past it.
    ///
    /// One comparison stands for the C's zero, overflow and allocated-bit
    /// tests, so the edge it puts them on is worth pinning: the biggest block
    /// size that leaves the bit clear, and not one alignment step more.
    #[test]
    fn the_largest_request_leaves_the_allocated_bit_clear() {
        let round = |wanted: usize| (wanted + Heap::STRUCT_SIZE).next_multiple_of(ALIGN);
        assert_eq!(
            round(Heap::MAXIMUM_REQUEST),
            Heap::ALLOCATED_BIT - ALIGN,
            "the largest request is the largest that fits under the bit"
        );
        assert_eq!(round(Heap::MAXIMUM_REQUEST + 1), Heap::ALLOCATED_BIT);

        let mut heap = Heap::new();
        for refused in [
            0,
            Heap::MAXIMUM_REQUEST,
            Heap::MAXIMUM_REQUEST + 1,
            Heap::ALLOCATED_BIT,
            usize::MAX - ALIGN,
            usize::MAX,
        ] {
            assert_eq!(heap.alloc(refused), None, "{refused}");
        }
        assert!(heap.alloc(1).is_some(), "and the smallest is not");
    }

    /// An interior offset is refused -- and this is the case `heap_4.c` does
    /// NOT catch.
    ///
    /// `heapVALIDATE_BLOCK_POINTER` only range-checks, so a pointer into the
    /// middle of a live block is inside the heap, passes, and is then used to
    /// read a header out of user data. A block start is always aligned, so an
    /// offset that is not cannot name one -- the cheapest possible refusal.
    #[test]
    fn an_interior_offset_is_refused() {
        let mut heap = Heap::new();
        let block = heap.alloc(128).expect("room for 128 bytes");

        let interior = forged(block.offset().saturating_add(1), block.generation());
        assert_eq!(heap.free(interior), Err(Error::InvalidArgument));

        assert_eq!(heap.free(block), Ok(()), "the real one still frees");
    }

    /// `offset_of` at both ends of the arena, and one step past each.
    ///
    /// One comparison answers for both, so the low side is the one to pin: an
    /// address under the base has to wrap to something refused, not to
    /// something small.
    #[test]
    fn a_pointer_from_outside_the_arena_has_no_offset() {
        let mut heap = Heap::new();
        let base = heap.address_of(0).expect("the first byte").as_ptr();
        let end = base.wrapping_add(TOTAL);
        assert_eq!(heap.offset_of(base), Some(0));
        assert_eq!(
            heap.offset_of(end.wrapping_sub(1)),
            Some(TOTAL as u64 - 1),
            "the last byte is in it"
        );
        for outside in [
            end,
            base.wrapping_sub(1),
            base.wrapping_sub(TOTAL),
            core::ptr::null_mut(),
            core::ptr::null_mut::<u8>().wrapping_sub(1),
        ] {
            assert_eq!(heap.offset_of(outside), None);
        }
        assert_eq!(heap.address_of(TOTAL as u64), None);
        assert_eq!(heap.address_of(u64::MAX), None);
    }

    /// Which single regions are accepted, and what they leave free, over every
    /// start and size around a small arena and the ends of the range.
    ///
    /// The expectation is `vPortDefineHeapRegions` step by step, losses taken
    /// out of the size as the C takes them, so the shorter arithmetic in
    /// `define_regions` has something to disagree with.
    #[test]
    fn a_region_is_judged_as_the_c_judges_it() {
        const SMALL: usize = 64;
        let edge = [usize::MAX - 9, usize::MAX - 8, usize::MAX - 1, usize::MAX];
        let mut accepted = 0;
        for start in (0..SMALL + 12).chain(edge) {
            for size in (0..SMALL + 12).chain(edge) {
                let aligned = start.saturating_add(ALIGN - 1) & !(ALIGN - 1);
                let left = size.saturating_sub(aligned - start.min(aligned));
                let top = aligned.saturating_add(left);
                let end = top.saturating_sub(LINK) & !(ALIGN - 1);
                let fits = top <= SMALL && end > aligned;

                let mut heap: Heap4<SMALL, ALIGN, LINK> = Heap4::new();
                let got = heap.define_regions(&[super::Region::new(start, size)]);
                assert_eq!(got.is_ok(), fits, "start {start} size {size}");
                if fits {
                    accepted += 1;
                    assert_eq!(heap.free_bytes(), end - aligned);
                    assert_eq!(heap.free_list_shape(), (1, end - aligned));
                }
            }
        }
        assert!(accepted > 500, "only {accepted} regions were good ones");
    }

    /// Three live blocks with a free one between each, so the free list is
    /// `[at(0), at(1), at(2), the tail]`, and the live blocks to free.
    fn holed() -> (Heap, [usize; 3], [Block; 3]) {
        let mut heap = Heap::new();
        let mut take = || heap.alloc(64).expect("room for 64 bytes");
        let holes = [take(), take(), take(), take(), take(), take()];
        let [a, x, b, y, c, z] = holes;
        for hole in [a, b, c] {
            assert_eq!(heap.free(hole), Ok(()));
        }
        assert_eq!(heap.free_list_shape().0, 4);
        let at = [a, b, c].map(|hole| hole.offset as usize - Heap::STRUCT_SIZE);
        (heap, at, [x, y, z])
    }

    /// A free-list link that does not go UP the arena is a corrupt one.
    ///
    /// The list is in address order, so a link back to an earlier block, or to
    /// itself, is a list with no end in it. Every walk has to notice, because
    /// the alternative is not a wrong answer but a core that never comes back:
    /// this test used to hang rather than fail. What a caller who overran a
    /// block can write there is anything at all.
    #[test]
    fn a_link_that_goes_backwards_is_refused_by_every_walk() {
        for target in 0..3 {
            let (mut heap, at, [x, y, z]) = holed();
            let [.., last] = at;
            heap.set_next(last, *at.get(target).expect("one of the three"));
            let before = (heap.free_bytes(), heap.frees(), heap.allocations());

            // Past the bad link: refused, and nothing has been counted.
            assert_eq!(heap.alloc(1024), None);
            assert_eq!(heap.free(z), Err(Error::NotActive));
            assert_eq!(heap.free_raw(z.offset()), Err(Error::NotActive));
            assert_eq!(
                (heap.free_bytes(), heap.frees(), heap.allocations()),
                before
            );
            assert_eq!(heap.free_list_shape().0, 3, "what comes before it");

            // Before it: the walk never gets that far, so these still work.
            let first = heap.alloc(64).expect("the first hole");
            assert_eq!(heap.free(first), Ok(()));
            assert_eq!(heap.free(y), Ok(()));
            assert_eq!(heap.free(x), Ok(()));

            // Those two joined every hole into one block, and the bad link is
            // now its own: what follows it is inside it, or below it.
            assert_eq!(heap.alloc(64), None);
        }
    }

    /// Run `work`, or fail after ten seconds: what these tests look for is a
    /// walk that never comes back, and a test that hangs says nothing.
    fn returns<T: Send + 'static>(
        what: &'static str,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        extern crate std;
        use std::{sync::mpsc, thread, time::Duration};
        let (done, wait) = mpsc::channel();
        thread::spawn(move || done.send(work()));
        wait.recv_timeout(Duration::from_secs(10)).expect(what)
    }

    /// A link into the block's own header is one that does not go up either.
    ///
    /// The walk clears the low bits of a link, because a header starts on a
    /// word. So the link to refuse is not only the block itself: one, two or
    /// three past it land on it again.
    #[test]
    fn a_link_into_its_own_header_is_refused() {
        for low in 0..8 {
            let answer = returns("alloc went round for ever", move || {
                let (mut heap, at, _) = holed();
                let [first, ..] = at;
                heap.set_next(first, first + low);
                (heap.alloc(1024), heap.free_list_shape().0)
            });
            assert_eq!(answer.0, None, "a link to itself plus {low}");
            assert!(answer.1 < 4, "a link to itself plus {low}");
        }
    }

    /// No word at all in a free block's link makes a walk endless, for either
    /// header width: each value a small arena can hold, and the ends of the
    /// range.
    #[test]
    fn no_link_makes_a_walk_endless() {
        fn every<const WIDE: usize>() {
            const SMALL: usize = 512;
            let ends = [1 << 31, u32::MAX as usize - 1, usize::MAX - 4, usize::MAX];
            for link in (0..SMALL + 12).chain(ends) {
                for hole in 0..2 {
                    let mut heap: Heap4<SMALL, ALIGN, WIDE> = Heap4::new();
                    let mut take = || heap.alloc(40).expect("room for 40 bytes");
                    let [a, x, b, y] = [take(), take(), take(), take()];
                    assert_eq!(heap.free(a), Ok(()));
                    assert_eq!(heap.free(b), Ok(()));
                    let holes = [a, b].map(|b| b.offset as usize - 2 * (WIDE / 2));
                    heap.set_next(*holes.get(hole).expect("one of two"), link);

                    // What they answer is for the tests above. That they
                    // answer, and that no block passes the end, is for here.
                    let _ = heap.free_list_shape();
                    for wanted in [48, 100, 200] {
                        if let Some(got) = heap.alloc(wanted) {
                            assert!(got.offset as usize + wanted <= SMALL);
                        }
                    }
                    let _ = heap.free(y);
                    let _ = heap.free_raw(x.offset());
                    let _ = heap.alloc(48);
                }
            }
        }
        returns("a walk went round for ever", || {
            every::<8>();
            every::<16>();
        });
    }

    /// A size word wider than a register is not an allocated block's.
    ///
    /// Only a 32-bit part modelling the 16-byte header can meet one, so this
    /// runs only where a `usize` is four bytes, which CI has a job for; the
    /// rule itself is tested on every host, below. What is behind a forged or a
    /// stale offset is somebody's data, and data with anything in the high
    /// half used to read as a block with the allocated bit set: the free went
    /// through, and two gigabytes were added to the total.
    #[cfg(target_pointer_width = "32")]
    #[test]
    fn a_size_wider_than_a_register_is_not_an_allocated_block() {
        type Wide = Heap4<4096, ALIGN, 16>;
        fn poke(heap: &mut Wide, at: usize, word: u64) {
            let slot = heap.store.0.get_mut(at..at + 8).expect("in the arena");
            slot.copy_from_slice(&word.to_ne_bytes());
        }
        // The last five have bit 31, which is where the allocated bit is.
        for word in [
            1 << 32,
            0x1234_5678_0000_0040,
            1 << 63,
            u64::MAX,
            1 << 31,
            0x8000_0040,
            0x8000_0000_8000_0040,
            0x8000_0040_8000_0040,
        ] {
            let mut heap = Wide::new();
            let live = heap.alloc(256).expect("room for 256 bytes");
            let other = heap.alloc(64).expect("room for 64 bytes");
            let at = live.offset as usize;
            let before = (heap.free_bytes(), heap.frees());

            // An offset into the block's own bytes, with that word before it.
            poke(&mut heap, at + 56, word);
            assert_eq!(heap.free_raw(at as u64 + 64), Err(Error::Gone), "{word:#x}");
            // A handle whose generation still matches, and its size does not.
            poke(&mut heap, at - 8, word);
            assert_eq!(heap.free(live), Err(Error::Gone), "{word:#x}");
            assert_eq!((heap.free_bytes(), heap.frees()), before);

            // On the free list it is a block with nothing in it.
            poke(&mut heap, at - 8, 0x7fff_feef_8000_0110);
            assert_eq!(heap.free(live), Ok(()));
            poke(&mut heap, at - 8, word);
            let got = heap.alloc(200).expect("from the tail");
            assert!(got.offset > other.offset, "{word:#x}");
            assert_eq!(heap.free(got), Ok(()));
            assert!(heap.free_list_shape().1 < 4096, "{word:#x}");
        }
    }

    /// What a 32-bit part makes of an eight-byte size word, on any host.
    ///
    /// Each size that part can have comes back as it was, and a word that is
    /// not one of those, by a single bit or by a whole half, is no size.
    /// Nor is one value twice over, which is what a filled buffer holds.
    #[test]
    fn a_wide_size_word_is_what_a_narrow_register_wrote_or_nothing() {
        use super::{size_in_arena, size_in_register};
        const BIT: u64 = 1 << 31;
        for size in [0, 8, 0x40, 272, 0x1234_5678, BIT - 8] {
            for raw in [size, size | BIT] {
                let word = size_in_arena(raw, 32);
                assert_eq!(size_in_register(word, 32), raw, "{raw:#x}");
                for bit in 0..64 {
                    let wrong = word ^ 1 << bit;
                    assert_eq!(size_in_register(wrong, 32), 0, "{wrong:#x}");
                }
                for data in [raw, raw << 32, raw << 32 | raw] {
                    assert_eq!(size_in_register(data, 32), 0, "{data:#x}");
                }
                // Where the register is as wide as the word, it IS the word.
                for word in [raw, word, !word] {
                    assert_eq!(size_in_register(word, 64), word);
                    assert_eq!(size_in_arena(word, 64), word);
                }
            }
        }
    }

    /// A region may not start on the marker of the one before it.
    ///
    /// Judged by address order alone it can: the marker is a header, and a
    /// 16-byte one on 8-byte alignment has a second boundary inside it. The
    /// block laid out there would write over the marker's size.
    #[test]
    fn a_region_on_the_marker_before_it_is_refused() {
        fn pair<const WIDE: usize>(second: usize) -> Result<(), Error> {
            let mut heap: Heap4<512, ALIGN, WIDE> = Heap4::new();
            let regions = [
                super::Region::new(0, 104),
                super::Region::new(second, 512 - second),
            ];
            heap.define_regions(&regions)
        }
        // The marker is at 88, and runs to 104: that is where the next may go.
        assert_eq!(pair::<16>(96), Err(Error::InvalidArgument));
        assert_eq!(pair::<16>(104), Ok(()), "abutting is allowed");
        // Eight bytes at 96, so the same.
        assert_eq!(pair::<8>(96), Err(Error::InvalidArgument));
        assert_eq!(pair::<8>(104), Ok(()));
    }

    /// A region must have room for a block's header, not merely for a byte.
    ///
    /// The marker's place is aligned down to `ALIGN`, so where a header is
    /// wider than that the block below it can come out smaller than the header
    /// it needs, and writing that header writes over the marker. Every start
    /// and size in a small arena: what is accepted has to leave its marker
    /// alone.
    #[test]
    fn a_region_too_small_for_a_header_is_refused() {
        fn every<const BOUNDARY: usize, const WIDE: usize>() -> usize {
            const SMALL: usize = 96;
            let mut accepted = 0;
            for start in 0..SMALL {
                for size in 0..=SMALL - start {
                    let mut heap: Heap4<SMALL, BOUNDARY, WIDE> = Heap4::new();
                    if heap.define_regions(&[super::Region::new(start, size)]) == Ok(()) {
                        accepted += 1;
                        let what = (BOUNDARY, WIDE, start, size);
                        let none = Heap4::<SMALL, BOUNDARY, WIDE>::NONE;
                        assert_eq!(heap.header_of(heap.end), (none, 0), "{what:?}");
                        assert!(heap.free_bytes() >= WIDE, "{what:?}");
                    }
                }
            }
            accepted
        }
        for accepted in [every::<8, 8>(), every::<8, 16>(), every::<4, 8>()] {
            assert!(accepted > 1000, "only {accepted} regions were good ones");
        }
    }

    /// A block may not be handed out past the end of the arena.
    ///
    /// A free block's size is a word in the arena like any other, so an
    /// overrun can make it say anything. Believing it lends the caller memory
    /// that is not this heap's, which is the one thing worse than refusing.
    #[test]
    fn a_block_that_claims_to_pass_the_end_is_refused() {
        let mut heap = Heap::new();
        // Fill it, then free every other block: plenty free, no two together.
        let mut held = [None; 200];
        for cell in &mut held {
            *cell = heap.alloc(64);
        }
        for block in held.iter().step_by(2).flatten() {
            assert_eq!(heap.free(*block), Ok(()));
        }
        assert!(heap.free_bytes() > 2048);
        assert_eq!(heap.alloc(1024), None, "it is all in small pieces");

        // The last piece, overwritten to look large enough.
        let mut last = heap.start_next;
        while heap.next_of(last) != heap.end {
            last = heap.next_of(last);
        }
        let room = heap.end - last;
        for claims in [room + ALIGN, 2048, TOTAL, Heap::ALLOCATED_BIT - ALIGN] {
            heap.set_raw_size(last, claims);
            assert_eq!(heap.alloc(1024), None, "claims {claims} of {room}");
            assert_eq!(heap.alloc(room), None, "claims {claims} of {room}");
        }
        // And what is really there is still to be had.
        heap.set_raw_size(last, room);
        assert!(heap.alloc(room - Heap::STRUCT_SIZE).is_some());
    }

    /// A block may not be handed out past what follows it on the free list.
    ///
    /// With one arena that is a corrupt size swallowing the blocks up to the
    /// next free one. With regions it is worse: what follows a region is a gap,
    /// which is not this heap's memory at all, and the end of the LAST region
    /// is no bound on a block in the first.
    #[test]
    fn a_block_that_claims_to_reach_the_next_free_one_is_refused() {
        const FIRST: usize = 1024;
        const SECOND: usize = 4096;
        let regions = [
            super::Region::new(0, FIRST),
            super::Region::new(SECOND, FIRST),
        ];
        let marker = FIRST - Heap::STRUCT_SIZE;
        for claims in (marker + ALIGN..=SECOND + marker).step_by(ALIGN) {
            let mut heap = Heap::new();
            assert_eq!(heap.define_regions(&regions), Ok(()));
            heap.set_raw_size(0, claims);
            let before = heap.free_bytes();
            assert_eq!(heap.alloc(FIRST), None, "claims {claims} of {marker}");
            assert_eq!(heap.free_bytes(), before);
        }

        // The same inside one arena, over the live block and the hole after it.
        let (mut heap, [first, second, _], _) = holed();
        heap.set_raw_size(first, second - first + ALIGN);
        assert_eq!(heap.alloc(80), None);
    }

    /// The bound is still there once a region has been used.
    ///
    /// The C folds a region's marker into the block that ends at it, and then
    /// what follows that block on the list is the NEXT region: the gap is
    /// inside the bound. One alloc and one free was enough. So the marker stays
    /// on the list here, where it is what every block below it is held to.
    #[test]
    fn a_used_region_still_ends_where_it_did() {
        const FIRST: usize = 1024;
        const SECOND: usize = 4096;
        let marker = FIRST - Heap::STRUCT_SIZE;
        for claims in (marker + ALIGN..=TOTAL).step_by(ALIGN) {
            let mut heap = Heap::new();
            let regions = [
                super::Region::new(0, FIRST),
                super::Region::new(SECOND, FIRST),
            ];
            assert_eq!(heap.define_regions(&regions), Ok(()));
            let all = heap.alloc(marker - Heap::STRUCT_SIZE).expect("all of it");
            assert_eq!(all.offset, 8);
            assert_eq!(heap.free(all), Ok(()));

            heap.set_raw_size(0, claims);
            assert_eq!(heap.alloc(FIRST), None, "claims {claims} of {marker}");
        }
    }

    /// The count of free blocks is the C's, markers and all.
    ///
    /// `vPortGetHeapStats` counts what is on its list, and a marker is on it
    /// until a block is freed against it. Here it stays on for good.
    #[test]
    fn a_marker_is_counted_until_a_block_is_freed_against_it() {
        let mut heap = Heap::new();
        let regions = [
            super::Region::new(0, 1024),
            super::Region::new(2048, 1024),
            super::Region::new(4096, 1024),
        ];
        assert_eq!(heap.define_regions(&regions), Ok(()));
        assert_eq!(heap.free_list_shape(), (5, 1016), "three and two markers");
        let first = heap.alloc(1008).expect("the first region");
        assert_eq!(heap.free_list_shape(), (4, 1016));
        let second = heap.alloc(1008).expect("the second");
        assert_eq!(heap.free_list_shape(), (3, 1016));
        assert_eq!(heap.free(first), Ok(()));
        assert_eq!(heap.free_list_shape(), (3, 1016), "one marker folded in");
        assert_eq!(heap.free(second), Ok(()));
        assert_eq!(heap.free_list_shape(), (3, 1016), "and the other");
        for left in (0..3).rev() {
            assert!(heap.alloc(1008).is_some());
            assert_eq!(heap.free_list_shape().0, left, "neither comes back");
        }
    }

    /// A block is not joined to the marker below it, whatever that claims.
    ///
    /// The marker's size is what would say it reaches the next region, so the
    /// one that spans the gap exactly is the one to refuse; and one less, since
    /// the link to a marker is one more than where it is.
    #[test]
    fn a_marker_that_claims_the_gap_takes_nothing_with_it() {
        let marker = 1024 - Heap::STRUCT_SIZE;
        for claims in [4096 - marker, 4096 - marker - 1] {
            let mut heap = Heap::new();
            let regions = [super::Region::new(0, 1024), super::Region::new(4096, 1024)];
            assert_eq!(heap.define_regions(&regions), Ok(()));
            let first = heap.alloc(1008).expect("the first region");
            let second = heap.alloc(1008).expect("the second");
            heap.set_raw_size(marker, claims);
            assert_eq!(heap.free(second), Ok(()));
            // Refused while the marker lies, and all there when it does not.
            assert_eq!(heap.alloc(1008), None);
            heap.set_raw_size(marker, 0);
            assert_eq!(heap.alloc(1008).map(Block::offset), Some(4104));
            assert_eq!(heap.free(first), Ok(()));
        }
    }

    /// No single wrong size, in any header, puts a block across a gap.
    ///
    /// Every header there is -- free, live, and the markers -- given every size
    /// a small arena can hold and the ends of the range, in a heap that is
    /// fresh, one that has been used and emptied, and one with blocks live in
    /// it. Then everything live is freed and the heap is asked for all it will
    /// give. What comes back may be wrong, but it is inside a region.
    #[test]
    fn no_size_puts_a_block_across_a_gap() {
        const SMALL: usize = 512;
        // Unaligned ones too: the gaps are 104..160 and 258..320.
        const REGIONS: [super::Region; 3] = [
            super::Region::new(0, 104),
            super::Region::new(160, 98),
            super::Region::new(320, 192),
        ];

        fn state<const WIDE: usize>(
            used: usize,
        ) -> (Heap4<SMALL, ALIGN, WIDE>, [Option<Block>; 16]) {
            let mut heap = Heap4::new();
            assert_eq!(heap.define_regions(&REGIONS), Ok(()));
            let mut held = [None; 16];
            if used > 0 {
                for cell in &mut held {
                    *cell = heap.alloc(24);
                }
                // All of them back, or every other one from either end.
                for (i, cell) in held.iter_mut().enumerate() {
                    if used == 1 || i % 2 == used % 2 {
                        if let Some(block) = cell.take() {
                            assert_eq!(heap.free(block), Ok(()));
                        }
                    }
                }
            }
            (heap, held)
        }

        fn every<const WIDE: usize>() -> usize {
            let ends = [1 << 30, (1 << 31) - 8, usize::MAX / 2 - 7];
            let mut served = 0;
            for used in 0..4 {
                let (heap, _) = state::<WIDE>(used);
                let ours = |at: usize| {
                    REGIONS
                        .iter()
                        .any(|r| at >= r.start && at + WIDE <= r.start + r.size)
                };
                for at in (0..SMALL).step_by(ALIGN).filter(|at| ours(*at)) {
                    let live = heap.header_of(at).1 & Heap4::<SMALL, ALIGN, WIDE>::ALLOCATED_BIT;
                    for claims in (0..SMALL + ALIGN).chain(ends) {
                        let (mut heap, mut held) = state::<WIDE>(used);
                        heap.set_raw_size(at, claims | live);
                        for cell in &mut held {
                            if let Some(block) = cell.take() {
                                let _ = heap.free(block);
                            }
                        }
                        for wanted in [200, 120, 60, 24, 24, 24, 24, 8, 8, 8] {
                            let Some(got) = heap.alloc(wanted) else {
                                continue;
                            };
                            served += 1;
                            let from = got.offset as usize;
                            assert!(
                                REGIONS.iter().any(|r| {
                                    from >= r.start && from + wanted <= r.start + r.size
                                }),
                                "{wanted} bytes at {from}: header {at} claims {claims}, \
                                 state {used}, LINK {WIDE}"
                            );
                        }
                    }
                }
            }
            served
        }
        assert!(every::<8>() > 100_000);
        assert!(every::<16>() > 100_000);
    }

    /// An offset past the arena is refused rather than silently ignored.
    #[test]
    fn an_offset_past_the_arena_is_refused() {
        let mut heap = Heap::new();
        let _ = heap.alloc(64).expect("lay the arena out");
        let bogus = forged(TOTAL as u64 + ALIGN as u64, 1);
        assert_eq!(heap.free(bogus), Err(Error::InvalidArgument));
    }

    /// An offset too small to carry a header behind it is refused.
    #[test]
    fn an_offset_below_the_first_header_is_refused() {
        let mut heap = Heap::new();
        let _ = heap.alloc(64).expect("lay the arena out");
        assert_eq!(heap.free(forged(0, 1)), Err(Error::InvalidArgument));
    }

    /// An aligned, in-range offset that was never allocated is `Gone`.
    ///
    /// It lands inside the one big free block, whose allocated bit is clear --
    /// which is the check that catches it, and the reason the allocated bit is
    /// tested BEFORE the generation: a free block's link word holds a next
    /// pointer, and reading that as a generation is how this check would fool
    /// itself.
    #[test]
    fn an_offset_that_was_never_allocated_is_refused() {
        let mut heap = Heap::new();
        let live = heap.alloc(64).expect("room for 64 bytes");
        let never = forged(live.offset().saturating_add(1024), 1);
        assert_eq!(heap.free(never), Err(Error::Gone));
        assert_eq!(heap.free(live), Ok(()));
    }

    /// A right offset with a wrong generation is refused.
    ///
    /// The narrowest case: everything about the handle is correct except which
    /// allocation it names.
    #[test]
    fn the_right_offset_with_the_wrong_generation_is_refused() {
        let mut heap = Heap::new();
        let block = heap.alloc(64).expect("room for 64 bytes");

        let wrong = forged(block.offset(), block.generation().wrapping_add(1));
        assert_eq!(heap.free(wrong), Err(Error::Gone));
        assert_eq!(heap.free(block), Ok(()));
    }
}
