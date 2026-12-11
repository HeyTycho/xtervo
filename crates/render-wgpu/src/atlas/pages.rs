//! Pure page packing and glyph-directory structures for the multi-page atlas.
//!
//! Nothing in this module touches wgpu or fontdue, so page rollover, whole-page
//! LRU eviction, per-frame pinning and overflow behavior are unit-testable
//! without a GPU adapter.
//!
//! [`PageAllocator`] fills pages sequentially: the current shelf allocator is
//! used until it reports `Full`, then the next unopened page is opened. Once
//! every page has been opened, a whole page is recycled instead of failing the
//! frame: the least-recently-used page that was **not** pinned during the
//! current frame epoch is cleared and reused. Pinning protects the pages a
//! frame has already referenced (cache hits and fresh allocations), so an
//! eviction can never invalidate geometry that is about to be drawn.

use std::collections::HashMap;
use std::hash::Hash;

use super::MAX_ATLAS_PAGES;

/// Clamps a configured page count to the supported range and the device's
/// `max_texture_array_layers`.
///
/// A device limit of zero (invalid in wgpu, but cheap to defend against) is
/// treated as one layer so the atlas always has a usable page.
pub(crate) fn effective_pages(configured: u32, device_max_layers: u32) -> u32 {
    configured
        .clamp(1, MAX_ATLAS_PAGES)
        .min(device_max_layers.max(1))
}

/// Shelf allocator for one atlas page.
///
/// Packing is deliberately simple: glyphs are placed left-to-right in a shelf
/// whose height is the tallest glyph of that row. There is no backfill and no
/// per-glyph eviction; a page is either still open for packing or recycled as a
/// whole (see [`PageAllocator`]).
#[derive(Debug)]
pub(crate) struct ShelfAllocator {
    width: u32,
    height: u32,
    padding: u32,
    pen_x: u32,
    pen_y: u32,
    row_height: u32,
}

/// Failure of one allocation attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AllocError {
    /// The glyph is larger than a page in at least one dimension.
    TooLarge,
    /// The page/allocator has no vertical space left. `PageAllocator` tries the
    /// next page or an eviction before surfacing this to the caller.
    Full,
}

impl ShelfAllocator {
    pub(crate) fn new(width: u32, height: u32, padding: u32) -> Self {
        Self {
            width,
            height,
            padding,
            pen_x: 0,
            pen_y: 0,
            row_height: 0,
        }
    }

    pub(crate) fn allocate(&mut self, w: u32, h: u32) -> Result<(u32, u32), AllocError> {
        if w == 0 || h == 0 {
            return Ok((0, 0));
        }
        if w > self.width || h > self.height {
            return Err(AllocError::TooLarge);
        }
        if self.pen_x + w > self.width {
            self.pen_x = 0;
            self.pen_y = self.pen_y.saturating_add(self.row_height + self.padding);
            self.row_height = 0;
        }
        if self.pen_y + h > self.height {
            return Err(AllocError::Full);
        }
        let position = (self.pen_x, self.pen_y);
        self.pen_x = self.pen_x.saturating_add(w + self.padding);
        self.row_height = self.row_height.max(h);
        Ok(position)
    }
}

/// Result of one successful page allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Allocation {
    /// Texture-array layer that owns the returned rectangle.
    pub page: u16,
    /// Left edge inside the page.
    pub x: u32,
    /// Top edge inside the page.
    pub y: u32,
    /// The page was recycled by whole-page LRU eviction. The caller must drop
    /// every directory entry and CPU mirror that referenced this page and
    /// zero the GPU layer before uploading the new glyph.
    pub evicted: bool,
    /// The page was opened for the first time (it still contains only zeros).
    pub opened: bool,
}

#[derive(Debug)]
struct PageState {
    allocator: ShelfAllocator,
    opened: bool,
    /// Referenced by the current frame (cache hit or fresh allocation).
    pinned: bool,
    /// Monotonic access tick; the lowest unpinned tick is the LRU victim.
    last_used: u64,
}

impl PageState {
    fn new(width: u32, height: u32, padding: u32) -> Self {
        Self {
            allocator: ShelfAllocator::new(width, height, padding),
            opened: false,
            pinned: false,
            last_used: 0,
        }
    }
}

