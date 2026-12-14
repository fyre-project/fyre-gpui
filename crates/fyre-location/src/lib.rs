//! Layer-3 privacy-isolated opt-in Geolocation capability (`fyre.geolocation`, `SPEC.md` §8.2).
//!
//! This crate MUST NEVER be listed as a dependency of `fyre-gpui`, `fyre-showcase-kit`,
//! `fyre-showcase-app`, or `fyre_starter`. Host applications opt in explicitly and register
//! [`FyreLocationCapability`] via `engine.register_capability(...)`.
//!
//! Per `SPEC.md` §8.2 and `fyre-tck/fixtures/capabilities/schemas.json`:
//! - Never returns hardcoded or fabricated coordinates (e.g., San Francisco / Denver / Apple Park).
//! - Defaults to returning `{"error":"unavailable"}` when no OS location provider is wired.
//! - Rejects non-finite (`NaN`, `±Inf`) or out-of-bounds coordinates before JSON serialization.

use std::sync::{Arc, Mutex};

use fyre_bridge::{FyreCapabilityProvider, capability_ids};

/// Canonical capability ID for geolocation (`SPEC.md` §8.2).
pub const CAPABILITY_ID: &str = capability_ids::GEOLOCATION;

/// Availability / permission error surfaced by a [`FyreLocationBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreLocationError {
    /// OS location hardware/service is unavailable on this host.
    Unavailable,
    /// User denied geolocation permission.
    PermissionDenied,
    /// Backend failure with diagnostic detail.
    Other(String),
}

impl FyreLocationError {
    #[must_use]
    pub fn as_error_code(&self) -> Option<&'static str> {
        match self {
            Self::Unavailable => Some("unavailable"),
            Self::PermissionDenied => Some("permission_denied"),
            Self::Other(_) => None,
        }
    }
}

/// Structured geographic position reading (`SPEC.md` §8.2).
#[derive(Debug, Clone, Copy, PartialEq)]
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
    /// Constructs a geographic position reading with required canonical fields.
    #[must_use]
    pub fn new(latitude: f64, longitude: f64, accuracy: f64, timestamp: f64) -> Self {
        Self {
            latitude,
            longitude,
            accuracy,
            timestamp,
            altitude: None,
            altitude_accuracy: None,
            heading: None,
            speed: None,
        }
    }

    /// Validates all required bounds and finite-float invariants per `SPEC.md` §8.2.
    pub fn validate(&self) -> Result<(), String> {
        if !self.latitude.is_finite() || !(-90.0..=90.0).contains(&self.latitude) {
            return Err("geolocation latitude must be finite and within [-90, 90]".to_owned());
        }
        if !self.longitude.is_finite() || !(-180.0..=180.0).contains(&self.longitude) {
            return Err("geolocation longitude must be finite and within [-180, 180]".to_owned());
        }
        if !self.accuracy.is_finite() || self.accuracy < 0.0 {
            return Err("geolocation accuracy must be finite and >= 0".to_owned());
        }
        if !self.timestamp.is_finite() || self.timestamp < 0.0 {
            return Err("geolocation timestamp must be finite and >= 0".to_owned());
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
                return Err(format!("geolocation {name} must be finite"));
            }
        }
        Ok(())
    }
}

/// Pluggable backend supplying real OS geolocation fixes for [`FyreLocationCapability`].
pub trait FyreLocationBackend: Send + Sync {
    fn request_current_position(&self) -> Result<FyreGeoPosition, FyreLocationError>;
}

/// Honest default backend reporting `{"error":"unavailable"}` when no OS location sensor is attached.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableLocationBackend;

impl FyreLocationBackend for UnavailableLocationBackend {
    fn request_current_position(&self) -> Result<FyreGeoPosition, FyreLocationError> {
        Err(FyreLocationError::Unavailable)
    }
}

/// Deterministic in-memory location backend for testing and explicit host injection.
#[derive(Debug, Clone)]
pub struct StaticLocationBackend {
    position: Arc<Mutex<Result<FyreGeoPosition, FyreLocationError>>>,
}

impl Default for StaticLocationBackend {
    fn default() -> Self {
        Self::unavailable()
    }
}

