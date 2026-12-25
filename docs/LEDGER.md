# rusty_rtos_heap — the ledger

Every number this package claims, with the run that produced it. A row
without a method is not a number. Counters before clocks; an external oracle
before a self-metric; the method line names the machine, the pinning, the arm
order and the null-arm floor for anything timed.

## Every allocator, in instructions (2026-12-24, corrected 2026-12-25)

**Method.** `bench/rv32-ir`: rv32imac, `-O2`, one codegen unit, no LTO, rustc
1.98.0, QEMU `-icount shift=0`, `minstret` around each row. The same source
gives the same number, run twice to check. Every row folds its answers into an
anchor and all 27 are equal at both ends. `LINK = 8`, the geometry that ships,
on every heap_4 and heap_5 row except `w_mix`, which is `LINK = 16`. These are
instruction counts, not times.

**Before** is the library at `9df06a7`, the commit that adds the bench.
**After** is `52fc803`, with every defect fix and its cost included: a review of
`72d9b3b` found that alloc could still go round a corrupt list for ever, and
three smaller things, and the four fixes for them move this table a little.
`c_mix` was counted with the bench of `93821d0`, which stops its anchor depending
on where the arena is linked.

| row | before | after | |
|---|---:|---:|---:|
| `h4_mix` | 6,325,601 | 2,647,365 | -58.1% |
| `h4_pair` | 7,100,038 | 2,900,037 | -59.2% |
| `h4_walk` | 10,186,022 | 2,954,022 | -71.0% |
| `h4_exact` | 980,623 | 446,223 | -54.5% |
| `st_long` | 1,532,813 | 566,213 | -63.1% |
| `st_short` | 1,320,013 | 660,013 | -50.0% |
| `h4_refuse` | 790,205 | 735,083 | -7.0% |
| `w_mix` | 9,211,974 | 3,304,049 | -64.1% |
| `c_mix` | 5,822,314 | 2,235,438 | -61.6% |
| `c_refuse` | 535,020 | 420,020 | -21.5% |
| `fw_mix` | 16,779,223 | 5,370,667 | -68.0% |
| `h5_new4` | 485,815 | 461,615 | -5.0% |
| `h5_new1` | 448,215 | 442,815 | -1.2% |
| `h5_bad` | 530,826 | 516,426 | -2.7% |
| `h5_mix` | 6,625,507 | 2,673,193 | -59.7% |
| `pool_mix` | 1,250,185 | 1,200,209 | -4.0% |
| `pool_burst` | 2,044,019 | 1,949,619 | -4.6% |
| `pool_bytes` | 1,960,033 | 1,960,033 | 0 |
| `pool_refuse` | 560,024 | 560,024 | 0 |
| `h1_even` | 880,026 | 760,026 | -13.6% |
| `h1_odd` | 897,521 | 760,021 | -15.3% |
| `h1_refuse` | 575,021 | 525,021 | -8.7% |
| `h1_bytes` | 1,020,108 | 960,103 | -5.9% |
| `h3_mix` | 2,719,222 | 2,463,747 | -9.4% |
| `h3_many` | 2,308,154 | 518,766 | -77.5% |
| `h3_bytes` | 980,015 | 980,015 | 0 |
| `h3_stats` | 304,214 | 304,214 | 0 |

### The wins

One commit each, measured against its parent on the row named. Every other row
that moved, in either direction, is in the commit's body.

