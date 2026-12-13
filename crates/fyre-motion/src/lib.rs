//! Layer 3 opt-in privacy-isolated device motion capability (`"fyre.motion"`).
//!
//! NEVER linked by `fyre-gtk`, `fyre-showcase-kit`, `fyre-showcase-app`, or `fyre_starter`
//! (`SPEC.md` §8.2 & §8.4).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use fyre_bridge::{FyreCapability, JsonValue};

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
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut accel = BTreeMap::new();
        accel.insert("x".to_owned(), JsonValue::Number(self.acceleration_x));
        accel.insert("y".to_owned(), JsonValue::Number(self.acceleration_y));
        accel.insert("z".to_owned(), JsonValue::Number(self.acceleration_z));

        let mut rot = BTreeMap::new();
        rot.insert("alpha".to_owned(), JsonValue::Number(self.rotation_rate_alpha));
        rot.insert("beta".to_owned(), JsonValue::Number(self.rotation_rate_beta));
        rot.insert("gamma".to_owned(), JsonValue::Number(self.rotation_rate_gamma));

        let mut att = BTreeMap::new();
        att.insert("roll".to_owned(), JsonValue::Number(self.attitude_roll));
        att.insert("pitch".to_owned(), JsonValue::Number(self.attitude_pitch));
        att.insert("yaw".to_owned(), JsonValue::Number(self.attitude_yaw));

        let mut root = BTreeMap::new();
        root.insert("acceleration".to_owned(), JsonValue::Object(accel));
        root.insert("rotationRate".to_owned(), JsonValue::Object(rot));
        root.insert("attitude".to_owned(), JsonValue::Object(att));
        root.insert("timestamp".to_owned(), JsonValue::Number(self.timestamp));
        JsonValue::Object(root).to_json_string()
    }
}

pub type MotionProviderFn = Arc<dyn Fn() -> Result<FyreMotionSample, String> + Send + Sync>;

/// Opt-in Linux `iio-sensor-proxy` / accelerometer capability (`"fyre.motion"`).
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
        Self { provider: Mutex::new(None) }
    }

    #[must_use]
    pub fn with_provider<F>(provider: F) -> Self
    where
        F: Fn() -> Result<FyreMotionSample, String> + Send + Sync + 'static,
    {
        Self { provider: Mutex::new(Some(Arc::new(provider))) }
    }
}

impl FyreCapability for GtkMotionCapability {
    fn id(&self) -> &str {
        "fyre.motion"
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
            Ok(provider()?.to_json())
        } else {
            Err("iio-sensor-proxy motion sensor unavailable".to_owned())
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
        assert_eq!(cap.id(), "fyre.motion");
        let json = cap.invoke("requestCurrentMotion", "{}").expect("ok");
        let parsed = JsonValue::parse(&json).expect("valid json");
        assert_eq!(
            parsed.get("acceleration").and_then(|a| a.get("y")).and_then(JsonValue::as_f64),
            Some(-9.81)
        );
    }
}
