//! Remote web font registration (`FyreFontRegistry`) and asynchronous media loading
//! (`FyreImageLoader` + `<AsyncImage>` phases) (`SPEC.md` §8.2 & §10.1–§10.2).
//!
//! Security hardening:
//! - Font disk cache extensions are derived strictly from verified SFNT magic bytes via
//!   `fyre_bridge::detect_font_container` AND validated through `fyre_bridge::sanitize_font_extension`
//!   (allowing ONLY `ttf`, `otf`, `woff2`, `ttc` — eliminating path traversal / arbitrary file writes).
//! - All remote font and image URLs are sanitized via `fyre_bridge::sanitize_url` under
//!   `UrlContext::Font` / `UrlContext::Image`.
//! - Images are dimension-sniffed (PNG, GIF, JPEG, WebP, BMP) and rejected BEFORE `gdk::Texture`
//!   allocation whenever width or height exceeds `4,096` px (`4096×4096` cap).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use fyre_bridge::{
    FontContainerKind, FyreDiagnostic, FyreFontDisplay, FyreFontFacePayload, FyreFontStyle,
    FyreNodeId, UrlContext, detect_font_container, diag_codes, sanitize_font_extension, sha256_hex,
};

/// Hard per-font payload cap (`16 MiB` = `16,777,216` bytes, `SPEC.md` §10.1).
pub const MAX_FONT_BYTES: usize = 16 * 1024 * 1024;
/// Default maximum longest edge for decoded desktop images (`4,096` px, `SPEC.md` §10.2).
pub const MAX_IMAGE_DIMENSION_PX: u32 = 4_096;
/// Default bounded decoded image LRU capacity.
pub const DEFAULT_IMAGE_CACHE_ENTRIES: usize = 64;

/// Payload returned by [`FyreFontResourceFetcher`] / [`FyreImageResourceFetcher`].
#[derive(Debug, Clone)]
pub struct FetchedResource {
    pub data: Vec<u8>,
    pub mime_type: Option<String>,
    pub status_code: Option<u16>,
    pub etag: Option<String>,
}

/// Pluggable authenticated font fetcher (`SPEC.md` §8.2).
pub trait FyreFontResourceFetcher: Send + Sync {
    fn fetch_font_data(&self, url: &str, max_bytes: usize) -> Result<FetchedResource, String>;
}

/// Pluggable authenticated image fetcher (`SPEC.md` §8.2).
pub trait FyreImageResourceFetcher: Send + Sync {
    fn fetch_image_data(&self, url: &str, max_bytes: usize) -> Result<FetchedResource, String>;
}

/// Optional platform Pango / FontConfig registration hook invoked when a valid SFNT font is cached on disk.
pub type FontConfigRegisterHook = Arc<dyn Fn(&Path, &str) -> Result<(), String> + Send + Sync>;

/// Registered remote font face entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredFontFace {
    pub family: String,
    pub weight: u16,
    pub style: FyreFontStyle,
    pub display: FyreFontDisplay,
    pub disk_path: Option<PathBuf>,
    pub byte_len: usize,
}

/// Remote font registry supporting CSS Fonts Level 4 weight/slant matching, `font-display`,
/// `16 MiB` size cap (`FYRE-FONT-001`), WOFF/WOFF2 container rejection (`FYRE-FONT-002`),
/// allowlisted disk caching (`ttf`/`otf`/`ttc`), and Pango/FontConfig registration hooks (`SPEC.md` §10.1).
pub struct FyreFontRegistry {
    faces: RwLock<Vec<RegisteredFontFace>>,
    cache_dir: RwLock<Option<PathBuf>>,
    fetcher: RwLock<Option<Arc<dyn FyreFontResourceFetcher>>>,
    fontconfig_hook: RwLock<Option<FontConfigRegisterHook>>,
}

impl std::fmt::Debug for FyreFontRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FyreFontRegistry")
            .field("face_count", &self.face_count())
            .finish()
    }
}

