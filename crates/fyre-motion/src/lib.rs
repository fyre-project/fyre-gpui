//! Layer-3 privacy-isolated opt-in Motion Sensors capability (`fyre.motion`, `SPEC.md` §8.2).
//!
//! This crate MUST NEVER be listed as a dependency of `fyre-gpui`, `fyre-showcase-kit`,
//! `fyre-showcase-app`, or `fyre_starter`.
//!
//! Per `SPEC.md` §8.2 and `fyre-tck/fixtures/capabilities/schemas.json`:
//! - Defaults to returning `{"error":"unavailable"}` when no IMU hardware is attached.
//! - Rejects any non-finite (`NaN`, `+Inf`, `-Inf`) float across all numeric sensor fields.

use std::sync::{Arc, Mutex};

use fyre_bridge::{FyreCapabilityProvider, capability_ids};

/// Canonical capability ID for motion sensors (`SPEC.md` §8.2).
pub const CAPABILITY_ID: &str = capability_ids::MOTION;

/// Availability / permission error surfaced by a [`FyreMotionBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreMotionError {
    /// No IMU / motion sensor hardware is available on this host.
    Unavailable,
    /// User denied motion sensor permission.
    PermissionDenied,
    /// Backend failure with diagnostic detail.
    Other(String),
}

impl FyreMotionError {
    #[must_use]
    pub fn as_error_code(&self) -> Option<&'static str> {
        match self {
            Self::Unavailable => Some("unavailable"),
            Self::PermissionDenied => Some("permission_denied"),
            Self::Other(_) => None,
        }
    }
}

/// Structured motion sensor reading (`SPEC.md` §8.2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FyreMotionSample {
    pub acceleration_x: f64,
    pub acceleration_y: f64,
    pub acceleration_z: f64,
    pub rotation_alpha: f64,
    pub rotation_beta: f64,
    pub rotation_gamma: f64,
    pub attitude_roll: f64,
    pub attitude_pitch: f64,
    pub attitude_yaw: f64,
    pub timestamp: f64,
}

impl FyreMotionSample {
    /// Validates that EVERY numeric reading is finite (`NaN`, `+Inf`, `-Inf` rejected)
    /// and `timestamp >= 0.0`.
    pub fn validate(&self) -> Result<(), String> {
        let fields = [
            ("acceleration.x", self.acceleration_x),
            ("acceleration.y", self.acceleration_y),
            ("acceleration.z", self.acceleration_z),
            ("rotationRate.alpha", self.rotation_alpha),
            ("rotationRate.beta", self.rotation_beta),
            ("rotationRate.gamma", self.rotation_gamma),
            ("attitude.roll", self.attitude_roll),
            ("attitude.pitch", self.attitude_pitch),
            ("attitude.yaw", self.attitude_yaw),
            ("timestamp", self.timestamp),
        ];
        for (name, value) in fields {
            if !value.is_finite() {
                return Err(format!("non-finite motion reading for '{name}'"));
            }
        }
        if self.timestamp < 0.0 {
            return Err("motion timestamp must be >= 0".to_owned());
        }
        Ok(())
    }
}

/// Pluggable backend supplying motion sensor readings.
pub trait FyreMotionBackend: Send + Sync {
    fn request_current_motion(&self) -> Result<FyreMotionSample, FyreMotionError>;
}

/// Honest default backend reporting `{"error":"unavailable"}` when no IMU hardware is attached.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableMotionBackend;

impl FyreMotionBackend for UnavailableMotionBackend {
    fn request_current_motion(&self) -> Result<FyreMotionSample, FyreMotionError> {
        Err(FyreMotionError::Unavailable)
    }
}

/// Deterministic in-memory motion sensor backend for testing and explicit host injection.
#[derive(Debug, Clone)]
pub struct StaticMotionBackend {
    sample: Arc<Mutex<Result<FyreMotionSample, FyreMotionError>>>,
}

