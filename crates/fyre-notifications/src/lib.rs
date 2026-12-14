//! Layer-3 privacy-isolated opt-in Local Notifications capability (`fyre.notifications`, `SPEC.md` §8.2).
//!
//! This crate MUST NEVER be listed as a dependency of `fyre-gpui`, `fyre-showcase-kit`,
//! `fyre-showcase-app`, or `fyre_starter`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use fyre_bridge::{FyreCapabilityProvider, JsonValue, write_json_string};

/// Canonical capability ID for local notifications (`SPEC.md` §8.2).
pub const CAPABILITY_ID: &str = "fyre.notifications";

/// A notification dispatched through [`FyreNotificationsCapability`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreNotificationRecord {
    pub id: u64,
    pub title: String,
    pub body: String,
}

/// Pluggable backend handling notification permission requests and delivery.
pub trait FyreNotificationBackend: Send + Sync {
    fn request_permission(&self) -> Result<bool, String>;
    fn post(&self, title: &str, body: &str) -> Result<u64, String>;
}

/// Recording in-memory notification backend for tests and desktop mock runs.
#[derive(Debug)]
pub struct RecordingNotificationBackend {
    granted: Mutex<bool>,
    delivered: Mutex<Vec<FyreNotificationRecord>>,
    next_id: AtomicU64,
}

impl Default for RecordingNotificationBackend {
    fn default() -> Self {
        Self::new(true)
    }
}

impl RecordingNotificationBackend {
    #[must_use]
    pub fn new(granted: bool) -> Self {
        Self {
            granted: Mutex::new(granted),
            delivered: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn set_granted(&self, granted: bool) {
        if let Ok(mut g) = self.granted.lock() {
            *g = granted;
        }
    }

    #[must_use]
    pub fn delivered(&self) -> Vec<FyreNotificationRecord> {
        self.delivered.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl FyreNotificationBackend for RecordingNotificationBackend {
    fn request_permission(&self) -> Result<bool, String> {
        self.granted
            .lock()
            .map(|g| *g)
            .map_err(|_| "notification backend mutex poisoned".to_owned())
    }

    fn post(&self, title: &str, body: &str) -> Result<u64, String> {
        let granted = self.request_permission()?;
        if !granted {
            return Err("notification permission denied".to_owned());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut list) = self.delivered.lock() {
            list.push(FyreNotificationRecord { id, title: title.to_owned(), body: body.to_owned() });
        }
        Ok(id)
    }
}

/// Opt-in `fyre.notifications` capability provider.
pub struct FyreNotificationsCapability {
    backend: Arc<dyn FyreNotificationBackend>,
}

impl Default for FyreNotificationsCapability {
    fn default() -> Self {
        Self::new(Arc::new(RecordingNotificationBackend::default()))
    }
}

impl FyreNotificationsCapability {
    #[must_use]
    pub fn new(backend: Arc<dyn FyreNotificationBackend>) -> Self {
        Self { backend }
    }
}

impl FyreCapabilityProvider for FyreNotificationsCapability {
    fn capability_id(&self) -> &'static str {
        CAPABILITY_ID
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        match method {
            "requestPermission" => {
                let granted = self.backend.request_permission()?;
                let status = if granted { "granted" } else { "denied" };
                Ok(format!("{{\"granted\":{granted},\"status\":\"{status}\"}}"))
            }
            "post" => {
                let parsed = JsonValue::parse(payload_json).unwrap_or(JsonValue::Null);
                let title = parsed.get("title").and_then(JsonValue::as_str).unwrap_or("");
                let body = parsed.get("body").and_then(JsonValue::as_str).unwrap_or("");
                let id = self.backend.post(title, body)?;
                let mut out = format!("{{\"delivered\":true,\"id\":{id},\"title\":");
                write_json_string(&mut out, title);
                out.push('}');
                Ok(out)
            }
            other => Err(format!("Unsupported method '{other}' for {CAPABILITY_ID}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications_capability_requests_permission_and_posts() {
        let backend = Arc::new(RecordingNotificationBackend::new(true));
        let cap = FyreNotificationsCapability::new(Arc::clone(&backend) as Arc<dyn FyreNotificationBackend>);
        assert_eq!(cap.capability_id(), "fyre.notifications");
        let perm = cap.invoke("requestPermission", "{}").expect("perm");
        assert!(perm.contains("\"granted\":true"));
        let res = cap
            .invoke("post", r#"{"title":"Fyre","body":"Build ready"}"#)
            .expect("post");
        assert!(res.contains("\"delivered\":true"));
        assert_eq!(backend.delivered().len(), 1);
    }
}
