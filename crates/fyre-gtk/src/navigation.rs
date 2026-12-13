//! Navigation coordination, 16-entry LRU frozen back-stack snapshots, distinct `sheet` vs
//! `fullScreenCover` modal presentations, FIFO `pending_dialogs`, deep-link sanitization
//! (`FyreDeepLinkRouter`), and 64 KiB bounded `FyreRestorableSessionState` (`SPEC.md` §4.4 & §9).

use std::collections::{BTreeMap, HashMap, VecDeque};

use fyre_bridge::{
    FyreDiagnostic, FyreDialogRequest, FyreNavigationEvent, FyreNavigationFailure,
    FyreNavigationKind, FyrePresentationHint, JsonValue, MAX_HISTORY_DELTA, diag_codes,
};

use crate::store::FyreNodeSnapshot;

/// Maximum frozen back-stack snapshots kept in LRU memory (`SPEC.md` §9.1).
pub const MAX_FROZEN_SNAPSHOTS: usize = 16;
/// Hard byte cap for serialized [`FyreRestorableSessionState`] (`SPEC.md` §4.4 — 64 KiB).
pub const MAX_RESTORABLE_SESSION_BYTES: usize = 65_536;
/// Schema version for [`FyreRestorableSessionState`].
pub const RESTORABLE_SESSION_SCHEMA_VERSION: u32 = 1;

/// Single navigation entry on the session stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationEntry {
    pub url: String,
    pub title: Option<String>,
    pub entry_index: usize,
    pub entry_key: String,
    pub presentation_hint: FyrePresentationHint,
}

/// Active modal presentation kind (strictly distinguishing `Sheet` vs `FullScreenCover`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveModalPresentation {
    Sheet { url: String, title: Option<String>, entry_key: String },
    FullScreenCover { url: String, title: Option<String>, entry_key: String },
}

/// Non-blocking navigation error banner surfaced when navigation fails over an existing live `<body>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationErrorBanner {
    pub url: String,
    pub message: String,
    pub status_code: Option<i32>,
    pub is_offline: bool,
}

/// Per-tab navigation coordinator synchronized with Crane session history (`SPEC.md` §9.1–§9.2).
#[derive(Debug, Clone, Default)]
pub struct NavigationCoordinator {
    stack: Vec<NavigationEntry>,
    current_index: Option<usize>,
    active_modal: Option<ActiveModalPresentation>,
    frozen_order: VecDeque<String>,
    frozen_snapshots: HashMap<String, FyreNodeSnapshot>,
    active_frozen_key: Option<String>,
    pending_dialogs: VecDeque<FyreDialogRequest>,
    error_banner: Option<NavigationErrorBanner>,
    diagnostics: Vec<FyreDiagnostic>,
}

impl NavigationCoordinator {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn stack(&self) -> &[NavigationEntry] {
        &self.stack
    }

    #[must_use]
    pub fn current_entry(&self) -> Option<&NavigationEntry> {
        self.current_index.and_then(|idx| self.stack.get(idx))
    }

    #[must_use]
    pub fn current_url(&self) -> Option<&str> {
        self.current_entry().map(|e| e.url.as_str())
    }

    #[must_use]
    pub fn can_go_back(&self) -> bool {
        self.current_index.is_some_and(|i| i > 0) || self.active_modal.is_some()
    }

    #[must_use]
    pub fn can_go_forward(&self) -> bool {
        self.current_index.is_some_and(|i| i + 1 < self.stack.len())
    }

    #[must_use]
    pub fn active_modal(&self) -> Option<&ActiveModalPresentation> {
        self.active_modal.as_ref()
    }

    #[must_use]
    pub fn error_banner(&self) -> Option<&NavigationErrorBanner> {
        self.error_banner.as_ref()
    }

    pub fn dismiss_error_banner(&mut self) {
        self.error_banner = None;
    }

    /// Returns whether the view is currently displaying an immutable frozen back-stack snapshot
    /// (`isFrozenSnapshot == true` -> suppresses interactive events with `FYRE-EVT-002`).
    #[must_use]
    pub fn is_frozen_snapshot_active(&self) -> bool {
        self.active_frozen_key.is_some()
    }

    #[must_use]
    pub fn active_frozen_snapshot(&self) -> Option<&FyreNodeSnapshot> {
        self.active_frozen_key
            .as_deref()
            .and_then(|k| self.frozen_snapshots.get(k))
    }

    pub fn activate_frozen_snapshot(&mut self, entry_key: &str) -> bool {
        if self.frozen_snapshots.contains_key(entry_key) {
            self.active_frozen_key = Some(entry_key.to_owned());
            true
        } else {
            false
        }
    }