/// Multi-page shelf allocator with whole-page LRU eviction.
///
/// Pinning is scoped to a frame epoch: call [`Self::begin_frame`] once before
/// allocating/looking up the glyphs of a frame, then [`Self::pin`] every page a
/// cache hit or allocation references. Eviction never picks a pinned page; if
/// every page is pinned, [`Self::allocate`] returns [`AllocError::Full`] and the
/// renderer falls back to its reset-and-retry path.
#[derive(Debug)]
pub(crate) struct PageAllocator {
    width: u32,
    height: u32,
    padding: u32,
    pages: Vec<PageState>,
    current: Option<u16>,
    tick: u64,
    evictions: u64,
}

impl PageAllocator {
    pub(crate) fn new(width: u32, height: u32, padding: u32, pages: u32) -> Self {
        let page_count = pages.max(1) as usize;
        Self {
            width,
            height,
            padding,
            pages: (0..page_count)
                .map(|_| PageState::new(width, height, padding))
                .collect(),
            current: None,
            tick: 0,
            evictions: 0,
        }
    }

    /// Configured page capacity (after device clamps).
    pub(crate) fn capacity(&self) -> u32 {
        self.pages.len() as u32
    }

    /// Pages opened so far. Opened pages are never closed until [`Self::reset`],
    /// so after rollover this counts pages that contain live glyphs.
    pub(crate) fn active_pages(&self) -> u32 {
        self.pages.iter().filter(|page| page.opened).count() as u32
    }

    /// Cumulative whole-page evictions (not reset by [`Self::reset`]).
    pub(crate) fn evictions(&self) -> u64 {
        self.evictions
    }

    /// Starts a new frame epoch and unpins every page.
    pub(crate) fn begin_frame(&mut self) {
        for page in &mut self.pages {
            page.pinned = false;
        }
    }

    /// Marks `page` as referenced by the current frame. Cache hits call this so
    /// whole-page eviction keeps coverage that is still needed on screen.
    pub(crate) fn pin(&mut self, page: u16) {
        if let Some(state) = self.pages.get_mut(page as usize) {
            if state.opened {
                state.pinned = true;
                self.tick = self.tick.wrapping_add(1);
                state.last_used = self.tick;
            }
        }
    }

    /// Whether `page` is pinned for the current epoch (tests/diagnostics).
    #[cfg(test)]
    pub(crate) fn is_pinned(&self, page: u16) -> bool {
        self.pages
            .get(page as usize)
            .is_some_and(|state| state.pinned)
    }

    /// Allocates one glyph, opening pages sequentially and finally recycling
    /// the least-recently-used unpinned page.
    pub(crate) fn allocate(&mut self, w: u32, h: u32) -> Result<Allocation, AllocError> {
        if w == 0 || h == 0 {
            // Empty outlines consume no texels and open no page.
            return Ok(Allocation {
                page: self.current.unwrap_or(0),
                x: 0,
                y: 0,
                evicted: false,
                opened: false,
            });
        }
        if w > self.width || h > self.height {
            return Err(AllocError::TooLarge);
        }

        // Continue filling the current page.
        if let Some(current) = self.current {
            let index = current as usize;
            match self.pages[index].allocator.allocate(w, h) {
                Ok((x, y)) => {
                    self.touch(index, true);
                    return Ok(Allocation {
                        page: current,
                        x,
                        y,
                        evicted: false,
                        opened: false,
                    });
                }
                Err(AllocError::TooLarge) => return Err(AllocError::TooLarge),
                Err(AllocError::Full) => {}
            }
        }

        // Roll over to the first still-unopened page.
        if let Some(index) = self.pages.iter().position(|page| !page.opened) {
            self.pages[index].opened = true;
            self.current = Some(index as u16);
            let (x, y) = self.pages[index].allocator.allocate(w, h)?;
            self.touch(index, true);
            return Ok(Allocation {
                page: index as u16,
                x,
                y,
                evicted: false,
                opened: true,
            });
        }

        // Every page is open and the current one is full: recycle the LRU
        // page that this frame has not referenced. All pinned means the frame's
        // visible glyph set does not fit; the renderer resets and retries.
        let victim = self
            .pages
            .iter()
            .enumerate()
            .filter(|(_, page)| !page.pinned)
            .min_by_key(|(_, page)| page.last_used)
            .map(|(index, _)| index)
            .ok_or(AllocError::Full)?;

        self.pages[victim].allocator = ShelfAllocator::new(self.width, self.height, self.padding);
        let (x, y) = self.pages[victim].allocator.allocate(w, h)?;
        self.current = Some(victim as u16);
        self.evictions += 1;
        self.touch(victim, true);
        Ok(Allocation {
            page: victim as u16,
            x,
            y,
            evicted: true,
            opened: false,
        })
    }

