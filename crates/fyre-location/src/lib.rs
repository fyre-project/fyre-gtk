//! Layer 3 opt-in privacy-isolated geolocation capability (`"fyre.geolocation"`).
//!
//! NEVER linked by `fyre-gtk`, `fyre-showcase-kit`, `fyre-showcase-app`, or `fyre_starter`
//! (`SPEC.md` §8.2 & §8.4). Host apps opt in explicitly by depending on `fyre-location` and
//! calling `engine.register_capability(Arc::new(GtkLocationCapability::new()))` before `start()`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use fyre_bridge::{FyreCapability, JsonValue};

/// Geographic coordinates returned by `fyre.geolocation.requestCurrentPosition` (`SPEC.md` §8.2).
#[derive(Debug, Clone, PartialEq)]
pub struct FyreGeoPosition {
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy: f64,
    pub altitude: Option<f64>,
    pub altitude_accuracy: Option<f64>,
    pub heading: Option<f64>,
    pub speed: Option<f64>,
}

impl FyreGeoPosition {
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut obj = BTreeMap::new();
        obj.insert("latitude".to_owned(), JsonValue::Number(self.latitude));
        obj.insert("longitude".to_owned(), JsonValue::Number(self.longitude));
        obj.insert("accuracy".to_owned(), JsonValue::Number(self.accuracy));
        if let Some(v) = self.altitude {
            obj.insert("altitude".to_owned(), JsonValue::Number(v));
        }
        if let Some(v) = self.altitude_accuracy {
            obj.insert("altitudeAccuracy".to_owned(), JsonValue::Number(v));
        }
        if let Some(v) = self.heading {
            obj.insert("heading".to_owned(), JsonValue::Number(v));
        }
        if let Some(v) = self.speed {
            obj.insert("speed".to_owned(), JsonValue::Number(v));
        }
        JsonValue::Object(obj).to_json_string()
    }
}

pub type LocationProviderFn = Arc<dyn Fn() -> Result<FyreGeoPosition, String> + Send + Sync>;

/// Opt-in GTK / Linux GeoClue2 geolocation capability (`"fyre.geolocation"`).
pub struct GtkLocationCapability {
    provider: Mutex<Option<LocationProviderFn>>,
}

impl Default for GtkLocationCapability {
    fn default() -> Self {
        Self::new()
    }
}

impl GtkLocationCapability {
    #[must_use]
    pub fn new() -> Self {
        Self { provider: Mutex::new(None) }
    }

    #[must_use]
    pub fn with_provider<F>(provider: F) -> Self
    where
        F: Fn() -> Result<FyreGeoPosition, String> + Send + Sync + 'static,
    {
        Self { provider: Mutex::new(Some(Arc::new(provider))) }
    }
}

impl FyreCapability for GtkLocationCapability {
    fn id(&self) -> &str {
        "fyre.geolocation"
    }

    fn supported_methods(&self) -> &[&str] {
        &["requestCurrentPosition"]
    }

    fn invoke(&self, method: &str, _payload_json: &str) -> Result<String, String> {
        if method != "requestCurrentPosition" {
            return Err(format!("Unsupported fyre.geolocation method '{method}'"));
        }
        let provider_opt = self.provider.lock().ok().and_then(|g| g.clone());
        if let Some(provider) = provider_opt {
            Ok(provider()?.to_json())
        } else {
            Err("GeoClue2 location portal unavailable or permission not granted".to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn location_capability_round_trip() {
        let cap = GtkLocationCapability::with_provider(|| {
            Ok(FyreGeoPosition {
                latitude: 42.3601,
                longitude: -71.0589,
                accuracy: 10.0,
                altitude: Some(14.0),
                altitude_accuracy: Some(2.0),
                heading: None,
                speed: None,
            })
        });
        assert_eq!(cap.id(), "fyre.geolocation");
        let res = cap.invoke("requestCurrentPosition", "{}").expect("ok");
        let parsed = JsonValue::parse(&res).expect("valid json");
        assert_eq!(parsed.get("latitude").and_then(JsonValue::as_f64), Some(42.3601));
    }
}
