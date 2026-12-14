//! Layer 3 opt-in privacy-isolated desktop notification capability (`"fyre.notifications"`).
//!
//! NEVER linked by `fyre-gtk`, `fyre-showcase-kit`, `fyre-showcase-app`, or `fyre_starter`
//! (`SPEC.md` §8.2 & §8.4).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use fyre_bridge::{FyreCapabilityProvider, JsonValue, capability_ids};

/// Notification authorization status per `SPEC.md` §8.2 (`fyre.notifications.requestPermission`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationPermissionStatus {
    Granted,
    Denied,
    Undetermined,
}

impl NotificationPermissionStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Denied => "denied",
            Self::Undetermined => "undetermined",
        }
    }
}

/// Notification record posted via `fyre.notifications.post`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreNotification {
    pub id: String,
    pub title: String,
    pub body: String,
}

pub type NotificationHandlerFn = Arc<dyn Fn(&FyreNotification) -> Result<(), String> + Send + Sync>;
pub type NotificationPermissionFn =
    Arc<dyn Fn() -> Result<NotificationPermissionStatus, String> + Send + Sync>;

/// Opt-in desktop notification capability (`"fyre.notifications"`) wrapping
/// `org.freedesktop.Notifications` / `GNotification` hooks.
///
/// Without a bound desktop portal or explicit permission callback, `requestPermission`
/// honestly returns `{"status":"denied"}` rather than silently auto-granting permission.
pub struct GtkNotificationsCapability {
    status: Mutex<NotificationPermissionStatus>,
    permission_handler: Mutex<Option<NotificationPermissionFn>>,
    handler: Mutex<Option<NotificationHandlerFn>>,
    posted: Mutex<Vec<FyreNotification>>,
    next_id: AtomicU64,
}

impl Default for GtkNotificationsCapability {
    fn default() -> Self {
        Self::new()
    }
}

impl GtkNotificationsCapability {
    /// Creates an unbound capability with no desktop portal attached.
    #[must_use]
    pub fn new() -> Self {
        Self {
            status: Mutex::new(NotificationPermissionStatus::Undetermined),
            permission_handler: Mutex::new(None),
            handler: Mutex::new(None),
            posted: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(1),
        }
    }

    /// Creates a capability wired to a host delivery handler (starts `Undetermined` until
    /// `requestPermission` succeeds via the permission handler or default granted hook).
    #[must_use]
    pub fn with_handler<F>(handler: F) -> Self
    where
        F: Fn(&FyreNotification) -> Result<(), String> + Send + Sync + 'static,
    {
        Self {
            status: Mutex::new(NotificationPermissionStatus::Undetermined),
            permission_handler: Mutex::new(Some(Arc::new(|| {
                Ok(NotificationPermissionStatus::Granted)
            }))),
            handler: Mutex::new(Some(Arc::new(handler))),
            posted: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(1),
        }
    }

    /// Attaches an explicit permission prompt callback (e.g. XDG Desktop Portal consent).
    #[must_use]
    pub fn with_permission_handler<P>(self, permission_handler: P) -> Self
    where
        P: Fn() -> Result<NotificationPermissionStatus, String> + Send + Sync + 'static,
    {
        if let Ok(mut guard) = self.permission_handler.lock() {
            *guard = Some(Arc::new(permission_handler));
        }
        self
    }

    #[must_use]
    pub fn permission_status(&self) -> NotificationPermissionStatus {
        self.status
            .lock()
            .map(|g| *g)
            .unwrap_or(NotificationPermissionStatus::Denied)
    }