    /// Forgets every page and starts over at page 0. Cumulative eviction
    /// statistics are kept by the caller-facing atlas stats, not here.
    pub(crate) fn reset(&mut self) {
        for page in &mut self.pages {
            *page = PageState::new(self.width, self.height, self.padding);
        }
        self.current = None;
        self.tick = 0;
    }

    fn touch(&mut self, index: usize, pinned: bool) {
        self.tick = self.tick.wrapping_add(1);
        let page = &mut self.pages[index];
        page.pinned |= pinned;
        page.last_used = self.tick;
    }
}

#[derive(Debug)]
struct DirectoryEntry<V> {
    page: Option<u16>,
    value: V,
}

/// Cached glyph directory with a page index.
///
/// The atlas needs two operations a plain `HashMap` cannot provide cheaply:
/// remove every glyph that lives on an evicted page, and replace an entry that
/// moved to another page without leaking stale keys in the page index.
pub(crate) struct GlyphDirectory<K, V> {
    entries: HashMap<K, DirectoryEntry<V>>,
    by_page: Vec<Vec<K>>,
}

impl<K, V> std::fmt::Debug for GlyphDirectory<K, V>
where
    K: std::fmt::Debug,
    V: std::fmt::Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlyphDirectory")
            .field("entries", &self.entries)
            .field("pages", &self.by_page.len())
            .finish()
    }
}

