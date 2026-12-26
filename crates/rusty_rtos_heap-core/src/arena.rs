//! The bytes a heap hands out, on an eight-byte boundary.

/// `ucHeap`, aligned.
///
/// The offsets these heaps answer are multiples of `portBYTE_ALIGNMENT` from
/// the arena's BASE, so they say something about an address only if the base
/// is on the boundary too. FreeRTOS arranges that at run time, by rounding the
/// start of `ucHeap` up. Here it is the type's job: without it the field sits
/// wherever the struct's layout puts it, which was four bytes off on a 32-bit
/// target for `heap_1`, and anywhere at all for a `heap_4` whose length is not
/// a multiple of eight.
///
/// Eight is `portBYTE_ALIGNMENT` on every port this family has. `repr(align)`
/// cannot take a const parameter, so a caller asking for sixteen still gets
/// offsets on sixteen from a base on eight.
#[derive(Debug)]
#[repr(align(8))]
pub(crate) struct Arena<const N: usize>(pub(crate) [u8; N]);
