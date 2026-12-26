const abi = @import("abi.zig");
const kernel = @import("kernel.zig");
const Away = @import("Away.zig");
const Chain = @import("Chain.zig");
const Layer = @import("Layer.zig");
const Region = @import("Region.zig");

/// The regions that share the layer in hand. Only used under the module's
/// lock, which every fold holds; not on the stack, as Away's are not.
var shared_by: [Away.most_sharing]*Region = undefined;

/// Makes the pages the pairs name one page each, where their bytes are the
/// same. The caller only proposes: nothing it says is taken on trust.
///
/// In two steps, so that no two machines' bucket locks are ever held for one
/// another. First the page to keep is sealed: unmapped wherever it is
/// mapped, found to be held by its store alone, and from then on written by
/// no one, since a write to a folded page takes a copy (Chain.owned). Then
/// the other page is unmapped, compared with it and let go. Whatever becomes
/// of the first machine's entry between the two, the page kept has the same
/// bytes for good, and the reference taken with the first keeps it.
///
/// Under the module's lock, so no freeze, merge, eviction or removal runs.
pub fn pages(from: *Layer, into: *Layer, pairs: []abi.Pair) void {
    for (pairs) |*pair| {
        pair.came = one(from, into, pair);
        kernel.page.resched();
    }
}

fn one(from: *Layer, into: *Layer, pair: *const abi.Pair) abi.Came {
    if (from == into and pair.from == pair.into) return .already;
    if (!settled(from) or !settled(into)) return .busy;
    if (pair.from == abi.zeros) return give(into, pair.into, kernel.page.zero());
    const kept = sealed(from, pair.from) orelse return .busy;
    defer kernel.page.put(kept);
    return give(into, pair.into, kept);
}

/// Whether the layer's pages are there to stay as they are but for its
/// machine's own writes: not read from a file, not still arriving, not being
/// merged, and not laid into before its machine first runs.
fn settled(layer: *Layer) bool {
    if (layer.origin == .file or !layer.isWhole() or layer.filling or layer.merging != 0) return false;
    var region = Region.all;
    while (region) |found| : (region = found.next) {
        const chain = @atomicLoad(*Chain, &found.chain, .acquire);
        if (chain.top() != layer) continue;
        const memory = found.memory orelse return false;
        return memory.isSealed() and !found.isPinned();
    }
    return true;
}

/// Holds page `index` of every region that sees the layer, and unmaps it.
const Held = struct {
    regions: []*Region,
    bucket: u32,

    fn take(layer: *Layer, index: u64) ?Held {
        const count = Away.sharing(layer, &shared_by);
        if (count > Away.most_sharing) return null;
        const held: Held = .{ .regions = shared_by[0..count], .bucket = Region.bucketOf(index) };
        for (held.regions) |region| kernel.lock.holdBucket(region.table, held.bucket);
        return held;
    }

    fn unmap(held: *const Held, layer: *Layer, index: u64) void {
        for (held.regions) |region| {
            if (index >= region.pages) continue;
            region.zap(index, 1);
            const chain = @atomicLoad(*Chain, &region.chain, .acquire);
            if (chain.top() == layer) region.markUnmapped(index);
        }
    }

    fn release(held: *const Held) void {
        for (held.regions) |region| kernel.lock.releaseBucket(region.table, held.bucket);
    }
};

/// The layer's page as one that others may share, with a reference taken;
/// null when it cannot be one now.
fn sealed(layer: *Layer, index: u64) ?*kernel.Page {
    if (index >= layer.pages) return null;
    const held = Held.take(layer, index) orelse return null;
    defer held.release();
    const page = kernel.store.get(layer.store, index) orelse return null;
    if (page == kernel.page.zero()) return null;
    if (!kernel.page.isFolded(page)) {
        held.unmap(layer, index);
        if (!kernel.page.seal(page)) return null;
    }
    kernel.page.get(page);
    return page;
}

fn give(layer: *Layer, index: u64, kept: *kernel.Page) abi.Came {
    if (index >= layer.pages) return .busy;
    const held = Held.take(layer, index) orelse return .busy;
    defer held.release();
    const page = kernel.store.get(layer.store, index) orelse return .busy;
    if (page == kept) return .already;
    if (page == kernel.page.zero()) return .differs;
    // Looked at before it is unmapped: a page that differs costs its
    // machine nothing. What is seen here may change until the unmapping.
    if (!kernel.page.same(page, kept)) return .differs;
    held.unmap(layer, index);
    if (!kernel.page.isFolded(page) and !kernel.page.isAlone(page)) return .busy;
    if (!kernel.page.same(page, kept)) return .differs;
    return if (kernel.store.fold(layer.store, index, page, kept)) .folded else .busy;
}
