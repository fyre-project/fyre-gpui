//! Layer-1 capability provider trait shared cleanly by Layer-2 built-in capabilities
//! and Layer-3 privacy-isolated opt-in modules (`fyre-location`, `fyre-motion`, `fyre-notifications`).

/// Trait implemented by native capability providers registered on `FyreEngine` (`SPEC.md` §8).
///
/// Layer-3 opt-in privacy modules (`fyre-location`, `fyre-motion`, `fyre-notifications`) depend
/// strictly on `fyre-bridge` and implement this trait without pulling in Layer-2 UI crates.
pub trait FyreCapabilityProvider: Send + Sync {
    /// Canonical capability ID (e.g., `"fyre.clipboard"`, `"fyre.geolocation"`).
    fn capability_id(&self) -> &'static str;

    /// Handles a synchronous JSON-RPC invocation `(method, payload_json)` and returns UTF-8 JSON.
    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String>;
}
