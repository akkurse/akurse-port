//! The title's alias pool on the host: its resources' host copies share
//! memory where the title has them share physical pages.
//!
//! The title's render targets, the other textures its passes write and its
//! pass-lifetime buffers lie in one reservation, the alias pool, whose
//! address pages show few physical pages: resources whose passes do not
//! overlap are given the same pages.
//! A drive as a Series S had 1,739 MiB of addresses over 360 MiB of pages.
//! A host copy of memory of its own for each resource holds what the
//! addresses come to, not what the pages do: 1,072 MiB for the 530
//! resources used in one run, 1,645 for all 644.
//!
//! Here the pool's resources are placed in one heap, and two of them
//! overlap in it only if the title has them share a physical page. That
//! restriction is what makes the title's own records enough: the title
//! takes a resource into use by a barrier from the undefined layout, with
//! the discard flag or a clear behind it for a texture, and at that barrier
//! puts every resource that shares a page with it back to undefined
//! (`crate::barriers` passes them unchanged), which is what D3D12 asks of
//! resources that share memory. Two resources the title does not have
//! share get no such barriers between them, however far apart their passes
//! are, so they never overlap here. The title's pages cannot be followed
//! page by page: it gives a resource pages that are not next to each
//! other, and a placed resource is one range of its heap. So the layer
//! packs them itself under the restriction, which came to 387 MiB for
//! those 530 resources and 476 for the 644.
//!
//! **Tiled.** A placed resource is one range of its heap, so the packing
//! above held 476-499 MB for 272 MB of the title's pages. Where the host
//! has one heap for any resource and tiled resources of the second tier,
//! the copies are reserved instead and their 64 KiB tiles mapped to the
//! heap's tiles as the title maps its pages ([`tile_layout`], [`map`]):
//! a heap tile for each of the title's pages, each copy's tiles over its
//! pages in address order. The restriction holds tile by tile: a heap tile
//! holds only members that share a page with each other. A copy larger
//! than the title's (a depth and stencil format of 8 bytes for the
//! console's 5) takes tiles past its pages wherever every member there
//! shares with it; what the host refuses to reserve (depth and stencil) is
//! placed whole in the same heap, over the pages of its own. The mappings
//! go to the graphics queue ahead of the next submission's lists
//! ([`send`]). A drive as a Series S: 389 MB for the 644 resources.
//! (larpcity/larp#5693).
//!
//! **The members** are the title's objects at addresses in the pool
//! ([`member`], at `crate::resource` `create_at_address`; [`gone`] at their
//! end). The title places the pool and creates every object of it before
//! any is used, at start-up and again at a frame reset, where it frees the
//! reservation and takes a new one.
//!
//! **The layout** of a reservation is made at the first host copy asked
//! for in it ([`texture`], [`buffer`]): each member's size and alignment
//! from the device, the physical pages under it from `larp_hle`
//! (`crate::regions::pool_pages`), the members packed largest first at the
//! lowest offset where everything they would overlap shares a page with
//! them, and a heap of what that comes to. A host whose heaps hold one kind
//! of resource gets a heap for targets, one for other textures and one for
//! buffers. A member made after the layout, or whose description is not
//! the one laid out, gets memory of its own as before (counted).
//!
//! A placed resource holds its heap (private data), so a layout whose
//! reservation the title freed is dropped here and its heap goes with the
//! last resource in it.
//!
//! Sharing is for a card that has no room for a host copy each
//! (`crate::cardmem::share_pool`); with room, nothing here is used.
//! Even when sharing, the previous scene colour sampled by water gets
//! disjoint memory by default where the budget permits ([`AliasPolicy`]).
//!
//! Lock order: [`STATE`] is taken under a texture's own lock
//! (`crate::resource` `hosted`); a buffer's copy asks for its place with no
//! lock of `crate::shadow`'s held. Under it only the reservations' lock
//! (`crate::regions`) is taken, and `larp_hle`'s table of pages is
//! asked without waiting for it. A place is fixed per member and nothing
//! is reserved by asking: a copy made and let go unused (another thread's
//! was stored first) leaves nothing behind.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_FEATURE_D3D12_OPTIONS, D3D12_FEATURE_DATA_D3D12_OPTIONS, D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESIDENCY_PRIORITY_HIGH,
    D3D12_RESIDENCY_PRIORITY_LOW, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE3D, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_HEAP_TIER_2, D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE,
    D3D12_TILE_MAPPING_FLAG_NONE, D3D12_TILE_REGION_SIZE, D3D12_TILED_RESOURCE_COORDINATE,
    D3D12_TILED_RESOURCES_TIER_2, D3D12_TILED_RESOURCES_TIER_3, ID3D12Device1, ID3D12Heap, ID3D12Pageable, ID3D12Resource,
};
use windows::core::Interface;

const PAGE: usize = 64 << 10;

/// A title object at an address of the pool.
struct Member {
    /// The object (several may be made at one address; the last is the
    /// member).
    object: usize,
    placement: u64,
    /// The end of its title memory.
    end: usize,
    /// Its host copy's description (a buffer's: its bytes on 64 KiB), and
    /// the formats a texture's host copy is made castable to
    /// (`crate::formatviews::casts_for`).
    desc: D3D12_RESOURCE_DESC,
    casts: Box<[u32]>,
}

/// Where a member's host copy lies.
struct Place {
    heap: usize,
    offset: u64,
    desc: D3D12_RESOURCE_DESC,
    /// In a layout of tiles: the heap tile of each of its tiles.
    tiles: Option<Arc<[u32]>>,
}

/// Where a host copy goes ([`texture`], [`buffer_where`]): placed in a heap at an
/// offset, or reserved with its tiles mapped to the heap's tiles named
/// ([`map`]) (larpcity/larp#5693).
pub(crate) enum Where {
    Placed(ID3D12Heap, u64),
    Tiled(ID3D12Heap, Arc<[u32]>),
}

/// A reservation's layout.
struct Layout {
    range: (usize, usize),
    /// Which placement of the pool it is of
    /// (`crate::regions::pool_placements`).
    placement: u64,
    heaps: Vec<ID3D12Heap>,
    places: HashMap<usize, Place>,
    /// Object-view keys (index AND generation), never host pointers or COM
    /// references. The layout and its heaps can still drop immediately.
    released: Vec<u64>,
}

/// Maximum number of replaced placements kept for late [`gone`] calls.
const MAX_SUPERSEDED_PLACEMENTS: usize = 8;

#[derive(Default)]
struct State {
    /// By address.
    members: BTreeMap<usize, Member>,
    layouts: Vec<Layout>,
    /// Reservations (with their placement) no heap could be made for: not
    /// tried again.
    refused: Vec<(usize, usize, u64)>,
    /// `(object, address)` pairs from replaced placements (`placement < latest_placement`)
    /// that had not yet dropped when `place` discarded their `Layout` (or when
    /// a newer placement's `member` overwrote their address slot), keyed by
    /// placement so late [`gone`] calls still feed [`ResetViews`].
    superseded: BTreeMap<u64, HashSet<(usize, usize)>>,
    /// Highest placement observed by [`State::supersede_layouts`], catching a
    /// [`gone`] whose `Layout` is replaced while `STATE` is dropped to read
    /// `descriptor::pool_view_keys`.
    latest_placement: u64,
    reset: ResetViews,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for State {}

impl State {
    fn trim_superseded(&mut self) {
        while self.superseded.len() > MAX_SUPERSEDED_PLACEMENTS {
            self.superseded.pop_first();
        }
    }

    fn remove_superseded(&mut self, placement: u64, object: usize, address: usize) -> bool {
        let Some(set) = self.superseded.get_mut(&placement) else { return false };
        let removed = set.remove(&(object, address));
        if set.is_empty() {
            self.superseded.remove(&placement);
        }
        removed
    }

    fn insert_member(&mut self, address: usize, member: Member) {
        let placement = member.placement;
        let object = member.object;
        if let Some(prev) = self.members.insert(address, member)
            && prev.object != object
            && prev.placement < placement
            && self.layouts.iter().any(|l| l.placement == prev.placement && l.places.contains_key(&address))
        {
            self.superseded.entry(prev.placement).or_default().insert((prev.object, address));
            self.trim_superseded();
        }
    }

    fn supersede_layouts(&mut self, placement: u64, live: &[(usize, usize)], frame: u64) -> (u64, Vec<ID3D12Heap>) {
        // Never regress behind a newer placement seen while `STATE` was unlocked.
        let placement = placement.max(self.latest_placement);
        self.latest_placement = placement;
        let members = &self.members;
        let superseded = &mut self.superseded;
        let reset = &mut self.reset;
        let mut demote = Vec::new();
        self.layouts.retain_mut(|l| {
            reset.add(l, placement, frame);
            let keep = l.placement == placement && live.contains(&l.range);
            if !keep {
                demote.append(&mut l.heaps);
                if l.placement < placement {
                    for &address in l.places.keys() {
                        if let Some(member) = members.get(&address).filter(|m| m.placement == l.placement) {
                            superseded.entry(l.placement).or_default().insert((member.object, address));
                        }
                    }
                }
            }
            keep
        });
        self.trim_superseded();
        (self.reset.after, demote)
    }

    fn take_gone(&mut self, object: usize, address: usize) -> Option<(u64, bool)> {
        if let Some(member) = self.members.get(&address).filter(|m| m.object == object) {
            let placement = member.placement;
            self.members.remove(&address);
            let in_layout = self.layouts.iter().any(|l| l.placement == placement && l.places.contains_key(&address));
            let in_superseded = self.remove_superseded(placement, object, address);
            (in_layout || in_superseded).then_some((placement, in_superseded))
        } else {
            let placement =
                self.superseded.iter().find_map(|(&p, set)| set.contains(&(object, address)).then_some(p))?;
            self.remove_superseded(placement, object, address);
            Some((placement, true))
        }
    }