| area | commit | what | row | before | after | |
|---|---|---|---|---:|---:|---:|
| header | `9f7f1e6` | a header word is one aligned load, not four byte loads | `h4_walk` | 10,186,022 | 5,089,022 | -50.0% |
| header | `a239ac0` | offsets and sizes are `usize` in registers, not `u64` | `h4_walk` | 5,089,022 | 3,423,022 | -32.7% |
| header | `9941234` | the bookkeeping sits in front of the arena | `h4_pair` | 2,960,035 | 2,880,037 | -2.7% |
| alloc | `430ca87` | two tests a node, one read of the block it stops on | `fw_mix` | 6,504,921 | 5,171,240 | -20.5% |
| alloc | `5a1db5f` | zero, overflow and the allocated bit are one comparison | `h4_pair` | 3,000,035 | 2,960,035 | -1.3% |
| free | `921a362` | one range check and one aligned header read | `h4_pair` | 3,620,035 | 3,160,035 | -12.7% |
| free | `e2c1d82` | both merges decided in registers, the header written once | `h4_pair` | 3,160,035 | 3,080,035 | -2.5% |
| free | `0195a3c` | the predecessor's header is an aligned read after the walk | `fw_mix` | 4,983,639 | 4,883,105 | -2.0% |
| free | `0c45778` | the forward merge is a difference, not a saturating sum | `h4_pair` | 3,080,035 | 3,000,035 | -2.6% |
| stats | `a4ddad3` | `free_list_shape` reads each header once | `st_long` | 687,213 | 526,013 | -23.5% |
| stats | `c176c3b` | it tests the allocated bit instead of masking it | `st_long` | 526,013 | 485,813 | -7.6% |
| binding | `4202a49` | `offset_of` tests both ends in one comparison | `c_refuse` | 465,020 | 400,020 | -14.0% |
| binding | `6ff2056` | `address_of` is non-null by construction | `fw_mix` | 4,851,746 | 4,841,680 | -0.2% |
| regions | `ba357cd` | a region is checked before it is aligned | `h5_new4` | 472,215 | 461,215 | -2.3% |
| regions | `5a39e65` | the region total does not saturate | `h5_new4` | 461,215 | 459,415 | -0.4% |
| pool | `b099446` | free counts the block where it pushes it | `pool_burst` | 2,044,019 | 1,986,419 | -2.8% |
| pool | `ded8924` | an empty pool is refused by the stack's bounds check | `pool_burst` | 1,986,419 | 1,949,619 | -1.9% |
| heap_1 | `4839e9e` | the request is rounded with a mask | `h1_odd` | 897,521 | 860,021 | -4.2% |
| heap_1 | `d604a5d` | the bound is asked of the room left | `h1_odd` | 860,021 | 820,021 | -4.7% |
| heap_1 | `4893ce1` | the count of allocations does not saturate | `h1_odd` | 820,021 | 760,021 | -7.3% |
| heap_1 | `deccbd9` | `bytes_mut` splits twice instead of summing an end | `h1_bytes` | 980,104 | 960,103 | -2.0% |
| heap_3 | `d9dee9f` | the free slot is looked for from where one can be | `h3_many` | 2,308,154 | 525,144 | -77.2% |
| heap_3 | `ca123cd` | the live byte count does not saturate | `h3_mix` | 2,493,825 | 2,463,747 | -1.2% |

### The defects, and what fixing them costs

| commit | defect | cost |
|---|---|---|
| `8a4084b` | the arena could start off `portBYTE_ALIGNMENT`, so the addresses did too | none: 27 rows unmoved |
| `8550eff` | `Heap1::address_of` gave a pointer good for one byte (Miri) | none: `h1_bytes` -3.9% |
| `9baaa7a` | a link pointing back or at itself was walked for ever; it said every walk was bounded, and alloc's was not until `bfc754c` | `h4_walk` +15.6%, `st_long` +16.6%, `st_short` +10.0%, `fw_mix` +11.2%, `c_mix` +4.3%, `h5_mix` +3.8%, `w_mix` +3.1%, `h4_mix` +2.9%; `h4_pair` -1.4%, `h4_exact` -2.2% |
| `ae5c5de` | at `LINK = 16` a region could start on the end marker before it | `h5_bad` +0.2% |
| `e2ef876` | a corrupt size could hand out a block past the end of the arena | `h4_exact` +0.7%, `h4_pair` +0.7%, `h4_mix` +0.4% |
| `bfc754c` | a link one to three past its own block still sent alloc round for ever | `h4_exact` +0.7%, `h4_pair` +0.7%, `h4_mix` and `w_mix` +0.05%; `h4_walk` 0, `c_mix` -0.3%, `h5_mix` -0.3%, `fw_mix` -0.2% |
| `48b6c71` | at `LINK = 16` on a 32-bit part, `a239ac0` let data with a high half pass for an allocated block | none: `w_mix` -0.4% |
| `bbaef28` | a region could be too small for its block's header, which then went over the marker | none: 27 rows unmoved |
| `52fc803` | a corrupt size could hand out a block across the gap between regions, or over live ones up to the next free block | `c_mix` +0.8%, `h4_exact` +0.7%, `h4_pair` +0.7%, `h5_mix` +0.7%, `h4_mix` +0.4%, `fw_mix` +0.4%, `w_mix` +0.3% |

Still not caught: a wrong size that ends before the next free block, and a size
written over the marker between two regions. Nothing in the header says what
either should have been.

The last four were run against `72d9b3b` in 20,000 random runs for each of three
geometries, one arena and several regions, on x86-64 and i686: every offset,
generation, counter and list shape the same, and the only region lists judged
differently were the ones `bbaef28` is about. 20,000 more runs of each with words
of the arena overwritten at random gave no hang and no block past the arena; the
same runs hang on `72d9b3b`.

### On a 64-bit host heap_4 costs more than it did

The work was steered by rv32. The same differential workload (`bench/heap4-ir`
and `bench/pool-ir`, `-O3`, LTO, callgrind, checksum and counts equal) at both
ends of the branch, counted again in one sitting on 2026-12-25:

| | before | after | |
|---|---:|---:|---:|
| heap_4, i686 | 4,915,452 | 3,953,284 | -19.6% |
| heap_4, x86-64 | 2,515,924 | 2,847,539 | **+13.2%** |
| pool, i686 | 1,284,842 | 1,324,849 | **+3.1%** |
| pool, x86-64 | 1,192,203 | 1,172,163 | -1.7% |

