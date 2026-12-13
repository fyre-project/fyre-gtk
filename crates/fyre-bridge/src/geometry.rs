//! Thread-safe RAII wrapper over all 14 `crane_geometry_*` C ABI functions from `crane-mock`.

use std::fmt;

use crate::ffi::{
    self, CraneBytes, CraneGeometry, CraneOwnedBytes, CraneRect, CraneScrollMetrics,
    CraneViewportMetrics, OwnedBytes,
};
use crate::types::FyreNodeId;

/// Screen-space layout bounding rectangle in logical GTK/GDK points.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FyreRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl FyreRect {
    /// Constructs a new [`FyreRect`].
    #[must_use]
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self { x, y, width, height }
    }

    pub(crate) const fn to_ffi(self) -> CraneRect {
        CraneRect { x: self.x, y: self.y, width: self.width, height: self.height }
    }

    pub(crate) const fn from_ffi(r: CraneRect) -> Self {
        Self { x: r.x, y: r.y, width: r.width, height: r.height }
    }
}

/// Scroll offset and content/viewport dimensions for a scrollable node.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FyreScrollMetrics {
    pub offset_x: f64,
    pub offset_y: f64,
    pub content_width: f64,
    pub content_height: f64,
    pub viewport_width: f64,
    pub viewport_height: f64,
}

impl FyreScrollMetrics {
    pub(crate) const fn to_ffi(self) -> CraneScrollMetrics {
        CraneScrollMetrics {
            offset_x: self.offset_x,
            offset_y: self.offset_y,
            content_width: self.content_width,
            content_height: self.content_height,
            viewport_width: self.viewport_width,
            viewport_height: self.viewport_height,
        }
    }

    pub(crate) const fn from_ffi(m: CraneScrollMetrics) -> Self {
        Self {
            offset_x: m.offset_x,
            offset_y: m.offset_y,
            content_width: m.content_width,
            content_height: m.content_height,
            viewport_width: m.viewport_width,
            viewport_height: m.viewport_height,
        }
    }
}

/// Desktop/window viewport geometry metrics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FyreViewportMetrics {
    pub width: f64,
    pub height: f64,
    pub scale_factor: f64,
    pub refresh_rate_hz: f64,
}

impl Default for FyreViewportMetrics {
    fn default() -> Self {
        Self { width: 1280.0, height: 800.0, scale_factor: 1.0, refresh_rate_hz: 60.0 }
    }
}

impl FyreViewportMetrics {
    pub(crate) const fn to_ffi(self) -> CraneViewportMetrics {
        CraneViewportMetrics {
            width: self.width,
            height: self.height,
            scale_factor: self.scale_factor,
            refresh_rate_hz: self.refresh_rate_hz,
        }
    }

    pub(crate) const fn from_ffi(v: CraneViewportMetrics) -> Self {
        Self {
            width: v.width,
            height: v.height,
            scale_factor: v.scale_factor,
            refresh_rate_hz: v.refresh_rate_hz,
        }
    }
}

/// Thread-safe RAII wrapper over Zig `crane-mock`'s `crane_geometry_t` geometry & hit-test table.
pub struct GeometrySnapshot {
    raw: *mut CraneGeometry,
}

// SAFETY: `crane_geometry_t` is internally mutex-synchronized in Zig (`crane-mock/src/geometry.zig`).
unsafe impl Send for GeometrySnapshot {}
unsafe impl Sync for GeometrySnapshot {}

impl fmt::Debug for GeometrySnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeometrySnapshot")
            .field("tracked_count", &self.tracked_count())
            .field("viewport", &self.viewport())
            .finish()
    }
}

impl Default for GeometrySnapshot {
    fn default() -> Self {
        Self::new()
    }
}

impl GeometrySnapshot {
    /// Allocates a new thread-safe [`GeometrySnapshot`] via `crane_geometry_create`.
    #[must_use]
    pub fn new() -> Self {
        // SAFETY: Allocates a fresh `crane_geometry_t` handle owned by this wrapper.
        let raw = unsafe { ffi::crane_geometry_create() };
        assert!(!raw.is_null(), "crane_geometry_create returned NULL");
        Self { raw }
    }

    /// Clears all tracked nodes from this geometry snapshot (`crane_geometry_reset`).
    pub fn reset(&self) {
        // SAFETY: `self.raw` is valid until `Drop`.
        unsafe { ffi::crane_geometry_reset(self.raw) };
    }