    fn record_gone_keys(
        &mut self,
        placement: u64,
        address: usize,
        was_superseded: bool,
        keys: Vec<u64>,
        frame: u64,
    ) -> Option<u64> {
        if let Some(layout) =
            self.layouts.iter_mut().find(|l| l.placement == placement && l.places.contains_key(&address))
        {
            layout.released.extend(keys);
            None
        } else if was_superseded || self.latest_placement > placement {
            let before = self.reset.after;
            self.reset.add_keys(keys, frame);
            (self.reset.after != before).then_some(self.reset.after)
        } else {
            None
        }
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keys from superseded placements only. As in slotfree, allow three submit
/// frames for lists recorded before a reset to reach the queues. The host
/// must still drain those queues before changing any shader-visible slot.
#[derive(Default)]
struct ResetViews {
    after: u64,
    keys: HashSet<u64>,
}

impl ResetViews {
    fn add_keys(&mut self, keys: impl IntoIterator<Item = u64>, frame: u64) {
        let before = self.keys.len();
        self.keys.extend(keys);
        if self.keys.len() > before {
            // Rapid successive resets share a pass after the last one's grace period.
            self.after = self.after.max(frame.saturating_add(3));
        }
    }

    fn add(&mut self, layout: &mut Layout, placement: u64, frame: u64) {
        if layout.placement < placement && !layout.released.is_empty() {
            self.add_keys(layout.released.drain(..), frame);
        }
    }

    fn take(&mut self, frame: u64, (started, finished): (u64, u64)) -> Option<HashSet<u64>> {
        if self.keys.is_empty() || frame < self.after || started != finished {
            return None;
        }
        Some(std::mem::take(self).keys)
    }
}

/// Fast negative check at each submission. Only written under STATE.
static RESET_AFTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn reset_due() -> bool {
    let after = RESET_AFTER.load(Acquire);
    after != 0 && crate::frame::current() >= after
}

/// Under the submission lock after settling. Another reset may have
/// extended the wait since reset_due, so recheck while taking the keys.
pub(crate) fn reset_views() -> Option<HashSet<u64>> {
    let mut g = state();
    let keys = g.as_mut()?.reset.take(crate::frame::current(), crate::host::submissions())?;
    RESET_AFTER.store(0, Release);
    Some(keys)
}

// Since the start.
const LAID_OUT: usize = 0;
const PLACED_TEXTURES: usize = 1;
const PLACED_BUFFERS: usize = 2;
/// A host copy asked for at a pool address that the layout does not have
/// (made after it), and one whose description is not the one laid out.
const LATE: usize = 3;
const UNLIKE: usize = 4;
/// The pages could not be asked without waiting; a heap was refused; a
/// placement was refused (the caller then makes the copy on its own).
const BUSY: usize = 5;
const NO_HEAP: usize = 6;
const REFUSED: usize = 7;
/// A reserved copy with more tiles than laid out (or that could not hold
/// its heap): made on its own.
const MORE_TILES: usize = 8;
const COUNTS: usize = 9;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// Of the layout made last: members, the bytes of a host copy each, the
/// heaps' bytes.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The title made `object`, of host description `desc`, at `[address,
/// end)` (a buffer's: its bytes on 64 KiB): a member, if the address is in
/// the pool.
/// `casts`: the formats a texture's host copy is made castable to.
pub(crate) fn member(object: usize, address: usize, end: usize, desc: D3D12_RESOURCE_DESC, casts: Box<[u32]>) {
    if crate::regions::pool_range_of(address).is_none() {
        return;
    }
    let placement = crate::regions::pool_placements();
    state().get_or_insert_with(State::default).insert_member(address, Member { object, placement, end, desc, casts });
}

/// `object` at `address` ended.
pub(crate) fn gone(object: usize, address: usize) {
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    let Some((placement, was_superseded)) = s.take_gone(object, address) else { return };
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| crate::enabled_by_default("LARP_ALIAS_LET_GO")) {
        return;
    }
    // Resource::drop calls us just before descriptor::forget invalidates
    // the object's views. Never take the view table lock under STATE.
    drop(g);
    let keys = crate::descriptor::pool_view_keys(object);
    if !keys.is_empty() {
        let mut g = state();
        if let Some(s) = g.as_mut()
            && let Some(after) = s.record_gone_keys(placement, address, was_superseded, keys, crate::frame::current())
        {
            RESET_AFTER.store(after, Release);
        }
    }
}

/// Where the host copy of the texture at `address`, of host description
/// `desc`, goes: placed in a heap or reserved with its tiles mapped
/// (larpcity/larp#5693). `None`: it is made with memory of its own.
pub(crate) fn texture(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<Where> {
    let found = place(address, desc);
    if found.is_some() {
        COUNT[PLACED_TEXTURES].fetch_add(1, Relaxed);
    }
    found
}

/// As [`texture`], for the host copy of the buffer at `address` of `size`
/// bytes (on 64 KiB) (larpcity/larp#5693).
pub(crate) fn buffer_where(address: usize, size: u64) -> Option<Where> {
    let found = place(address, &buffer_desc(size));
    if found.is_some() {
        COUNT[PLACED_BUFFERS].fetch_add(1, Relaxed);
    }
    found
}

/// A placement the host refused: the caller made the copy on its own.
pub(crate) fn refused() {
    COUNT[REFUSED].fetch_add(1, Relaxed);
}

/// `LARP_ALIAS_INIT` (on; `0` turns it off): each texture placed in the pool's heap is
/// initialised (a barrier from the undefined layout to the one it was made in, with the
/// discard flag) on the graphics queue ahead of the first submission after it was made
/// ([`to_init`], `crate::host` `pool_init_send`). Fixes device loss on first frames on cards
/// under 10 GB. From clancy-larp 6944a2d / 848fdc1 (ka1qux), GPL-3.0.
pub(crate) fn init_on() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let on = std::env::var("LARP_ALIAS_INIT").as_deref().map(str::trim) != Ok("0");
        if !on {
            tracing::info!("alias pool: members placed in its heap are not initialised ahead of their first use (LARP_ALIAS_INIT=0)");
        }
        on
    });
    *ON
}

static TO_INIT: std::sync::Mutex<Vec<(ID3D12Resource, u32)>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn to_init(texture: &ID3D12Resource, layout: u32) {
    TO_INIT.lock().unwrap_or_else(|e| e.into_inner()).push((texture.clone(), layout));
}

pub(crate) fn take_to_init() -> Vec<(ID3D12Resource, u32)> {
    let mut all = TO_INIT.lock().unwrap_or_else(|e| e.into_inner());
    if all.is_empty() {
        return Vec::new();
    }
    std::mem::take(&mut *all)
}

/// `resource`, placed in `heap`, holds it until the host destroys it.
/// `false` where it cannot be made to (said once): the caller lets the
/// resource go and makes the copy on its own.
pub(crate) fn hold(resource: &ID3D12Resource, heap: &ID3D12Heap) -> bool {
    // {8E0B2F64-6C1D-4E57-9A33-51D0C7A4E2B9}
    const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x8e0b2f64_6c1d_4e57_9a33_51d0c7a4e2b9);
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own to the heap and releases it when it destroys the resource.
    match unsafe { resource.SetPrivateDataInterface(&KEY, heap) } {
        Ok(()) => true,
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(error = %e, "alias pool: a resource placed in its heap could not be made to hold the heap: made on its own (said once)"));
            false
        }
    }
}

/// The description of a host buffer of `size` bytes, as
/// `Host::uav_buffer_from` makes it.
pub(crate) fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_TEXTURE_LAYOUT_ROW_MAJOR};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    }
}

fn same(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    (a.Dimension, a.Width, a.Height, a.DepthOrArraySize, a.MipLevels, a.Format, a.SampleDesc.Count, a.SampleDesc.Quality, a.Flags)
        == (b.Dimension, b.Width, b.Height, b.DepthOrArraySize, b.MipLevels, b.Format, b.SampleDesc.Count, b.SampleDesc.Quality, b.Flags)
}