Three commits put x86-64 up: `9baaa7a`, the cyclic-link fix, by 260,690;
`9f7f1e6`, the mask that proves alignment on a machine that never needed the
proof, by 232,632; and `9941234`, the field order, by 211,779. The wins between
them took 296,000 back, and the last four fixes take 77,503 off x86-64 and put
72,259 on i686. The pool's rise on i686 is `b099446` and `ded8924`. No 64-bit or
x86 part ships, so nothing was traded for these.

### The pool against heap_4, from a bench that is in the repo

`bench/bands-ir`, sizes 256 to 512 against `Pool<512, 48>`, 10,014 allocations
and 9,986 frees in every arm:

| | heap_4 | pool | |
|---|---:|---:|---:|
| x86-64, `LINK = 16` | 3,199,114 | 1,175,192 | -63.3% |
| i686, `LINK = 8`, the geometry that ships | 3,352,549 | 1,288,160 | -61.6% |
| i686, `LINK = 16` | 4,056,885 | 1,288,160 | -68.2% |

This replaces -61.5% and -66.5%, which came from an edited `heap4-ir` that was
never committed, and which used the 16-byte header at both widths. With the
header a 32-bit part has, the pool's lead is no wider there than on the host.

### Refuted, with numbers

| idea | result |
|---|---|
| refuse a misaligned offset with a branch instead of a mask | `h4_walk` +37.5%, `h4_mix` +16.0%; with the mask as well, the same |
| `block != link` as free's alignment test | `h4_walk` +22.9%, `fw_mix` +14.4%, `h4_mix` +2.9% |
| free's walk carries its cursor already masked | `h4_pair` +11.7%, `h4_mix` +2.6%, `fw_mix` +1.7% |
| ask whether `prvHeapInit` has run only when a request does not fit | `h4_pair` -2.0%, but `fw_mix` +10.8% inline, +2.1% outlined; as a tail call `h4_refuse` +21.7% |
| the new alloc tail over the old walk | `h4_pair` -5.5%, `h4_walk` +5.5%; it wins with the new walk |
| alloc's last store through the walk's cursor; its tail outlined; a coarser mask; one shared exit | each worse than what landed: `h4_mix` -8.4%, -5.7%, (`h4_pair` -6.9%), -2.2%, against -11.8% |
| compare the links after the walk has moved on (cyclic-link fix) | `h4_walk` +24.2%, against +15.6% |
| take free's counts after the walk (cyclic-link fix) | `h4_pair` +2.8% |
| own-header link fix: `next <= block \| 3`; `next < block + 4` | `h4_walk` +13.6%; +6.8%; against 0 |
| own-header link fix: compare the cleared link, then follow it | `h4_pair` +11.2%, `h4_walk` +7.3% |
| own-header link fix: `NONE` for `xStart` in the carried bound | `h4_exact` +3.6%, or `c_mix` +1.4% with the test in `relink` |
| gap fix: the new comparison beside the two old ones | `h4_pair` +1.4%, against +0.7% |
| region fix: `end < start + header` with no constant to fold it | `h5_new4` +1.0%, against 0 |
| build `Heap5` inside its `Result` | `h5_bad` +155%, `h5_new4` +0.2% |
| both header words of a region in one store | `h5_new4` +0.35% |
| write each region's marker once | `h5_new4` -0.2%, `h5_new1` +0.4% |
| split the pool's `live` and generation test into two returns | `pool_bytes` +1.0%, others unmoved |
| fold heap_1's zero test into its bound | `h1_refuse` +11.4%, others unmoved |
| let heap_3's `allocations` and `frees` wrap | `h3_mix` -0.6%, not taken: they only grow, and would start again from zero |

`pool_bytes`, `pool_refuse`, `h3_bytes` and `h3_stats` did not move at all.

### Bookkeeping

`size_of::<Heap4<1024, 8, 8>>() - 1024` is **32** bytes on rv32imac and
thumbv7em and **56** on x86-64. The README said 56 for all of them. Heap1 is 8
and 16.

### Gate

`cargo test --workspace`: 57 passed, the committed C traces unchanged; 58 with
`--target i686-pc-windows-msvc`, where one test needs a four-byte `usize`. Clippy
with `-D warnings` and `cargo fmt --check`: clean. `cargo check` of both crates,
with and without `alloc`, on `thumbv7em-none-eabihf` and
`riscv32imac-unknown-none-elf`: passes. Nothing here has run on a chip.

## The build fact (2026-09-09)

| gate | result |
|---|---|
| `cargo check --workspace` on the host | passes at scaffold |
| `cargo check -p rusty_rtos_heap-core --no-default-features` and `--features alloc` on `thumbv7em-none-eabihf`, `thumbv8m.main-none-eabihf`, `riscv32imac-unknown-none-elf`, `riscv32imafc-unknown-none-elf` | passes at scaffold (`kairos check`) |
| `cargo clippy --workspace --all-targets -- -D warnings` under the workspace lint policy | clean at scaffold |
| `cargo deny check` | see the hardening plan's H-08 row |

At that date nothing here had been measured, and nothing had run on a chip.