impl Default for StaticMotionBackend {
    fn default() -> Self {
        Self::unavailable()
    }
}

impl StaticMotionBackend {
    #[must_use]
    pub fn new(sample: FyreMotionSample) -> Self {
        Self { sample: Arc::new(Mutex::new(Ok(sample))) }
    }

    #[must_use]
    pub fn unavailable() -> Self {
        Self { sample: Arc::new(Mutex::new(Err(FyreMotionError::Unavailable))) }
    }

    #[must_use]
    pub fn permission_denied() -> Self {
        Self { sample: Arc::new(Mutex::new(Err(FyreMotionError::PermissionDenied))) }
    }

    pub fn set_sample(&self, sample: FyreMotionSample) {
        if let Ok(mut guard) = self.sample.lock() {
            *guard = Ok(sample);
        }
    }
}

impl FyreMotionBackend for StaticMotionBackend {
    fn request_current_motion(&self) -> Result<FyreMotionSample, FyreMotionError> {
        self.sample
            .lock()
            .map_err(|_| FyreMotionError::Other("motion backend mutex poisoned".to_owned()))?
            .clone()
    }
}

/// Opt-in `fyre.motion` capability provider.
pub struct FyreMotionCapability {
    backend: Arc<dyn FyreMotionBackend>,
}

impl Default for FyreMotionCapability {
    fn default() -> Self {
        Self::new(Arc::new(UnavailableMotionBackend))
    }
}

impl FyreMotionCapability {
    #[must_use]
    pub fn new(backend: Arc<dyn FyreMotionBackend>) -> Self {
        Self { backend }
    }
}

impl FyreCapabilityProvider for FyreMotionCapability {
    fn capability_id(&self) -> &str {
        CAPABILITY_ID
    }

    fn supported_methods(&self) -> &[&str] {
        &["requestCurrentMotion"]
    }