/// Lowers residency priority of superseded alias-pool heaps outside [`STATE`]
/// so WDDM evicts dying heaps before live textures or the incoming layout.
fn demote_heaps(heaps: &[ID3D12Heap]) {
    if heaps.is_empty() || !alias_pool_high() {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    let Ok(dev1) = host.device.cast::<ID3D12Device1>() else { return };
    for heap in heaps {
        if let Ok(pageable) = heap.cast::<ID3D12Pageable>() {
            let objects = [Some(pageable)];
            let priorities = [D3D12_RESIDENCY_PRIORITY_LOW];
            // SAFETY: single valid heap pageable and matching priority pointer.
            let _ = unsafe { dev1.SetResidencyPriority(1, objects.as_ptr(), priorities.as_ptr()) };
        }
    }
}

fn place(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<Where> {
    let range = crate::regions::pool_range_of(address)?;
    if !crate::cardmem::share_pool() {
        return None;
    }
    let tight = crate::cardmem::tight_budget();
    let mut g = state();
    let placement = loop {
        let s = g.as_mut()?;
        // Refresh monotonically inside `STATE` so unlocking across `demote_heaps`
        // cannot let a stale placement supersede or demote a newer layout.
        let placement = crate::regions::pool_placements().max(s.latest_placement);
        if s.layouts.iter().any(|l| l.range == range && l.placement == placement) {
            break placement;
        }
        // The layouts of placements before this one go, and of reservations
        // the title freed: their heaps stay with what is still placed in
        // them, demoted to LOW outside STATE before creating the new heap.
        let live = crate::regions::pool_ranges();
        let frame = crate::frame::current();
        let (after, demote) = s.supersede_layouts(placement, &live, frame);
        RESET_AFTER.store(after, Release);
        s.refused.retain(|r| r.2 == placement && live.contains(&(r.0, r.1)));
        if !demote.is_empty() {
            drop(g);
            demote_heaps(&demote);
            drop(demote);
            g = state();
            continue;
        }
        if !live.contains(&range) || s.refused.contains(&(range.0, range.1, placement)) {
            return None;
        }
        match lay_out(&s.members, range, placement, tight) {
            Ok(layout) => s.layouts.push(layout),
            Err(Why::Busy) => {
                COUNT[BUSY].fetch_add(1, Relaxed);
                return None;
            }
            Err(Why::NoHeap) => {
                COUNT[NO_HEAP].fetch_add(1, Relaxed);
                s.refused.push((range.0, range.1, placement));
                return None;
            }
        }
        break placement;
    };
    let s = g.as_ref()?;
    let layout = s.layouts.iter().find(|l| l.range == range && l.placement == placement)?;
    let Some(place) = layout.places.get(&address) else {
        COUNT[LATE].fetch_add(1, Relaxed);
        return None;
    };
    if !same(&place.desc, desc) {
        COUNT[UNLIKE].fetch_add(1, Relaxed);
        return None;
    }
    let heap = layout.heaps[place.heap].clone();
    Some(match &place.tiles {
        Some(tiles) => Where::Tiled(heap, tiles.clone()),
        None => Where::Placed(heap, place.offset),
    })
}

/// The bytes a reserved texture of `desc` takes in tiles (as the host lays
/// it out in 64 KiB tiles of undefined swizzle).
fn tiled_size(host: &crate::host::Host, desc: &D3D12_RESOURCE_DESC) -> Option<u64> {
    let desc = reserved_desc(desc);
    // SAFETY: a plain query on a live device.
    let info = unsafe { host.device.GetResourceAllocationInfo(0, &[desc]) };
    (info.SizeInBytes != u64::MAX && info.Alignment != 0).then_some(info.SizeInBytes)
}

/// `desc` as a reserved resource is made: a texture in 64 KiB tiles.
pub(crate) fn reserved_desc(desc: &D3D12_RESOURCE_DESC) -> D3D12_RESOURCE_DESC {
    let mut desc = *desc;
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER {
        desc.Layout = D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE;
    }
    desc.Alignment = 0;
    desc
}

/// Mappings to send ahead of the next submission's lists ([`send`]): each
/// resource, its heap, the heap's tile ranges (first, count) its tiles go
/// to in order, and its tiles.
struct Mapping {
    resource: ID3D12Resource,
    heap: ID3D12Heap,
    ranges: Vec<(u32, u32)>,
    tiles: u32,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Mapping {}

static MAPPINGS: Mutex<Vec<Mapping>> = Mutex::new(Vec::new());
static MAPPINGS_DUE: AtomicBool = AtomicBool::new(false);

/// The heap tiles `tiles` names, as ranges of tiles next to each other.
fn ranges(tiles: &[u32]) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for &t in tiles {
        match out.last_mut() {
            Some((first, count)) if *first + *count == t => *count += 1,
            _ => out.push((t, 1)),
        }
    }
    out
}

// {4B729C18-3F5E-4A21-B6D4-19E80C537A62}
const TILED_KEY: windows::core::GUID = windows::core::GUID::from_u128(0x4b72_9c18_3f5e_4a21_b6d4_19e8_0c53_7a62);

/// Whether `resource` was mapped as a reserved tiled alias-pool member ([`map`]).
pub(crate) fn is_tiled(resource: &ID3D12Resource) -> bool {
    let mut size = 1u32;
    let mut mark = 0u8;
    // SAFETY: `mark` holds `size` (1) writable byte on a live resource.
    unsafe { resource.GetPrivateData(&TILED_KEY, &raw mut size, Some((&raw mut mark).cast())) }.is_ok()
        && size == 1
        && mark == 1
}

/// Reserved `resource` ([`Where::Tiled`]) gets its tiles mapped to `heap`'s
/// tiles `tiles` names, on the graphics queue ahead of the next
/// submission's lists ([`send`]), and holds the heap ([`hold`]). `false`
/// where it has more tiles than laid out, or cannot hold the heap: the
/// caller lets it go and makes the copy on its own.
pub(crate) fn map(resource: &ID3D12Resource, heap: &ID3D12Heap, tiles: &[u32]) -> bool {
    let Some(host) = crate::host::host() else { return false };
    let mut count = 0u32;
    // SAFETY: a plain query on a live reserved resource; only the count is
    // asked for.
    unsafe { host.device.GetResourceTiling(resource, Some(&mut count), None, None, None, 0, std::ptr::null_mut()) };
    let mark = 1u8;
    // SAFETY: 1-byte private-data tag copied by D3D12 onto a live reserved resource.
    if count == 0
        || count as usize > tiles.len()
        || !hold(resource, heap)
        || unsafe { resource.SetPrivateData(&TILED_KEY, 1, Some((&raw const mark).cast())) }.is_err()
    {
        COUNT[MORE_TILES].fetch_add(1, Relaxed);
        return false;
    }
    let mapping = Mapping { resource: resource.clone(), heap: heap.clone(), ranges: ranges(&tiles[..count as usize]), tiles: count };
    MAPPINGS.lock().unwrap_or_else(|e| e.into_inner()).push(mapping);
    MAPPINGS_DUE.store(true, Release);
    true
}

/// The mappings made since the last submission ([`map`]), on the graphics
/// queue ahead of this one's lists (`Host::submit`, as `crate::sparse`'s):
/// new mappings, which nothing sent before reaches.
pub(crate) fn send(host: &crate::host::Host) {
    if !MAPPINGS_DUE.swap(false, Acquire) {
        return;
    }
    let mappings = std::mem::take(&mut *MAPPINGS.lock().unwrap_or_else(|e| e.into_inner()));
    if mappings.is_empty() {
        return;
    }
    host.tiles_send(false, |queue| {
        for m in &mappings {
            let first = [D3D12_TILED_RESOURCE_COORDINATE::default()];
            let size = [D3D12_TILE_REGION_SIZE { NumTiles: m.tiles, UseBox: false.into(), ..Default::default() }];
            let starts: Vec<u32> = m.ranges.iter().map(|r| r.0).collect();
            let counts: Vec<u32> = m.ranges.iter().map(|r| r.1).collect();
            // SAFETY: our queue, a live reserved resource and heap; one
            // region of every tile of the resource, from its first, in the
            // resource's tile order; ranges as many as their arrays, inside
            // the heap (laid out so).
            unsafe {
                queue.UpdateTileMappings(
                    &m.resource,
                    1,
                    Some(first.as_ptr()),
                    Some(size.as_ptr()),
                    &m.heap,
                    starts.len() as u32,
                    None,
                    Some(starts.as_ptr()),
                    Some(counts.as_ptr()),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
            }
        }
    });
    // Signal `tiles_fence` on the graphics queue after all alias-pool tile
    // mappings so the copy queue (`Host::copies_behind_tiles` in `small_send`)
    // waits for both the tile mappings and any earlier graphics flights using
    // those physical tiles before copying into a newly mapped tiled buffer.
    host.geometry_tiles_sent();
}

enum Why {
    Busy,
    NoHeap,
}

/// Adapted from ka1qux/clancy-larp adae0edb. Even a whole-page overlap
/// can destroy the previous frame's R11G11B10 scene colour. Keep the
/// format separate on both packers, without disabling sharing globally.
/// The existing byte and HDR limits can only restrict sharing further.
#[derive(Clone, Debug)]
struct AliasPolicy {
    own: Vec<i32>,
    whole: Vec<i32>,
    min: f64,
    automatic: bool,
}

impl AliasPolicy {
    fn new(own: Option<&str>, whole: Option<&str>, min: Option<&str>) -> Self {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R11G11B10_FLOAT;
        let formats = |text: &str| {
            text.split(|c: char| c == ',' || c.is_whitespace()).filter_map(|v| v.parse::<i32>().ok()).collect()
        };
        Self {
            // Explicitly empty disables just this rule, leaving the older safeguards intact.
            own: own.map_or_else(|| vec![DXGI_FORMAT_R11G11B10_FLOAT.0], formats),
            whole: whole.map_or_else(Vec::new, formats),
            // VODKA already gives each member its own memory on roomy cards.
            // Do not raise the global overlap threshold on tight budgets.
            min: min.and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite()).unwrap_or(0.0).clamp(0.0, 1.0),
            automatic: own.is_none(),
        }
    }

    fn current() -> &'static Self {
        static POLICY: std::sync::LazyLock<AliasPolicy> = std::sync::LazyLock::new(|| {
            AliasPolicy::new(
                std::env::var("LARP_ALIAS_OWN").ok().as_deref(),
                std::env::var("LARP_ALIAS_WHOLE").ok().as_deref(),
                std::env::var("LARP_ALIAS_SHARE_MIN").ok().as_deref(),
            )
        });
        &POLICY
    }

    /// Whether `desc` must stay disjoint from other members. Under an automatic
    /// tight-budget policy, isolate only 2D single-slice render targets wide
    /// enough to be the prior-frame scene colour sampled by water; explicit
    /// `LARP_ALIAS_OWN` overrides (`!self.automatic`) keep whole-format isolation.
    fn owns(&self, desc: &D3D12_RESOURCE_DESC, tight: bool) -> bool {
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        if !self.own.contains(&desc.Format.0) {
            return false;
        }
        if !self.automatic || !tight {
            return true;
        }
        desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
            && desc.DepthOrArraySize == 1
            && desc.SampleDesc.Count == 1
            && (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET).0 != 0
            && desc.Width >= 640
    }

    /// Count distinct shared guest pages against the smaller member's
    /// original page count. The tile packer also indexes pages directly,
    /// so denying a pair in the matrix alone would not keep it apart.
    fn sharing(
        &self,
        descs: &[D3D12_RESOURCE_DESC],
        pages: &mut [Vec<[usize; 2]>],
        by_page: &HashMap<[usize; 2], Vec<usize>>,
        tiled: bool,
        tight: bool,
    ) -> Vec<Vec<bool>> {
        let n = pages.len();
        let mut shares = vec![vec![false; n]; n];
        let own: Vec<_> = descs.iter().map(|d| self.owns(d, tight)).collect();
        if self.min == 0.0 && self.whole.is_empty() {
            // Usual path. Preserve the original page walk without
            // calculating fractions or looking up each member's pages.
            for there in by_page.values() {
                for &i in there {
                    if own[i] {
                        if tiled {
                            pages[i].clear();
                        }
                    } else {
                        for &j in there {
                            shares[i][j] = i != j && !own[j];
                        }
                    }
                }
            }
            return shares;
        }
        let whole: Vec<_> = descs.iter().map(|d| self.whole.contains(&d.Format.0)).collect();
        let mut detach = own.clone();
        let mut counts = vec![0usize; n];
        for i in 0..n {
            if own[i] {
                continue;
            }
            counts.fill(0);
            for page in &pages[i] {
                for &j in &by_page[page] {
                    counts[j] += 1;
                }
            }
            for j in i + 1..n {
                if own[j] || counts[j] == 0 {
                    continue;
                }
                let smaller = if pages[i].len() <= pages[j].len() { i } else { j };
                let fraction = counts[j] as f64 / pages[smaller].len() as f64;
                let min = if whole[i] || whole[j] { 1.0 } else { self.min };
                if fraction >= min {
                    shares[i][j] = true;
                    shares[j][i] = true;
                } else {
                    detach[smaller] = true;
                }
            }
        }
        if tiled {
            for (indices, detach) in pages.iter_mut().zip(detach) {
                if detach {
                    indices.clear();
                }
            }
        }
        shares
    }

    fn fits(&self, memory: Option<crate::cardmem::Figures>, bytes: u64) -> bool {
        !self.automatic || memory.is_some_and(|f| {
            bytes <= f.target().saturating_sub(f.used).saturating_sub(f.reserve())
        })
    }
}

/// Which heap a resource of `desc` goes in on a host whose heaps hold one
/// kind: targets, other textures, buffers.
fn kind(desc: &D3D12_RESOURCE_DESC) -> usize {
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        2
    } else if (desc.Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)).0 != 0 {
        0
    } else {
        1
    }
}

/// The layout of reservation `range`, the pool's `placement`th, for
/// `members` (module comment).
fn lay_out(members: &BTreeMap<usize, Member>, range: (usize, usize), placement: u64, tight: bool) -> Result<Layout, Why> {
    let policy = AliasPolicy::current();
    match try_layout(members, range, placement, policy, tight) {
        Err(Why::NoHeap) if policy.automatic
            && members.range(range.0..range.1).any(|(_, m)| policy.owns(&m.desc, tight)) =>
        {
            // Retry before publishing any places. Never fall straight to
            // a committed allocation for *every* member on an 8 GiB card.
            tracing::warn!("alias pool: retrying without automatic R11G11B10 isolation");
            let fallback = AliasPolicy { own: Vec::new(), automatic: false, ..policy.clone() };
            try_layout(members, range, placement, &fallback, tight)
        }
        result => result,
    }
}

/// What cannot be reserved in tiles (depth/stencil, and 3D textures below
/// Tier 3) is placed whole in the shared heap (`larpcity/larp#5693`).
fn is_whole_member(desc: &D3D12_RESOURCE_DESC, tier: i32) -> bool {
    (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL).0 != 0
        || (desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D && tier < D3D12_TILED_RESOURCES_TIER_3.0)
}

/// Computes `(size, alignment, inflation_saved)` for a non-buffer member
/// without cross-inflating reserved tiled textures with opaque non-tiled sizes
/// or inflating whole placed textures with 64 KiB tiled sizes.
fn member_layout_size(
    is_whole: bool,
    plain: (u64, u64),
    plain_castable: Option<(u64, u64)>,
    tiled_info: Option<u64>,
    reserved_castable: Option<(u64, u64)>,
) -> (u64, u64, u64) {
    let page = PAGE as u64;
    if is_whole {
        let size = plain.0.max(plain_castable.map_or(0, |c| c.0));
        let alignment = plain.1.max(plain_castable.map_or(0, |c| c.1)).max(page);
        (size, alignment, 0)
    } else {
        let size = match tiled_info {
            Some(in_tiles) => in_tiles.max(reserved_castable.map_or(0, |c| c.0)),
            None => plain.0.max(plain_castable.map_or(0, |c| c.0)),
        };
        let old = plain.0.max(plain_castable.map_or(0, |c| c.0)).max(tiled_info.unwrap_or(0));
        (size, page, old.saturating_sub(size))
    }
}

