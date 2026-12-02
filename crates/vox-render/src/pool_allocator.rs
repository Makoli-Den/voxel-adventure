//! The mesh pool's sub-allocator: a buddy allocator over quad ranges (decision 0018, point 3).
//!
//! All chunk and tile meshes live in one storage buffer, the mesh pool. This module only
//! decides which range of that pool a mesh gets; it knows nothing about Vulkan or memory, so
//! it is plain arithmetic and fully unit tested. Blocks are powers of two from
//! [`MIN_BLOCK_QUADS`] to [`MAX_BLOCK_QUADS`] quads, split on allocation and merged with their
//! buddy on free, never defragmented and never grown.
//!
//! The renderer frees a range only once no frame in flight can read it: a replaced mesh's
//! range is retired with the frame count and handed back here once per frame, after the frame
//! slot's fence wait (decision 0018, point 4). This module trusts that timing.

/// Bytes of one packed quad (`ChunkQuad`: two `u32` words, decision 0018, point 1).
const QUAD_BYTES: u64 = vox_world::ChunkQuad::BYTES as u64;

/// Size of the mesh pool: 16 M quads, the 128 MiB `maxStorageBufferRange` every device has
/// (decisions 0018 and 0019). The largest settings (radius 16, horizon 32,768) measured
/// 32.5 MiB of payload, and the buddy blocks can round a payload up to twice its size, so
/// 64 MiB was no longer sure to hold it.
pub(crate) const MESH_POOL_BYTES: u64 = 128 * 1024 * 1024;

/// Quads the mesh pool holds.
pub(crate) const MESH_POOL_QUADS: u32 = (MESH_POOL_BYTES / QUAD_BYTES) as u32;

/// The pool size for a device whose `maxStorageBufferRange` is `limit_bytes`: the wanted
/// [`MESH_POOL_QUADS`], or the largest whole number of [`MAX_BLOCK_QUADS`] that fits the limit
/// if that is smaller. The Vulkan spec guarantees 128 MiB, so the smaller size only happens on
/// a device that breaks the spec; 0 quads means not even one block fits.
pub(crate) fn pool_quads_for_limit(limit_bytes: u64) -> u32 {
    let fitting =
        limit_bytes / QUAD_BYTES / u64::from(MAX_BLOCK_QUADS) * u64::from(MAX_BLOCK_QUADS);
    // Lossless: the minimum is at most `MESH_POOL_QUADS`, a `u32`.
    fitting.min(u64::from(MESH_POOL_QUADS)) as u32
}

/// Smallest block, 256 bytes: a level-4 tile has 23 to 45 quads, so smaller blocks would
/// only lengthen the free lists.
pub(crate) const MIN_BLOCK_QUADS: u32 = 32;

/// Largest block, 1 MiB: above the largest possible mesh (98,304 quads, the checkerboard).
pub(crate) const MAX_BLOCK_QUADS: u32 = 131_072;

/// Number of block sizes, [`MIN_BLOCK_QUADS`] to [`MAX_BLOCK_QUADS`] by doubling.
const ORDER_COUNT: usize = (MAX_BLOCK_QUADS / MIN_BLOCK_QUADS).trailing_zeros() as usize + 1;

/// End of a free list.
const NIL: u32 = u32::MAX;

const _: () = assert!(MIN_BLOCK_QUADS.is_power_of_two() && MAX_BLOCK_QUADS.is_power_of_two());
const _: () = assert!(MESH_POOL_QUADS % MAX_BLOCK_QUADS == 0);

/// A range of the pool handed out by [`PoolAllocator::allocate`]: a whole block, which may be
/// larger than the quads asked for. Give it back unchanged to [`PoolAllocator::free`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PoolRange {
    /// First quad of the block in the pool.
    pub(crate) first_quad: u32,
    /// Quads in the block, a power of two from [`MIN_BLOCK_QUADS`] to [`MAX_BLOCK_QUADS`].
    pub(crate) quads: u32,
}

/// Pool usage at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PoolStats {
    /// Live ranges.
    pub(crate) allocations: u32,
    /// Quads in live blocks, rounding waste included.
    pub(crate) used_quads: u32,
    /// Quads of the whole pool.
    pub(crate) pool_quads: u32,
}

