//! Pure domain logic & port trait for persistent named volumes (`ruscker volume`).

use std::path::PathBuf;
use std::sync::Arc;

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::ports::NodeStore;

const MAX_VOLUME_NAME_LEN: usize = 64;

/// Metadata for a managed named volume stored under `<root>/volumes/<name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeRecord {
    pub name: String,
    pub mountpoint: PathBuf,
}

/// Port for host directory storage backing named volumes.
pub trait VolumeStore: Send + Sync {
    fn create(&self, name: &str) -> DomainResult<VolumeRecord>;
    fn get(&self, name: &str) -> DomainResult<VolumeRecord>;
    fn list(&self) -> DomainResult<Vec<VolumeRecord>>;
    fn remove(&self, name: &str) -> DomainResult<()>;
}

/// Validate a named volume identifier (no path separators or traversal).
pub fn validate_volume_name(name: &str) -> DomainResult<()> {
    if name.is_empty() || name.len() > MAX_VOLUME_NAME_LEN {
        return Err(DomainError::InvalidConfig(format!(
            "volume name must be 1..={MAX_VOLUME_NAME_LEN} characters"
        )));
    }
    let mut chars = name.chars();
    let first_ok = chars
        .next()
        .map(|c| c.is_ascii_alphanumeric())
        .unwrap_or(false);
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if !first_ok || !rest_ok || name.contains("..") {
        return Err(DomainError::InvalidConfig(format!(
            "volume name '{name}' contains invalid characters"
        )));
    }
    Ok(())
}

/// Returns true if a bind-mount `source` string looks like a named volume (not a path).
pub fn is_named_volume_ref(source: &std::path::Path) -> bool {
    let raw = source.to_string_lossy();
    !source.is_absolute() && !raw.contains('/') && !raw.starts_with('.')
}

/// Domain service orchestrating volume lifecycle with in-use reference checks.
pub struct VolumeManager<VS, NS> {
    volumes: Arc<VS>,
    nodes: Arc<NS>,
}

impl<VS, NS> VolumeManager<VS, NS>
where
    VS: VolumeStore,
    NS: NodeStore,
{
    pub fn new(volumes: Arc<VS>, nodes: Arc<NS>) -> Self {
        Self { volumes, nodes }
    }

    pub fn create_volume(&self, name: &str) -> DomainResult<VolumeRecord> {
        validate_volume_name(name)?;
        self.volumes.create(name)
    }

    pub fn list_volumes(&self) -> DomainResult<Vec<VolumeRecord>> {
        self.volumes.list()
    }

    pub fn remove_volume(&self, name: &str, force: bool) -> DomainResult<String> {
        validate_volume_name(name)?;
        let vol = self.volumes.get(name)?;
        if !force {
            let nodes = self.nodes.list()?;
            if nodes
                .iter()
                .any(|n| n.mounts.iter().any(|m| m.source == vol.mountpoint))
            {
                return Err(DomainError::InvalidState(format!(
                    "volume '{name}' is in use by an existing node (use force to remove)"
                )));
            }
        }
        self.volumes.remove(name)?;
        Ok(name.to_string())
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use super::{VolumeRecord, VolumeStore};
    use crate::domain::error::{DomainError, DomainResult};

    #[derive(Default)]
    pub struct InMemoryVolumeStore {
        vols: Mutex<HashMap<String, VolumeRecord>>,
    }

    impl VolumeStore for InMemoryVolumeStore {
        fn create(&self, name: &str) -> DomainResult<VolumeRecord> {
            let mut map = self
                .vols
                .lock()
                .map_err(|e| DomainError::System(e.to_string()))?;
            if map.contains_key(name) {
                return Err(DomainError::AlreadyExists(format!(
                    "volume '{name}' already exists"
                )));
            }
            let rec = VolumeRecord {
                name: name.to_string(),
                mountpoint: PathBuf::from(format!("/var/lib/ruscker/volumes/{name}")),
            };
            map.insert(name.to_string(), rec.clone());
            Ok(rec)
        }

        fn get(&self, name: &str) -> DomainResult<VolumeRecord> {
            let map = self
                .vols
                .lock()
                .map_err(|e| DomainError::System(e.to_string()))?;
            map.get(name)
                .cloned()
                .ok_or_else(|| DomainError::NotFound(format!("volume '{name}' not found")))
        }

        fn list(&self) -> DomainResult<Vec<VolumeRecord>> {
            let map = self
                .vols
                .lock()
                .map_err(|e| DomainError::System(e.to_string()))?;
            let mut items: Vec<_> = map.values().cloned().collect();
            items.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(items)
        }

        fn remove(&self, name: &str) -> DomainResult<()> {
            let mut map = self
                .vols
                .lock()
                .map_err(|e| DomainError::System(e.to_string()))?;
            map.remove(name)
                .map(|_| ())
                .ok_or_else(|| DomainError::NotFound(format!("volume '{name}' not found")))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use super::test_support::InMemoryVolumeStore;
    use super::{is_named_volume_ref, validate_volume_name, VolumeManager};
    use crate::domain::error::DomainError;
    use crate::domain::node::test_support::InMemoryStore;

    #[test]
    fn validates_volume_names_and_crud_lifecycle() {
        assert!(validate_volume_name("pgdata-1").is_ok());
        assert!(matches!(
            validate_volume_name("../escape"),
            Err(DomainError::InvalidConfig(_))
        ));
        assert!(is_named_volume_ref(Path::new("pgdata")));
        assert!(!is_named_volume_ref(Path::new("/host/dir")));
        assert!(!is_named_volume_ref(Path::new("./local")));

        let mgr = VolumeManager::new(
            Arc::new(InMemoryVolumeStore::default()),
            Arc::new(InMemoryStore::default()),
        );
        let created = mgr.create_volume("data").unwrap();
        assert_eq!(created.name, "data");
        assert!(matches!(
            mgr.create_volume("data"),
            Err(DomainError::AlreadyExists(_))
        ));
        assert_eq!(mgr.list_volumes().unwrap().len(), 1);
        mgr.remove_volume("data", false).unwrap();
        assert!(mgr.list_volumes().unwrap().is_empty());
    }
}