fn try_layout(
    members: &BTreeMap<usize, Member>,
    range: (usize, usize),
    placement: u64,
    policy: &AliasPolicy,
    tight: bool,
) -> Result<Layout, Why> {
    let host = crate::host::host().ok_or(Why::NoHeap)?;
    let pages = crate::regions::pool_pages(range.0, range.1).ok_or(Why::Busy)?;
    // (The pages come in address order.)
    let under = |from: usize, to: usize| {
        let first = pages.partition_point(|p| p.0 < from & !(PAGE - 1));
        pages[first..].iter().take_while(move |p| p.0 < to).map(|p| p.1)
    };
    struct One {
        address: usize,
        desc: D3D12_RESOURCE_DESC,
        size: u64,
        alignment: u64,
        heap: usize,
        /// Console byte span and per-page sub-ranges (`larpcity/larp#1816`).
        bytes: u64,
        spans: Vec<([usize; 2], usize, usize)>,
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a structure of the size given.
    let one_heap = unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS>() as u32,
        )
    }
    .is_ok()
        && options.ResourceHeapTier.0 >= D3D12_RESOURCE_HEAP_TIER_2.0;
    // Tiles (module comment, "Tiled"): one heap of any resource, every tile
    // of a reserved texture mapped (3D textures need the third tier).
    let tier = options.TiledResourcesTier.0;
    // (Measured on Windows NVIDIA only: AMD and Wine keep the placed layout
    // until they are tried, CONTRIBUTING.md Rule 2.)
    let tiled = alias_tiled() && one_heap && tier >= D3D12_TILED_RESOURCES_TIER_2.0 && !host.is_amd() && !crate::host::on_wine();
    let mut ones: Vec<One> = Vec::new();
    let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
    // Each member's pages, in address order, each once.
    let mut pages_of: Vec<Vec<[usize; 2]>> = Vec::new();
    let mut inflated_max_bytes = 0u64;
    for (&address, m) in members.range(range.0..range.1) {
        // One the title gave no pages has no memory of the pool's.
        let mut its: Vec<[usize; 2]> = Vec::new();
        for page in under(address, m.end) {
            if !its.contains(&page) {
                its.push(page);
            }
        }
        if its.is_empty() {
            continue;
        }
        let (size, alignment) = if m.desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            (m.desc.Width.next_multiple_of(PAGE as u64), PAGE as u64)
        } else {
            // SAFETY: a plain query on a live device.
            let info = unsafe { host.device.GetResourceAllocationInfo(0, &[m.desc]) };
            if info.SizeInBytes == u64::MAX || info.Alignment == 0 {
                continue;
            }
            let whole_here = !tiled || is_whole_member(&m.desc, tier);
            let (plain_castable, tiled_info, reserved_castable) = if whole_here {
                (castable_info(host, &m.desc, &m.casts), None, None)
            } else {
                let in_tiles = tiled_size(host, &m.desc);
                if in_tiles.is_some() {
                    let reserved = reserved_desc(&m.desc);
                    (None, in_tiles, castable_info(host, &reserved, &m.casts))
                } else {
                    (castable_info(host, &m.desc, &m.casts), None, None)
                }
            };
            let (size, alignment, saved) = member_layout_size(
                whole_here,
                (info.SizeInBytes, info.Alignment),
                plain_castable,
                tiled_info,
                reserved_castable,
            );
            inflated_max_bytes = inflated_max_bytes.saturating_add(saved);
            (size, alignment)
        };
        for &page in &its {
            by_page.entry(page).or_default().push(ones.len());
        }
        pages_of.push(its);
        let first = pages.partition_point(|p| p.0 < address & !(PAGE - 1));
        let spans = pages[first..]
            .iter()
            .take_while(|p| p.0 < m.end)
            .map(|p| (p.1, address.max(p.0) - p.0, m.end.min(p.0 + PAGE) - p.0))
            .collect();
        ones.push(One {
            address,
            desc: m.desc,
            size,
            alignment,
            heap: if one_heap { 0 } else { kind(&m.desc) },
            bytes: (m.end - address) as u64,
            spans,
        });
    }
    let descs: Vec<_> = ones.iter().map(|o| o.desc).collect();
    let mut shares = policy.sharing(&descs, &mut pages_of, &by_page, tiled, tight);
    // Issue #215 / larpcity #1816 (hasmangreg, ivorycrayon): two alias-pool members
    // that share a console physical page usually overlap on only part of their bytes,
    // and the title reads retained bytes from the non-overlapping part even across an
    // UNDEFINED barrier. Allowing arbitrary host overlap overwrote those bytes and
    // produced bright red/blue/purple outlines along water edges and silhouettes over
    // water. Limit host overlap to each pair's common console bytes scaled to host size.
    //
    // PR #443 (rison1337, issues #295 / #322): even with exact guest page overlap,
    // the shoreline RGBA32F UAV and R11G11B10_FLOAT RT+UAV have incompatible opaque
    // native layouts when only partially overlapping — keep them disjoint on both
    // the tiled (#5693) and placed packers.
    let limit_overlap = !tiled && alias_overlap_limit();
    let common_bytes = |a: &One, b: &One| -> u64 {
        let mut total = 0u64;
        for &(pa, a0, a1) in &a.spans {
            for &(pb, b0, b1) in &b.spans {
                if pa == pb && a1.min(b1) > a0.max(b0) {
                    total += (a1.min(b1) - a0.max(b0)) as u64;
                }
            }
        }
        total
    };
    let mut conflict_edges: Vec<(usize, usize)> = Vec::new();
    // `[r11_r16, r16_r32, r11_r32, other]` counts of conflicting format pairs.
    let mut conflict_pairs = [0usize; 4];
    for i in 0..ones.len() {
        for j in (i + 1)..ones.len() {
            if !shares[i][j] {
                continue;
            }
            let (a, b) = (&ones[i], &ones[j]);
            let conflict = if tiled {
                incompatible_tiled_2d_pair((&a.desc, a.bytes), (&b.desc, b.bytes), || common_bytes(a, b))
            } else {
                is_shoreline_float_pair(&a.desc, &b.desc)
                    && incompatible_float_alias((&a.desc, a.bytes), (&b.desc, b.bytes), common_bytes(a, b))
            };
            if !conflict {
                continue;
            }
            shares[i][j] = false;
            shares[j][i] = false;
            if tiled {
                use windows::Win32::Graphics::Dxgi::Common::{
                    DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT,
                };
                let (fa, fb) = if a.desc.Format.0 <= b.desc.Format.0 {
                    (a.desc.Format, b.desc.Format)
                } else {
                    (b.desc.Format, a.desc.Format)
                };
                let slot = match (fa, fb) {
                    (DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R11G11B10_FLOAT) => 0,
                    (DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT) => 1,
                    (DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_R11G11B10_FLOAT) => 2,
                    _ => 3,
                };
                conflict_pairs[slot] += 1;
                conflict_edges.push((i, j));
            }
        }
    }
    let (tile_slots, isolated, evicted_slots) = if tiled {
        let member_sizes: Vec<u64> = ones.iter().map(|o| o.size).collect();
        resolve_tiled_conflicts(&pages_of, &member_sizes, &conflict_edges)
    } else {
        (Vec::new(), 0, 0)
    };
    let isolated_bytes = evicted_slots as u64 * PAGE as u64;
    if isolated != 0 {
        tracing::info!(
            isolated,
            evicted_slots,
            "alias pool: separated partially overlapping HDR textures in the tiled heap"
        );
    }
    let common: Vec<Vec<u64>> = if limit_overlap {
        let mut on_page: HashMap<[usize; 2], Vec<(usize, usize, usize)>> = HashMap::new();
        for (i, one) in ones.iter().enumerate() {
            for &(page, lo, hi) in &one.spans {
                on_page.entry(page).or_default().push((i, lo, hi));
            }
        }
        let mut c = vec![vec![0u64; ones.len()]; ones.len()];
        for there in on_page.values() {
            for &(i, a0, a1) in there {
                for &(j, b0, b1) in there {
                    if i != j && a1.min(b1) > a0.max(b0) {
                        c[i][j] += (a1.min(b1) - a0.max(b0)) as u64;
                    }
                }
            }
        }
        c
    } else {
        Vec::new()
    };
    let heaps_n = if one_heap { 1 } else { 3 };
    let mut tile_maps: Vec<Option<Arc<[u32]>>> = vec![None; ones.len()];
    let mut whole_count = 0usize;
    let mut whole_bytes = 0u64;
    let mut tile_stats = TileLayoutStats::default();
    let (offsets, placed) = if tiled {
        let whole: Vec<bool> = ones.iter().map(|o| is_whole_member(&o.desc, tier)).collect();
        for (o, &w) in ones.iter().zip(&whole) {
            if w {
                whole_count += 1;
                whole_bytes = whole_bytes.saturating_add(o.size);
            }
        }
        let sizes: Vec<(u64, u64)> = ones.iter().map(|o| (o.size, o.alignment)).collect();
        let (offsets, maps, top, stats) = tile_layout_slots(&sizes, &whole, &tile_slots, &shares);
        tile_stats = stats;
        let mut placed: Vec<(u64, u64, usize)> =
            (0..ones.len()).filter(|&i| whole[i]).map(|i| (offsets[i], offsets[i] + ones[i].size, i)).collect();
        for (i, map) in maps.into_iter().enumerate() {
            tile_maps[i] = map.map(Into::into);
        }
        placed.push((0, top * PAGE as u64, usize::MAX));
        (offsets, vec![placed])
    } else if limit_overlap {
        // Largest first, each at the lowest offset (0, or the end of one
        // placed) where everything placed that it would overlap shares a page
        // with it, by no more than the common-byte limit above.
        let allow = |i: usize, j: usize| -> u64 {
            let (a, b) = (&ones[i], &ones[j]);
            let common = common[i][j];
            if incompatible_float_alias((&a.desc, a.bytes), (&b.desc, b.bytes), common) {
                return 0;
            }
            allowed_overlap(common, a.bytes, a.size, b.bytes, b.size)
        };
        let mut order: Vec<usize> = (0..ones.len()).collect();
        order.sort_by_key(|&i| (std::cmp::Reverse(ones[i].size), ones[i].address));
        let mut placed: Vec<Vec<(u64, u64, usize)>> = vec![Vec::new(); heaps_n];
        let mut ends: Vec<Vec<u64>> = vec![vec![0]; heaps_n];
        let mut offsets = vec![0u64; ones.len()];
        for &i in &order {
            let one = &ones[i];
            let there = &mut placed[one.heap];
            let at = ends[one.heap]
                .iter()
                .map(|&end| end.next_multiple_of(one.alignment))
                .find(|&at| {
                    there.iter().all(|&(from, to, j)| {
                        to <= at
                            || from >= at + one.size
                            || (shares[i][j] && to.min(at + one.size) - from.max(at) <= allow(i, j))
                    })
                })
                .unwrap_or(0);
            offsets[i] = at;
            there.push((at, at + one.size, i));
            let end = at + one.size;
            let ends = &mut ends[one.heap];
            if let Err(spot) = ends.binary_search(&end) {
                ends.insert(spot, end);
            }
        }
        (offsets, placed)
    } else {
        let packed: Vec<Packed> = ones
            .iter()
            .map(|o| Packed { size: o.size, alignment: o.alignment, heap: o.heap, address: o.address })
            .collect();
        pack(&packed, &shares, heaps_n)
    };
    let flags: [D3D12_HEAP_FLAGS; 3] = if one_heap {
        [D3D12_HEAP_FLAG_NONE; 3]
    } else {
        [D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS]
    };
    let heap_size = |there: &[(u64, u64, usize)]| {
        let top = there.iter().map(|p| p.1).max().unwrap_or(0).max(PAGE as u64).next_multiple_of(PAGE as u64);
        let alignment =
            there.iter().map(|p| ones.get(p.2).map_or(PAGE as u64, |o| o.alignment)).max().unwrap_or(PAGE as u64);
        (top.next_multiple_of(alignment), alignment)
    };
    let protected_bytes = ones.iter().filter(|o| policy.owns(&o.desc, tight)).map(|o| o.size).sum::<u64>();
    if protected_bytes != 0 && policy.automatic {
        let bytes = placed.iter().map(|there| heap_size(there).0).sum::<u64>();
        let memory = crate::cardmem::fresh_figures();
        if !policy.fits(memory, bytes) {
            tracing::info!(bytes, ?memory, "alias pool: isolated layout cannot confirm streaming headroom");
            return Err(Why::NoHeap);
        }
    }
    let mut heaps: Vec<ID3D12Heap> = Vec::new();
    let mut held = 0u64;
    for (n, there) in placed.iter().enumerate() {
        let (size, alignment) = heap_size(there);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: size,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: alignment,
            Flags: flags[n],
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
        let Some(heap) = made.as_ref().ok().and(heap) else {
            tracing::warn!(
                error = ?made.err(),
                bytes = desc.SizeInBytes,
                "alias pool: could not allocate the shared heap"
            );
            return Err(Why::NoHeap);
        };
        crate::hostmem::heap(crate::hostmem::Pool::AliasPool, &heap);
        crate::host::name(&heap, || format!("the alias pool {:#x}+{:#x}, heap {n}", range.0, range.1 - range.0));
        // larpcity #3789 / #4650: the pool's members are the title's render targets and
        // depth buffers. Left at WDDM's default priority on cards under 10 GiB, this heap
        // (about 0.5 GiB) is the first thing the system moves to PC memory when a new heap
        // needs room, and the wait for the card then stays at ~100 ms a frame (#4650:
        // 25.9 -> 7.7 fps without it, 26.5 -> 18-20 fps with it). Keep it at HIGH, as
        // LarpCity does since v1.3.1-rc.2 (`LARP_RESIDENCY_ALIAS_POOL`, default on, `0`
        // turns it off).
        if alias_pool_high()
            && let Ok(dev1) = host.device.cast::<ID3D12Device1>()
            && let Ok(pageable) = heap.cast::<ID3D12Pageable>()
        {
            let objects = [Some(pageable)];
            let priorities = [D3D12_RESIDENCY_PRIORITY_HIGH];
            // SAFETY: single valid heap pageable and matching priority pointer.
            let _ = unsafe { dev1.SetResidencyPriority(1, objects.as_ptr(), priorities.as_ptr()) };
        }
        held += desc.SizeInBytes;
        heaps.push(heap);
    }
    let own: u64 = ones.iter().map(|o| o.size).sum();
    COUNT[LAID_OUT].fetch_add(1, Relaxed);
    LAST[0].store(ones.len() as u64, Relaxed);
    LAST[1].store(own, Relaxed);
    LAST[2].store(held, Relaxed);
    // Once a layout (a few a run): at info, as the card memory summary.
    tracing::info!(
        own_formats = ?policy.own, whole_formats = ?policy.whole, minimum = policy.min, protected_bytes,
        whole_mb = whole_bytes >> 20, whole_count, isolated_mb = isolated_bytes >> 20,
        before_overflow_mb = (tile_stats.before_overflow * PAGE as u64) >> 20,
        whole_tiles_mb = (tile_stats.whole_tiles * PAGE as u64) >> 20,
        expansion_missing_mb = (tile_stats.expansion_missing * PAGE as u64) >> 20,
        evicted_reused_mb = (tile_stats.evicted_reused * PAGE as u64) >> 20,
        overflow_tiles_mb = (tile_stats.overflow_new * PAGE as u64) >> 20,
        conflict_pairs = format_args!(
            "r11_r16={} r16_r32={} r11_r32={} other={}",
            conflict_pairs[0], conflict_pairs[1], conflict_pairs[2], conflict_pairs[3],
        ),
        inflated_max_mb = inflated_max_bytes >> 20,
        // Cumulative across prior layouts (`map()` runs lazily for this layout).
        more_tiles = COUNT[MORE_TILES].load(Relaxed),
        "alias pool: {:#x}+{:#x} laid out on the host: {} members of {} with pages under them, {} MB with memory of its \
         own each, {} MB in {} heap(s) of {} (the title's pages: {} MB), members overlapping only where the title has \
         them share a page",
        range.0,
        range.1 - range.0,
        ones.len(),
        members.range(range.0..range.1).count(),
        own >> 20,
        held >> 20,
        heaps.len(),
        if tiled { "tiles" } else { "placed resources" },
        (by_page.len() * PAGE) >> 20,
    );
    let places = ones
        .iter()
        .zip(tile_maps)
        .enumerate()
        .map(|(i, (o, tiles))| (o.address, Place { heap: o.heap, offset: offsets[i], desc: o.desc, tiles }))
        .collect();
    Ok(Layout { range, placement, heaps, places, released: Vec::new() })
}