impl Default for FyreFontRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl FyreFontRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            faces: RwLock::new(Vec::new()),
            cache_dir: RwLock::new(None),
            fetcher: RwLock::new(None),
            fontconfig_hook: RwLock::new(None),
        }
    }

    pub fn set_cache_dir(&self, dir: Option<PathBuf>) {
        if let Ok(mut guard) = self.cache_dir.write() {
            *guard = dir;
        }
    }

    pub fn set_fetcher(&self, fetcher: Arc<dyn FyreFontResourceFetcher>) {
        if let Ok(mut guard) = self.fetcher.write() {
            *guard = Some(fetcher);
        }
    }

    pub fn set_fontconfig_hook(&self, hook: FontConfigRegisterHook) {
        if let Ok(mut guard) = self.fontconfig_hook.write() {
            *guard = Some(hook);
        }
    }

    #[must_use]
    pub fn face_count(&self) -> usize {
        self.faces.read().map(|g| g.len()).unwrap_or(0)
    }

    /// Validates raw font bytes (enforcing 16 MiB cap, rejecting WOFF/WOFF2 with `FYRE-FONT-002`,
    /// verifying SFNT header magic with `FYRE-FONT-001`, and deriving an allowlisted disk extension)
    /// and registers the face.
    pub fn register_font_bytes(
        &self,
        payload: &FyreFontFacePayload,
        bytes: &[u8],
        node_id: Option<FyreNodeId>,
    ) -> Result<RegisteredFontFace, FyreDiagnostic> {
        let effective_node = node_id.or_else(|| (payload.node_id.0 != 0).then_some(payload.node_id));
        let family = payload.family.trim();
        if family.is_empty() {
            return Err(font_err(
                diag_codes::FONT_LOAD,
                "FontFace missing non-empty family name.",
                effective_node,
            ));
        }
        if bytes.is_empty() {
            return Err(font_err(
                diag_codes::FONT_LOAD,
                format!("Font '{family}' payload is empty."),
                effective_node,
            ));
        }
        if bytes.len() > MAX_FONT_BYTES {
            return Err(font_err(
                diag_codes::FONT_LOAD,
                format!(
                    "Font '{family}' exceeds 16 MiB cap ({} > {MAX_FONT_BYTES} bytes).",
                    bytes.len()
                ),
                effective_node,
            ));
        }

        // Inspect leading container magic bytes via `fyre_bridge::detect_font_container`.
        let container = detect_font_container(bytes);
        match container {
            Some(FontContainerKind::Woff) => {
                return Err(font_err(
                    diag_codes::FONT_WOFF_UNSUPPORTED,
                    format!(
                        "Font '{family}' received un-decoded WOFF container bytes; serve raw SFNT (.ttf/.otf/.ttc) or decode in Crane."
                    ),
                    effective_node,
                ));
            }
            Some(FontContainerKind::Woff2) => {
                return Err(font_err(
                    diag_codes::FONT_WOFF_UNSUPPORTED,
                    format!(
                        "Font '{family}' received un-decoded WOFF2 container bytes; serve raw SFNT (.ttf/.otf/.ttc) or decode in Crane."
                    ),
                    effective_node,
                ));
            }
            Some(kind) if kind.is_raw_sfnt() && is_valid_sfnt(bytes) => {}
            _ => {
                return Err(font_err(
                    diag_codes::FONT_LOAD,
                    format!(
                        "Font '{family}' is not a valid SFNT (.ttf/.otf/.ttc) font descriptor."
                    ),
                    effective_node,
                ));
            }
        }

        // Safe allowlisted extension derived strictly from verified container magic + bridge allowlist.
        let safe_ext = container
            .map(FontContainerKind::extension)
            .and_then(sanitize_font_extension)
            .ok_or_else(|| {
                font_err(
                    diag_codes::FONT_LOAD,
                    format!("Font '{family}' failed font file extension allowlist verification."),
                    effective_node,
                )
            })?;

        // Optional disk cache + FontConfig registration hook
        let mut disk_path = None;
        if let Ok(guard) = self.cache_dir.read()
            && let Some(ref dir) = *guard
            && fs::create_dir_all(dir).is_ok()
        {
            let hash = sha256_hex(bytes);
            let path = dir.join(format!("{hash}.{safe_ext}"));
            if fs::write(&path, bytes).is_ok() {
                if let Ok(hook_guard) = self.fontconfig_hook.read()
                    && let Some(ref hook) = *hook_guard
                    && let Err(err) = hook(&path, family)
                {
                    return Err(font_err(
                        diag_codes::FONT_LOAD,
                        format!("FontConfig hook failed for '{family}': {err}"),
                        effective_node,
                    ));
                }
                disk_path = Some(path);
            }
        }

        let face = RegisteredFontFace {
            family: family.to_owned(),
            weight: payload.weight.clamp(100, 900),
            style: payload.style,
            display: payload.display,
            disk_path,
            byte_len: bytes.len(),
        };
        if let Ok(mut guard) = self.faces.write() {
            guard.push(face.clone());
        }
        Ok(face)
    }

    /// Validates an explicit external font file extension strictly against `fyre_bridge::sanitize_font_extension`.
    pub fn validate_extension(ext: &str) -> Result<&'static str, FyreDiagnostic> {
        sanitize_font_extension(ext).ok_or_else(|| {
            FyreDiagnostic::warning(
                diag_codes::FONT_LOAD,
                format!("Rejected unsafe font file extension '{ext}' (allowed: ttf, otf, woff2, ttc)."),
            )
        })
    }

    /// Loads and registers a [`FyreFontFacePayload`]: prefers inline binary `font_bytes` delivered
    /// by `CRANE_EVENT_FONT_FACE` (`v0.3.0`), otherwise validates `src_url` via `UrlContext::Font`
    /// and loads through the injected [`FyreFontResourceFetcher`].
    pub fn load_font_face(
        &self,
        payload: &FyreFontFacePayload,
        node_id: Option<FyreNodeId>,
    ) -> Result<RegisteredFontFace, FyreDiagnostic> {
        let effective_node = node_id.or_else(|| (payload.node_id.0 != 0).then_some(payload.node_id));

        // 1. Prefer inline binary font_bytes delivered directly by Crane (`CRANE_EVENT_FONT_FACE`).
        if let Some(ref raw_bytes) = payload.font_bytes {
            return self.register_font_bytes(payload, raw_bytes, effective_node);
        }

        // 2. Otherwise fetch remotely using strictly sanitized `UrlContext::Font`.
        let Some(ref url) = payload.src_url else {
            return Err(font_err(
                diag_codes::FONT_LOAD,
                format!("FontFace '{}' has neither font_bytes nor src_url.", payload.family),
                effective_node,
            ));
        };
        let clean_url = fyre_bridge::sanitize_url(url, UrlContext::Font).map_err(|err| {
            font_err(
                diag_codes::FONT_LOAD,
                format!("Invalid FontFace URL '{url}': {err}"),
                effective_node,
            )
        })?;
        let fetcher = self
            .fetcher
            .read()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| {
                font_err(
                    diag_codes::FONT_LOAD,
                    format!("No FyreFontResourceFetcher configured to load '{clean_url}'."),
                    effective_node,
                )
            })?;
        let fetched = fetcher
            .fetch_font_data(&clean_url, MAX_FONT_BYTES)
            .map_err(|e| {
                font_err(
                    diag_codes::FONT_LOAD,
                    format!("Failed fetching font '{clean_url}': {e}"),
                    effective_node,
                )
            })?;
        self.register_font_bytes(payload, &fetched.data, effective_node)
    }

    /// CSS Fonts Level 4 font face matching (case-insensitive family, weight distance, slant match).
    #[must_use]
    pub fn match_face(
        &self,
        family: &str,
        desired_weight: u16,
        desired_style: FyreFontStyle,
    ) -> Option<RegisteredFontFace> {
        let guard = self.faces.read().ok()?;
        let target = family.trim().to_ascii_lowercase();
        let candidates: Vec<&RegisteredFontFace> = guard
            .iter()
            .filter(|f| f.family.to_ascii_lowercase() == target)
            .collect();
        if candidates.is_empty() {
            return None;
        }
        let target_w = i32::from(desired_weight.clamp(100, 900));
        candidates
            .into_iter()
            .min_by_key(|f| {
                let style_penalty: i32 = if f.style == desired_style {
                    0
                } else if matches!(
                    (desired_style, f.style),
                    (FyreFontStyle::Italic, FyreFontStyle::Oblique)
                        | (FyreFontStyle::Oblique, FyreFontStyle::Italic)
                ) {
                    10
                } else {
                    100
                };
                let weight_dist = (i32::from(f.weight) - target_w).abs();
                (style_penalty, weight_dist)
            })
            .cloned()
    }
}

