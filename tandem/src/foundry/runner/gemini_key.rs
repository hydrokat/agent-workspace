//! The user's Gemini API key: typed in `/settings` and kept in the system keychain, or
//! taken from `GEMINI_API_KEY`.

use std::fmt;
use std::sync::Arc;

use crate::factory::broker::keychain::KeychainItem;

/// The keychain item's name.
pub const SERVICE: &str = "tandem-foundry-gemini-api-key";
const LENGTH: std::ops::RangeInclusive<usize> = 20..=256;

/// A key that is never shown, not even by `{:?}`.
#[derive(Clone, PartialEq, Eq)]
pub struct GeminiKey(String);

impl GeminiKey {
    /// Checks what the user typed, without repeating it in the error.
    pub fn parse(typed: &str) -> Result<Self, String> {
        let key = typed.trim();
        if key.is_empty() {
            return Err("Type or paste the key first.".to_string());
        }
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
        if !LENGTH.contains(&key.len()) || !key.chars().all(plain) {
            return Err("That does not look like a Gemini API key.".to_string());
        }
        Ok(Self(key.to_string()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for GeminiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GeminiKey(hidden)")
    }
}

/// Where the saved key is kept.
pub trait KeyStore: Send + Sync {
    fn read(&self) -> Result<Option<GeminiKey>, String>;
    fn save(&self, key: &GeminiKey) -> Result<(), String>;
    fn remove(&self) -> Result<(), String>;
}

impl KeyStore for KeychainItem {
    fn read(&self) -> Result<Option<GeminiKey>, String> {
        KeychainItem::read(self)?
            .map(|key| GeminiKey::parse(&key))
            .transpose()
    }

    fn save(&self, key: &GeminiKey) -> Result<(), String> {
        KeychainItem::save(self, key.expose())
    }

    fn remove(&self) -> Result<(), String> {
        KeychainItem::remove(self)
    }
}

/// For systems without a keychain tandem can use.
pub struct NoKeyStore;

impl KeyStore for NoKeyStore {
    fn read(&self) -> Result<Option<GeminiKey>, String> {
        Ok(None)
    }

    fn save(&self, _key: &GeminiKey) -> Result<(), String> {
        Err(
            "Keys can be saved only in the macOS keychain. Set GEMINI_API_KEY before you \
             start the Foundry instead."
                .to_string(),
        )
    }

    fn remove(&self) -> Result<(), String> {
        Ok(())
    }
}

pub fn system_store() -> Arc<dyn KeyStore> {
    if cfg!(target_os = "macos") {
        Arc::new(KeychainItem::new(SERVICE))
    } else {
        Arc::new(NoKeyStore)
    }
}

/// Which key the next run uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    Saved,
    Environment,
    NotSet,
}