/// The layout of a heap of tiles for members of `sizes` (bytes, alignment),
/// the title's pages under each (`pages_of`, in address order, each once)
/// and which share a page (`shares`): each member's offset (of one placed
/// `whole`, else 0), each other one's heap tile for each of its tiles, and
/// the heap's tiles.
///
/// Every heap tile has the members on it, and a member goes on a tile only
/// if it shares a page with every member there: so two members overlap
/// only where the title has them share a page, as placed members do
/// ([`pack`]), tile by tile. A heap tile stands for each of the title's
/// pages, ordered first by the pages of the whole members, in address
/// order, so that one finds its own pages next to each other; a member in
/// tiles maps its tiles to its pages in address order. Then the whole
/// members, largest first, each at the lowest offset on its alignment
/// where every tile takes it; then the tiles a member has past its pages
/// (the host's copy larger than the title's), each at the first tile that
/// takes it, new tiles past the end where none does.
/// Resolves pairwise HDR conflicts (`edges`) via a deterministic weighted
/// greedy vertex cover, dropping **only** the guest-page slots shared with
/// still-unresolved conflicting partners (`None` preserves exact tile-slot
/// index `k` alignment for all surviving non-conflicting slots).
///
/// Returns `(slots, isolated_members, evicted_slots)`.
fn resolve_tiled_conflicts(
    pages_of: &[Vec<[usize; 2]>],
    sizes: &[u64],
    edges: &[(usize, usize)],
) -> (Vec<Vec<Option<[usize; 2]>>>, usize, usize) {
    let n = pages_of.len();
    let mut slots: Vec<Vec<Option<[usize; 2]>>> =
        pages_of.iter().map(|ps| ps.iter().copied().map(Some).collect()).collect();
    if edges.is_empty() {
        return (slots, 0, 0);
    }
    let tile = PAGE as u64;
    let tiles_of: Vec<usize> = sizes.iter().map(|&s| s.div_ceil(tile) as usize).collect();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(i, j) in edges {
        if i != j && !adj[i].contains(&j) {
            adj[i].push(j);
            adj[j].push(i);
        }
    }
    let mut deg: Vec<usize> = adj.iter().map(Vec::len).collect();
    let mut resolved = vec![false; n];
    let mut isolated_members = 0usize;
    let mut evicted_slots = 0usize;
    let collides = |slots: &[Vec<Option<[usize; 2]>>], v: usize, page: [usize; 2], resolved: &[bool]| -> bool {
        adj[v].iter().any(|&u| !resolved[u] && slots[u].iter().take(tiles_of[u]).any(|&s| s == Some(page)))
    };
    loop {
        // Pick unresolved vertex `v` minimizing `evict_cost(v) / deg(v)` via
        // integer cross-multiplication; break ties by higher `deg`, smaller
        // `sizes[v]`, then lower index.
        let mut best: Option<(usize, u64, usize)> = None;
        for v in 0..n {
            let dv = deg[v];
            if resolved[v] || dv == 0 {
                continue;
            }
            let cv = slots[v]
                .iter()
                .take(tiles_of[v])
                .flatten()
                .filter(|&&p| collides(&slots, v, p, &resolved))
                .count() as u64;
            let better = match best {
                None => true,
                Some((bv, bc, bd)) => {
                    let lhs = u128::from(cv) * u128::from(bd as u64);
                    let rhs = u128::from(bc) * u128::from(dv as u64);
                    lhs < rhs || (lhs == rhs && (dv > bd || (dv == bd && (sizes[v], v) < (sizes[bv], bv))))
                }
            };
            if better {
                best = Some((v, cv, dv));
            }
        }
        let Some((v, _, _)) = best else { break };
        let conflict_pages: Vec<[usize; 2]> = slots[v]
            .iter()
            .take(tiles_of[v])
            .flatten()
            .copied()
            .filter(|&p| collides(&slots, v, p, &resolved))
            .collect();
        let mut dropped_here = 0usize;
        if !conflict_pages.is_empty() {
            for slot in slots[v].iter_mut().take(tiles_of[v]) {
                if let Some(p) = *slot
                    && conflict_pages.contains(&p)
                {
                    *slot = None;
                    dropped_here += 1;
                }
            }
        }
        if dropped_here != 0 {
            isolated_members += 1;
            evicted_slots += dropped_here;
        }
        resolved[v] = true;
        deg[v] = 0;
        for &u in &adj[v] {
            if !resolved[u] {
                deg[u] -= 1;
            }
        }
    }
    (slots, isolated_members, evicted_slots)
}

#[cfg(test)]
fn tile_layout(
    sizes: &[(u64, u64)],
    whole: &[bool],
    pages_of: &[Vec<[usize; 2]>],
    shares: &[Vec<bool>],
) -> (Vec<u64>, Vec<Option<Vec<u32>>>, u64) {
    let slots: Vec<Vec<Option<[usize; 2]>>> =
        pages_of.iter().map(|ps| ps.iter().copied().map(Some).collect()).collect();
    let (offsets, maps, top, _) = tile_layout_slots(sizes, whole, &slots, shares);
    (offsets, maps, top)
}

#[derive(Default, Clone, Copy)]
struct TileLayoutStats {
    whole_tiles: u64,
    before_overflow: u64,
    overflow_new: u64,
    expansion_missing: u64,
    evicted_reused: u64,
}

fn tile_layout_slots(
    sizes: &[(u64, u64)],
    whole: &[bool],
    pages_of: &[Vec<Option<[usize; 2]>>],
    shares: &[Vec<bool>],
) -> (Vec<u64>, Vec<Option<Vec<u32>>>, u64, TileLayoutStats) {
    let tile = PAGE as u64;
    let n = sizes.len();
    let tiles_of = |i: usize| sizes[i].0.div_ceil(tile) as usize;
    // The members in tiles over each page (a member's pages past its tiles
    // are not its).
    let mut over: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
    for i in (0..n).filter(|&i| !whole[i]) {
        for &page in pages_of[i].iter().take(tiles_of(i)).flatten() {
            over.entry(page).or_default().push(i);
        }
    }
    let mut index: HashMap<[usize; 2], u32> = HashMap::new();
    let mut on: Vec<Vec<usize>> = Vec::new();
    let fits = |there: &[usize], i: usize| there.iter().all(|&j| j == i || shares[i][j]);
    // The whole members first, largest first, each at the lowest offset on
    // its alignment where every tile takes it; a page of its not given a
    // tile yet goes on the tile it lies on there (with the members over
    // it), so the members over its pages share its tiles.
    let mut offsets = vec![0u64; n];
    let mut wholes: Vec<usize> = (0..n).filter(|&i| whole[i]).collect();
    wholes.sort_by_key(|&i| (std::cmp::Reverse(sizes[i].0), i));
    let empty = Vec::new();
    for i in wholes {
        let (count, step) = (tiles_of(i), (sizes[i].1 / tile).max(1) as usize);
        let pages = &pages_of[i];
        let takes = |at: usize| {
            (0..count).all(|k| {
                let there = on.get(at + k).unwrap_or(&empty);
                let fresh = pages.get(k).copied().flatten().filter(|p| !index.contains_key(p));
                fits(there, i)
                    && fresh.is_none_or(|p| {
                        over.get(&p).unwrap_or(&empty).iter().all(|&m| !there.contains(&m) && fits(there, m))
                    })
            })
        };
        let mut at = 0;
        while !takes(at) {
            at += step;
        }
        if on.len() < at + count {
            on.resize(at + count, Vec::new());
        }
        for k in 0..count {
            on[at + k].push(i);
            if let Some(page) = pages.get(k).copied().flatten()
                && !index.contains_key(&page)
            {
                index.insert(page, (at + k) as u32);
                on[at + k].extend(over.get(&page).unwrap_or(&empty));
            }
        }
        offsets[i] = at as u64 * tile;
    }
    // Every other page, in the order of their names, on the first tile
    // whose members all share a page with every member over it (a whole
    // one's past its own pages, mostly), else on a new tile.
    let mut rest: Vec<[usize; 2]> = over.keys().filter(|p| !index.contains_key(*p)).copied().collect();
    rest.sort_unstable();
    let whole_tiles = on.len();
    for page in rest {
        let members = &over[&page];
        // (Never a tile a member over it is on already: two of its own
        // tiles would be one.)
        let at = (0..whole_tiles).find(|&t| members.iter().all(|&m| !on[t].contains(&m) && fits(&on[t], m)));
        let at = at.unwrap_or_else(|| {
            on.push(Vec::new());
            on.len() - 1
        });
        index.insert(page, at as u32);
        on[at].extend(members);
    }
    // Keep each surviving anchored page at its exact tile slot `k`; `None`
    // marks an evicted conflicting slot or a host-expansion overflow slot.
    let mut maps: Vec<Option<Vec<Option<u32>>>> = vec![None; n];
    let mut order: Vec<(usize, usize, usize)> = Vec::new();
    let mut expansion_missing = 0u64;
    for i in (0..n).filter(|&i| !whole[i]) {
        let count = tiles_of(i);
        expansion_missing += count.saturating_sub(pages_of[i].len()) as u64;
        let map: Vec<Option<u32>> =
            (0..count).map(|k| pages_of[i].get(k).copied().flatten().map(|p| index[&p])).collect();
        let missing = map.iter().filter(|s| s.is_none()).count();
        if missing != 0 {
            let degree = shares[i].iter().filter(|&&s| s).count();
            order.push((i, missing, degree));
        }
        maps[i] = Some(map);
    }
    // Pack the most-constrained overflow members first (most missing slots,
    // fewest compatible partners), choosing the fullest compatible tile.
    order.sort_by_key(|&(i, missing, degree)| (std::cmp::Reverse(missing), degree, i));
    let before_overflow = on.len();
    let mut evicted_reused = 0u64;
    for (i, _, _) in order {
        let Some(map) = maps[i].as_mut() else { continue };
        for (k, slot) in map.iter_mut().enumerate() {
            if slot.is_some() {
                continue;
            }
            let mut best: Option<(usize, usize)> = None;
            for (t, there) in on.iter().enumerate() {
                let len = there.len();
                if best.is_some_and(|(_, best_len)| len <= best_len) {
                    continue;
                }
                if !there.contains(&i) && fits(there, i) {
                    best = Some((t, len));
                }
            }
            let t = match best {
                Some((t, _)) => {
                    if pages_of[i].get(k) == Some(&None) {
                        evicted_reused += 1;
                    }
                    t
                }
                None => {
                    let t = on.len();
                    on.push(Vec::new());
                    t
                }
            };
            on[t].push(i);
            *slot = Some(t as u32);
        }
    }
    let stats = TileLayoutStats {
        whole_tiles: whole_tiles as u64,
        before_overflow: before_overflow as u64,
        overflow_new: (on.len() - before_overflow) as u64,
        expansion_missing,
        evicted_reused,
    };
    let maps = maps
        .into_iter()
        .map(|m| m.map(|v| v.into_iter().map(|s| s.expect("every tile slot filled")).collect()))
        .collect();
    (offsets, maps, on.len() as u64, stats)
}

