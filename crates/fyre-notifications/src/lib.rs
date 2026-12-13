//! Layer 3 opt-in privacy-isolated desktop notification capability (`"fyre.notifications"`).
//!
//! NEVER linked by `fyre-gtk`, `fyre-showcase-kit`, `fyre-showcase-app`, or `fyre_starter`
//! (`SPEC.md` §8.2 & §8.4).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use fyre_bridge::{FyreCapability, JsonValue};

/// Notification record posted via `fyre.notifications.post`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreNotification {
    pub title: String,
    pub body: String,
}

pub type NotificationHandlerFn = Arc<dyn Fn(&FyreNotification) -> Result<(), String> + Send + Sync>;

/// Opt-in desktop notification capability (`"fyre.notifications"`) wrapping
/// `org.freedesktop.Notifications` / `GNotification` hooks.
pub struct GtkNotificationsCapability {
    permission_granted: AtomicBool,
    handler: Mutex<Option<NotificationHandlerFn>>,
    posted: Mutex<Vec<FyreNotification>>,
}

impl Default for GtkNotificationsCapability {
    fn default() -> Self {
        Self::new()
    }
}

impl GtkNotificationsCapability {
    #[must_use]
    pub fn new() -> Self {
        Self {
            permission_granted: AtomicBool::new(false),
            handler: Mutex::new(None),
            posted: Mutex::new(Vec::new()),
        }
    }

    #[must_use]
    pub fn with_handler<F>(handler: F) -> Self
    where
        F: Fn(&FyreNotification) -> Result<(), String> + Send + Sync + 'static,
    {
        Self {
            permission_granted: AtomicBool::new(true),
            handler: Mutex::new(Some(Arc::new(handler))),
            posted: Mutex::new(Vec::new()),
        }
    }

    #[must_use]
    pub fn posted(&self) -> Vec<FyreNotification> {
        self.posted.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl FyreCapability for GtkNotificationsCapability {
    fn id(&self) -> &str {
        "fyre.notifications"
    }

    fn supported_methods(&self) -> &[&str] {
        &["requestPermission", "post"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        match method {
            "requestPermission" => {
                self.permission_granted.store(true, Ordering::SeqCst);
                Ok("{\"granted\":true}".to_owned())
            }
            "post" => {
                if !self.permission_granted.load(Ordering::SeqCst) {
                    return Err("Notification permission not granted".to_owned());
                }
                let parsed = if payload_json.trim().is_empty() {
                    JsonValue::Object(BTreeMap::new())
                } else {
                    JsonValue::parse(payload_json)?
                };
                let title = parsed.get("title").and_then(JsonValue::as_str).unwrap_or("Fyre").to_owned();
                let body = parsed.get("body").and_then(JsonValue::as_str).unwrap_or("").to_owned();
                let notif = FyreNotification { title, body };
                if let Some(h) = self.handler.lock().ok().and_then(|g| g.clone()) {
                    h(&notif)?;
                }
                if let Ok(mut list) = self.posted.lock() {
                    list.push(notif);
                }
                Ok("{\"ok\":true,\"posted\":true}".to_owned())
            }
            other => Err(format!("Unsupported fyre.notifications method '{other}'")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications_capability_round_trip() {
        let cap = GtkNotificationsCapability::new();
        assert_eq!(cap.id(), "fyre.notifications");
        assert!(cap.invoke("post", r#"{"title":"Hi","body":"Denied"}"#).is_err());
        let perm = cap.invoke("requestPermission", "{}").expect("perm");
        assert!(perm.contains("true"));
        let res = cap.invoke("post", r#"{"title":"Fyre","body":"Ready"}"#).expect("post");
        assert!(res.contains("posted"));
        assert_eq!(cap.posted().len(), 1);
    }
}