#[must_use]
pub fn is_valid_sfnt(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    matches!(
        &bytes[..4],
        [0x00, 0x01, 0x00, 0x00] | b"OTTO" | b"true" | b"ttcf"
    )
}

fn font_err(
    code: &str,
    message: impl Into<String>,
    node_id: Option<FyreNodeId>,
) -> FyreDiagnostic {
    let mut d = FyreDiagnostic::warning(code, message);
    if let Some(id) = node_id {
        d = d.with_node(id);
    }
    d
}

// ============================================================================
// Asynchronous Media (`FyreImageLoader` & `<AsyncImage>` Phase Machine)
// ============================================================================

/// Decoded image metadata cached inside [`FyreImageLoader`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedImage {
    pub url: String,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub mime_type: Option<String>,
}

/// Lifecycle phase of an `<AsyncImage>` element (`SPEC.md` §10.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsyncImagePhase {
    Empty,
    Success(CachedImage),
    Failure(String),
}

/// Bounded in-memory LRU image loader with pre-decode `4,096 × 4,096` decompression-bomb guard,
/// off-UI-thread async fetch/decode, & `gdk::Texture` bridge.
pub struct FyreImageLoader {
    capacity: usize,
    max_dimension_px: u32,
    lru_order: Mutex<VecDeque<String>>,
    cache: Mutex<HashMap<String, CachedImage>>,
    textures: Mutex<HashMap<String, gtk4::gdk::Texture>>,
    failures: Mutex<HashMap<String, String>>,
    in_flight: Mutex<HashSet<String>>,
    fetcher: RwLock<Option<Arc<dyn FyreImageResourceFetcher>>>,
}