    fn invoke(&self, method: &str, _payload_json: &str) -> Result<String, String> {
        match method {
            "requestCurrentMotion" => match self.backend.request_current_motion() {
                Ok(s) => {
                    s.validate()?;
                    Ok(format!(
                        "{{\"acceleration\":{{\"x\":{},\"y\":{},\"z\":{}}},\"rotationRate\":{{\"alpha\":{},\"beta\":{},\"gamma\":{}}},\"attitude\":{{\"roll\":{},\"pitch\":{},\"yaw\":{}}},\"timestamp\":{}}}",
                        s.acceleration_x,
                        s.acceleration_y,
                        s.acceleration_z,
                        s.rotation_alpha,
                        s.rotation_beta,
                        s.rotation_gamma,
                        s.attitude_roll,
                        s.attitude_pitch,
                        s.attitude_yaw,
                        s.timestamp
                    ))
                }
                Err(err) => match err.as_error_code() {
                    Some(code) => Ok(format!("{{\"error\":\"{code}\"}}")),
                    None => match err {
                        FyreMotionError::Other(msg) => Err(msg),
                        _ => Err("unavailable".to_owned()),
                    },
                },
            },
            other => Err(format!("Unsupported method '{other}' for {CAPABILITY_ID}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fyre_bridge::JsonValue;

    fn sample_ok() -> FyreMotionSample {
        FyreMotionSample {
            acceleration_x: 0.1,
            acceleration_y: -0.2,
            acceleration_z: -9.81,
            rotation_alpha: 0.01,
            rotation_beta: 0.02,
            rotation_gamma: 0.03,
            attitude_roll: 0.1,
            attitude_pitch: 0.2,
            attitude_yaw: 0.3,
            timestamp: 1234.5,
        }
    }

    #[test]
    fn default_motion_reports_unavailable() {
        let cap = FyreMotionCapability::default();
        assert_eq!(cap.capability_id(), "fyre.motion");
        let raw = cap.invoke("requestCurrentMotion", "{}").expect("json");
        let val = JsonValue::parse(&raw).expect("valid json");
        assert_eq!(val.get("error").and_then(JsonValue::as_str), Some("unavailable"));
    }

    #[test]
    fn motion_valid_sample_serializes_canonical_schema() {
        let cap = FyreMotionCapability::new(Arc::new(StaticMotionBackend::new(sample_ok())));
        let raw = cap.invoke("requestCurrentMotion", "{}").expect("ok");
        let val = JsonValue::parse(&raw).expect("valid json");
        assert!(val.get("acceleration").and_then(|a| a.get("x")).and_then(JsonValue::as_f64).is_some());
        assert!(val.get("acceleration").and_then(|a| a.get("y")).and_then(JsonValue::as_f64).is_some());
        assert!(val.get("acceleration").and_then(|a| a.get("z")).and_then(JsonValue::as_f64).is_some());
        assert!(val.get("rotationRate").and_then(|r| r.get("alpha")).and_then(JsonValue::as_f64).is_some());
        assert!(val.get("rotationRate").and_then(|r| r.get("beta")).and_then(JsonValue::as_f64).is_some());
        assert!(val.get("rotationRate").and_then(|r| r.get("gamma")).and_then(JsonValue::as_f64).is_some());
        assert_eq!(val.get("timestamp").and_then(JsonValue::as_f64), Some(1234.5));
    }

    #[test]
    fn motion_rejects_nan_and_infinity_in_all_fields() {
        let mut cases = Vec::new();
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut s = sample_ok();
            s.acceleration_x = bad;
            cases.push(s);
            let mut s = sample_ok();
            s.rotation_gamma = bad;
            cases.push(s);
            let mut s = sample_ok();
            s.attitude_yaw = bad;
            cases.push(s);
            let mut s = sample_ok();
            s.timestamp = bad;
            cases.push(s);
        }
        for sample in cases {
            let cap = FyreMotionCapability::new(Arc::new(StaticMotionBackend::new(sample)));
            assert!(cap.invoke("requestCurrentMotion", "{}").is_err());
        }
    }

    #[test]
    fn tck_schemas_motion_conformance() {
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
        let motion = json.get("capabilities").and_then(|c| c.get(CAPABILITY_ID)).expect("fyre.motion");
        let method = motion
            .get("methods")
            .and_then(|m| m.get("requestCurrentMotion"))
            .expect("requestCurrentMotion");
        let allowed_errors: Vec<&str> = method
            .get("response_error_allowed")
            .and_then(JsonValue::as_array)
            .unwrap()
            .iter()
            .filter_map(JsonValue::as_str)
            .collect();

        let default_json =
            JsonValue::parse(&FyreMotionCapability::default().invoke("requestCurrentMotion", "{}").unwrap())
                .unwrap();
        let err = default_json.get("error").and_then(JsonValue::as_str).expect("error string");
        assert!(allowed_errors.contains(&err), "unexpected error {err:?}");

        let ok_cap = FyreMotionCapability::new(Arc::new(StaticMotionBackend::new(sample_ok())));
        let ok_json = JsonValue::parse(&ok_cap.invoke("requestCurrentMotion", "{}").unwrap()).unwrap();
        for field in method.get("response_success_required").and_then(JsonValue::as_array).unwrap() {
            let key = field.as_str().unwrap();
            assert!(ok_json.get(key).is_some(), "missing required {key}");
        }
        for af in method.get("acceleration_fields").and_then(JsonValue::as_array).unwrap() {
            let k = af.as_str().unwrap();
            assert!(ok_json.get("acceleration").and_then(|a| a.get(k)).and_then(JsonValue::as_f64).is_some());
        }
        for rf in method.get("rotation_rate_fields").and_then(JsonValue::as_array).unwrap() {
            let k = rf.as_str().unwrap();
            assert!(ok_json.get("rotationRate").and_then(|r| r.get(k)).and_then(JsonValue::as_f64).is_some());
        }
    }
}
