//! App-owned qualification persistence rooted by the native app's existing
//! Application Support path policy.

use anyhow::Result;
use limen_core::{QualificationEvidence, QualificationStore};
use std::path::{Path, PathBuf};

/// Thin native-app adapter around the shared qualification store.
///
/// The caller supplies the already-validated `Application Support/Limen`
/// root; this module deliberately does not discover HOME, parse command-line
/// overrides, or invent another path policy.
#[derive(Debug, Clone)]
pub struct QualificationPersistence {
    store: QualificationStore,
}

impl QualificationPersistence {
    /// Open app-owned qualification state below an absolute Application
    /// Support root.
    ///
    /// # Errors
    ///
    /// Returns an error when the supplied root is relative.
    pub fn open(application_support: PathBuf) -> Result<Self> {
        Ok(Self {
            store: QualificationStore::for_application_support(application_support)?,
        })
    }

    /// Persist one typed record atomically through the shared store.
    ///
    /// # Errors
    ///
    /// Returns an error for inconsistent evidence or persistence failures.
    pub fn save(&self, evidence: &QualificationEvidence) -> Result<()> {
        self.store.save(evidence)?;
        Ok(())
    }

    /// Load every record for one exact title/build/configuration tuple.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed stored state or persistence failures.
    pub fn load(
        &self,
        title_id: &str,
        game_build: &str,
        configuration_id: &str,
    ) -> Result<Vec<QualificationEvidence>> {
        Ok(self.store.load(title_id, game_build, configuration_id)?)
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        self.store.root()
    }

    #[must_use]
    pub fn store(&self) -> &QualificationStore {
        &self.store
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn uses_existing_application_support_root_without_rediscovery() {
        let temporary = tempdir().unwrap();
        let application_support = temporary.path().join("Library/Application Support/Limen");
        let persistence = QualificationPersistence::open(application_support.clone()).unwrap();
        assert_eq!(
            persistence.root(),
            application_support.join(QualificationStore::APPLICATION_SUPPORT_DIRECTORY)
        );
    }

    #[test]
    fn rejects_relative_application_support_root() {
        assert!(QualificationPersistence::open(PathBuf::from("relative")).is_err());
    }
}
