//! Layer 3 opt-in privacy-isolated geolocation capability (`"fyre.geolocation"`).
//!
//! NEVER linked by `fyre-gtk`, `fyre-showcase-kit`, `fyre-showcase-app`, or `fyre_starter`
//! (`SPEC.md` §8.2 & §8.4). Host apps opt in explicitly by depending on `fyre-location` and
//! calling `engine.register_capability(Arc::new(GtkLocationCapability::new()))` before `start()`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use fyre_bridge::{FyreCapabilityProvider, JsonValue, capability_ids};

/// Geographic coordinates returned by `fyre.geolocation.getCurrentPosition` (`SPEC.md` §8.2).
#[derive(Debug, Clone, PartialEq)]
pub struct FyreGeoPosition {
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy: f64,
    pub timestamp: f64,
    pub altitude: Option<f64>,
    pub altitude_accuracy: Option<f64>,
    pub heading: Option<f64>,
    pub speed: Option<f64>,
}

impl FyreGeoPosition {
    /// Validates finite IEEE-754 bounds for all fields per `SPEC.md` §8.2.
    pub fn validate(&self) -> Result<(), String> {
        if !self.latitude.is_finite() || !(-90.0..=90.0).contains(&self.latitude) {
            return Err("latitude must be finite and within [-90.0, 90.0]".to_owned());
        }
        if !self.longitude.is_finite() || !(-180.0..=180.0).contains(&self.longitude) {
            return Err("longitude must be finite and within [-180.0, 180.0]".to_owned());
        }
        if !self.accuracy.is_finite() || self.accuracy < 0.0 {
            return Err("accuracy must be finite and >= 0.0".to_owned());
        }
        if !self.timestamp.is_finite() || self.timestamp < 0.0 {
            return Err("timestamp must be finite and >= 0.0".to_owned());
        }
        for (name, opt) in [
            ("altitude", self.altitude),
            ("altitudeAccuracy", self.altitude_accuracy),
            ("heading", self.heading),
            ("speed", self.speed),
        ] {
            if let Some(v) = opt
                && !v.is_finite()
            {
                return Err(format!("{name} must be finite"));
            }
        }
        Ok(())
    }

    /// Serializes a validated position into canonical `fyre.geolocation` JSON.
    pub fn to_json(&self) -> Result<String, String> {
        self.validate()?;
        let mut obj = BTreeMap::new();
        obj.insert("latitude".to_owned(), JsonValue::Number(self.latitude));
        obj.insert("longitude".to_owned(), JsonValue::Number(self.longitude));
        obj.insert("accuracy".to_owned(), JsonValue::Number(self.accuracy));
        obj.insert("timestamp".to_owned(), JsonValue::Number(self.timestamp));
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
        Ok(JsonValue::Object(obj).to_json_string())
    }
}

pub type LocationProviderFn = Arc<dyn Fn() -> Result<FyreGeoPosition, String> + Send + Sync>;

/// Opt-in GTK / Linux GeoClue2 geolocation capability (`"fyre.geolocation"`).
///
/// When no platform sensor/portal provider is attached, honestly returns
/// `{"error":"unavailable"}` — never fabricates static stub coordinates.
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
        Self {
            provider: Mutex::new(None),
        }
    }

    #[must_use]
    pub fn with_provider<F>(provider: F) -> Self
    where
        F: Fn() -> Result<FyreGeoPosition, String> + Send + Sync + 'static,
    {
        Self {
            provider: Mutex::new(Some(Arc::new(provider))),
        }
    }
}

impl FyreCapabilityProvider for GtkLocationCapability {
    fn capability_id(&self) -> &str {
        capability_ids::GEOLOCATION
    }

    fn supported_methods(&self) -> &[&str] {
        &["getCurrentPosition"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        if method != "getCurrentPosition" {
            return Err(format!("Unsupported fyre.geolocation method '{method}'"));
        }
        if !payload_json.trim().is_empty() {
            let parsed = JsonValue::parse(payload_json)?;
            if let Some(timeout) = parsed.get("timeoutMs") {
                match timeout.as_f64() {
                    Some(ms) if ms.is_finite() && ms >= 0.0 => {}
                    _ => return Err("timeoutMs must be a finite non-negative number".to_owned()),
                }
            }
        }
        let provider_opt = self.provider.lock().ok().and_then(|g| g.clone());
        if let Some(provider) = provider_opt {
            match provider() {
                Ok(pos) => pos.to_json(),
                Err(code) if code == "permission_denied" => {
                    Ok(r#"{"error":"permission_denied"}"#.to_owned())
                }
                Err(code) if code == "unavailable" => {
                    Ok(r#"{"error":"unavailable"}"#.to_owned())
                }
                Err(other) => Err(other),
            }
        } else {
            Ok(r#"{"error":"unavailable"}"#.to_owned())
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
                timestamp: 1_700_000_000_000.0,
                altitude: Some(14.0),
                altitude_accuracy: Some(2.0),
                heading: None,
                speed: None,
            })
        });
        assert_eq!(cap.capability_id(), "fyre.geolocation");
        assert_eq!(cap.supported_methods(), &["getCurrentPosition"]);
        let res = cap.invoke("getCurrentPosition", "{}").expect("ok");
        let parsed = JsonValue::parse(&res).expect("valid json");
        assert_eq!(
            parsed.get("latitude").and_then(JsonValue::as_f64),
            Some(42.3601)
        );
        assert_eq!(
            parsed.get("longitude").and_then(JsonValue::as_f64),
            Some(-71.0589)
        );
        assert_eq!(
            parsed.get("accuracy").and_then(JsonValue::as_f64),
            Some(10.0)
        );
        assert_eq!(
            parsed.get("timestamp").and_then(JsonValue::as_f64),
            Some(1_700_000_000_000.0)
        );
    }

    #[test]
    fn location_capability_returns_honest_unavailable_without_sensor() {
        let cap = GtkLocationCapability::new();
        let res = cap
            .invoke("getCurrentPosition", "{}")
            .expect("honest unavailable json");
        let parsed = JsonValue::parse(&res).expect("valid json");
        assert_eq!(
            parsed.get("error").and_then(JsonValue::as_str),
            Some("unavailable")
        );
    }

    #[test]
    fn location_capability_rejects_out_of_bounds_and_non_finite() {
        let cap_nan = GtkLocationCapability::with_provider(|| {
            Ok(FyreGeoPosition {
                latitude: f64::NAN,
                longitude: 0.0,
                accuracy: 5.0,
                timestamp: 1.0,
                altitude: None,
                altitude_accuracy: None,
                heading: None,
                speed: None,
            })
        });
        assert!(cap_nan.invoke("getCurrentPosition", "{}").is_err());

        let cap_oob = GtkLocationCapability::with_provider(|| {
            Ok(FyreGeoPosition {
                latitude: 95.0,
                longitude: 0.0,
                accuracy: 5.0,
                timestamp: 1.0,
                altitude: None,
                altitude_accuracy: None,
                heading: None,
                speed: None,
            })
        });
        assert!(cap_oob.invoke("getCurrentPosition", "{}").is_err());
    }
}