    pub fn clear_active_frozen_snapshot(&mut self) {
        self.active_frozen_key = None;
    }

    /// Stores a frozen back-stack snapshot in the bounded 16-entry LRU cache (`SPEC.md` §9.1).
    pub fn cache_frozen_snapshot(&mut self, entry_key: impl Into<String>, snapshot: FyreNodeSnapshot) {
        let key = entry_key.into();
        self.frozen_order.retain(|k| k != &key);
        while self.frozen_order.len() >= MAX_FROZEN_SNAPSHOTS {
            if let Some(evicted) = self.frozen_order.pop_front() {
                self.frozen_snapshots.remove(&evicted);
                if self.active_frozen_key.as_deref() == Some(evicted.as_str()) {
                    self.active_frozen_key = None;
                }
            }
        }
        self.frozen_order.push_back(key.clone());
        self.frozen_snapshots.insert(key, snapshot);
    }

    #[must_use]
    pub fn frozen_snapshot(&self, entry_key: &str) -> Option<&FyreNodeSnapshot> {
        self.frozen_snapshots.get(entry_key)
    }

    #[must_use]
    pub fn frozen_snapshot_count(&self) -> usize {
        self.frozen_snapshots.len()
    }

    /// Clears all cached frozen back-stack snapshots (called on `handle_memory_pressure`).
    pub fn clear_frozen_snapshots(&mut self) {
        self.frozen_order.clear();
        self.frozen_snapshots.clear();
        self.active_frozen_key = None;
    }

    /// Clamps a history delta strictly to `[-1024, +1024]` (`SPEC.md` §9.1), returning `None` for `0`.
    #[must_use]
    pub fn clamp_history_delta(delta: isize) -> Option<isize> {
        if delta == 0 {
            None
        } else {
            Some(delta.clamp(-MAX_HISTORY_DELTA, MAX_HISTORY_DELTA))
        }
    }

    /// Computes exact negative delta required for `pop_to_root()`, or `None` if already at root.
    #[must_use]
    pub fn pop_to_root_delta(&self) -> Option<isize> {
        let idx = self.current_index?;
        if idx == 0 {
            None
        } else {
            Some(-(isize::try_from(idx).unwrap_or(MAX_HISTORY_DELTA)).clamp(-MAX_HISTORY_DELTA, MAX_HISTORY_DELTA))
        }
    }

    /// Dismisses the active modal (`Sheet` or `FullScreenCover`), returning `true` if a modal was open.
    pub fn dismiss_modal(&mut self) -> bool {
        self.active_modal.take().is_some()
    }

