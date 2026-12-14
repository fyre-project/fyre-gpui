//! In-memory [`gpui::AssetSource`] for bundled SVG marks and local media assets.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use gpui::{AssetSource, Result, SharedString};

/// Thread-safe GPUI [`AssetSource`] serving bundled static SVG/image bytes by logical path.
#[derive(Clone, Default)]
pub struct FyreAssetSource {
    assets: Arc<RwLock<HashMap<String, Cow<'static, [u8]>>>>,
}

impl FyreAssetSource {
    /// Creates an empty [`FyreAssetSource`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers static asset bytes under `path` (e.g., `"fyre-mark.svg"`).
    pub fn register_static(&self, path: impl Into<String>, bytes: &'static [u8]) {
        if let Ok(mut map) = self.assets.write() {
            map.insert(normalize_asset_key(&path.into()), Cow::Borrowed(bytes));
        }
    }

    /// Registers owned asset bytes under `path`.
    pub fn register_owned(&self, path: impl Into<String>, bytes: Vec<u8>) {
        if let Ok(mut map) = self.assets.write() {
            map.insert(normalize_asset_key(&path.into()), Cow::Owned(bytes));
        }
    }

    /// Returns `true` if `path` is registered in this asset source.
    #[must_use]
    pub fn contains(&self, path: &str) -> bool {
        let key = normalize_asset_key(path);
        self.assets.read().is_ok_and(|m| m.contains_key(&key))
    }
}

impl AssetSource for FyreAssetSource {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let key = normalize_asset_key(path);
        let guard = self.assets.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(guard.get(&key).cloned())
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let prefix = normalize_asset_key(path);
        let guard = self.assets.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(guard
            .keys()
            .filter(|k| prefix.is_empty() || k.starts_with(&prefix))
            .cloned()
            .map(SharedString::from)
            .collect())
    }
}

fn normalize_asset_key(raw: &str) -> String {
    raw.trim().trim_start_matches('/').to_owned()
}