impl StaticLocationBackend {
    #[must_use]
    pub fn new(position: FyreGeoPosition) -> Self {
        Self { position: Arc::new(Mutex::new(Ok(position))) }
    }

    #[must_use]
    pub fn unavailable() -> Self {
        Self { position: Arc::new(Mutex::new(Err(FyreLocationError::Unavailable))) }
    }

    #[must_use]
    pub fn permission_denied() -> Self {
        Self { position: Arc::new(Mutex::new(Err(FyreLocationError::PermissionDenied))) }
    }

    #[must_use]
    pub fn denied(reason: impl Into<String>) -> Self {
        let reason_str = reason.into();
        let err = if reason_str == "permission_denied" || reason_str == "denied" {
            FyreLocationError::PermissionDenied
        } else if reason_str == "unavailable" {
            FyreLocationError::Unavailable
        } else {
            FyreLocationError::Other(reason_str)
        };
        Self { position: Arc::new(Mutex::new(Err(err))) }
    }

    pub fn set_position(&self, position: FyreGeoPosition) {
        if let Ok(mut guard) = self.position.lock() {
            *guard = Ok(position);
        }
    }
}

impl FyreLocationBackend for StaticLocationBackend {
    fn request_current_position(&self) -> Result<FyreGeoPosition, FyreLocationError> {
        self.position
            .lock()
            .map_err(|_| FyreLocationError::Other("location backend mutex poisoned".to_owned()))?
            .clone()
    }
}

/// Opt-in `fyre.geolocation` capability provider.
pub struct FyreLocationCapability {
    backend: Arc<dyn FyreLocationBackend>,
}

impl Default for FyreLocationCapability {
    fn default() -> Self {
        Self::new(Arc::new(UnavailableLocationBackend))
    }
}

impl FyreLocationCapability {
    #[must_use]
    pub fn new(backend: Arc<dyn FyreLocationBackend>) -> Self {
        Self { backend }
    }
}

impl FyreCapabilityProvider for FyreLocationCapability {
    fn capability_id(&self) -> &str {
        CAPABILITY_ID
    }

    fn supported_methods(&self) -> &[&str] {
        &["getCurrentPosition"]
    }