    /// Records or updates a rendered node's frame, visibility, z-order, optional scroll
    /// metrics, and optional rendered text (`crane_geometry_update_node`).
    pub fn update_node(
        &self,
        node_id: FyreNodeId,
        frame: FyreRect,
        is_rendered: bool,
        z_order: i64,
        scroll: Option<FyreScrollMetrics>,
        rendered_text: Option<&str>,
    ) {
        let (has_scroll, scroll_ffi) = match scroll {
            Some(m) => (true, m.to_ffi()),
            None => (false, CraneScrollMetrics::default()),
        };
        let (has_text, text_bytes) = match rendered_text {
            Some(t) => (true, CraneBytes::from_str(t)),
            None => (false, CraneBytes::empty()),
        };
        // SAFETY: `self.raw` is valid and `text_bytes` lives for the call.
        unsafe {
            ffi::crane_geometry_update_node(
                self.raw,
                node_id.0,
                frame.to_ffi(),
                is_rendered,
                z_order,
                has_scroll,
                scroll_ffi,
                has_text,
                text_bytes,
            );
        }
    }

    /// Updates scroll metrics for an already tracked node (`crane_geometry_update_scroll`).
    pub fn update_scroll(&self, node_id: FyreNodeId, metrics: FyreScrollMetrics) {
        // SAFETY: `self.raw` is valid.
        unsafe { ffi::crane_geometry_update_scroll(self.raw, node_id.0, metrics.to_ffi()) };
    }

    /// Removes a single node from the geometry snapshot (`crane_geometry_remove_node`).
    pub fn remove_node(&self, node_id: FyreNodeId) {
        // SAFETY: `self.raw` is valid.
        unsafe { ffi::crane_geometry_remove_node(self.raw, node_id.0) };
    }

    /// Updates the active viewport metrics (`crane_geometry_update_viewport`).
    pub fn update_viewport(&self, viewport: FyreViewportMetrics) {
        // SAFETY: `self.raw` is valid.
        unsafe { ffi::crane_geometry_update_viewport(self.raw, viewport.to_ffi()) };
    }

    /// Queries the current viewport metrics (`crane_geometry_get_viewport`).
    #[must_use]
    pub fn viewport(&self) -> FyreViewportMetrics {
        // SAFETY: `self.raw` is valid.
        let raw = unsafe { ffi::crane_geometry_get_viewport(self.raw) };
        FyreViewportMetrics::from_ffi(raw)
    }

    /// Performs z-ordered hit-testing at `(x, y)` (`crane_geometry_hit_test`).
    #[must_use]
    pub fn hit_test(&self, x: f64, y: f64) -> Option<FyreNodeId> {
        let mut out_id = 0u64;
        // SAFETY: `self.raw` and stack out-pointer are valid.
        let hit = unsafe { ffi::crane_geometry_hit_test(self.raw, x, y, &mut out_id) };
        hit.then_some(FyreNodeId(out_id))
    }

    /// Queries the screen-space layout box for `node_id` (`crane_geometry_get_layout_box`).
    #[must_use]
    pub fn layout_box(&self, node_id: FyreNodeId) -> Option<FyreRect> {
        let mut rect = CraneRect::default();
        // SAFETY: `self.raw` and stack out-pointer are valid.
        let found = unsafe { ffi::crane_geometry_get_layout_box(self.raw, node_id.0, &mut rect) };
        found.then(|| FyreRect::from_ffi(rect))
    }

    /// Returns whether `node_id` was rendered in the latest frame (`crane_geometry_is_rendered`).
    #[must_use]
    pub fn is_rendered(&self, node_id: FyreNodeId) -> bool {
        // SAFETY: `self.raw` is valid.
        unsafe { ffi::crane_geometry_is_rendered(self.raw, node_id.0) }
    }

    /// Queries scroll metrics for `node_id` (`crane_geometry_get_scroll`).
    #[must_use]
    pub fn scroll_metrics(&self, node_id: FyreNodeId) -> Option<FyreScrollMetrics> {
        let mut out = CraneScrollMetrics::default();
        // SAFETY: `self.raw` and stack out-pointer are valid.
        let found = unsafe { ffi::crane_geometry_get_scroll(self.raw, node_id.0, &mut out) };
        found.then(|| FyreScrollMetrics::from_ffi(out))
    }

    /// Queries the captured rendered text for `node_id` (`crane_geometry_get_rendered_text`).
    #[must_use]
    pub fn rendered_text(&self, node_id: FyreNodeId) -> Option<String> {
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.raw` and stack out-pointer are valid.
        let found =
            unsafe { ffi::crane_geometry_get_rendered_text(self.raw, node_id.0, &mut out) };
        let guard = OwnedBytes::from_raw(out);
        found.then(|| guard.to_string_lossy())
    }

    /// Returns the total number of tracked nodes (`crane_geometry_tracked_count`).
    #[must_use]
    pub fn tracked_count(&self) -> usize {
        // SAFETY: `self.raw` is valid.
        unsafe { ffi::crane_geometry_tracked_count(self.raw) }
    }
}

impl Drop for GeometrySnapshot {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` was allocated by `crane_geometry_create` and is freed once here.
            unsafe { ffi::crane_geometry_destroy(self.raw) };
            self.raw = std::ptr::null_mut();
        }
    }
}
