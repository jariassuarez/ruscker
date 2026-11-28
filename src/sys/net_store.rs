use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::ports::{LinkRecord, LinkStore, NetworkRecord, NetworkStore};

/// Atomic on-disk JSON store for bridge networks (`<root>/networks/<name>.json`).
pub struct JsonNetworkStore {
    dir: PathBuf,
    lock: Mutex<()>,
}

impl JsonNetworkStore {
    pub fn new(root: &Path) -> DomainResult<Self> {
        let dir = root.join("networks");
        fs::create_dir_all(&dir)
            .map_err(|e| DomainError::System(format!("create networks dir: {e}")))?;
        Ok(Self {
            dir,
            lock: Mutex::new(()),
        })
    }

    fn path_for(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.json"))
    }

    fn write_atomic(&self, net: &NetworkRecord) -> DomainResult<()> {
        let tmp = self.dir.join(format!(".{}.json.tmp", net.name));
        let final_path = self.path_for(&net.name);
        let payload = serde_json::to_vec_pretty(net)
            .map_err(|e| DomainError::System(format!("serialize network: {e}")))?;
        let mut f = File::create(&tmp)
            .map_err(|e| DomainError::System(format!("create temp network file: {e}")))?;
        f.write_all(&payload)
            .map_err(|e| DomainError::System(format!("write temp network file: {e}")))?;
        f.sync_all()
            .map_err(|e| DomainError::System(format!("fsync temp network file: {e}")))?;
        fs::rename(&tmp, &final_path)
            .map_err(|e| DomainError::System(format!("commit network file: {e}")))?;
        Ok(())
    }
}

impl NetworkStore for JsonNetworkStore {
    fn insert(&self, network: NetworkRecord) -> DomainResult<()> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        if self.path_for(&network.name).is_file() {
            return Err(DomainError::AlreadyExists(format!(
                "network '{}' already exists",
                network.name
            )));
        }
        self.write_atomic(&network)
    }

    fn get(&self, name: &str) -> DomainResult<NetworkRecord> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        let path = self.path_for(name);
        if !path.is_file() {
            return Err(DomainError::NotFound(format!("network '{name}' not found")));
        }
        let bytes =
            fs::read(&path).map_err(|e| DomainError::System(format!("read network file: {e}")))?;
        serde_json::from_slice(&bytes)
            .map_err(|e| DomainError::System(format!("corrupt network file: {e}")))
    }

    fn update(&self, network: NetworkRecord) -> DomainResult<()> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        if !self.path_for(&network.name).is_file() {
            return Err(DomainError::NotFound(format!(
                "network '{}' not found",
                network.name
            )));
        }
        self.write_atomic(&network)
    }

    fn remove(&self, name: &str) -> DomainResult<()> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        let path = self.path_for(name);
        if !path.is_file() {
            return Err(DomainError::NotFound(format!("network '{name}' not found")));
        }
        fs::remove_file(&path)
            .map_err(|e| DomainError::System(format!("remove network file: {e}")))?;
        Ok(())
    }

    fn list(&self) -> DomainResult<Vec<NetworkRecord>> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        let entries = fs::read_dir(&self.dir)
            .map_err(|e| DomainError::System(format!("read networks dir: {e}")))?;
        let mut nets = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(|e| DomainError::System(format!("read network entry: {e}")))?
                .path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let bytes = fs::read(&path)
                .map_err(|e| DomainError::System(format!("read network file: {e}")))?;
            let rec: NetworkRecord = serde_json::from_slice(&bytes)
                .map_err(|e| DomainError::System(format!("corrupt network file: {e}")))?;
            nets.push(rec);
        }
        nets.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(nets)
    }
}

/// Atomic on-disk JSON store for active links (`<root>/links/<link_id>.json`).
pub struct JsonLinkStore {
    dir: PathBuf,
    lock: Mutex<()>,
}

impl JsonLinkStore {
    pub fn new(root: &Path) -> DomainResult<Self> {
        let dir = root.join("links");
        fs::create_dir_all(&dir)
            .map_err(|e| DomainError::System(format!("create links dir: {e}")))?;
        Ok(Self {
            dir,
            lock: Mutex::new(()),
        })
    }

    fn path_for(&self, link_id: &str) -> PathBuf {
        self.dir.join(format!("{link_id}.json"))
    }

    fn write_atomic(&self, link: &LinkRecord) -> DomainResult<()> {
        let tmp = self.dir.join(format!(".{}.json.tmp", link.link_id));
        let final_path = self.path_for(&link.link_id);
        let payload = serde_json::to_vec_pretty(link)
            .map_err(|e| DomainError::System(format!("serialize link: {e}")))?;
        let mut f = File::create(&tmp)
            .map_err(|e| DomainError::System(format!("create temp link file: {e}")))?;
        f.write_all(&payload)
            .map_err(|e| DomainError::System(format!("write temp link file: {e}")))?;
        f.sync_all()
            .map_err(|e| DomainError::System(format!("fsync temp link file: {e}")))?;
        fs::rename(&tmp, &final_path)
            .map_err(|e| DomainError::System(format!("commit link file: {e}")))?;
        Ok(())
    }
}

impl LinkStore for JsonLinkStore {
    fn insert(&self, link: LinkRecord) -> DomainResult<()> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        self.write_atomic(&link)
    }

    fn get(&self, link_id: &str) -> DomainResult<LinkRecord> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        let path = self.path_for(link_id);
        if !path.is_file() {
            return Err(DomainError::NotFound(format!("link '{link_id}' not found")));
        }
        let bytes =
            fs::read(&path).map_err(|e| DomainError::System(format!("read link file: {e}")))?;
        serde_json::from_slice(&bytes)
            .map_err(|e| DomainError::System(format!("corrupt link file: {e}")))
    }

    fn update(&self, link: LinkRecord) -> DomainResult<()> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        if !self.path_for(&link.link_id).is_file() {
            return Err(DomainError::NotFound(format!(
                "link '{}' not found",
                link.link_id
            )));
        }
        self.write_atomic(&link)
    }

    fn remove(&self, link_id: &str) -> DomainResult<()> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        let path = self.path_for(link_id);
        if !path.is_file() {
            return Err(DomainError::NotFound(format!("link '{link_id}' not found")));
        }
        fs::remove_file(&path)
            .map_err(|e| DomainError::System(format!("remove link file: {e}")))?;
        Ok(())
    }

    fn list(&self) -> DomainResult<Vec<LinkRecord>> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        let entries = fs::read_dir(&self.dir)
            .map_err(|e| DomainError::System(format!("read links dir: {e}")))?;
        let mut links = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(|e| DomainError::System(format!("read link entry: {e}")))?
                .path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let bytes =
                fs::read(&path).map_err(|e| DomainError::System(format!("read link file: {e}")))?;
            let rec: LinkRecord = serde_json::from_slice(&bytes)
                .map_err(|e| DomainError::System(format!("corrupt link file: {e}")))?;
            links.push(rec);
        }
        links.sort_by(|a, b| a.link_id.cmp(&b.link_id));
        Ok(links)
    }
}