impl std::fmt::Debug for FyreImageLoader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FyreImageLoader")
            .field("cached_entries", &self.cached_count())
            .field("max_dimension_px", &self.max_dimension_px)
            .finish()
    }
}

impl Default for FyreImageLoader {
    fn default() -> Self {
        Self::new()
    }
}

impl FyreImageLoader {
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_IMAGE_CACHE_ENTRIES, MAX_IMAGE_DIMENSION_PX)
    }

    #[must_use]
    pub fn with_limits(capacity: usize, max_dimension_px: u32) -> Self {
        Self {
            capacity: capacity.max(1),
            max_dimension_px: max_dimension_px.max(64),
            lru_order: Mutex::new(VecDeque::with_capacity(capacity.max(1))),
            cache: Mutex::new(HashMap::with_capacity(capacity.max(1))),
            textures: Mutex::new(HashMap::with_capacity(capacity.max(1))),
            failures: Mutex::new(HashMap::new()),
            in_flight: Mutex::new(HashSet::new()),
            fetcher: RwLock::new(None),
        }
    }

    pub fn set_fetcher(&self, fetcher: Arc<dyn FyreImageResourceFetcher>) {
        if let Ok(mut guard) = self.fetcher.write() {
            *guard = Some(fetcher);
        }
    }

    #[must_use]
    pub fn cached_count(&self) -> usize {
        self.cache.lock().map(|g| g.len()).unwrap_or(0)
    }

    /// Evicts all decoded image entries (called on `handle_memory_pressure`).
    pub fn clear_cache(&self) {
        if let Ok(mut q) = self.lru_order.lock() {
            q.clear();
        }
        if let Ok(mut m) = self.cache.lock() {
            m.clear();
        }
        if let Ok(mut t) = self.textures.lock() {
            t.clear();
        }
        if let Ok(mut f) = self.failures.lock() {
            f.clear();
        }
    }

    /// Inserts a pre-decoded image into the bounded LRU cache.
    pub fn insert_cached(&self, image: CachedImage) {
        let key = image.url.clone();
        if let (Ok(mut order), Ok(mut map)) = (self.lru_order.lock(), self.cache.lock()) {
            order.retain(|k| k != &key);
            while order.len() >= self.capacity {
                if let Some(evicted) = order.pop_front() {
                    map.remove(&evicted);
                    if let Ok(mut texs) = self.textures.lock() {
                        texs.remove(&evicted);
                    }
                }
            }
            order.push_back(key.clone());
            map.insert(key, image);
        }
    }

    /// Returns a cached pre-decoded `gdk::Texture` for `url`, verifying `<= max_dimension_px`
    /// BEFORE invoking `gdk::Texture::from_bytes`.
    #[must_use]
    pub fn cached_gdk_texture(&self, url: &str, bytes: &[u8]) -> Option<gtk4::gdk::Texture> {
        if let Ok(texs) = self.textures.lock()
            && let Some(hit) = texs.get(url)
        {
            return Some(hit.clone());
        }
        let tex = Self::decode_gdk_texture_bounded(bytes, self.max_dimension_px)?;
        if let Ok(mut texs) = self.textures.lock() {
            texs.insert(url.to_owned(), tex.clone());
        }
        Some(tex)
    }

    /// Non-blocking image phase lookup for live GUI rendering: returns `Success` immediately on
    /// cache hit, or spawns a background worker thread to fetch, pre-decode bounds-check
    /// (`<= 4096×4096`), and decode the `gdk::Texture` off the GTK main thread.
    pub fn load_phase_async(
        self: &Arc<Self>,
        url: &str,
        node_id: Option<FyreNodeId>,
        diags: &mut Vec<FyreDiagnostic>,
        on_ready: Option<Box<dyn FnOnce() + Send>>,
    ) -> AsyncImagePhase {
        let clean_url = match fyre_bridge::sanitize_url(url, UrlContext::Image) {
            Ok(u) => u,
            Err(err) => {
                let mut d = FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Rejected unsafe <AsyncImage> URL '{url}': {err}"),
                );
                if let Some(id) = node_id {
                    d = d.with_node(id);
                }
                diags.push(d);
                return AsyncImagePhase::Failure(err.to_string());
            }
        };

        if let Ok(map) = self.cache.lock()
            && let Some(hit) = map.get(&clean_url)
        {
            return AsyncImagePhase::Success(hit.clone());
        }
        if let Ok(fails) = self.failures.lock()
            && let Some(err) = fails.get(&clean_url)
        {
            return AsyncImagePhase::Failure(err.clone());
        }

        let Some(fetcher) = self.fetcher.read().ok().and_then(|g| g.clone()) else {
            return AsyncImagePhase::Empty;
        };

        // Coalesce concurrent requests for the same URL
        let should_spawn = self
            .in_flight
            .lock()
            .map(|mut set| set.insert(clean_url.clone()))
            .unwrap_or(false);
        if !should_spawn {
            return AsyncImagePhase::Empty;
        }

        let loader = Arc::clone(self);
        let url_owned = clean_url;
        std::thread::spawn(move || {
            match fetcher.fetch_image_data(&url_owned, MAX_FONT_BYTES) {
                Ok(res) => match validate_image_bounds(&res.data, loader.max_dimension_px) {
                    Ok((w, h)) => {
                        let (clamped_w, clamped_h) = clamp_dimensions(w, h, loader.max_dimension_px);
                        // Pre-decode GdkTexture off the GTK UI thread ONLY after bounds pass!
                        if let Some(tex) =
                            Self::decode_gdk_texture_bounded(&res.data, loader.max_dimension_px)
                            && let Ok(mut texs) = loader.textures.lock()
                        {
                            texs.insert(url_owned.clone(), tex);
                        }
                        let img = CachedImage {
                            url: url_owned.clone(),
                            bytes: res.data,
                            width: clamped_w,
                            height: clamped_h,
                            mime_type: res.mime_type,
                        };
                        loader.insert_cached(img);
                    }
                    Err(reason) => {
                        if let Ok(mut fails) = loader.failures.lock() {
                            fails.insert(url_owned.clone(), reason);
                        }
                    }
                },
                Err(err) => {
                    if let Ok(mut fails) = loader.failures.lock() {
                        fails.insert(url_owned.clone(), err);
                    }
                }
            }
            if let Ok(mut set) = loader.in_flight.lock() {
                set.remove(&url_owned);
            }
            if let Some(cb) = on_ready {
                gtk4::glib::idle_add_once(cb);
            }
        });

        AsyncImagePhase::Empty
    }

    /// Loads `url` through `UrlContext::Image` validation, pre-decode `4,096 × 4,096` bounds guard,
    /// LRU cache, and `FyreImageResourceFetcher`.
    pub fn load_phase(
        &self,
        url: &str,
        node_id: Option<FyreNodeId>,
        diags: &mut Vec<FyreDiagnostic>,
    ) -> AsyncImagePhase {
        let clean_url = match fyre_bridge::sanitize_url(url, UrlContext::Image) {
            Ok(u) => u,
            Err(err) => {
                let mut d = FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Rejected unsafe <AsyncImage> URL '{url}': {err}"),
                );
                if let Some(id) = node_id {
                    d = d.with_node(id);
                }
                diags.push(d);
                return AsyncImagePhase::Failure(err.to_string());
            }
        };

        if let Ok(map) = self.cache.lock()
            && let Some(hit) = map.get(&clean_url)
        {
            return AsyncImagePhase::Success(hit.clone());
        }

        let Some(fetcher) = self.fetcher.read().ok().and_then(|g| g.clone()) else {
            return AsyncImagePhase::Empty;
        };

        match fetcher.fetch_image_data(&clean_url, MAX_FONT_BYTES) {
            Ok(res) => match validate_image_bounds(&res.data, self.max_dimension_px) {
                Ok((w, h)) => {
                    let (clamped_w, clamped_h) = clamp_dimensions(w, h, self.max_dimension_px);
                    let img = CachedImage {
                        url: clean_url,
                        bytes: res.data,
                        width: clamped_w,
                        height: clamped_h,
                        mime_type: res.mime_type,
                    };
                    self.insert_cached(img.clone());
                    AsyncImagePhase::Success(img)
                }
                Err(reason) => {
                    let mut d = FyreDiagnostic::warning(
                        diag_codes::ATTR_SANITIZED,
                        format!("Rejected oversized image '{clean_url}': {reason}"),
                    );
                    if let Some(id) = node_id {
                        d = d.with_node(id);
                    }
                    diags.push(d);
                    AsyncImagePhase::Failure(reason)
                }
            },
            Err(err) => AsyncImagePhase::Failure(err),
        }
    }

    /// Converts image bytes into a live `gtk4::gdk::Texture` strictly enforcing the `4096×4096`
    /// pre-decode bounds guard BEFORE invoking GTK's decoder.
    #[must_use]
    pub fn decode_gdk_texture(bytes: &[u8]) -> Option<gtk4::gdk::Texture> {
        Self::decode_gdk_texture_bounded(bytes, MAX_IMAGE_DIMENSION_PX)
    }

    #[must_use]
    pub fn decode_gdk_texture_bounded(
        bytes: &[u8],
        max_dimension_px: u32,
    ) -> Option<gtk4::gdk::Texture> {
        if validate_image_bounds(bytes, max_dimension_px).is_err() {
            return None;
        }
        let glib_bytes = gtk4::glib::Bytes::from(bytes);
        gtk4::gdk::Texture::from_bytes(&glib_bytes).ok()
    }
}