    /// Applies an incoming [`FyreNavigationEvent`] and optionally caches an outgoing snapshot.
    pub fn apply_navigation_event(
        &mut self,
        event: &FyreNavigationEvent,
        outgoing_snapshot: Option<FyreNodeSnapshot>,
        has_rendered_body: bool,
    ) {
        match event {
            FyreNavigationEvent::Started { .. } => {}
            FyreNavigationEvent::Committed {
                url,
                title,
                entry_index,
                entry_key,
                presentation_hint,
                navigation_kind,
                ..
            } => {
                self.error_banner = None;
                self.active_frozen_key = None;

                if let (Some(prev), Some(snap)) = (self.current_entry(), outgoing_snapshot)
                    && matches!(
                        presentation_hint,
                        FyrePresentationHint::None
                            | FyrePresentationHint::Push
                            | FyrePresentationHint::Sheet
                            | FyrePresentationHint::FullScreenCover
                    )
                    && !matches!(navigation_kind, FyreNavigationKind::SameDocumentReplace)
                {
                    let prev_key = prev.entry_key.clone();
                    self.cache_frozen_snapshot(prev_key, snap);
                }

                let key = if entry_key.is_empty() {
                    format!("entry-{entry_index}-{url}")
                } else {
                    entry_key.clone()
                };

                match presentation_hint {
                    FyrePresentationHint::Sheet => {
                        self.active_modal = Some(ActiveModalPresentation::Sheet {
                            url: url.clone(),
                            title: title.clone(),
                            entry_key: key.clone(),
                        });
                    }
                    FyrePresentationHint::FullScreenCover => {
                        self.active_modal = Some(ActiveModalPresentation::FullScreenCover {
                            url: url.clone(),
                            title: title.clone(),
                            entry_key: key.clone(),
                        });
                    }
                    FyrePresentationHint::PopToRoot => {
                        self.active_modal = None;
                        self.stack.truncate(1);
                        if self.stack.is_empty() {
                            self.stack.push(NavigationEntry {
                                url: url.clone(),
                                title: title.clone(),
                                entry_index: 0,
                                entry_key: key,
                                presentation_hint: *presentation_hint,
                            });
                        }
                        self.current_index = Some(0);
                        return;
                    }
                    _ => {
                        self.active_modal = None;
                    }
                }

                let new_entry = NavigationEntry {
                    url: url.clone(),
                    title: title.clone(),
                    entry_index: *entry_index,
                    entry_key: key,
                    presentation_hint: *presentation_hint,
                };

                match navigation_kind {
                    FyreNavigationKind::SameDocumentReplace => {
                        if let Some(idx) = self.current_index
                            && let Some(slot) = self.stack.get_mut(idx)
                        {
                            *slot = new_entry;
                        } else {
                            self.stack.push(new_entry);
                            self.current_index = Some(self.stack.len() - 1);
                        }
                    }
                    FyreNavigationKind::SameDocumentTraverse => {
                        if let Some(pos) =
                            self.stack.iter().position(|e| e.entry_key == new_entry.entry_key)
                        {
                            self.current_index = Some(pos);
                        } else if *entry_index < self.stack.len() {
                            self.current_index = Some(*entry_index);
                        }
                    }
                    FyreNavigationKind::Committed | FyreNavigationKind::SameDocumentPush => {
                        if *presentation_hint == FyrePresentationHint::Replace
                            && let Some(idx) = self.current_index
                            && let Some(slot) = self.stack.get_mut(idx)
                        {
                            *slot = new_entry;
                            return;
                        }
                        if let Some(idx) = self.current_index {
                            self.stack.truncate(idx + 1);
                        }
                        self.stack.push(new_entry);
                        self.current_index = Some(self.stack.len() - 1);
                    }
                }
            }
            FyreNavigationEvent::Failed(fail) => {
                self.record_navigation_failure(fail, has_rendered_body);
            }
        }
    }

    pub fn record_navigation_failure(&mut self, fail: &FyreNavigationFailure, has_rendered_body: bool) {
        self.diagnostics.push(FyreDiagnostic::warning(
            diag_codes::NAV_ERROR,
            format!("Navigation failed for '{}': {}", fail.url, fail.message),
        ));
        if has_rendered_body {
            self.error_banner = Some(NavigationErrorBanner {
                url: fail.url.clone(),
                message: fail.message.clone(),
                status_code: fail.status_code,
                is_offline: fail.is_offline,
            });
        }
    }

    /// Watchdog helper reporting `FYRE-NAV-001` when a destination or modal fails to mount.
    pub fn report_mount_timeout(&mut self, destination: &str) {
        self.diagnostics.push(
            FyreDiagnostic::warning(
                diag_codes::NAV_MOUNT_TIMEOUT,
                format!("Navigation destination '{destination}' failed to mount within watchdog timeout."),
            )
            .with_hint("Check for colliding modal presenters or unmounted NavigationStack container."),
        );
    }

    /// Watchdog helper reporting `FYRE-NAV-002` when a popped destination remains mounted.
    pub fn report_stale_popped_destination(&mut self, destination: &str) {
        self.diagnostics.push(
            FyreDiagnostic::warning(
                diag_codes::NAV_POP_STALE,
                format!("Popped navigation destination '{destination}' remained mounted; reconciling path."),
            )
            .with_hint("Ensure NavigationStack path matches NavigationCoordinator stack."),
        );
    }

    // ---- FIFO Pending Dialog Queue (`SPEC.md` §9.2) ----

    pub fn enqueue_dialog(&mut self, req: FyreDialogRequest) {
        if !self.pending_dialogs.iter().any(|d| d.id == req.id) {
            self.pending_dialogs.push_back(req);
        }
    }

    #[must_use]
    pub fn active_dialog(&self) -> Option<&FyreDialogRequest> {
        self.pending_dialogs.front()
    }

    pub fn dequeue_dialog(&mut self, request_id: u64) -> Option<FyreDialogRequest> {
        let pos = self.pending_dialogs.iter().position(|d| d.id == request_id)?;
        self.pending_dialogs.remove(pos)
    }

    #[must_use]
    pub fn pending_dialogs(&self) -> &VecDeque<FyreDialogRequest> {
        &self.pending_dialogs
    }

    pub fn drain_diagnostics(&mut self) -> Vec<FyreDiagnostic> {
        std::mem::take(&mut self.diagnostics)
    }
}

// ============================================================================
// Deep-Link Sanitization (`SPEC.md` §4.4)
// ============================================================================