/// What a minimum-size slot of the pool is, seen from the block that starts there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotState {
    /// Inside a larger block, not the start of one.
    Inner,
    /// Start of a free block of this order, linked into its free list.
    Free(u8),
    /// Start of a live block of this order.
    Used(u8),
}

/// One minimum-size slot: its state and, while it heads a free block, its list links.
#[derive(Clone, Copy, Debug)]
struct Slot {
    state: SlotState,
    prev: u32,
    next: u32,
}

/// The buddy allocator. Positions are counted in slots of [`MIN_BLOCK_QUADS`] quads; a block
/// of order `k` spans `2^k` slots and starts at a multiple of `2^k`.
#[derive(Debug)]
pub(crate) struct PoolAllocator {
    /// One entry per slot: free list links live here, so unlinking a buddy is O(1).
    slots: Vec<Slot>,
    /// First slot of each order's free list, or [`NIL`].
    free_heads: [u32; ORDER_COUNT],
    stats: PoolStats,
}

impl PoolAllocator {
    /// An empty pool of `pool_quads` quads, all of it free in blocks of [`MAX_BLOCK_QUADS`].
    ///
    /// # Panics
    /// If `pool_quads` is zero or not a multiple of [`MAX_BLOCK_QUADS`]: the pool size is a
    /// constant, so that is a programming error.
    pub(crate) fn new(pool_quads: u32) -> Self {
        assert!(pool_quads > 0 && pool_quads % MAX_BLOCK_QUADS == 0);
        let slot_count = pool_quads / MIN_BLOCK_QUADS;
        let empty = Slot {
            state: SlotState::Inner,
            prev: NIL,
            next: NIL,
        };
        let mut allocator = Self {
            slots: vec![empty; slot_count as usize],
            free_heads: [NIL; ORDER_COUNT],
            stats: PoolStats {
                pool_quads,
                ..PoolStats::default()
            },
        };
        let top = (ORDER_COUNT - 1) as u8;
        for slot in (0..slot_count).step_by(slots_of(top) as usize) {
            allocator.push_free(slot, top);
        }
        allocator
    }

    /// A block of at least `quads` quads (a zero count gets the smallest block), or `None` if
    /// `quads` is above [`MAX_BLOCK_QUADS`] or no free block is large enough.
    // HOT PATH: runs for every uploaded mesh; O(log n) list work, no allocation.
    pub(crate) fn allocate(&mut self, quads: u32) -> Option<PoolRange> {
        if quads > MAX_BLOCK_QUADS {
            return None;
        }
        let wanted = order_for(quads);
        let mut order =
            (wanted..ORDER_COUNT as u8).find(|&o| self.free_heads[o as usize] != NIL)?;
        let slot = self.free_heads[order as usize];
        self.unlink(slot, order);
        while order > wanted {
            order -= 1;
            self.push_free(slot + slots_of(order), order);
        }
        self.slots[slot as usize].state = SlotState::Used(wanted);
        let range = PoolRange {
            first_quad: slot * MIN_BLOCK_QUADS,
            quads: quads_of(wanted),
        };
        self.stats.allocations += 1;
        self.stats.used_quads += range.quads;
        Some(range)
    }

    /// Returns a range from [`Self::allocate`] to the pool and merges it with its free buddies.
    ///
    /// # Panics
    /// If `range` is not a live allocation of this pool (a double free or a made-up range):
    /// going on would hand the same quads to two meshes.
    // HOT PATH: runs for every retired mesh, hundreds in one frame on a level-border crossing.
    pub(crate) fn free(&mut self, range: PoolRange) {
        let mut slot = range.first_quad / MIN_BLOCK_QUADS;
        let mut order = order_for(range.quads);
        let is_live = range.first_quad % MIN_BLOCK_QUADS == 0
            && quads_of(order) == range.quads
            && self.slots.get(slot as usize).map(|s| s.state) == Some(SlotState::Used(order));
        assert!(is_live, "freeing a range that is not allocated: {range:?}");
        self.stats.allocations -= 1;
        self.stats.used_quads -= range.quads;
        self.slots[slot as usize].state = SlotState::Inner;
        while (order as usize) < ORDER_COUNT - 1 {
            let buddy = slot ^ slots_of(order);
            if self.slots[buddy as usize].state != SlotState::Free(order) {
                break;
            }
            self.unlink(buddy, order);
            self.slots[buddy as usize].state = SlotState::Inner;
            slot = slot.min(buddy);
            order += 1;
        }
        self.push_free(slot, order);
    }

