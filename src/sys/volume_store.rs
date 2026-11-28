//! Filesystem-backed named volume store under `<root>/volumes/<name>/`.

use std::fs;
use std::path::{Path, PathBuf};

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::volume::{VolumeRecord, VolumeStore};

pub struct FsVolumeStore {
    volumes_dir: PathBuf,
}

impl FsVolumeStore {
    pub fn new(root: &Path) -> DomainResult<Self> {
        let volumes_dir = root.join("volumes");
        fs::create_dir_all(&volumes_dir)
            .map_err(|e| DomainError::System(format!("create volumes dir: {e}")))?;
        Ok(Self { volumes_dir })
    }
}

impl VolumeStore for FsVolumeStore {
    fn create(&self, name: &str) -> DomainResult<VolumeRecord> {
        let dir = self.volumes_dir.join(name);
        if dir.exists() {
            return Err(DomainError::AlreadyExists(format!(
                "volume '{name}' already exists"
            )));
        }
        fs::create_dir(&dir).map_err(|e| DomainError::System(format!("create volume dir: {e}")))?;
        Ok(VolumeRecord {
            name: name.to_string(),
            mountpoint: dir,
        })
    }

    fn get(&self, name: &str) -> DomainResult<VolumeRecord> {
        let dir = self.volumes_dir.join(name);
        if !dir.is_dir() {
            return Err(DomainError::NotFound(format!("volume '{name}' not found")));
        }
        Ok(VolumeRecord {
            name: name.to_string(),
            mountpoint: dir,
        })
    }

    fn list(&self) -> DomainResult<Vec<VolumeRecord>> {
        let mut items = Vec::new();
        for entry in fs::read_dir(&self.volumes_dir)
            .map_err(|e| DomainError::System(format!("read volumes dir: {e}")))?
        {
            let entry =
                entry.map_err(|e| DomainError::System(format!("read volume entry: {e}")))?;
            let path = entry.path();
            if path.is_dir() {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    items.push(VolumeRecord {
                        name: name.to_string(),
                        mountpoint: path,
                    });
                }
            }
        }
        items.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(items)
    }

    fn remove(&self, name: &str) -> DomainResult<()> {
        let dir = self.volumes_dir.join(name);
        if !dir.is_dir() {
            return Err(DomainError::NotFound(format!("volume '{name}' not found")));
        }
        fs::remove_dir_all(&dir)
            .map_err(|e| DomainError::System(format!("remove volume dir: {e}")))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::FsVolumeStore;
    use crate::domain::ports::IdGenerator;
    use crate::domain::volume::VolumeStore;
    use crate::sys::id::RandomIdGenerator;

    #[test]
    fn fs_volume_store_creates_lists_and_removes() {
        let uid = RandomIdGenerator::new().next_id();
        let root = std::env::temp_dir().join(format!("ruscker-vol-test-{uid}"));
        let store = FsVolumeStore::new(&root).unwrap();

        let rec = store.create("app-data").unwrap();
        assert!(rec.mountpoint.is_dir());
        assert_eq!(store.list().unwrap().len(), 1);
        store.remove("app-data").unwrap();
        assert!(!rec.mountpoint.exists());

        let _ = fs::remove_dir_all(&root);
    }
}