/// A member (or its tiles of its own) as [`pack`] lays it out.
struct Packed {
    size: u64,
    alignment: u64,
    heap: usize,
    address: usize,
}

/// The offsets of `ones` in `heaps_n` heaps, and each heap's members (from,
/// to, member): largest first, each at the lowest offset (0, or the end of
/// one placed) where everything placed that it would overlap shares a page
/// with it (`shares`). Those of no bytes are left at 0, in no heap.
fn pack(ones: &[Packed], shares: &[Vec<bool>], heaps_n: usize) -> (Vec<u64>, Vec<Vec<(u64, u64, usize)>>) {
    let mut order: Vec<usize> = (0..ones.len()).filter(|&i| ones[i].size > 0).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(ones[i].size), ones[i].address));
    let mut placed: Vec<Vec<(u64, u64, usize)>> = vec![Vec::new(); heaps_n];
    let mut ends: Vec<Vec<u64>> = vec![vec![0]; heaps_n];
    let mut offsets = vec![0u64; ones.len()];
    for &i in &order {
        let one = &ones[i];
        let there = &mut placed[one.heap];
        let at = ends[one.heap]
            .iter()
            .map(|&end| end.next_multiple_of(one.alignment))
            .find(|&at| there.iter().all(|&(from, to, j)| to <= at || from >= at + one.size || shares[i][j]))
            .unwrap_or(0);
        offsets[i] = at;
        there.push((at, at + one.size, i));
        let end = at + one.size;
        let ends = &mut ends[one.heap];
        if let Err(spot) = ends.binary_search(&end) {
            ends.insert(spot, end);
        }
    }
    (offsets, placed)
}

/// The size and alignment of a texture of `desc` made castable to `casts`,
/// where there are any and the host has the call that says.
fn castable_info(host: &crate::host::Host, desc: &D3D12_RESOURCE_DESC, casts: &[u32]) -> Option<(u64, u64)> {
    use windows::Win32::Graphics::Direct3D12::{D3D12_MIP_REGION, D3D12_RESOURCE_DESC1, ID3D12Device12};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
    use windows::core::Interface;
    if casts.is_empty() {
        return None;
    }
    let device: ID3D12Device12 = host.device.cast().ok()?;
    let desc1 = D3D12_RESOURCE_DESC1 {
        Dimension: desc.Dimension,
        Alignment: desc.Alignment,
        Width: desc.Width,
        Height: desc.Height,
        DepthOrArraySize: desc.DepthOrArraySize,
        MipLevels: desc.MipLevels,
        Format: desc.Format,
        SampleDesc: desc.SampleDesc,
        Layout: desc.Layout,
        Flags: desc.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    };
    let formats: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
    let (count, list) = (formats.len() as u32, formats.as_ptr());
    // SAFETY: one description, its one list of `count` formats.
    let info = unsafe { device.GetResourceAllocationInfo3(0, 1, &desc1, Some(&count), Some(&list), None) };
    (info.SizeInBytes != u64::MAX && info.Alignment != 0).then_some((info.SizeInBytes, info.Alignment))
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].load(Relaxed));
    let members = state().as_ref().map_or(0, |s| s.members.len());
    tracing::debug!(
        "memory of the alias pool, shared on the host (on: {}): {members} title objects in it now; layouts made {}, the last \
         of {} members, {} MB with memory of its own each, {} MB in its heaps; host copies placed in a heap since the start: \
         {} textures, {} buffers; made with memory of their own: {} not in the layout (made after it), {} of another \
         description than laid out, {} whose placement the host refused, {} with more tiles than laid out (each \
         expected 0); layouts put off because the pages' table was busy {}, heaps refused {}",
        u8::from(crate::cardmem::share_pool()),
        c[LAID_OUT],
        LAST[0].load(Relaxed),
        LAST[1].load(Relaxed) >> 20,
        LAST[2].load(Relaxed) >> 20,
        c[PLACED_TEXTURES],
        c[PLACED_BUFFERS],
        c[LATE],
        c[UNLIKE],
        c[REFUSED],
        c[MORE_TILES],
        c[BUSY],
        c[NO_HEAP],
    );
}

/// Whether the alias pool uses 64 KiB reserved/tiled resources (`#5693`) on
/// supported GPUs (`LARP_ALIAS_TILED`: default on; `0` falls back to placed).
fn alias_tiled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LARP_ALIAS_TILED")
            .is_none_or(|v| v.to_str().map(str::trim) != Some("0"));
        if !on {
            tracing::info!("alias pool: tiled layout disabled (LARP_ALIAS_TILED=0); using placed heaps");
        }
        on
    })
}

/// Whether the alias pool's heaps are kept at `D3D12_RESIDENCY_PRIORITY_HIGH`
/// (`LARP_RESIDENCY_ALIAS_POOL`: unset or anything but `0` is on), on every card.
fn alias_pool_high() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LARP_RESIDENCY_ALIAS_POOL")
            .is_none_or(|v| v.to_str().map(str::trim) != Some("0"));
        tracing::info!(on, "alias pool: heaps at HIGH residency priority (LARP_RESIDENCY_ALIAS_POOL)");
        on
    })
}

/// Whether alias-pool host overlaps are bounded to each pair's common console bytes
/// (`LARP_ALIAS_OVERLAP_LIMIT`: unset or anything but `0` is on; issue #215 / larpcity #1816).
fn alias_overlap_limit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LARP_ALIAS_OVERLAP_LIMIT")
            .is_none_or(|v| v.to_str().map(str::trim) != Some("0"));
        tracing::info!(on, "alias pool: common-byte overlap limit (LARP_ALIAS_OVERLAP_LIMIT)");
        on
    })
}

/// Quick format/dimension/flag check for the shoreline RGBA32F UAV and
/// R11G11B10_FLOAT RT+UAV pair (PR #443, rison1337; issues #295 / #322).
fn is_shoreline_float_pair(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT,
    };
    let (storage, target) = match (a.Format, b.Format) {
        (DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_R11G11B10_FLOAT) => (a, b),
        (DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT) => (b, a),
        _ => return false,
    };
    storage.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && target.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && storage.Flags == D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
        && target.Flags == (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
}

/// The shoreline pass writes an RGBA32F UAV (691c456b95e4519f) and later
/// samples it (ee153b918d4ef2c9). A packed-float render target aliases
/// part of it on the console. On D3D12 those textures have opaque native
/// layouts: even matching the guest page offsets left a blue fringe (#322).
fn incompatible_float_alias(
    (a, bytes_a): (&D3D12_RESOURCE_DESC, u64),
    (b, bytes_b): (&D3D12_RESOURCE_DESC, u64),
    common: u64,
) -> bool {
    if common >= bytes_a && common >= bytes_b {
        return false;
    }
    is_shoreline_float_pair(a, b)
}

/// Cross-format HDR writes through partially shared tiles can leave bright
/// fringes on foliage and water (#729, adwen-007). Check the descriptors
/// before walking the page spans. Only equal-sized allocations can fully overlap.
fn incompatible_tiled_2d_pair(
    (a, bytes_a): (&D3D12_RESOURCE_DESC, u64),
    (b, bytes_b): (&D3D12_RESOURCE_DESC, u64),
    common: impl FnOnce() -> u64,
) -> bool {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT,
    };
    if a.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || b.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
        return false;
    }
    if a.Format == b.Format {
        return false;
    }
    let rw = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    let is_hdr_float_rw = |d: &D3D12_RESOURCE_DESC| {
        (d.Flags & rw).0 != 0
            && matches!(
                d.Format,
                DXGI_FORMAT_R11G11B10_FLOAT
                    | DXGI_FORMAT_R16G16B16A16_FLOAT
                    | DXGI_FORMAT_R32G32B32A32_FLOAT
            )
    };
    is_hdr_float_rw(a) && is_hdr_float_rw(b) && (bytes_a != bytes_b || common() < bytes_a)
}

/// Maximum host byte overlap allowed between two alias-pool members that share `common`
/// console bytes, scaled to the smaller of each member's host size fraction.
fn allowed_overlap(common: u64, bytes_a: u64, size_a: u64, bytes_b: u64, size_b: u64) -> u64 {
    let scaled = |bytes: u64, size: u64| {
        (common.min(bytes) as u128 * size as u128 / bytes.max(1) as u128) as u64
    };
    scaled(bytes_a, size_a).min(scaled(bytes_b, size_b))
}

#[cfg(test)]
mod alias_policy_tests {
    use super::*;
    use crate::cardmem::Figures;

    fn fixture(policy: AliasPolicy, tiled: bool) -> (Vec<Vec<[usize; 2]>>, Vec<Vec<bool>>) {
        // The first two share all their pages. The third shares only
        // one, and the last is disjoint from all the others.
        let mut pages = vec![
            vec![[0, 1], [0, 2]],
            vec![[0, 1], [0, 2]],
            vec![[0, 2], [0, 3]],
            vec![[1, 2]],
        ];
        let mut by_page = HashMap::new();
        for (i, here) in pages.iter().enumerate() {
            for &page in here {
                by_page.entry(page).or_insert_with(Vec::new).push(i);
            }
        }
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        let descs: Vec<_> = [26, 10, 28, 28]
            .into_iter()
            .map(|f| D3D12_RESOURCE_DESC { Format: DXGI_FORMAT(f), ..Default::default() })
            .collect();
        let shares = policy.sharing(&descs, &mut pages, &by_page, tiled, false);
        (pages, shares)
    }

    #[test]
    fn water_copy_is_disjoint_in_placed_and_tiled_layouts() {
        let policy = AliasPolicy::new(None, None, None);
        assert_eq!(policy.own, [26]);
        assert!(policy.automatic);
        let p = PAGE as u64;
        let (_, placed) = fixture(policy.clone(), false);
        assert!(placed[0].iter().all(|&v| !v));
        assert!(placed.iter().all(|row| !row[0]));
        assert!(placed[1][2] && placed[2][1]);
        let sizes = [(2 * p, p), (2 * p, p), (2 * p, p), (p, p)];
        let packed: Vec<_> = sizes.iter().enumerate().map(|(address, &(size, alignment))| {
            Packed { size, alignment, heap: 0, address }
        }).collect();
        let (offsets, _) = pack(&packed, &placed, 1);
        assert_eq!(offsets, [0, 2 * p, 2 * p, 4 * p]);
        let (pages, tiled) = fixture(policy, true);
        assert_eq!(tiled, placed);
        for whole in [[false; 4], [false, true, false, false], [true, false, false, false]] {
            let (offsets, maps, _) = tile_layout(&sizes, &whole, &pages, &tiled);
            let tiles = |i: usize| {
                maps[i].clone().unwrap_or_else(|| {
                    let from = (offsets[i] / p) as u32;
                    (from..from + (sizes[i].0 / p) as u32).collect()
                })
            };
            let water = tiles(0);
            for i in 1..4 {
                assert!(tiles(i).iter().all(|t| !water.contains(t)));
            }
        }
    }

    #[test]
    fn empty_own_restores_sharing_and_explicit_lists_override_the_default() {
        let (pages, baseline) = fixture(AliasPolicy::new(Some(""), None, None), true);
        assert!(pages.iter().all(|p| !p.is_empty()));
        assert!(baseline[0][1] && baseline[0][2] && baseline[1][2]);
        assert!(baseline[3].iter().all(|&v| !v));
        let policy = AliasPolicy::new(Some("10, 28  invalid"), Some("26"), None);
        assert_eq!(policy.own, [10, 28]);
        let (_, shares) = fixture(policy, true);
        assert!(shares.iter().flatten().all(|&v| !v));
        let (_, forced) = fixture(AliasPolicy::new(Some("26"), Some("26"), Some("0")), true);
        assert!(!forced[0][1] && forced[1][2]);
    }