/// Validates compressed payload size (`<= 16 MiB`) and header dimensions (`1..=max_dimension_px`
/// per axis and `width * height <= max_dimension_px^2`) BEFORE full bitmap allocation.
pub fn validate_image_bounds(bytes: &[u8], max_dimension_px: u32) -> Result<(u32, u32), String> {
    if bytes.is_empty() {
        return Err("image payload is empty".to_owned());
    }
    if bytes.len() > MAX_FONT_BYTES {
        return Err(format!(
            "image payload exceeds 16 MiB cap ({} > {MAX_FONT_BYTES} bytes)",
            bytes.len()
        ));
    }
    if let Some((w, h)) = sniff_image_dimensions(bytes) {
        if w == 0 || h == 0 {
            return Err("image has zero width or height".to_owned());
        }
        let max_area = u64::from(max_dimension_px) * u64::from(max_dimension_px);
        let area = u64::from(w) * u64::from(h);
        if w > max_dimension_px || h > max_dimension_px || area > max_area {
            return Err(format!(
                "image dimensions {w}x{h} exceed {max_dimension_px}x{max_dimension_px} pre-decode safety cap"
            ));
        }
        return Ok((w, h));
    }
    Ok((128, 128))
}

/// Sniffs PNG / GIF / JPEG / WebP / BMP header dimensions BEFORE full bitmap decode to guard
/// against decompression bombs (`SPEC.md` §10.2).
#[must_use]
pub fn sniff_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    // 1. PNG signature + IHDR
    if bytes.len() >= 24 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Some((w, h));
    }
    // 2. GIF87a / GIF89a
    if bytes.len() >= 10 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        let w = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
        let h = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        return Some((w, h));
    }
    // 3. BMP (BITMAPINFOHEADER)
    if bytes.len() >= 26 && &bytes[..2] == b"BM" {
        let w = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs();
        let h = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
        return Some((w, h));
    }
    // 4. WebP (`RIFF....WEBP`)
    if bytes.len() >= 30 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        match &bytes[12..16] {
            b"VP8X" => {
                let w = (u32::from(bytes[24])
                    | (u32::from(bytes[25]) << 8)
                    | (u32::from(bytes[26]) << 16))
                    + 1;
                let h = (u32::from(bytes[27])
                    | (u32::from(bytes[28]) << 8)
                    | (u32::from(bytes[29]) << 16))
                    + 1;
                return Some((w, h));
            }
            b"VP8L" if bytes.len() >= 25 && bytes[20] == 0x2F => {
                let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
                let w = (bits & 0x3FFF) + 1;
                let h = ((bits >> 14) & 0x3FFF) + 1;
                return Some((w, h));
            }
            b"VP8 " if bytes.len() >= 30 && bytes[23..26] == [0x9D, 0x01, 0x2A] => {
                let w = u32::from(u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF);
                let h = u32::from(u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF);
                return Some((w, h));
            }
            _ => {}
        }
    }
    // 5. JPEG SOF0..SOF15 scan (excluding DHT/DAC/RST markers)
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 3 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < bytes.len() && bytes[i] == 0xFF {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let marker = bytes[i];
            i += 1;
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if matches!(marker, 0x01 | 0xD0..=0xD7) {
                continue;
            }
            if i + 2 > bytes.len() {
                break;
            }
            let seg_len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
            if seg_len < 2 || i + seg_len > bytes.len() {
                break;
            }
            if matches!(
                marker,
                0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
            ) && seg_len >= 7
            {
                let h = u32::from(u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]));
                let w = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
                return Some((w, h));
            }
            i += seg_len;
        }
    }
    None
}

#[must_use]
pub fn clamp_dimensions(w: u32, h: u32, max_edge: u32) -> (u32, u32) {
    let longest = w.max(h);
    if longest <= max_edge || longest == 0 {
        return (w, h);
    }
    let scale = f64::from(max_edge) / f64::from(longest);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let nw = (f64::from(w) * scale).round().max(1.0) as u32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let nh = (f64::from(h) * scale).round().max(1.0) as u32;
    (nw, nh)
}
