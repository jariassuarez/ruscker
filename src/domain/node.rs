use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::ports::{
    BindMountSpec, ExecOutput, IdGenerator, NodeRecord, NodeStatus, NodeStore, RuntimeOps,
    SpawnSpec,
};

const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;
const MAX_NAME_LEN: usize = 64;

/// Input specification for creating a new node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateNodeSpec {
    pub name: String,
    pub hostname: Option<String>,
    pub rootfs: PathBuf,
    pub command: Vec<String>,
    pub env: Vec<String>,
    pub workdir: Option<PathBuf>,
    pub mounts: Vec<BindMountSpec>,
}

/// Pure domain orchestration service for node lifecycle & command execution.
pub struct NodeManager<R, S, I> {
    runtime: Arc<R>,
    store: Arc<S>,
    id_gen: Arc<I>,
}

impl<R, S, I> NodeManager<R, S, I>
where
    R: RuntimeOps,
    S: NodeStore,
    I: IdGenerator,
{
    pub fn new(runtime: Arc<R>, store: Arc<S>, id_gen: Arc<I>) -> Self {
        Self {
            runtime,
            store,
            id_gen,
        }
    }

    pub fn create_node(&self, spec: CreateNodeSpec) -> DomainResult<NodeRecord> {
        validate_name(&spec.name, "node name")?;

        let hostname = match spec.hostname {
            Some(ref h) if !h.is_empty() => {
                validate_hostname(h)?;
                h.clone()
            }
            _ => spec.name.clone(),
        };

        if spec.rootfs.as_os_str().is_empty() {
            return Err(DomainError::InvalidConfig(
                "rootfs path must not be empty".into(),
            ));
        }

        validate_command(&spec.command)?;
        validate_env_list(&spec.env)?;

        let workdir = match spec.workdir {
            Some(ref w) if !w.as_os_str().is_empty() => {
                validate_container_path(w, "workdir")?;
                w.clone()
            }
            _ => PathBuf::from("/"),
        };

        for mount in &spec.mounts {
            if mount.source.as_os_str().is_empty() {
                return Err(DomainError::InvalidConfig(
                    "bind mount source must not be empty".into(),
                ));
            }
            validate_container_path(&mount.target, "bind mount target")?;
        }

        let record = NodeRecord {
            node_id: self.id_gen.next_id(),
            name: spec.name,
            hostname,
            rootfs: spec.rootfs,
            command: spec.command,
            env: spec.env,
            workdir,
            mounts: spec.mounts,
            status: NodeStatus::Created,
            pid: None,
            exit_code: None,
        };

        self.store.insert(record.clone())?;
        Ok(record)
    }

    pub fn start_node(&self, id_or_name: &str) -> DomainResult<NodeRecord> {
        let mut node = self.refresh_liveness(self.store.get(id_or_name)?)?;
        if node.status == NodeStatus::Running {
            return Err(DomainError::InvalidState(format!(
                "node '{}' is already running",
                node.name
            )));
        }

        let spawn_spec = SpawnSpec {
            node_id: node.node_id.clone(),
            hostname: node.hostname.clone(),
            rootfs: node.rootfs.clone(),
            command: node.command.clone(),
            env: node.env.clone(),
            workdir: node.workdir.clone(),
            mounts: node.mounts.clone(),
        };

        match self.runtime.spawn_node(&spawn_spec) {
            Ok(pid) => {
                node.status = NodeStatus::Running;
                node.pid = Some(pid);
                node.exit_code = None;
                self.store.update(node.clone())?;
                Ok(node)
            }
            Err(err) => {
                node.status = NodeStatus::Failed;
                node.pid = None;
                let _ = self.store.update(node);
                Err(err)
            }
        }
    }

    pub fn stop_node(&self, id_or_name: &str, timeout_seconds: u32) -> DomainResult<NodeRecord> {
        let mut node = self.refresh_liveness(self.store.get(id_or_name)?)?;
        if node.status != NodeStatus::Running {
            return Err(DomainError::InvalidState(format!(
                "node '{}' is not running",
                node.name
            )));
        }

        let pid = node.pid.ok_or_else(|| {
            DomainError::InvalidState(format!("running node '{}' has no pid", node.name))
        })?;

        self.runtime.signal_node(pid, SIGTERM)?;

        let deadline = Instant::now() + Duration::from_secs(u64::from(timeout_seconds));
        while self.runtime.is_process_alive(pid) {
            if Instant::now() >= deadline {
                let _ = self.runtime.signal_node(pid, SIGKILL);
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        node.status = NodeStatus::Stopped;
        node.pid = None;
        self.store.update(node.clone())?;
        Ok(node)
    }

    pub fn remove_node(&self, id_or_name: &str, force: bool) -> DomainResult<String> {
        let node = self.refresh_liveness(self.store.get(id_or_name)?)?;
        if node.status == NodeStatus::Running {
            if !force {
                return Err(DomainError::InvalidState(format!(
                    "cannot remove running node '{}' without force",
                    node.name
                )));
            }
            self.stop_node(&node.node_id, 5)?;
        }

        self.store.remove(&node.node_id)?;
        Ok(node.node_id)
    }

    pub fn list_nodes(&self, include_stopped: bool) -> DomainResult<Vec<NodeRecord>> {
        let nodes = self.store.list()?;
        let mut result = Vec::with_capacity(nodes.len());
        for node in nodes {
            let refreshed = self.refresh_liveness(node)?;
            if include_stopped || refreshed.status == NodeStatus::Running {
                result.push(refreshed);
            }
        }
        Ok(result)
    }

    pub fn inspect_node(&self, id_or_name: &str) -> DomainResult<NodeRecord> {
        let node = self.store.get(id_or_name)?;
        self.refresh_liveness(node)
    }

    pub fn exec(
        &self,
        id_or_name: &str,
        command: Vec<String>,
        env: Vec<String>,
        workdir: Option<String>,
    ) -> DomainResult<ExecOutput> {
        validate_command(&command)?;
        validate_env_list(&env)?;

        let target_workdir = match workdir {
            Some(ref w) if !w.is_empty() => {
                validate_container_path(Path::new(w), "workdir")?;
                w.clone()
            }
            _ => "/".to_string(),
        };

        let node = self.refresh_liveness(self.store.get(id_or_name)?)?;
        if node.status != NodeStatus::Running {
            return Err(DomainError::InvalidState(format!(
                "cannot exec in non-running node '{}'",
                node.name
            )));
        }

        let pid = node.pid.ok_or_else(|| {
            DomainError::InvalidState(format!("running node '{}' has no pid", node.name))
        })?;

        self.runtime
            .exec_in_node(pid, &command, &env, &target_workdir)
    }

    fn refresh_liveness(&self, mut node: NodeRecord) -> DomainResult<NodeRecord> {
        if node.status == NodeStatus::Running {
            let alive = node
                .pid
                .map(|p| self.runtime.is_process_alive(p))
                .unwrap_or(false);
            if !alive {
                node.status = NodeStatus::Stopped;
                node.pid = None;
                self.store.update(node.clone())?;
            }
        }
        Ok(node)
    }
}

fn validate_name(value: &str, label: &str) -> DomainResult<()> {
    if value.is_empty() || value.len() > MAX_NAME_LEN {
        return Err(DomainError::InvalidConfig(format!(
            "{label} must be 1..={MAX_NAME_LEN} characters"
        )));
    }
    let mut chars = value.chars();
    let first_ok = chars
        .next()
        .map(|c| c.is_ascii_alphanumeric())
        .unwrap_or(false);
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if !first_ok || !rest_ok {
        return Err(DomainError::InvalidConfig(format!(
            "{label} '{value}' contains invalid characters"
        )));
    }
    Ok(())
}

fn validate_hostname(value: &str) -> DomainResult<()> {
    if value.is_empty() || value.len() > MAX_NAME_LEN {
        return Err(DomainError::InvalidConfig(format!(
            "hostname must be 1..={MAX_NAME_LEN} characters"
        )));
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
    {
        return Err(DomainError::InvalidConfig(format!(
            "hostname '{value}' contains invalid characters"
        )));
    }
    Ok(())
}

fn validate_command(command: &[String]) -> DomainResult<()> {
    if command.is_empty() || command[0].is_empty() {
        return Err(DomainError::InvalidConfig(
            "command must not be empty".into(),
        ));
    }
    Ok(())
}

fn validate_env_list(env: &[String]) -> DomainResult<()> {
    for entry in env {
        match entry.split_once('=') {
            Some((key, _)) if !key.is_empty() => {}
            _ => {
                return Err(DomainError::InvalidConfig(format!(
                    "invalid env entry '{entry}': expected KEY=VALUE"
                )));
            }
        }
    }
    Ok(())
}

fn validate_container_path(path: &Path, label: &str) -> DomainResult<()> {
    if !path.is_absolute() {
        return Err(DomainError::InvalidConfig(format!(
            "{label} '{}' must be an absolute path",
            path.display()
        )));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(DomainError::InvalidConfig(format!(
            "{label} '{}' must not contain '..'",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;

    use crate::domain::error::{DomainError, DomainResult};
    use crate::domain::ports::{
        ExecOutput, IdGenerator, NodeRecord, NodeStore, RuntimeOps, SpawnSpec,
    };

    pub struct SeqIdGen(AtomicU64);

    impl SeqIdGen {
        pub fn new() -> Self {
            Self(AtomicU64::new(1))
        }
    }

    impl IdGenerator for SeqIdGen {
        fn next_id(&self) -> String {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            format!("node-{n:08}")
        }
    }

    #[derive(Default)]
    pub struct InMemoryStore {
        nodes: Mutex<HashMap<String, NodeRecord>>,
    }

    impl NodeStore for InMemoryStore {
        fn insert(&self, node: NodeRecord) -> DomainResult<()> {
            let mut map = self
                .nodes
                .lock()
                .map_err(|e| DomainError::System(e.to_string()))?;
            if map.values().any(|n| n.name == node.name) {
                return Err(DomainError::AlreadyExists(format!(
                    "node name '{}' already exists",
                    node.name
                )));
            }
            map.insert(node.node_id.clone(), node);
            Ok(())
        }

        fn get(&self, id_or_name: &str) -> DomainResult<NodeRecord> {
            let map = self
                .nodes
                .lock()
                .map_err(|e| DomainError::System(e.to_string()))?;
            map.get(id_or_name)
                .or_else(|| map.values().find(|n| n.name == id_or_name))
                .cloned()
                .ok_or_else(|| DomainError::NotFound(format!("node '{id_or_name}' not found")))
        }

        fn update(&self, node: NodeRecord) -> DomainResult<()> {
            let mut map = self
                .nodes
                .lock()
                .map_err(|e| DomainError::System(e.to_string()))?;
            if !map.contains_key(&node.node_id) {
                return Err(DomainError::NotFound(format!(
                    "node '{}' not found",
                    node.node_id
                )));
            }
            map.insert(node.node_id.clone(), node);
            Ok(())
        }

        fn remove(&self, node_id: &str) -> DomainResult<()> {
            let mut map = self
                .nodes
                .lock()
                .map_err(|e| DomainError::System(e.to_string()))?;
            map.remove(node_id)
                .map(|_| ())
                .ok_or_else(|| DomainError::NotFound(format!("node '{node_id}' not found")))
        }

        fn list(&self) -> DomainResult<Vec<NodeRecord>> {
            let map = self
                .nodes
                .lock()
                .map_err(|e| DomainError::System(e.to_string()))?;
            let mut items: Vec<_> = map.values().cloned().collect();
            items.sort_by(|a, b| a.node_id.cmp(&b.node_id));
            Ok(items)
        }
    }

    pub struct FakeRuntime {
        pub next_pid: AtomicU64,
        pub fail_spawn: Mutex<bool>,
        pub alive_pids: Mutex<Vec<i32>>,
        pub signaled: Mutex<Vec<(i32, i32)>>,
        pub exec_response: Mutex<ExecOutput>,
    }

    impl FakeRuntime {
        pub fn new() -> Self {
            Self {
                next_pid: AtomicU64::new(1000),
                fail_spawn: Mutex::new(false),
                alive_pids: Mutex::new(Vec::new()),
                signaled: Mutex::new(Vec::new()),
                exec_response: Mutex::new(ExecOutput {
                    exit_code: 0,
                    stdout: b"ok\n".to_vec(),
                    stderr: Vec::new(),
                }),
            }
        }

        pub fn mark_dead(&self, pid: i32) {
            if let Ok(mut pids) = self.alive_pids.lock() {
                pids.retain(|p| *p != pid);
            }
        }
    }

    impl RuntimeOps for FakeRuntime {
        fn spawn_node(&self, _spec: &SpawnSpec) -> DomainResult<i32> {
            if *self.fail_spawn.lock().unwrap() {
                return Err(DomainError::System("spawn failed".into()));
            }
            let pid = self.next_pid.fetch_add(1, Ordering::SeqCst) as i32;
            self.alive_pids.lock().unwrap().push(pid);
            Ok(pid)
        }

        fn exec_in_node(
            &self,
            _pid: i32,
            _command: &[String],
            _env: &[String],
            _workdir: &str,
        ) -> DomainResult<ExecOutput> {
            Ok(self.exec_response.lock().unwrap().clone())
        }

        fn signal_node(&self, pid: i32, signal: i32) -> DomainResult<()> {
            self.signaled.lock().unwrap().push((pid, signal));
            self.mark_dead(pid);
            Ok(())
        }

        fn is_process_alive(&self, pid: i32) -> bool {
            self.alive_pids.lock().unwrap().contains(&pid)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::test_support::{FakeRuntime, InMemoryStore, SeqIdGen};
    use super::{CreateNodeSpec, NodeManager};
    use crate::domain::error::DomainError;
    use crate::domain::ports::{BindMountSpec, NodeStatus};

    fn make_manager() -> (
        NodeManager<FakeRuntime, InMemoryStore, SeqIdGen>,
        Arc<FakeRuntime>,
    ) {
        let rt = Arc::new(FakeRuntime::new());
        let store = Arc::new(InMemoryStore::default());
        let ids = Arc::new(SeqIdGen::new());
        (NodeManager::new(rt.clone(), store, ids), rt)
    }

    fn valid_spec(name: &str) -> CreateNodeSpec {
        CreateNodeSpec {
            name: name.into(),
            hostname: None,
            rootfs: PathBuf::from("/tmp/rootfs"),
            command: vec!["/bin/sh".into()],
            env: vec!["FOO=bar".into()],
            workdir: None,
            mounts: vec![],
        }
    }

    #[test]
    fn create_node_sets_defaults_and_persists_created_status() {
        let (mgr, _) = make_manager();
        let node = mgr.create_node(valid_spec("alpha")).unwrap();

        assert_eq!(node.node_id, "node-00000001");
        assert_eq!(node.name, "alpha");
        assert_eq!(node.hostname, "alpha");
        assert_eq!(node.workdir, PathBuf::from("/"));
        assert_eq!(node.status, NodeStatus::Created);
        assert_eq!(node.pid, None);
    }

    #[test]
    fn create_node_rejects_invalid_inputs() {
        let (mgr, _) = make_manager();

        // Empty name
        let mut s = valid_spec("");
        assert!(matches!(
            mgr.create_node(s),
            Err(DomainError::InvalidConfig(_))
        ));

        // Empty command
        s = valid_spec("n1");
        s.command.clear();
        assert!(matches!(
            mgr.create_node(s),
            Err(DomainError::InvalidConfig(_))
        ));

        // Invalid env entry (missing '=')
        s = valid_spec("n2");
        s.env = vec!["NO_EQUALS".into()];
        assert!(matches!(
            mgr.create_node(s),
            Err(DomainError::InvalidConfig(_))
        ));

        // Path traversal in workdir
        s = valid_spec("n3");
        s.workdir = Some(PathBuf::from("/app/../../etc"));
        assert!(matches!(
            mgr.create_node(s),
            Err(DomainError::InvalidConfig(_))
        ));

        // Path traversal in bind mount target
        s = valid_spec("n4");
        s.mounts = vec![BindMountSpec {
            source: PathBuf::from("/tmp/data"),
            target: PathBuf::from("/mnt/../../etc"),
            read_only: true,
        }];
        assert!(matches!(
            mgr.create_node(s),
            Err(DomainError::InvalidConfig(_))
        ));
    }

    #[test]
    fn create_node_rejects_duplicate_name() {
        let (mgr, _) = make_manager();
        mgr.create_node(valid_spec("dup")).unwrap();
        let err = mgr.create_node(valid_spec("dup")).unwrap_err();
        assert!(matches!(err, DomainError::AlreadyExists(_)));
    }

    #[test]
    fn start_exec_stop_remove_lifecycle() {
        let (mgr, rt) = make_manager();
        let created = mgr.create_node(valid_spec("web")).unwrap();

        // Cannot exec before starting
        assert!(matches!(
            mgr.exec("web", vec!["id".into()], vec![], None),
            Err(DomainError::InvalidState(_))
        ));

        // Start
        let running = mgr.start_node(&created.node_id).unwrap();
        assert_eq!(running.status, NodeStatus::Running);
        assert_eq!(running.pid, Some(1000));

        // Exec succeeds while running
        let out = mgr
            .exec("web", vec!["hostname".into()], vec![], None)
            .unwrap();
        assert_eq!(out.exit_code, 0);
        assert_eq!(out.stdout, b"ok\n");

        // Cannot remove running node without force
        assert!(matches!(
            mgr.remove_node("web", false),
            Err(DomainError::InvalidState(_))
        ));

        // Stop
        let stopped = mgr.stop_node("web", 5).unwrap();
        assert_eq!(stopped.status, NodeStatus::Stopped);
        assert_eq!(stopped.pid, None);
        assert_eq!(rt.signaled.lock().unwrap().len(), 1);

        // Remove succeeds once stopped
        let removed_id = mgr.remove_node("web", false).unwrap();
        assert_eq!(removed_id, created.node_id);
        assert!(matches!(
            mgr.inspect_node("web"),
            Err(DomainError::NotFound(_))
        ));
    }

    #[test]
    fn start_failure_marks_node_failed() {
        let (mgr, rt) = make_manager();
        mgr.create_node(valid_spec("broken")).unwrap();
        *rt.fail_spawn.lock().unwrap() = true;

        assert!(matches!(
            mgr.start_node("broken"),
            Err(DomainError::System(_))
        ));
        let inspected = mgr.inspect_node("broken").unwrap();
        assert_eq!(inspected.status, NodeStatus::Failed);
    }

    #[test]
    fn list_nodes_refreshes_liveness_and_filters_stopped() {
        let (mgr, rt) = make_manager();
        mgr.create_node(valid_spec("a")).unwrap();
        mgr.create_node(valid_spec("b")).unwrap();
        let a = mgr.start_node("a").unwrap();
        mgr.start_node("b").unwrap();

        // Simulate process `a` exiting on its own
        rt.mark_dead(a.pid.unwrap());

        let running_only = mgr.list_nodes(false).unwrap();
        assert_eq!(running_only.len(), 1);
        assert_eq!(running_only[0].name, "b");

        let all = mgr.list_nodes(true).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].status, NodeStatus::Stopped);
        assert_eq!(all[1].status, NodeStatus::Running);
    }

    #[test]
    fn force_remove_stops_running_node() {
        let (mgr, _) = make_manager();
        mgr.create_node(valid_spec("ephemeral")).unwrap();
        mgr.start_node("ephemeral").unwrap();

        let id = mgr.remove_node("ephemeral", true).unwrap();
        assert_eq!(id, "node-00000001");
        assert!(matches!(
            mgr.inspect_node("ephemeral"),
            Err(DomainError::NotFound(_))
        ));
    }
}
