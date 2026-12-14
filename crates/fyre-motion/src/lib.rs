//! Layer 3 opt-in privacy-isolated device motion capability (`"fyre.motion"`).
//!
//! NEVER linked by `fyre-gtk`, `fyre-showcase-kit`, `fyre-showcase-app`, or `fyre_starter`
//! (`SPEC.md` §8.2 & §8.4).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use fyre_bridge::{FyreCapabilityProvider, JsonValue, capability_ids};

/// Motion sensor reading returned by `fyre.motion.requestCurrentMotion` (`SPEC.md` §8.2).
#[derive(Debug, Clone, PartialEq)]
pub struct FyreMotionSample {
    pub acceleration_x: f64,
    pub acceleration_y: f64,
    pub acceleration_z: f64,
    pub rotation_rate_alpha: f64,
    pub rotation_rate_beta: f64,
    pub rotation_rate_gamma: f64,
    pub attitude_roll: f64,
    pub attitude_pitch: f64,
    pub attitude_yaw: f64,
    pub timestamp: f64,
}

impl FyreMotionSample {
    /// Rejects any non-finite (`NaN`, `+Inf`, `-Inf`) sensor value per `SPEC.md` §8.2.
    pub fn validate(&self) -> Result<(), String> {
        let fields = [
            ("acceleration.x", self.acceleration_x),
            ("acceleration.y", self.acceleration_y),
            ("acceleration.z", self.acceleration_z),
            ("rotationRate.alpha", self.rotation_rate_alpha),
            ("rotationRate.beta", self.rotation_rate_beta),
            ("rotationRate.gamma", self.rotation_rate_gamma),
            ("attitude.roll", self.attitude_roll),
            ("attitude.pitch", self.attitude_pitch),
            ("attitude.yaw", self.attitude_yaw),
            ("timestamp", self.timestamp),
        ];
        for (name, val) in fields {
            if !val.is_finite() {
                return Err(format!("Motion field '{name}' must be finite"));
            }
        }
        if self.timestamp < 0.0 {
            return Err("Motion field 'timestamp' must be >= 0.0".to_owned());
        }
        Ok(())
    }

    /// Serializes a validated motion reading into canonical `fyre.motion` JSON.
    pub fn to_json(&self) -> Result<String, String> {
        self.validate()?;
        let mut accel = BTreeMap::new();
        accel.insert("x".to_owned(), JsonValue::Number(self.acceleration_x));
        accel.insert("y".to_owned(), JsonValue::Number(self.acceleration_y));
        accel.insert("z".to_owned(), JsonValue::Number(self.acceleration_z));

        let mut rot = BTreeMap::new();
        rot.insert(
            "alpha".to_owned(),
            JsonValue::Number(self.rotation_rate_alpha),
        );
        rot.insert("beta".to_owned(), JsonValue::Number(self.rotation_rate_beta));
        rot.insert(
            "gamma".to_owned(),
            JsonValue::Number(self.rotation_rate_gamma),
        );

        let mut att = BTreeMap::new();
        att.insert("roll".to_owned(), JsonValue::Number(self.attitude_roll));
        att.insert("pitch".to_owned(), JsonValue::Number(self.attitude_pitch));
        att.insert("yaw".to_owned(), JsonValue::Number(self.attitude_yaw));

        let mut root = BTreeMap::new();
        root.insert("acceleration".to_owned(), JsonValue::Object(accel));
        root.insert("rotationRate".to_owned(), JsonValue::Object(rot));
        root.insert("attitude".to_owned(), JsonValue::Object(att));
        root.insert("timestamp".to_owned(), JsonValue::Number(self.timestamp));
        Ok(JsonValue::Object(root).to_json_string())
    }
}

pub type MotionProviderFn = Arc<dyn Fn() -> Result<FyreMotionSample, String> + Send + Sync>;

/// Opt-in Linux `iio-sensor-proxy` / accelerometer capability (`"fyre.motion"`).
///
/// Honestly returns `{"error":"unavailable"}` when no desktop IMU hardware or
/// injected sensor provider is attached.
pub struct GtkMotionCapability {
    provider: Mutex<Option<MotionProviderFn>>,
}

impl Default for GtkMotionCapability {
    fn default() -> Self {
        Self::new()
    }
}

impl GtkMotionCapability {
    #[must_use]
    pub fn new() -> Self {
        Self {
            provider: Mutex::new(None),
        }
    }

    #[must_use]
    pub fn with_provider<F>(provider: F) -> Self
    where
        F: Fn() -> Result<FyreMotionSample, String> + Send + Sync + 'static,
    {
        Self {
            provider: Mutex::new(Some(Arc::new(provider))),
        }
    }
}

impl FyreCapabilityProvider for GtkMotionCapability {
    fn capability_id(&self) -> &str {
        capability_ids::MOTION
    }

    fn supported_methods(&self) -> &[&str] {
        &["requestCurrentMotion"]
    }

    fn invoke(&self, method: &str, _payload_json: &str) -> Result<String, String> {
        if method != "requestCurrentMotion" {
            return Err(format!("Unsupported fyre.motion method '{method}'"));
        }
        let provider_opt = self.provider.lock().ok().and_then(|g| g.clone());
        if let Some(provider) = provider_opt {
            match provider() {
                Ok(sample) => sample.to_json(),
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
    fn motion_capability_round_trip() {
        let cap = GtkMotionCapability::with_provider(|| {
            Ok(FyreMotionSample {
                acceleration_x: 0.0,
                acceleration_y: -9.81,
                acceleration_z: 0.0,
                rotation_rate_alpha: 0.1,
                rotation_rate_beta: 0.2,
                rotation_rate_gamma: 0.3,
                attitude_roll: 0.0,
                attitude_pitch: 0.0,
                attitude_yaw: 1.57,
                timestamp: 1234.5,
            })
        });
        assert_eq!(cap.capability_id(), "fyre.motion");
        let json = cap.invoke("requestCurrentMotion", "{}").expect("ok");
        let parsed = JsonValue::parse(&json).expect("valid json");
        assert_eq!(
            parsed
                .get("acceleration")
                .and_then(|a| a.get("y"))
                .and_then(JsonValue::as_f64),
            Some(-9.81)
        );
        assert_eq!(
            parsed
                .get("rotationRate")
                .and_then(|r| r.get("alpha"))
                .and_then(JsonValue::as_f64),
            Some(0.1)
        );
    }

    #[test]
    fn motion_capability_returns_honest_unavailable_and_rejects_non_finite() {
        let cap = GtkMotionCapability::new();
        let res = cap
            .invoke("requestCurrentMotion", "{}")
            .expect("honest unavailable");
        let parsed = JsonValue::parse(&res).expect("valid json");
        assert_eq!(
            parsed.get("error").and_then(JsonValue::as_str),
            Some("unavailable")
        );

        let bad = GtkMotionCapability::with_provider(|| {
            Ok(FyreMotionSample {
                acceleration_x: f64::INFINITY,
                acceleration_y: 0.0,
                acceleration_z: 0.0,
                rotation_rate_alpha: 0.0,
                rotation_rate_beta: 0.0,
                rotation_rate_gamma: 0.0,
                attitude_roll: 0.0,
                attitude_pitch: 0.0,
                attitude_yaw: 0.0,
                timestamp: 1.0,
            })
        });
        assert!(bad.invoke("requestCurrentMotion", "{}").is_err());
    }
}