/// Configuration controlling allowed schemes, hosts, and custom scheme origin rewriting.
#[derive(Debug, Clone)]
pub struct FyreDeepLinkConfiguration {
    pub allowed_schemes: Vec<String>,
    pub allowed_hosts: Option<Vec<String>>,
    /// Maps custom scheme (e.g. `"fyre"`) -> canonical origin (e.g. `"https://app.fyre.dev"`).
    pub custom_scheme_to_origin: HashMap<String, String>,
}

impl Default for FyreDeepLinkConfiguration {
    fn default() -> Self {
        Self {
            allowed_schemes: vec!["https".to_owned(), "http".to_owned()],
            allowed_hosts: None,
            custom_scheme_to_origin: HashMap::new(),
        }
    }
}

/// Validates and rewrites incoming deep links, emitting `FYRE-NAV-003` on rejection.
#[derive(Debug, Clone, Default)]
pub struct FyreDeepLinkRouter {
    config: FyreDeepLinkConfiguration,
}

impl FyreDeepLinkRouter {
    #[must_use]
    pub const fn new(config: FyreDeepLinkConfiguration) -> Self {
        Self { config }
    }

    /// Resolves `raw_url` to a safe navigable URL or returns a `FYRE-NAV-003` diagnostic.
    pub fn resolve(&self, raw_url: &str) -> Result<String, FyreDiagnostic> {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Err(nav_reject("Empty deep link URL."));
        }
        if trimmed.bytes().any(|b| b < 0x20 || b == 0x7F) {
            return Err(nav_reject("Deep link contains ASCII control characters."));
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("%00") || lower.contains('\\') || lower.contains("%5c") {
            return Err(nav_reject("Deep link contains null byte or backslash."));
        }
        let Some((raw_scheme, after_colon)) = trimmed.split_once(':') else {
            return Err(nav_reject("Deep link missing URL scheme."));
        };
        let scheme = raw_scheme.trim().to_ascii_lowercase();
        if matches!(scheme.as_str(), "javascript" | "vbscript" | "data" | "file") {
            return Err(nav_reject(&format!("Forbidden deep link scheme '{scheme}:'.")));
        }

        // Check custom scheme rewrite
        if let Some(target_origin) = self.config.custom_scheme_to_origin.get(&scheme) {
            let rest = after_colon.strip_prefix("//").unwrap_or(after_colon);
            let authority = rest.split('/').next().unwrap_or("");
            if authority.contains('@') {
                return Err(nav_reject("Userinfo ('user:pass@') forbidden on custom-scheme deep link."));
            }
            if authority.contains(':') {
                return Err(nav_reject("Port override forbidden on custom-scheme deep link."));
            }
            validate_path_segments(rest)?;
            let path = if rest.starts_with('/') {
                rest.to_owned()
            } else if rest.is_empty() {
                "/".to_owned()
            } else {
                format!("/{rest}")
            };
            let origin_clean = target_origin.trim_end_matches('/');
            return Ok(format!("{origin_clean}{path}"));
        }

        if !self.config.allowed_schemes.iter().any(|s| s.eq_ignore_ascii_case(&scheme)) {
            return Err(nav_reject(&format!("Disallowed deep link scheme '{scheme}:'.")));
        }

        let Some(after_slashes) = after_colon.strip_prefix("//") else {
            return Err(nav_reject("Deep link missing authority '//'."));
        };
        let (authority, path_and_query) = match after_slashes.find('/') {
            Some(idx) => (&after_slashes[..idx], &after_slashes[idx..]),
            None => (after_slashes, "/"),
        };
        if authority.is_empty() {
            return Err(nav_reject("Deep link missing host."));
        }
        if authority.contains('@') {
            return Err(nav_reject("Deep link userinfo ('user:pass@') rejected."));
        }
        let host = authority.split(':').next().unwrap_or("").to_ascii_lowercase();
        if let Some(ref allowed_hosts) = self.config.allowed_hosts
            && !allowed_hosts.iter().any(|h| h.eq_ignore_ascii_case(&host))
        {
            return Err(nav_reject(&format!("Host '{host}' is not in deep-link allowlist.")));
        }
        validate_path_segments(path_and_query)?;
        Ok(trimmed.to_owned())
    }
}

fn validate_path_segments(path_and_query: &str) -> Result<(), FyreDiagnostic> {
    let path_only = path_and_query.split(['?', '#']).next().unwrap_or(path_and_query);
    for seg in path_only.split('/') {
        let lower = seg.to_ascii_lowercase();
        if seg == "." || seg == ".." || lower == "%2e" || lower == "%2e%2e" {
            return Err(nav_reject(&format!("Dot-segment path traversal ('{seg}') rejected in deep link.")));
        }
    }
    Ok(())
}

