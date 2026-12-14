//! Layer-3 privacy-isolated opt-in Motion Sensors capability (`fyre.motion`, `SPEC.md` §8.2).
//!
//! This crate MUST NEVER be listed as a dependency of `fyre-gpui`, `fyre-showcase-kit`,
//! `fyre-showcase-app`, or `fyre_starter`.

use std::sync::{Arc, Mutex};

use fyre_bridge::FyreCapabilityProvider;

/// Canonical capability ID for motion sensors (`SPEC.md` §8.2).
pub const CAPABILITY_ID: &str = "fyre.motion";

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

impl Default for FyreMotionSample {
    fn default() -> Self {
        Self {
            acceleration_x: 0.0,
            acceleration_y: 0.0,
            acceleration_z: -9.81,
            rotation_alpha: 0.0,
            rotation_beta: 0.0,
            rotation_gamma: 0.0,
            attitude_roll: 0.0,
            attitude_pitch: 0.0,
            attitude_yaw: 0.0,
            timestamp: 0.0,
        }
    }
}

/// Pluggable backend supplying motion readings.
pub trait FyreMotionBackend: Send + Sync {
    fn request_current_motion(&self) -> Result<FyreMotionSample, String>;
}

/// Deterministic in-memory motion sensor backend.
#[derive(Debug, Clone)]
pub struct StaticMotionBackend {
    sample: Arc<Mutex<Result<FyreMotionSample, String>>>,
}

impl Default for StaticMotionBackend {
    fn default() -> Self {
        Self::new(FyreMotionSample::default())
    }
}

impl StaticMotionBackend {
    #[must_use]
    pub fn new(sample: FyreMotionSample) -> Self {
        Self { sample: Arc::new(Mutex::new(Ok(sample))) }
    }

    pub fn set_sample(&self, sample: FyreMotionSample) {
        if let Ok(mut guard) = self.sample.lock() {
            *guard = Ok(sample);
        }
    }
}

impl FyreMotionBackend for StaticMotionBackend {
    fn request_current_motion(&self) -> Result<FyreMotionSample, String> {
        self.sample
            .lock()
            .map_err(|_| "motion backend mutex poisoned".to_owned())?
            .clone()
    }
}

/// Opt-in `fyre.motion` capability provider.
pub struct FyreMotionCapability {
    backend: Arc<dyn FyreMotionBackend>,
}

impl Default for FyreMotionCapability {
    fn default() -> Self {
        Self::new(Arc::new(StaticMotionBackend::default()))
    }
}

impl FyreMotionCapability {
    #[must_use]
    pub fn new(backend: Arc<dyn FyreMotionBackend>) -> Self {
        Self { backend }
    }
}

impl FyreCapabilityProvider for FyreMotionCapability {
    fn capability_id(&self) -> &'static str {
        CAPABILITY_ID
    }

    fn invoke(&self, method: &str, _payload_json: &str) -> Result<String, String> {
        match method {
            "requestCurrentMotion" => {
                let s = self.backend.request_current_motion()?;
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
            other => Err(format!("Unsupported method '{other}' for {CAPABILITY_ID}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fyre_bridge::JsonValue;

    #[test]
    fn motion_capability_returns_valid_json() {
        let cap = FyreMotionCapability::default();
        assert_eq!(cap.capability_id(), "fyre.motion");
        let raw = cap.invoke("requestCurrentMotion", "{}").expect("ok");
        let val = JsonValue::parse(&raw).expect("valid json");
        assert!(val.get("acceleration").and_then(|a| a.get("z")).is_some());
        assert!(val.get("rotationRate").is_some());
        assert!(val.get("attitude").is_some());
    }
}
