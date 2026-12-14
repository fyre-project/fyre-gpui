//! Layer-3 privacy-isolated opt-in Geolocation capability (`fyre.geolocation`, `SPEC.md` §8.2).
//!
//! This crate MUST NEVER be listed as a dependency of `fyre-gpui`, `fyre-showcase-kit`,
//! `fyre-showcase-app`, or `fyre_starter`. Host applications opt in explicitly and register
//! [`FyreLocationCapability`] via `engine.register_capability(...)` before `engine.start()`.

use std::sync::{Arc, Mutex};

use fyre_bridge::FyreCapabilityProvider;

/// Canonical capability ID for geolocation (`SPEC.md` §8.2).
pub const CAPABILITY_ID: &str = "fyre.geolocation";

/// Structured geographic position reading (`SPEC.md` §8.2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FyreGeoPosition {
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy: f64,
    pub altitude: Option<f64>,
    pub altitude_accuracy: Option<f64>,
    pub heading: Option<f64>,
    pub speed: Option<f64>,
}

impl Default for FyreGeoPosition {
    fn default() -> Self {
        Self {
            latitude: 37.7749,
            longitude: -122.4194,
            accuracy: 10.0,
            altitude: Some(15.0),
            altitude_accuracy: Some(5.0),
            heading: None,
            speed: Some(0.0),
        }
    }
}

/// Pluggable backend supplying geolocation fixes for [`FyreLocationCapability`].
pub trait FyreLocationBackend: Send + Sync {
    fn request_current_position(&self) -> Result<FyreGeoPosition, String>;
}

/// Deterministic in-memory location backend suitable for testing and desktop simulation.
#[derive(Debug, Clone)]
pub struct StaticLocationBackend {
    position: Arc<Mutex<Result<FyreGeoPosition, String>>>,
}

impl Default for StaticLocationBackend {
    fn default() -> Self {
        Self::new(FyreGeoPosition::default())
    }
}

impl StaticLocationBackend {
    #[must_use]
    pub fn new(position: FyreGeoPosition) -> Self {
        Self { position: Arc::new(Mutex::new(Ok(position))) }
    }

    #[must_use]
    pub fn denied(reason: impl Into<String>) -> Self {
        Self { position: Arc::new(Mutex::new(Err(reason.into()))) }
    }

    pub fn set_position(&self, position: FyreGeoPosition) {
        if let Ok(mut guard) = self.position.lock() {
            *guard = Ok(position);
        }
    }
}

impl FyreLocationBackend for StaticLocationBackend {
    fn request_current_position(&self) -> Result<FyreGeoPosition, String> {
        self.position
            .lock()
            .map_err(|_| "location backend mutex poisoned".to_owned())?
            .clone()
    }
}

/// Opt-in `fyre.geolocation` capability provider.
pub struct FyreLocationCapability {
    backend: Arc<dyn FyreLocationBackend>,
}

impl Default for FyreLocationCapability {
    fn default() -> Self {
        Self::new(Arc::new(StaticLocationBackend::default()))
    }
}

impl FyreLocationCapability {
    #[must_use]
    pub fn new(backend: Arc<dyn FyreLocationBackend>) -> Self {
        Self { backend }
    }
}

impl FyreCapabilityProvider for FyreLocationCapability {
    fn capability_id(&self) -> &'static str {
        CAPABILITY_ID
    }

    fn invoke(&self, method: &str, _payload_json: &str) -> Result<String, String> {
        match method {
            "requestCurrentPosition" | "getCurrentPosition" => {
                let p = self.backend.request_current_position()?;
                if !p.latitude.is_finite() || !p.longitude.is_finite() || !p.accuracy.is_finite() {
                    return Err("non-finite geolocation coordinates".to_owned());
                }
                let alt = p.altitude.filter(|v| v.is_finite()).map_or_else(
                    || "null".to_owned(),
                    |v| format!("{v}"),
                );
                let alt_acc = p.altitude_accuracy.filter(|v| v.is_finite()).map_or_else(
                    || "null".to_owned(),
                    |v| format!("{v}"),
                );
                let heading = p.heading.filter(|v| v.is_finite()).map_or_else(
                    || "null".to_owned(),
                    |v| format!("{v}"),
                );
                let speed = p.speed.filter(|v| v.is_finite()).map_or_else(
                    || "null".to_owned(),
                    |v| format!("{v}"),
                );
                Ok(format!(
                    "{{\"latitude\":{},\"longitude\":{},\"accuracy\":{},\"altitude\":{alt},\"altitudeAccuracy\":{alt_acc},\"heading\":{heading},\"speed\":{speed}}}",
                    p.latitude, p.longitude, p.accuracy
                ))
            }
            other => Err(format!("Unsupported method '{other}' for {CAPABILITY_ID}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fyre_bridge::JsonValue;

    #[test]
    fn geolocation_capability_returns_valid_json() {
        let cap = FyreLocationCapability::default();
        assert_eq!(cap.capability_id(), "fyre.geolocation");
        let raw = cap.invoke("requestCurrentPosition", "{}").expect("ok");
        let val = JsonValue::parse(&raw).expect("valid json");
        assert!(val.get("latitude").and_then(JsonValue::as_f64).is_some());
        assert!(val.get("longitude").and_then(JsonValue::as_f64).is_some());
    }

    #[test]
    fn geolocation_denied_returns_error() {
        let cap = FyreLocationCapability::new(Arc::new(StaticLocationBackend::denied("denied")));
        assert!(cap.invoke("requestCurrentPosition", "{}").is_err());
    }
}