impl<K, V> GlyphDirectory<K, V> {
    pub(crate) fn new(pages: u32) -> Self {
        let page_count = pages.max(1) as usize;
        Self {
            entries: HashMap::new(),
            by_page: (0..page_count).map(|_| Vec::new()).collect(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        for keys in &mut self.by_page {
            keys.clear();
        }
    }
}

impl<K, V> GlyphDirectory<K, V>
where
    K: Eq + Hash + Clone,
{
    /// Inserts or replaces one glyph. Replacing an entry that pointed at a page
    /// removes the old key from that page's index. `page: None` is used by
    /// cached empty/whitespace glyphs, which consume no atlas texels.
    pub(crate) fn insert(&mut self, key: K, page: Option<u16>, value: V) -> Option<V> {
        let previous = self.entries.remove(&key);
        if let Some(previous) = &previous {
            if let Some(page) = previous.page {
                self.remove_key_from_page(page, &key);
            }
        }
        if let Some(page) = page {
            if let Some(keys) = self.by_page.get_mut(page as usize) {
                keys.push(key.clone());
            }
        }
        self.entries.insert(key, DirectoryEntry { page, value });
        previous.map(|entry| entry.value)
    }

    /// Drops every entry on `page` and returns their keys. Called after a
    /// whole-page eviction, before the layer is zeroed and reused.
    pub(crate) fn remove_page(&mut self, page: u16) -> Vec<K> {
        let keys = self
            .by_page
            .get_mut(page as usize)
            .map(std::mem::take)
            .unwrap_or_default();
        for key in &keys {
            self.entries.remove(key);
        }
        keys
    }

    /// Removes one entry and clears its page-index slot.
    #[cfg(test)]
    pub(crate) fn remove(&mut self, key: &K) -> Option<V> {
        let entry = self.entries.remove(key)?;
        if let Some(page) = entry.page {
            self.remove_key_from_page(page, key);
        }
        Some(entry.value)
    }

    fn remove_key_from_page(&mut self, page: u16, key: &K) {
        if let Some(keys) = self.by_page.get_mut(page as usize) {
            keys.retain(|candidate| candidate != key);
        }
    }
}

impl<K, V> GlyphDirectory<K, V>
where
    K: Eq + Hash,
{
    pub(crate) fn get(&self, key: &K) -> Option<&V> {
        self.entries.get(key).map(|entry| &entry.value)
    }

    /// Page that owns `key`, if it consumes atlas texels.
    #[cfg(test)]
    pub(crate) fn page_of(&self, key: &K) -> Option<u16> {
        self.entries.get(key).and_then(|entry| entry.page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shelf_allocator_packs_rows_and_reports_full() {
        let mut allocator = ShelfAllocator::new(16, 8, 1);
        assert_eq!(allocator.allocate(6, 3), Ok((0, 0)));
        assert_eq!(allocator.allocate(6, 3), Ok((7, 0)));
        // Third 6px glyph wraps to the next shelf.
        assert_eq!(allocator.allocate(6, 3), Ok((0, 4)));
        // 3px high glyph still fits on the second shelf.
        assert_eq!(allocator.allocate(6, 3), Ok((7, 4)));
        // A third shelf would start at y=8, which is outside the page.
        assert_eq!(allocator.allocate(6, 1), Err(AllocError::Full));
    }

    #[test]
    fn shelf_allocator_rejects_glyphs_larger_than_the_page() {
        let mut allocator = ShelfAllocator::new(16, 8, 1);
        assert_eq!(allocator.allocate(17, 1), Err(AllocError::TooLarge));
        assert_eq!(allocator.allocate(1, 9), Err(AllocError::TooLarge));
    }

    #[test]
    fn empty_bitmap_allocates_nothing() {
        let mut allocator = ShelfAllocator::new(16, 8, 1);
        assert_eq!(allocator.allocate(0, 0), Ok((0, 0)));
        assert_eq!(allocator.pen_x, 0);
        assert_eq!(allocator.pen_y, 0);

        let mut pages = PageAllocator::new(16, 8, 1, 3);
        let allocation = pages.allocate(0, 0).expect("empty allocation");
        assert_eq!(allocation.page, 0);
        assert!(!allocation.opened);
        assert!(!allocation.evicted);
        assert_eq!(
            pages.active_pages(),
            0,
            "an empty bitmap must not open a page"
        );
    }

    #[test]
    fn pages_fill_sequentially_and_open_in_order() {
        // 16x16 glyphs in a 32x48 page with 1px padding: one per shelf row
        // (32 - 16 - 1 < 16), exactly two rows, so two glyphs per page.
        let mut pages = PageAllocator::new(32, 48, 1, 3);
        let first = pages.allocate(16, 16).expect("first glyph");
        assert_eq!(
            first,
            Allocation {
                page: 0,
                x: 0,
                y: 0,
                evicted: false,
                opened: true,
            }
        );
        let second = pages.allocate(16, 16).expect("second glyph");
        assert_eq!((second.page, second.x, second.y), (0, 0, 17));
        assert!(!second.opened);

        // The current page is full: the allocator opens page 1, not an eviction.
        let third = pages.allocate(16, 16).expect("third glyph");
        assert_eq!(third.page, 1);
        assert!(third.opened);
        assert!(!third.evicted);
        assert_eq!(pages.capacity(), 3);
        assert_eq!(pages.active_pages(), 2);
        assert_eq!(pages.evictions(), 0);
    }

    #[test]
    fn allocation_on_the_current_page_pins_it_for_the_rest_of_the_frame() {
        // 32x64 page with 16x16 glyphs: three shelf rows fit per page.
        let mut pages = PageAllocator::new(32, 64, 1, 2);
        for _ in 0..5 {
            pages.allocate(16, 16).expect("fill glyph");
        }
        assert_eq!(pages.active_pages(), 2);

        pages.begin_frame();
        pages.pin(0);
        // This lands on the partially filled current page (page 1).
        let allocated = pages.allocate(16, 16).expect("current-page allocation");
        assert_eq!(allocated.page, 1);
        assert!(!allocated.evicted);

        // The allocation made page 1 referenced by this frame, so a later
        // allocation must not recycle it and invalidate already-built geometry.
        assert_eq!(pages.allocate(16, 16), Err(AllocError::Full));
        assert_eq!(pages.evictions(), 0);
    }

    #[test]
    fn lru_eviction_skips_pages_pinned_by_the_current_frame() {
        let mut pages = PageAllocator::new(32, 48, 1, 2);
        // Fill both pages (2 glyphs each).
        for _ in 0..4 {
            pages.allocate(16, 16).expect("fill glyph");
        }
        assert_eq!(pages.active_pages(), 2);

        // Pin page 0: it is the oldest page, but the current frame uses it.
        pages.begin_frame();
        pages.pin(0);
        assert!(pages.is_pinned(0));

        let evicted = pages.allocate(16, 16).expect("evict unpinned page");
        assert!(evicted.evicted);
        assert_eq!(evicted.page, 1, "LRU must skip the pinned page");
        assert_eq!(evicted.x, 0);
        assert_eq!(evicted.y, 0);
        assert_eq!(pages.evictions(), 1);
        // The eviction is itself referenced by this frame.
        assert!(pages.is_pinned(1));
    }

    #[test]
    fn all_pinned_pages_report_full() {
        let mut pages = PageAllocator::new(32, 48, 1, 2);
        for _ in 0..4 {
            pages.allocate(16, 16).expect("fill glyph");
        }
        pages.begin_frame();
        pages.pin(0);
        pages.pin(1);
        assert_eq!(pages.allocate(16, 16), Err(AllocError::Full));
        assert_eq!(pages.evictions(), 0, "pinned pages must never be evicted");

        // Once the frame ends, the next epoch can evict again.
        pages.begin_frame();
        assert!(
            pages
                .allocate(16, 16)
                .expect("eviction after frame")
                .evicted
        );
    }

    #[test]
    fn evicted_page_is_reused_before_the_next_eviction() {
        let mut pages = PageAllocator::new(32, 48, 1, 2);
        for _ in 0..4 {
            pages.allocate(16, 16).expect("fill glyph");
        }
        pages.begin_frame();
        let evicted = pages.allocate(16, 16).expect("evict");
        assert!(evicted.evicted);

        // The freshly recycled page has a full second shelf row available; the
        // next glyph reuses it instead of evicting once per glyph.
        let reused = pages.allocate(16, 16).expect("reuse recycled page");
        assert!(!reused.evicted);
        assert!(!reused.opened);
        assert_eq!(reused.page, evicted.page);
        assert_eq!((reused.x, reused.y), (0, 17));
        assert_eq!(pages.evictions(), 1);
    }

    #[test]
    fn reset_returns_to_page_zero_and_unpins() {
        let mut pages = PageAllocator::new(32, 48, 1, 2);
        for _ in 0..4 {
            pages.allocate(16, 16).expect("fill glyph");
        }
        pages.begin_frame();
        pages.allocate(16, 16).expect("evict once");
        pages.pin(1);
        pages.reset();
        assert_eq!(pages.active_pages(), 0);
        assert!(!pages.is_pinned(1));
        assert_eq!(pages.evictions(), 1, "cumulative evictions survive reset");

        let first = pages.allocate(16, 16).expect("after reset");
        assert_eq!(first.page, 0);
        assert!(first.opened);
        assert!(!first.evicted);
    }

    #[test]
    fn oversized_glyphs_are_reported_without_touching_pages() {
        let mut pages = PageAllocator::new(32, 32, 1, 2);
        assert_eq!(pages.allocate(33, 1), Err(AllocError::TooLarge));
        assert_eq!(pages.allocate(1, 33), Err(AllocError::TooLarge));
        assert_eq!(pages.active_pages(), 0);
    }

    #[test]
    fn effective_pages_clamps_configuration_and_device_limit() {
        assert_eq!(effective_pages(4, 8), 4);
        assert_eq!(effective_pages(0, 8), 1);
        assert_eq!(effective_pages(1, 8), 1);
        assert_eq!(effective_pages(99, 256), MAX_ATLAS_PAGES);
        assert_eq!(effective_pages(4, 2), 2);
        assert_eq!(effective_pages(4, 1), 1);
        assert_eq!(effective_pages(8, 0), 1);
    }

    #[test]
    fn directory_tracks_pages_and_drops_evicted_entries() {
        let mut directory: GlyphDirectory<i32, i32> = GlyphDirectory::new(3);
        assert!(directory.insert(1, Some(0), 10).is_none());
        assert!(directory.insert(2, Some(0), 20).is_none());
        assert!(directory.insert(3, Some(1), 30).is_none());
        assert!(directory.insert(4, None, 40).is_none());
        assert_eq!(directory.len(), 4);
        assert_eq!(directory.get(&1), Some(&10));
        assert_eq!(directory.page_of(&1), Some(0));
        assert_eq!(directory.page_of(&4), None);

        // Removing a page-less entry keeps the page index consistent.
        assert_eq!(directory.remove(&4), Some(40));
        assert_eq!(directory.get(&4), None);
        assert!(directory.insert(4, None, 40).is_none());

        let mut removed = directory.remove_page(0);
        removed.sort_unstable();
        assert_eq!(removed, vec![1, 2]);
        assert_eq!(directory.len(), 2);
        assert_eq!(directory.get(&1), None);
        assert_eq!(directory.get(&3), Some(&30));
        assert!(directory.remove_page(0).is_empty());

        // Moving an entry to another page must remove it from the old index.
        assert_eq!(directory.insert(3, Some(0), 31), Some(30));
        assert_eq!(directory.page_of(&3), Some(0));
        assert_eq!(directory.remove_page(1), Vec::<i32>::new());
        assert_eq!(directory.remove_page(0), vec![3]);

        directory.insert(5, None, 50);
        directory.clear();
        assert_eq!(directory.len(), 0);
        assert_eq!(directory.get(&5), None);
        assert!(directory.remove_page(0).is_empty());
    }
}