    #[must_use]
    pub fn posted(&self) -> Vec<FyreNotification> {
        self.posted.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl FyreCapabilityProvider for GtkNotificationsCapability {
    fn capability_id(&self) -> &str {
        capability_ids::NOTIFICATIONS
    }

    fn supported_methods(&self) -> &[&str] {
        &["requestPermission", "post"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        match method {
            "requestPermission" => {
                let resolved = if let Some(perm_fn) = self
                    .permission_handler
                    .lock()
                    .ok()
                    .and_then(|g| g.clone())
                {
                    perm_fn()?
                } else {
                    NotificationPermissionStatus::Denied
                };
                if let Ok(mut st) = self.status.lock() {
                    *st = resolved;
                }
                let mut out = BTreeMap::new();
                out.insert(
                    "status".to_owned(),
                    JsonValue::String(resolved.as_str().to_owned()),
                );
                Ok(JsonValue::Object(out).to_json_string())
            }
            "post" => {
                let parsed = if payload_json.trim().is_empty() {
                    return Err("fyre.notifications.post requires a JSON object with 'title'".to_owned());
                } else {
                    JsonValue::parse(payload_json)?
                };
                let title = parsed
                    .get("title")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| "fyre.notifications.post requires string field 'title'".to_owned())?
                    .to_owned();
                let body = parsed
                    .get("body")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_owned();
                let id = parsed
                    .get("id")
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        format!(
                            "fyre-notif-{}",
                            self.next_id.fetch_add(1, Ordering::Relaxed)
                        )
                    });

                if self.permission_status() != NotificationPermissionStatus::Granted {
                    let mut out = BTreeMap::new();
                    out.insert("delivered".to_owned(), JsonValue::Bool(false));
                    out.insert("id".to_owned(), JsonValue::String(id));
                    return Ok(JsonValue::Object(out).to_json_string());
                }

                let notif = FyreNotification {
                    id: id.clone(),
                    title,
                    body,
                };
                if let Some(h) = self.handler.lock().ok().and_then(|g| g.clone()) {
                    h(&notif)?;
                }
                if let Ok(mut list) = self.posted.lock() {
                    list.push(notif);
                }
                let mut out = BTreeMap::new();
                out.insert("delivered".to_owned(), JsonValue::Bool(true));
                out.insert("id".to_owned(), JsonValue::String(id));
                Ok(JsonValue::Object(out).to_json_string())
            }
            other => Err(format!("Unsupported fyre.notifications method '{other}'")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications_unbound_denies_permission_and_does_not_deliver() {
        let cap = GtkNotificationsCapability::new();
        assert_eq!(cap.capability_id(), "fyre.notifications");
        let perm = cap.invoke("requestPermission", "{}").expect("perm");
        let perm_json = JsonValue::parse(&perm).expect("json");
        assert_eq!(
            perm_json.get("status").and_then(JsonValue::as_str),
            Some("denied")
        );
        let res = cap
            .invoke("post", r#"{"title":"Hi","body":"Denied"}"#)
            .expect("json");
        let res_json = JsonValue::parse(&res).expect("json");
        assert_eq!(
            res_json.get("delivered").and_then(JsonValue::as_bool),
            Some(false)
        );
        assert!(cap.posted().is_empty());
    }

    #[test]
    fn notifications_with_handler_round_trip() {
        let cap = GtkNotificationsCapability::with_handler(|_| Ok(()));
        // Before permission granted, post returns delivered: false
        let pre = cap
            .invoke("post", r#"{"title":"Early","body":"Not yet"}"#)
            .expect("json");
        assert_eq!(
            JsonValue::parse(&pre)
                .unwrap()
                .get("delivered")
                .and_then(JsonValue::as_bool),
            Some(false)
        );

        let perm = cap.invoke("requestPermission", "{}").expect("perm");
        assert_eq!(
            JsonValue::parse(&perm)
                .unwrap()
                .get("status")
                .and_then(JsonValue::as_str),
            Some("granted")
        );

        let res = cap
            .invoke("post", r#"{"id":"n-1","title":"Fyre","body":"Ready"}"#)
            .expect("post");
        let parsed = JsonValue::parse(&res).expect("json");
        assert_eq!(
            parsed.get("delivered").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(parsed.get("id").and_then(JsonValue::as_str), Some("n-1"));
        assert_eq!(cap.posted().len(), 1);
    }

    #[test]
    fn notifications_post_requires_title() {
        let cap = GtkNotificationsCapability::with_handler(|_| Ok(()));
        let _ = cap.invoke("requestPermission", "{}");
        assert!(cap.invoke("post", r#"{"body":"no title"}"#).is_err());
    }
}