    /// Current usage.
    #[cfg(test)]
    pub(crate) fn stats(&self) -> PoolStats {
        self.stats
    }

    /// Marks `slot` as a free block of `order` and puts it at the head of that list.
    fn push_free(&mut self, slot: u32, order: u8) {
        let head = self.free_heads[order as usize];
        if head != NIL {
            self.slots[head as usize].prev = slot;
        }
        self.slots[slot as usize] = Slot {
            state: SlotState::Free(order),
            prev: NIL,
            next: head,
        };
        self.free_heads[order as usize] = slot;
    }

    /// Takes the free block at `slot` out of its list; the caller sets the new state.
    fn unlink(&mut self, slot: u32, order: u8) {
        let Slot { prev, next, .. } = self.slots[slot as usize];
        if prev == NIL {
            self.free_heads[order as usize] = next;
        } else {
            self.slots[prev as usize].next = next;
        }
        if next != NIL {
            self.slots[next as usize].prev = prev;
        }
    }
}

/// Order of the smallest block that holds `quads` (at most [`MAX_BLOCK_QUADS`]).
fn order_for(quads: u32) -> u8 {
    let block = quads.max(MIN_BLOCK_QUADS).next_power_of_two();
    (block / MIN_BLOCK_QUADS).trailing_zeros() as u8
}

/// Slots in a block of `order`.
fn slots_of(order: u8) -> u32 {
    1 << order
}