fn nav_reject(reason: &str) -> FyreDiagnostic {
    FyreDiagnostic::warning(diag_codes::NAV_ERROR, format!("Rejected deep link: {reason}"))
}

// ============================================================================
// 64 KiB Bounded Restorable Session State (`SPEC.md` §4.4)
// ============================================================================

/// Restorable session state encoded as compact UTF-8 JSON capped strictly at 64 KiB (`65,536` bytes).
#[derive(Debug, Clone, PartialEq)]
pub struct FyreRestorableSessionState {
    pub schema_version: u32,
    pub url: String,
    pub title: Option<String>,
    pub scroll_offsets: BTreeMap<String, (f64, f64)>,
}

impl FyreRestorableSessionState {
    #[must_use]
    pub fn new(url: impl Into<String>, title: Option<String>) -> Self {
        Self {
            schema_version: RESTORABLE_SESSION_SCHEMA_VERSION,
            url: url.into(),
            title,
            scroll_offsets: BTreeMap::new(),
        }
    }

    /// Encodes to UTF-8 JSON enforcing the 64 KiB cap (`FYRE-NAV-003` if exceeded or unsafe URL).
    pub fn encode_json(&self) -> Result<String, FyreDiagnostic> {
        let router = FyreDeepLinkRouter::default();
        router.resolve(&self.url)?;

        let mut obj = BTreeMap::new();
        obj.insert("schemaVersion".to_owned(), JsonValue::Number(f64::from(self.schema_version)));
        obj.insert("url".to_owned(), JsonValue::String(self.url.clone()));
        if let Some(ref t) = self.title {
            obj.insert("title".to_owned(), JsonValue::String(t.clone()));
        }
        let mut offsets_obj = BTreeMap::new();
        for (k, &(x, y)) in &self.scroll_offsets {
            let sx = if x.is_finite() { x } else { 0.0 };
            let sy = if y.is_finite() { y } else { 0.0 };
            offsets_obj.insert(
                k.clone(),
                JsonValue::Array(vec![JsonValue::Number(sx), JsonValue::Number(sy)]),
            );
        }
        obj.insert("scrollOffsets".to_owned(), JsonValue::Object(offsets_obj));
        let json = JsonValue::Object(obj).to_json_string();
        if json.len() > MAX_RESTORABLE_SESSION_BYTES {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!(
                    "Restorable session state exceeds 64 KiB cap ({} > {MAX_RESTORABLE_SESSION_BYTES} bytes).",
                    json.len()
                ),
            ));
        }
        Ok(json)
    }

    /// Decodes UTF-8 JSON enforcing the 64 KiB cap, `schemaVersion == 1`, and `http`/`https` URL allowlist.
    pub fn decode_json(raw: &str) -> Result<Self, FyreDiagnostic> {
        if raw.len() > MAX_RESTORABLE_SESSION_BYTES {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!(
                    "Oversized restorable session state dropped ({} > {MAX_RESTORABLE_SESSION_BYTES} bytes).",
                    raw.len()
                ),
            ));
        }
        let parsed = JsonValue::parse(raw).map_err(|e| {
            FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!("Corrupt restorable session state JSON dropped: {e}"),
            )
        })?;
        let ver = parsed.get("schemaVersion").and_then(JsonValue::as_u64);
        if ver != Some(u64::from(RESTORABLE_SESSION_SCHEMA_VERSION)) {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!("Unsupported restorable session schemaVersion ({ver:?}); dropped."),
            ));
        }
        let Some(url) = parsed.get("url").and_then(JsonValue::as_str) else {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                "Restorable session state missing 'url' field.",
            ));
        };
        let router = FyreDeepLinkRouter::default();
        let safe_url = router.resolve(url)?;
        let title = parsed.get("title").and_then(JsonValue::as_str).map(str::to_owned);
        let mut scroll_offsets = BTreeMap::new();
        if let Some(map) = parsed.get("scrollOffsets").and_then(JsonValue::as_object) {
            for (k, v) in map {
                if let Some(arr) = v.as_array()
                    && arr.len() == 2
                    && let (Some(x), Some(y)) = (arr[0].as_f64(), arr[1].as_f64())
                {
                    scroll_offsets.insert(k.clone(), (x, y));
                }
            }
        }
        Ok(Self {
            schema_version: RESTORABLE_SESSION_SCHEMA_VERSION,
            url: safe_url,
            title,
            scroll_offsets,
        })
    }
}