    #[test]
    fn whole_and_fraction_thresholds_use_the_original_guest_page_counts() {
        let (pages, shares) = fixture(AliasPolicy::new(Some(""), Some("26"), None), true);
        assert!(shares[0][1] && !shares[0][2] && shares[1][2]);
        assert!(pages[0].is_empty() || pages[2].is_empty());
        for (setting, partial) in [("0.5", true), ("0.51", false), ("2", false), ("-1", true), ("NaN", true)] {
            let (_, shares) = fixture(AliasPolicy::new(Some(""), None, Some(setting)), true);
            assert!(shares[0][1]);
            assert_eq!(shares[0][2], partial);
            assert_eq!(shares[1][2], partial);
            assert!(shares[3].iter().all(|&v| !v));
        }
    }

    #[test]
    fn automatic_isolation_keeps_streaming_reserve_on_an_eight_gib_card() {
        let auto = AliasPolicy::new(None, None, None);
        let memory = Figures { system: 8 << 30, budget: 7 << 30, used: 5 << 30 };
        let room = memory.target() - memory.used - memory.reserve();
        assert!(auto.fits(Some(memory), room));
        assert!(!auto.fits(Some(memory), room + 1));
        assert!(!auto.fits(Some(Figures { used: 8 << 30, ..memory }), 1));
        assert!(!auto.fits(None, 1));
        let forced = AliasPolicy::new(Some("26"), None, None);
        assert!(forced.fits(None, 1));
    }

    #[test]
    fn tight_automatic_isolation_keeps_only_scene_colour_render_targets() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
        let scene = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 960,
            Height: 544,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT(26),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let volume = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D, ..scene };
        let array = D3D12_RESOURCE_DESC { DepthOrArraySize: 6, ..scene };
        let msaa = D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 2, Quality: 0 }, ..scene };
        let uav_only = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ..scene };
        let small = D3D12_RESOURCE_DESC { Width: 512, ..scene };
        let min_width = D3D12_RESOURCE_DESC { Width: 640, ..scene };
        let other = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT(28), ..scene };

        let auto = AliasPolicy::new(None, None, None);
        assert!(auto.owns(&scene, true));
        assert!(auto.owns(&min_width, true));
        for non_scene in [&volume, &array, &msaa, &uav_only, &small] {
            assert!(!auto.owns(non_scene, true));
            assert!(auto.owns(non_scene, false));
        }

        let explicit = AliasPolicy::new(Some("26"), None, None);
        assert!(explicit.owns(&volume, true));
        let disabled = AliasPolicy::new(Some(""), None, None);
        assert!(!disabled.owns(&scene, true));

        let mut pages = vec![vec![[0, 1]], vec![[0, 1]], vec![[0, 1]]];
        let by_page = HashMap::from([([0, 1], vec![0, 1, 2])]);
        let shares = auto.sharing(&[scene, uav_only, other], &mut pages, &by_page, true, true);
        assert!(pages[0].is_empty() && !pages[1].is_empty() && !pages[2].is_empty());
        assert!(!shares[0][1] && !shares[0][2] && shares[1][2] && shares[2][1]);
    }
}

#[cfg(test)]
mod reset_tests {
    use super::*;

    fn layout(placement: u64, key: u64) -> Layout {
        Layout {
            range: (0, PAGE),
            placement,
            heaps: Vec::new(),
            places: HashMap::new(),
            released: vec![key],
        }
    }

    #[test]
    fn reset_views_require_both_recording_grace_and_completed_submissions() {
        let mut reset = ResetViews::default();
        reset.add(&mut layout(1, 42), 2, 10);
        assert!(reset.take(12, (50, 50)).is_none());
        assert!(reset.take(13, (60, 59)).is_none());
        assert_eq!(reset.take(14, (60, 60)), Some(HashSet::from([42])));
        assert!(reset.take(15, (61, 61)).is_none());
    }

    #[test]
    fn reset_views_ignore_current_ranges_and_wait_for_the_latest_reset() {
        let mut reset = ResetViews::default();
        let mut active = layout(2, 22);
        reset.add(&mut active, 2, 10);
        assert!(reset.keys.is_empty());
        assert_eq!(active.released, [22]);
        reset.add(&mut layout(1, 11), 2, 10);
        reset.add(&mut active, 3, 12);
        assert!(reset.take(14, (60, 60)).is_none());
        assert_eq!(reset.take(15, (60, 60)), Some(HashSet::from([11, 22])));
    }

    fn test_member(object: usize, placement: u64, address: usize) -> Member {
        Member {
            object,
            placement,
            end: address + PAGE,
            desc: D3D12_RESOURCE_DESC::default(),
            casts: Box::new([]),
        }
    }

    fn placed_layout(placement: u64, addresses: &[usize]) -> Layout {
        Layout {
            range: (0, PAGE * 4),
            placement,
            heaps: Vec::new(),
            places: addresses
                .iter()
                .map(|&a| (a, Place { heap: 0, offset: 0, desc: D3D12_RESOURCE_DESC::default(), tiles: None }))
                .collect(),
            released: Vec::new(),
        }
    }

    #[test]
    fn gone_after_or_during_supersede_still_queues_reset_views() {
        let mut s = State::default();
        s.insert_member(0x1000, test_member(1, 1, 0x1000));
        s.insert_member(0x2000, test_member(2, 1, 0x2000));
        s.insert_member(0x3000, test_member(3, 1, 0x3000));
        s.layouts.push(placed_layout(1, &[0x1000, 0x2000, 0x3000]));

        // Object 2 starts dropping while layout 1 is still live (simulating STATE released).
        let (p2, sup2) = s.take_gone(2, 0x2000).unwrap();
        assert_eq!((p2, sup2), (1, false));
        // A newer placement overwrites object 3's address slot before place() replaces layout 1.
        s.insert_member(0x3000, test_member(30, 2, 0x3000));
        assert_eq!(s.supersede_layouts(2, &[(0, PAGE * 4)], 10).0, 0);
        assert!(s.layouts.is_empty());

        // Object 1 drops after layout 1 was already removed.
        assert_eq!(s.take_gone(1, 0x1000), Some((1, true)));
        assert_eq!(s.record_gone_keys(1, 0x1000, true, vec![101], 12), Some(15));
        // Object 2 finishes recording its keys after the concurrent supersede.
        assert_eq!(s.record_gone_keys(p2, 0x2000, sup2, vec![102], 12), None);
        // Displaced object 3 drops after a newer placement took its address; bucket clears.
        assert_eq!(s.take_gone(3, 0x3000), Some((1, true)));
        assert_eq!(s.record_gone_keys(1, 0x3000, true, vec![103], 13), Some(16));
        assert!(s.superseded.is_empty());

        assert!(s.reset.take(15, (5, 5)).is_none());
        assert_eq!(s.reset.take(16, (5, 5)), Some(HashSet::from([101, 102, 103])));

        // A live (non-superseded) member keeps its released keys on its own layout.
        s.insert_member(0x4000, test_member(4, 2, 0x4000));
        s.layouts.push(placed_layout(2, &[0x4000]));
        assert_eq!(s.take_gone(4, 0x4000), Some((2, false)));
        assert_eq!(s.record_gone_keys(2, 0x4000, false, vec![104], 17), None);
        assert_eq!(s.layouts[0].released, [104]);
        assert!(s.reset.keys.is_empty());

        // Superseded placement tracking stays bounded to MAX_SUPERSEDED_PLACEMENTS.
        for p in 3..=(3 + MAX_SUPERSEDED_PLACEMENTS as u64 + 2) {
            s.insert_member(0x1000, test_member(p as usize, p, 0x1000));
            s.layouts.push(placed_layout(p, &[0x1000]));
            let _ = s.supersede_layouts(p + 1, &[(0, PAGE * 4)], 20 + p);
        }
        assert_eq!(s.superseded.len(), MAX_SUPERSEDED_PLACEMENTS);
    }

    #[test]
    fn stale_placement_does_not_regress_or_supersede_newer_layout() {
        let range = (0, PAGE * 4);
        let mut s = State::default();
        s.insert_member(0x1000, test_member(30, 3, 0x1000));
        s.layouts.push(placed_layout(3, &[0x1000]));
        assert_eq!(s.supersede_layouts(3, &[range], 10).0, 0);
        assert_eq!(s.latest_placement, 3);
        assert_eq!(s.layouts.len(), 1);

        // A stale placement (2 < 3) arriving after unlocking `STATE` must keep layout 3 intact.
        let (after, demote) = s.supersede_layouts(2, &[range], 11);
        assert_eq!(after, 0);
        assert!(demote.is_empty());
        assert_eq!(s.latest_placement, 3);
        assert_eq!(s.layouts.len(), 1);
        assert_eq!(s.layouts[0].placement, 3);
        assert!(s.superseded.is_empty());
        // Dropping `range` from `live` still removes the stale-range layout.
        let _ = s.supersede_layouts(2, &[], 12);
        assert!(s.layouts.is_empty());
        assert_eq!(s.latest_placement, 3);
    }
}

#[cfg(test)]
mod overlap_tests {
    use super::{allowed_overlap, incompatible_float_alias, incompatible_tiled_2d_pair, tile_layout, PAGE};

    #[test]
    fn shoreline_float_views_cannot_share_a_partial_allocation() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        let storage = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let target = D3D12_RESOURCE_DESC {
            Format: DXGI_FORMAT_R11G11B10_FLOAT,
            Flags: storage.Flags | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..storage
        };
        let full = 4 << 20;
        let part = 960 << 10;
        assert!(incompatible_float_alias((&storage, full), (&target, part), part));
        assert!(incompatible_float_alias((&target, part), (&storage, full), part));
        assert!(!incompatible_float_alias((&storage, full), (&target, full), full));
        assert!(incompatible_tiled_2d_pair((&storage, full), (&target, part), || part));
        assert!(!incompatible_tiled_2d_pair((&storage, full), (&target, full), || full));
        let mask = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R8_UNORM, ..target };
        assert!(!incompatible_float_alias((&storage, full), (&mask, part), part));
        let sampled = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_NONE, ..target };
        assert!(!incompatible_float_alias((&storage, full), (&sampled, part), part));
    }

    #[test]
    fn tiled_hdr_float_cross_format_pairs_cannot_partially_alias() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        let hdr16 = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let hdr11 = D3D12_RESOURCE_DESC {
            Format: DXGI_FORMAT_R11G11B10_FLOAT,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..hdr16
        };
        let hdr32 = D3D12_RESOURCE_DESC {
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..hdr16
        };
        let full = 4 << 20;
        let part = 1 << 20;
        assert!(incompatible_tiled_2d_pair((&hdr16, full), (&hdr11, part), || panic!("unequal sizes")));
        assert!(incompatible_tiled_2d_pair((&hdr11, part), (&hdr16, full), || part));
        assert!(incompatible_tiled_2d_pair((&hdr32, full), (&hdr16, part), || part));
        assert!(incompatible_tiled_2d_pair((&hdr32, full), (&hdr11, full), || part));
        // Full overlap or same-format pairs are still allowed to share tiles.
        assert!(!incompatible_tiled_2d_pair((&hdr16, full), (&hdr11, full), || full));
        assert!(!incompatible_tiled_2d_pair((&hdr16, full), (&hdr16, part), || part));
        // HDR paired with non-HDR UNORM stays shared to keep the tiled heap compact.
        let r8 = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R8G8B8A8_UNORM, ..hdr11 };
        let sampled = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_NONE, ..hdr11 };
        let volume = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D, ..hdr11 };
        for other in [r8, sampled, volume] {
            assert!(!incompatible_tiled_2d_pair((&hdr16, full), (&other, full), || panic!("unneeded page scan")));
        }
        // Placed heaps retain the narrower shoreline rule.
        assert!(!incompatible_float_alias((&hdr16, full), (&hdr11, part), part));
    }

    #[test]
    fn detached_tiled_partner_gets_disjoint_tiles_when_shares_cleared() {
        let p = PAGE as u64;
        let sizes = [(4 * p, p), (2 * p, p)];
        let whole = [false, false];
        // Member 1 detached from shared guest page indices and `shares` cleared.
        let pages_of = vec![vec![[0, 0], [0, 1], [0, 2], [0, 3]], Vec::new()];
        let shares = vec![vec![false; 2]; 2];
        let (_offsets, maps, top) = tile_layout(&sizes, &whole, &pages_of, &shares);
        let a = maps[0].as_ref().unwrap();
        let b = maps[1].as_ref().unwrap();
        assert_eq!(a.len(), 4);
        assert_eq!(b.len(), 2);
        assert!(b.iter().all(|t| !a.contains(t)), "incompatible pair must not share tiles: {a:?} vs {b:?}");
        assert_eq!(top, 6);
    }

    #[test]
    fn allowed_overlap_scales_common_console_bytes_to_host_size() {
        // 1 MiB shared out of a 4 MiB (host 4 MiB) and 2 MiB (host 3 MiB) member -> min(1 MiB, 1.5 MiB) = 1 MiB.
        assert_eq!(allowed_overlap(1 << 20, 4 << 20, 4 << 20, 2 << 20, 3 << 20), 1 << 20);
        // Zero common bytes allows zero host overlap even if pages touch.
        assert_eq!(allowed_overlap(0, 4 << 20, 4 << 20, 2 << 20, 2 << 20), 0);
        // Full overlap caps at the smaller member's host size.
        assert_eq!(allowed_overlap(2 << 20, 4 << 20, 4 << 20, 2 << 20, 2 << 20), 2 << 20);
    }
}