/// Quads in a block of `order`.
fn quads_of(order: u8) -> u32 {
    MIN_BLOCK_QUADS << order
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// A test pool of four largest blocks, small enough to fill and to scan.
    const TEST_POOL_QUADS: u32 = 4 * MAX_BLOCK_QUADS;

    /// A small deterministic generator (xorshift32, Marsaglia 2003), so the random tests need
    /// no crate and always see the same sequence.
    struct XorShift(u32);

    impl XorShift {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0
        }

        /// A quad count spread evenly over the block sizes, 1 to [`MAX_BLOCK_QUADS`].
        fn quads(&mut self) -> u32 {
            let order = (self.next() % ORDER_COUNT as u32) as u8;
            1 + self.next() % quads_of(order)
        }
    }

    /// Checks every structural invariant: the free lists match the slot states, blocks are
    /// aligned and tile the pool exactly, no two free buddies are left unmerged, and the stats
    /// add up.
    fn check_invariants(pool: &PoolAllocator) {
        let mut listed = 0;
        for (order, &head) in pool.free_heads.iter().enumerate() {
            let order = order as u8;
            let (mut prev, mut slot) = (NIL, head);
            while slot != NIL {
                let entry = pool.slots[slot as usize];
                assert_eq!(entry.state, SlotState::Free(order));
                assert_eq!(entry.prev, prev);
                listed += 1;
                (prev, slot) = (slot, entry.next);
            }
        }
        let (mut slot, mut free_blocks, mut used, mut live) = (0, 0, 0, 0);
        while (slot as usize) < pool.slots.len() {
            let order = match pool.slots[slot as usize].state {
                SlotState::Inner => panic!("slot {slot} starts no block"),
                SlotState::Free(order) => {
                    free_blocks += 1;
                    let buddy = slot ^ slots_of(order);
                    let top = order as usize == ORDER_COUNT - 1;
                    assert!(top || pool.slots[buddy as usize].state != SlotState::Free(order));
                    order
                }
                SlotState::Used(order) => {
                    used += quads_of(order);
                    live += 1;
                    order
                }
            };
            assert_eq!(slot % slots_of(order), 0, "block at {slot} misaligned");
            for inner in slot + 1..slot + slots_of(order) {
                assert_eq!(pool.slots[inner as usize].state, SlotState::Inner);
            }
            slot += slots_of(order);
        }
        assert_eq!(listed, free_blocks);
        assert_eq!(pool.stats().used_quads, used);
        assert_eq!(pool.stats().allocations, live);
    }

    /// True if the whole pool is one free list of largest blocks again.
    fn fully_merged(pool: &PoolAllocator) -> bool {
        let top = (ORDER_COUNT - 1) as u8;
        let tops = pool
            .slots
            .iter()
            .filter(|s| s.state == SlotState::Free(top))
            .count();
        tops as u32 == pool.stats().pool_quads / MAX_BLOCK_QUADS
    }

    #[test]
    fn the_pool_shrinks_to_a_device_limit_in_whole_blocks() {
        assert_eq!(pool_quads_for_limit(MESH_POOL_BYTES), MESH_POOL_QUADS);
        assert_eq!(pool_quads_for_limit(u64::MAX), MESH_POOL_QUADS);
        let block_bytes = MAX_BLOCK_QUADS as u64 * QUAD_BYTES;
        assert_eq!(
            pool_quads_for_limit(MESH_POOL_BYTES / 2 + block_bytes - 1),
            MESH_POOL_QUADS / 2
        );
        assert_eq!(pool_quads_for_limit(block_bytes - 1), 0);
    }

    #[test]
    fn constants_match_the_decision() {
        assert_eq!(MESH_POOL_QUADS, 16 * 1024 * 1024);
        assert_eq!(ORDER_COUNT, 13);
        assert_eq!(MAX_BLOCK_QUADS as u64 * QUAD_BYTES, 1024 * 1024);
    }

    #[test]
    fn rounds_up_to_a_power_of_two_block() {
        let mut pool = PoolAllocator::new(TEST_POOL_QUADS);
        for (asked, block) in [
            (0, 32),
            (1, 32),
            (32, 32),
            (33, 64),
            (98_304, MAX_BLOCK_QUADS),
        ] {
            let range = pool.allocate(asked).unwrap();
            assert_eq!(range.quads, block, "asked {asked}");
            assert_eq!(range.first_quad % block, 0);
        }
        assert_eq!(pool.allocate(MAX_BLOCK_QUADS + 1), None);
        check_invariants(&pool);
    }

    #[test]
    fn split_gives_adjacent_buddies_and_free_merges_them_back() {
        let mut pool = PoolAllocator::new(TEST_POOL_QUADS);
        let a = pool.allocate(MIN_BLOCK_QUADS).unwrap();
        let b = pool.allocate(MIN_BLOCK_QUADS).unwrap();
        assert_eq!(a.first_quad.abs_diff(b.first_quad), MIN_BLOCK_QUADS);
        check_invariants(&pool);
        pool.free(a);
        check_invariants(&pool);
        assert!(!fully_merged(&pool));
        pool.free(b);
        check_invariants(&pool);
        assert!(fully_merged(&pool));
        assert_eq!(
            pool.stats(),
            PoolStats {
                pool_quads: TEST_POOL_QUADS,
                ..Default::default()
            }
        );
    }

    #[test]
    fn full_pool_returns_none_and_recovers() {
        let mut pool = PoolAllocator::new(TEST_POOL_QUADS);
        let count = TEST_POOL_QUADS / MIN_BLOCK_QUADS;
        let ranges: Vec<_> = (0..count).map(|_| pool.allocate(1).unwrap()).collect();
        assert_eq!(pool.allocate(1), None);
        assert_eq!(pool.stats().used_quads, TEST_POOL_QUADS);
        check_invariants(&pool);
        for range in ranges {
            pool.free(range);
        }
        assert!(fully_merged(&pool));
        assert!(pool.allocate(MAX_BLOCK_QUADS).is_some());
    }

    #[test]
    fn fragmented_pool_refuses_a_large_block() {
        let mut pool = PoolAllocator::new(MAX_BLOCK_QUADS);
        let ranges: Vec<_> = (0..MAX_BLOCK_QUADS / MIN_BLOCK_QUADS)
            .map(|_| pool.allocate(1).unwrap())
            .collect();
        // Free every other block: half the pool is free, but no two free slots are buddies.
        for range in ranges.iter().step_by(2) {
            pool.free(*range);
        }
        assert_eq!(pool.allocate(2 * MIN_BLOCK_QUADS), None);
        assert!(pool.allocate(MIN_BLOCK_QUADS).is_some());
        check_invariants(&pool);
    }

    #[test]
    #[should_panic(expected = "not allocated")]
    fn double_free_panics() {
        let mut pool = PoolAllocator::new(TEST_POOL_QUADS);
        let range = pool.allocate(1).unwrap();
        pool.free(range);
        pool.free(range);
    }

    /// 100,000 random allocations and frees against a reference model of the slots: no two
    /// live ranges overlap, and an allocation fails only if no aligned free region of its size
    /// exists anywhere (the buddy allocator merges fully, so it must find one if it does).
    #[test]
    fn random_operations_match_a_reference_model() {
        const OPERATIONS: u32 = 100_000;
        const CHECK_EVERY: u32 = 1_000;
        let mut pool = PoolAllocator::new(TEST_POOL_QUADS);
        let mut used = vec![false; (TEST_POOL_QUADS / MIN_BLOCK_QUADS) as usize];
        let mut live: BTreeMap<u32, PoolRange> = BTreeMap::new();
        let mut random = XorShift(0x9E37_79B9);
        let (mut failures, mut successes) = (0, 0);
        for step in 0..OPERATIONS {
            let free_one = !live.is_empty() && random.next() % 2 == 0;
            if free_one {
                let key = random.next() % TEST_POOL_QUADS;
                let (&first, &range) = live.range(key..).next().or(live.iter().next()).unwrap();
                live.remove(&first);
                pool.free(range);
                mark(&mut used, range, false);
            } else {
                let quads = random.quads();
                match pool.allocate(quads) {
                    Some(range) => {
                        assert!(range.quads >= quads);
                        assert!(range.first_quad + range.quads <= TEST_POOL_QUADS);
                        mark(&mut used, range, true);
                        live.insert(range.first_quad, range);
                        successes += 1;
                    }
                    None => {
                        let block_slots = slots_of(order_for(quads)) as usize;
                        let any_free = used.chunks(block_slots).any(|c| c.iter().all(|u| !u));
                        assert!(!any_free, "refused {quads} quads with room left");
                        failures += 1;
                    }
                }
            }
            if step % CHECK_EVERY == 0 {
                check_invariants(&pool);
            }
        }
        assert!(
            failures > 0 && successes > failures,
            "{successes} ok, {failures} refused"
        );
        for range in std::mem::take(&mut live).into_values() {
            pool.free(range);
        }
        check_invariants(&pool);
        assert!(fully_merged(&pool));
    }

    /// Marks the slots of `range` in the reference model, asserting they were in the other
    /// state (so an overlapping allocation or a wrong free fails here).
    fn mark(used: &mut [bool], range: PoolRange, to: bool) {
        let first = (range.first_quad / MIN_BLOCK_QUADS) as usize;
        let count = (range.quads / MIN_BLOCK_QUADS) as usize;
        for slot in &mut used[first..first + count] {
            assert_ne!(*slot, to, "range {range:?} overlaps");
            *slot = to;
        }
    }

    /// Cost per allocation and per free on the full-size pool, mesh-like sizes, fastest of
    /// a few rounds. Run with
    /// `cargo test --release -p vox-render pool_timing -- --ignored --nocapture`.
    #[test]
    #[ignore = "timing printout, run in release"]
    fn pool_timing() {
        use std::hint::black_box;
        use std::time::Instant;
        const ROUNDS: u32 = 5;
        /// Mesh count, about the 3,080 meshes of the maximum settings rounded up.
        const MESHES: usize = 4_096;
        /// Largest mesh in this test, so the pool cannot fill.
        const MAX_TEST_QUADS: u32 = 2_048;
        let mut random = XorShift(0x1234_5678);
        let sizes: Vec<u32> = (0..MESHES)
            .map(|_| 1 + random.next() % MAX_TEST_QUADS)
            .collect();
        let mut pool = PoolAllocator::new(MESH_POOL_QUADS);
        let mut ranges = Vec::with_capacity(MESHES);
        let (mut best_alloc, mut best_free) = (f64::MAX, f64::MAX);
        for _ in 0..ROUNDS {
            let start = Instant::now();
            for &quads in &sizes {
                ranges.push(black_box(pool.allocate(quads).unwrap()));
            }
            let alloc = start.elapsed().as_nanos() as f64 / MESHES as f64;
            // Free in a scrambled order, as retirements arrive.
            for i in 0..MESHES {
                ranges.swap(i, random.next() as usize % MESHES);
            }
            let start = Instant::now();
            for range in ranges.drain(..) {
                pool.free(black_box(range));
            }
            let free = start.elapsed().as_nanos() as f64 / MESHES as f64;
            best_alloc = best_alloc.min(alloc);
            best_free = best_free.min(free);
        }
        println!(
            "pool: {:.0} ns per allocation, {:.0} ns per free",
            best_alloc, best_free
        );
    }
}