    fn invoke(&self, method: &str, _payload_json: &str) -> Result<String, String> {
        match method {
            "getCurrentPosition" | "requestCurrentPosition" => {
                match self.backend.request_current_position() {
                    Ok(p) => {
                        p.validate()?;
                        let alt = p.altitude.map_or_else(|| "null".to_owned(), |v| format!("{v}"));
                        let alt_acc = p
                            .altitude_accuracy
                            .map_or_else(|| "null".to_owned(), |v| format!("{v}"));
                        let heading =
                            p.heading.map_or_else(|| "null".to_owned(), |v| format!("{v}"));
                        let speed = p.speed.map_or_else(|| "null".to_owned(), |v| format!("{v}"));
                        Ok(format!(
                            "{{\"latitude\":{},\"longitude\":{},\"accuracy\":{},\"timestamp\":{},\"altitude\":{alt},\"altitudeAccuracy\":{alt_acc},\"heading\":{heading},\"speed\":{speed}}}",
                            p.latitude, p.longitude, p.accuracy, p.timestamp
                        ))
                    }
                    Err(err) => match err.as_error_code() {
                        Some(code) => Ok(format!("{{\"error\":\"{code}\"}}")),
                        None => match err {
                            FyreLocationError::Other(msg) => Err(msg),
                            _ => Err("unavailable".to_owned()),
                        },
                    },
                }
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
    fn default_geolocation_reports_unavailable_never_hardcoded_stub() {
        let cap = FyreLocationCapability::default();
        assert_eq!(cap.capability_id(), "fyre.geolocation");
        let raw = cap.invoke("getCurrentPosition", "{}").expect("honest unavailable json");
        let val = JsonValue::parse(&raw).expect("valid json");
        assert_eq!(val.get("error").and_then(JsonValue::as_str), Some("unavailable"));
        assert!(val.get("latitude").is_none());
        assert!(val.get("longitude").is_none());
    }

    #[test]
    fn geolocation_permission_denied_returns_canonical_error() {
        let cap = FyreLocationCapability::new(Arc::new(StaticLocationBackend::permission_denied()));
        let raw = cap.invoke("getCurrentPosition", "{}").expect("json");
        let val = JsonValue::parse(&raw).expect("valid json");
        assert_eq!(val.get("error").and_then(JsonValue::as_str), Some("permission_denied"));
    }

    #[test]
    fn geolocation_valid_position_serializes_required_fields() {
        let pos = FyreGeoPosition::new(42.3601, -71.0589, 8.5, 1_735_000_000_000.0);
        let cap = FyreLocationCapability::new(Arc::new(StaticLocationBackend::new(pos)));
        let raw = cap.invoke("getCurrentPosition", "{}").expect("ok");
        let val = JsonValue::parse(&raw).expect("valid json");
        assert_eq!(val.get("latitude").and_then(JsonValue::as_f64), Some(42.3601));
        assert_eq!(val.get("longitude").and_then(JsonValue::as_f64), Some(-71.0589));
        assert_eq!(val.get("accuracy").and_then(JsonValue::as_f64), Some(8.5));
        assert_eq!(val.get("timestamp").and_then(JsonValue::as_f64), Some(1_735_000_000_000.0));
    }

    #[test]
    fn geolocation_rejects_non_finite_and_out_of_bounds_values() {
        for bad in [
            FyreGeoPosition::new(f64::NAN, 0.0, 5.0, 1.0),
            FyreGeoPosition::new(0.0, f64::INFINITY, 5.0, 1.0),
            FyreGeoPosition::new(91.0, 0.0, 5.0, 1.0),
            FyreGeoPosition::new(0.0, -181.0, 5.0, 1.0),
            FyreGeoPosition::new(0.0, 0.0, -1.0, 1.0),
            FyreGeoPosition { altitude: Some(f64::NAN), ..FyreGeoPosition::new(0.0, 0.0, 1.0, 1.0) },
        ] {
            let cap = FyreLocationCapability::new(Arc::new(StaticLocationBackend::new(bad)));
            assert!(cap.invoke("getCurrentPosition", "{}").is_err());
        }
    }

    #[test]
    fn tck_schemas_geolocation_conformance() {
        let Some(schemas_path) = std::env::var_os("FYRE_TCK_DIR")
            .map(|d| std::path::PathBuf::from(d).join("fixtures/capabilities/schemas.json"))
            .filter(|p| p.is_file())
            .or_else(|| {
                let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../../fyre-tck/fixtures/capabilities/schemas.json");
                p.is_file().then_some(p)
            })
        else {
            return;
        };
        let raw = std::fs::read_to_string(&schemas_path).expect("read schemas.json");
        let json = JsonValue::parse(&raw).expect("parse schemas.json");
        let geo = json.get("capabilities").and_then(|c| c.get(CAPABILITY_ID)).expect("fyre.geolocation");
        let method = geo
            .get("methods")
            .and_then(|m| m.get("getCurrentPosition"))
            .expect("getCurrentPosition");
        let allowed_errors: Vec<&str> = method
            .get("response_error_allowed")
            .and_then(JsonValue::as_array)
            .unwrap()
            .iter()
            .filter_map(JsonValue::as_str)
            .collect();

        // Default capability MUST report an allowed honest error and NEVER any forbidden stub coords!
        let default_raw = FyreLocationCapability::default().invoke("getCurrentPosition", "{}").unwrap();
        let default_json = JsonValue::parse(&default_raw).unwrap();
        let err = default_json.get("error").and_then(JsonValue::as_str).expect("error string");
        assert!(allowed_errors.contains(&err), "unexpected error {err:?}");

        // Valid response MUST contain every `response_success_required` field!
        let ok_cap = FyreLocationCapability::new(Arc::new(StaticLocationBackend::new(
            FyreGeoPosition::new(42.3601, -71.0589, 5.0, 1_735_000_000_000.0),
        )));
        let ok_json = JsonValue::parse(&ok_cap.invoke("getCurrentPosition", "{}").unwrap()).unwrap();
        for field in method.get("response_success_required").and_then(JsonValue::as_array).unwrap() {
            let key = field.as_str().unwrap();
            assert!(ok_json.get(key).and_then(JsonValue::as_f64).is_some(), "missing required {key}");
        }
    }
}