#[cfg(test)]
mod tiled_layout_tests {
    // Ported from larpcity/larp#5693.
    use super::*;

    #[test]
    fn a_resources_tiles_go_to_the_heap_in_runs() {
        assert_eq!(ranges(&[4, 5, 6, 0, 1, 9]), vec![(4, 3), (0, 2), (9, 1)]);
        assert_eq!(ranges(&[]), vec![]);
        assert_eq!(ranges(&[7, 7]), vec![(7, 1), (7, 1)]);
    }

    #[test]
    fn members_overlap_only_where_they_share_a_page() {
        let one = |size: u64, address: usize| Packed { size, alignment: 1, heap: 0, address };
        // A (8) shares with C (4); B (6) with none; D has no bytes.
        let ones = [one(8, 0), one(6, 1), one(4, 2), one(0, 3)];
        let mut shares = vec![vec![false; 4]; 4];
        shares[0][2] = true;
        shares[2][0] = true;
        let (offsets, placed) = pack(&ones, &shares, 1);
        assert_eq!(offsets[..3], [0, 8, 0]);
        assert_eq!(placed[0].iter().map(|p| p.1).max(), Some(14));
        assert_eq!(placed[0].len(), 3);
    }

    #[test]
    fn a_heap_tile_holds_only_members_that_share_a_page() {
        const T: u64 = PAGE as u64;
        let page = |n: usize| [1, n];
        // 0: placed whole (depth), two tiles over pages 1 and 2. 1: three
        // tiles over page 1 alone; shares with 0. 2: one tile over page 3.
        let sizes = [(2 * T, T), (3 * T, T), (T, T)];
        let whole = [true, false, false];
        let pages_of = vec![vec![page(1), page(2)], vec![page(1)], vec![page(3)]];
        let mut shares = vec![vec![false; 3]; 3];
        shares[0][1] = true;
        shares[1][0] = true;
        let (offsets, maps, top) = tile_layout(&sizes, &whole, &pages_of, &shares);
        // The whole one on its own pages; 1 over its page, then on 0's
        // second tile (they share), then a new tile (not 2's).
        assert_eq!(offsets[0], 0);
        assert!(maps[0].is_none());
        assert_eq!(maps[1].as_deref(), Some(&[0, 1, 3][..]));
        assert_eq!(maps[2].as_deref(), Some(&[2][..]));
        assert_eq!(top, 4);
        // Sound: no tile holds two members that do not share.
        let mut on = vec![Vec::new(); top as usize];
        for t in 0..2 {
            on[t].push(0);
        }
        for (i, map) in maps.iter().enumerate() {
            for &t in map.iter().flatten() {
                on[t as usize].push(i);
            }
        }
        assert!(on.iter().all(|there| there.iter().all(|&i| there.iter().all(|&j| i == j || shares[i][j]))));
    }

    #[test]
    fn random_pools_never_put_members_that_share_nothing_on_one_tile() {
        const T: u64 = PAGE as u64;
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for _ in 0..200 {
            let n = 2 + rnd(30) as usize;
            let pool = 4 + rnd(60) as usize;
            let mut sizes = Vec::new();
            let mut whole = Vec::new();
            let mut pages_of: Vec<Vec<[usize; 2]>> = Vec::new();
            for _ in 0..n {
                let count = 1 + rnd(8) as usize;
                let mut its: Vec<[usize; 2]> = Vec::new();
                for _ in 0..count {
                    let page = [0, rnd(pool as u64) as usize];
                    if !its.contains(&page) {
                        its.push(page);
                    }
                }
                // Host copies larger or smaller than the title's pages.
                let tiles = (its.len() as u64 + rnd(4)).saturating_sub(1).max(1);
                sizes.push((tiles * T, T << rnd(2)));
                whole.push(rnd(4) == 0);
                pages_of.push(its);
            }
            let mut shares = vec![vec![false; n]; n];
            for i in 0..n {
                for j in 0..n {
                    shares[i][j] = i != j && pages_of[i].iter().any(|p| pages_of[j].contains(p));
                }
            }
            let (offsets, maps, top) = tile_layout(&sizes, &whole, &pages_of, &shares);
            let mut on: Vec<Vec<usize>> = vec![Vec::new(); top as usize];
            for i in 0..n {
                if whole[i] {
                    assert!(maps[i].is_none());
                    assert_eq!(offsets[i] % sizes[i].1, 0, "a whole one keeps its alignment");
                    for t in offsets[i] / T..(offsets[i] + sizes[i].0).div_ceil(T) {
                        on[t as usize].push(i);
                    }
                } else {
                    let map = maps[i].as_ref().unwrap();
                    assert_eq!(map.len() as u64, sizes[i].0 / T, "every tile mapped");
                    let mut seen = map.clone();
                    seen.sort_unstable();
                    seen.dedup();
                    assert_eq!(seen.len(), map.len(), "no two of a member's tiles on one heap tile");
                    for &t in map {
                        on[t as usize].push(i);
                    }
                }
            }
            for there in &on {
                for &i in there {
                    for &j in there {
                        assert!(i == j || shares[i][j], "members {i} and {j} share no page but a tile");
                    }
                }
            }
        }
    }

    #[test]
    fn a_reserved_texture_is_made_in_tiles_and_a_buffer_as_it_is() {
        let texture = D3D12_RESOURCE_DESC {
            Dimension: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 65536,
            ..Default::default()
        };
        assert_eq!(reserved_desc(&texture).Layout, D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE);
        assert_eq!(reserved_desc(&texture).Alignment, 0);
        let buffer = buffer_desc(1 << 16);
        assert_eq!(reserved_desc(&buffer).Layout, buffer.Layout);
    }

    #[test]
    fn weighted_vertex_cover_prefers_star_hub_and_chain_middle() {
        const T: u64 = PAGE as u64;
        let p = |n: usize| [0, n];

        // Star graph (same page): 1 large hub (4 tiles) vs 10 small leaves (1 tile each).
        // Evicting only the hub's single conflicting slot saves all 10 leaves.
        let mut pages = vec![vec![p(0), p(1), p(2), p(3)]];
        let mut sizes = vec![4 * T];
        let mut edges = Vec::new();
        for k in 1..=10 {
            pages.push(vec![p(0)]);
            sizes.push(T);
            edges.push((0, k));
        }
        let (slots, isolated, evicted) = resolve_tiled_conflicts(&pages, &sizes, &edges);
        assert_eq!((isolated, evicted), (1, 1));
        assert_eq!(slots[0], vec![None, Some(p(1)), Some(p(2)), Some(p(3))]);
        for k in 1..=10 {
            assert_eq!(slots[k], vec![Some(p(0))]);
        }

        // Star graph (spread across 4 pages): evicting hub costs 4 slots vs 10 for leaves.
        let mut spread_pages = vec![vec![p(0), p(1), p(2), p(3)]];
        for k in 0..10 {
            spread_pages.push(vec![p(k % 4)]);
        }
        let (spread_slots, spread_iso, spread_evicted) = resolve_tiled_conflicts(&spread_pages, &sizes, &edges);
        assert_eq!((spread_iso, spread_evicted), (1, 4));
        assert_eq!(spread_slots[0], vec![None; 4]);
        for k in 1..=10 {
            assert_eq!(spread_slots[k], vec![Some(p((k - 1) % 4))]);
        }

        // 3-node chain A - B - C: evicting B resolves both edges, preserves C and A,
        // and keeps B's non-conflicting middle slot p(5) intact at index 1.
        let chain_pages = vec![vec![p(0), p(1), p(2), p(3)], vec![p(0), p(5), p(4)], vec![p(4)]];
        let chain_sizes = vec![4 * T, 3 * T, T];
        let chain_edges = vec![(0, 1), (1, 2)];
        let (chain_slots, chain_iso, chain_evicted) =
            resolve_tiled_conflicts(&chain_pages, &chain_sizes, &chain_edges);
        assert_eq!((chain_iso, chain_evicted), (1, 2));
        assert_eq!(chain_slots[0], vec![Some(p(0)), Some(p(1)), Some(p(2)), Some(p(3))]);
        assert_eq!(chain_slots[1], vec![None, Some(p(5)), None]);
        assert_eq!(chain_slots[2], vec![Some(p(4))]);
    }

    #[test]
    fn per_slot_eviction_preserves_surviving_guest_tile_alignment() {
        const T: u64 = PAGE as u64;
        let p = |n: usize| [0, n];
        // A (3 tiles) conflicts with B (2 tiles) on p(0); C (2 tiles) shares safely with both.
        let pages = vec![vec![p(0), p(1), p(3)], vec![p(0), p(2)], vec![p(1), p(2)]];
        let sizes = vec![3 * T, 2 * T, 2 * T];
        let (slots, isolated, evicted) = resolve_tiled_conflicts(&pages, &sizes, &[(0, 1)]);
        assert_eq!((isolated, evicted), (1, 1));
        assert_eq!(slots[1], vec![None, Some(p(2))]);

        let mut shares = vec![vec![false; 3]; 3];
        shares[0][2] = true;
        shares[2][0] = true;
        shares[1][2] = true;
        shares[2][1] = true;
        let pair_sizes = [(3 * T, T), (2 * T, T), (2 * T, T)];
        let (_offsets, maps, _top, _stats) = tile_layout_slots(&pair_sizes, &[false; 3], &slots, &shares);
        let a = maps[0].as_ref().unwrap();
        let b = maps[1].as_ref().unwrap();
        let c = maps[2].as_ref().unwrap();
        assert_eq!(b[1], c[1], "surviving non-conflicting slot k=1 must stay aligned on p(2)");
        assert!(b.iter().all(|t| !a.contains(t)), "conflicting HDR pair must share zero tiles: {a:?} vs {b:?}");
    }

    #[test]
    fn member_layout_size_separates_whole_and_tiled_sizes() {
        const T: u64 = PAGE as u64;
        const M: u64 = 1 << 20;
        // Reserved tiled texture uses tiled size (not opaque non-tiled size) and PAGE alignment.
        assert_eq!(member_layout_size(false, (8 * M, T), None, Some(4 * M), None), (4 * M, T, 4 * M));
        // Reserved castable size wins over plain tiled size, still keeping PAGE alignment.
        assert_eq!(member_layout_size(false, (8 * M, 4 * M), None, Some(4 * M), Some((5 * M, 4 * M))), (5 * M, T, 3 * M));
        // If tiled_size is unavailable, falls back to plain/plain_castable.
        assert_eq!(
            member_layout_size(false, (8 * M, 4 * M), Some((10 * M, 4 * M)), None, None),
            (10 * M, T, 0)
        );
        // Whole placed texture ignores tiled_info and preserves its alignment.
        assert_eq!(
            member_layout_size(true, (5 * M, 4 * M), Some((6 * M, 4 * M)), Some(9 * M), None),
            (6 * M, 4 * M, 0)
        );
    }
}
