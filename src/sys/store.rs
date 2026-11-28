use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::ports::{NodeRecord, NodeStore};

/// Atomic on-disk JSON store for node metadata under `<root>/containers/<node_id>/state.json`.
pub struct JsonNodeStore {
    containers_dir: PathBuf,
    lock: Mutex<()>,
}

impl JsonNodeStore {
    pub fn new(root: &Path) -> DomainResult<Self> {
        let containers_dir = root.join("containers");
        fs::create_dir_all(&containers_dir)
            .map_err(|e| DomainError::System(format!("failed to create state dir: {e}")))?;
        Ok(Self {
            containers_dir,
            lock: Mutex::new(()),
        })
    }

    fn state_path(&self, node_id: &str) -> PathBuf {
        self.containers_dir.join(node_id).join("state.json")
    }

    fn write_atomic(&self, node: &NodeRecord) -> DomainResult<()> {
        let dir = self.containers_dir.join(&node.node_id);
        fs::create_dir_all(&dir)
            .map_err(|e| DomainError::System(format!("failed to create node dir: {e}")))?;

        let tmp_path = dir.join("state.json.tmp");
        let final_path = dir.join("state.json");
        let payload = serde_json::to_vec_pretty(node)
            .map_err(|e| DomainError::System(format!("failed to serialize node state: {e}")))?;

        let mut file = fs::File::create(&tmp_path)
            .map_err(|e| DomainError::System(format!("failed to create temp state file: {e}")))?;
        file.write_all(&payload)
            .map_err(|e| DomainError::System(format!("failed to write temp state file: {e}")))?;
        file.sync_all()
            .map_err(|e| DomainError::System(format!("failed to fsync temp state file: {e}")))?;

        fs::rename(&tmp_path, &final_path)
            .map_err(|e| DomainError::System(format!("failed to rename state file: {e}")))?;
        Ok(())
    }

    fn read_all_locked(&self) -> DomainResult<Vec<NodeRecord>> {
        let entries = fs::read_dir(&self.containers_dir)
            .map_err(|e| DomainError::System(format!("failed to read containers dir: {e}")))?;
        let mut nodes = Vec::new();
        for entry in entries {
            let entry =
                entry.map_err(|e| DomainError::System(format!("failed to read dir entry: {e}")))?;
            let state_file = entry.path().join("state.json");
            if !state_file.is_file() {
                continue;
            }
            let bytes = fs::read(&state_file)
                .map_err(|e| DomainError::System(format!("failed to read state file: {e}")))?;
            let record: NodeRecord = serde_json::from_slice(&bytes)
                .map_err(|e| DomainError::System(format!("corrupt state file: {e}")))?;
            nodes.push(record);
        }
        nodes.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        Ok(nodes)
    }
}

impl NodeStore for JsonNodeStore {
    fn insert(&self, node: NodeRecord) -> DomainResult<()> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        let existing = self.read_all_locked()?;
        if existing
            .iter()
            .any(|n| n.name == node.name || n.node_id == node.node_id)
        {
            return Err(DomainError::AlreadyExists(format!(
                "node '{}' already exists",
                node.name
            )));
        }
        self.write_atomic(&node)
    }

    fn get(&self, id_or_name: &str) -> DomainResult<NodeRecord> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        let state_path = self.state_path(id_or_name);
        if state_path.is_file() {
            let bytes = fs::read(&state_path)
                .map_err(|e| DomainError::System(format!("failed to read state file: {e}")))?;
            return serde_json::from_slice(&bytes)
                .map_err(|e| DomainError::System(format!("corrupt state file: {e}")));
        }

        self.read_all_locked()?
            .into_iter()
            .find(|n| n.name == id_or_name)
            .ok_or_else(|| DomainError::NotFound(format!("node '{id_or_name}' not found")))
    }

    fn update(&self, node: NodeRecord) -> DomainResult<()> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        if !self.state_path(&node.node_id).is_file() {
            return Err(DomainError::NotFound(format!(
                "node '{}' not found",
                node.node_id
            )));
        }
        self.write_atomic(&node)
    }

    fn remove(&self, node_id: &str) -> DomainResult<()> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        let dir = self.containers_dir.join(node_id);
        if !dir.exists() {
            return Err(DomainError::NotFound(format!("node '{node_id}' not found")));
        }
        fs::remove_dir_all(&dir)
            .map_err(|e| DomainError::System(format!("failed to remove node dir: {e}")))?;
        Ok(())
    }

    fn list(&self) -> DomainResult<Vec<NodeRecord>> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        self.read_all_locked()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::JsonNodeStore;
    use crate::domain::error::DomainError;
    use crate::domain::ports::IdGenerator;
    use crate::domain::ports::{NodeRecord, NodeStatus, NodeStore};
    use crate::sys::id::RandomIdGenerator;

    fn sample_record(id: &str, name: &str) -> NodeRecord {
        NodeRecord {
            node_id: id.into(),
            name: name.into(),
            hostname: name.into(),
            rootfs: PathBuf::from("/tmp/rootfs"),
            image: None,
            overlay_mounted: false,
            limits: Default::default(),
            security: Default::default(),
            command: vec!["/bin/sh".into()],
            env: vec![],
            workdir: PathBuf::from("/"),
            mounts: vec![],
            status: NodeStatus::Created,
            pid: None,
            exit_code: None,
        }
    }

    #[test]
    fn json_store_crud_and_lookup_by_name_or_id() {
        let unique = RandomIdGenerator::new().next_id();
        let root = std::env::temp_dir().join(format!("ruscker-store-test-{unique}"));
        let store = JsonNodeStore::new(&root).unwrap();

        let rec = sample_record("aaa111", "web");
        store.insert(rec.clone()).unwrap();

        // Duplicate rejected
        assert!(matches!(
            store.insert(sample_record("bbb222", "web")),
            Err(DomainError::AlreadyExists(_))
        ));

        // Lookup by ID and by name
        assert_eq!(store.get("aaa111").unwrap(), rec);
        assert_eq!(store.get("web").unwrap(), rec);

        // Update
        let mut updated = rec;
        updated.status = NodeStatus::Running;
        updated.pid = Some(4242);
        store.update(updated.clone()).unwrap();
        assert_eq!(store.get("web").unwrap().pid, Some(4242));

        // List & Remove
        assert_eq!(store.list().unwrap().len(), 1);
        store.remove("aaa111").unwrap();
        assert!(matches!(store.get("aaa111"), Err(DomainError::NotFound(_))));

        let _ = std::fs::remove_dir_all(&root);
    }
}
