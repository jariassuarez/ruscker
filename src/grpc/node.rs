use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use futures_util::Stream;
use tonic::{Request, Response, Status, Streaming};

use crate::domain::cgroup::{ResourceLimits as DomainResourceLimits, DEFAULT_CPU_PERIOD_US};
use crate::domain::node::{CreateNodeSpec, NodeManager};
use crate::domain::ports::{
    BindMountSpec, IdGenerator, NodeRecord, NodeStatus as DomainNodeStatus, NodeStore, RuntimeOps,
};
use crate::grpc::map_domain_error;
use crate::proto::v1::node_service_server::NodeService;
use crate::proto::v1::{
    BatchCreateNodesRequest, BatchCreateNodesResponse, BatchExecRequest, BatchExecResponse,
    BatchExecResult, BatchNodeActionResult, BatchNodeResult, BatchRemoveNodesRequest,
    BatchRemoveNodesResponse, BatchStopNodesRequest, BatchStopNodesResponse, BindMount,
    CreateNodeRequest, CreateNodeResponse, ExecRequest, ExecResponse, ExecStreamInput,
    ExecStreamOutput, GetNodeStatsRequest, GetNodeStatsResponse, InspectNodeRequest,
    InspectNodeResponse, ListNodesRequest, ListNodesResponse, LogChunk, NodeStats,
    NodeStatus as ProtoNodeStatus, NodeSummary, RemoveNodeRequest, RemoveNodeResponse,
    ResourceLimits as ProtoResourceLimits, StartNodeRequest, StartNodeResponse, StopNodeRequest,
    StopNodeResponse, StreamLogsRequest,
};

pub struct NodeGrpcService<R, S, I> {
    manager: Arc<NodeManager<R, S, I>>,
}

impl<R, S, I> NodeGrpcService<R, S, I> {
    pub fn new(manager: Arc<NodeManager<R, S, I>>) -> Self {
        Self { manager }
    }
}

#[tonic::async_trait]
impl<R, S, I> NodeService for NodeGrpcService<R, S, I>
where
    R: RuntimeOps + 'static,
    S: NodeStore + 'static,
    I: IdGenerator + 'static,
{
    type ExecStreamStream =
        Pin<Box<dyn Stream<Item = Result<ExecStreamOutput, Status>> + Send + 'static>>;
    type StreamLogsStream = Pin<Box<dyn Stream<Item = Result<LogChunk, Status>> + Send + 'static>>;

    async fn create_node(
        &self,
        request: Request<CreateNodeRequest>,
    ) -> Result<Response<CreateNodeResponse>, Status> {
        let req = request.into_inner();
        let limits = req
            .limits
            .map(|l| DomainResourceLimits {
                memory_bytes: (l.memory_bytes > 0).then_some(l.memory_bytes),
                cpu_quota_us: (l.cpu_quota_us > 0).then_some(l.cpu_quota_us),
                cpu_period_us: if l.cpu_period_us > 0 {
                    l.cpu_period_us
                } else {
                    DEFAULT_CPU_PERIOD_US
                },
                pids_limit: (l.pids_limit > 0).then_some(l.pids_limit),
            })
            .unwrap_or_default();

        let spec = CreateNodeSpec {
            name: req.name,
            hostname: (!req.hostname.is_empty()).then_some(req.hostname),
            rootfs: PathBuf::from(req.rootfs),
            image: (!req.image.is_empty()).then_some(req.image),
            command: req.command,
            env: req.env,
            workdir: (!req.workdir.is_empty()).then(|| PathBuf::from(req.workdir)),
            mounts: req
                .mounts
                .into_iter()
                .map(|m| BindMountSpec {
                    source: PathBuf::from(m.source),
                    target: PathBuf::from(m.target),
                    read_only: m.read_only,
                })
                .collect(),
            limits,
        };

        let mgr = Arc::clone(&self.manager);
        let record = tokio::task::spawn_blocking(move || mgr.create_node(spec))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(CreateNodeResponse {
            node_id: record.node_id,
        }))
    }

    async fn start_node(
        &self,
        request: Request<StartNodeRequest>,
    ) -> Result<Response<StartNodeResponse>, Status> {
        let node_id = request.into_inner().node_id;
        let mgr = Arc::clone(&self.manager);
        let record = tokio::task::spawn_blocking(move || mgr.start_node(&node_id))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(StartNodeResponse {
            node_id: record.node_id,
            pid: record.pid.unwrap_or(0),
        }))
    }

    async fn stop_node(
        &self,
        request: Request<StopNodeRequest>,
    ) -> Result<Response<StopNodeResponse>, Status> {
        let req = request.into_inner();
        let timeout = if req.timeout_seconds == 0 {
            10
        } else {
            req.timeout_seconds
        };
        let mgr = Arc::clone(&self.manager);
        let record = tokio::task::spawn_blocking(move || mgr.stop_node(&req.node_id, timeout))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(StopNodeResponse {
            node_id: record.node_id,
        }))
    }

    async fn remove_node(
        &self,
        request: Request<RemoveNodeRequest>,
    ) -> Result<Response<RemoveNodeResponse>, Status> {
        let req = request.into_inner();
        let mgr = Arc::clone(&self.manager);
        let node_id = tokio::task::spawn_blocking(move || mgr.remove_node(&req.node_id, req.force))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(RemoveNodeResponse { node_id }))
    }

    async fn list_nodes(
        &self,
        request: Request<ListNodesRequest>,
    ) -> Result<Response<ListNodesResponse>, Status> {
        let include_stopped = request.into_inner().include_stopped;
        let mgr = Arc::clone(&self.manager);
        let records = tokio::task::spawn_blocking(move || mgr.list_nodes(include_stopped))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(ListNodesResponse {
            nodes: records.iter().map(to_proto_summary).collect(),
        }))
    }

    async fn inspect_node(
        &self,
        request: Request<InspectNodeRequest>,
    ) -> Result<Response<InspectNodeResponse>, Status> {
        let node_id = request.into_inner().node_id;
        let mgr = Arc::clone(&self.manager);
        let record = tokio::task::spawn_blocking(move || mgr.inspect_node(&node_id))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(InspectNodeResponse {
            summary: Some(to_proto_summary(&record)),
            rootfs: record.rootfs.to_string_lossy().into_owned(),
            command: record.command,
            env: record.env,
            workdir: record.workdir.to_string_lossy().into_owned(),
            mounts: record
                .mounts
                .into_iter()
                .map(|m| BindMount {
                    source: m.source.to_string_lossy().into_owned(),
                    target: m.target.to_string_lossy().into_owned(),
                    read_only: m.read_only,
                })
                .collect(),
            exit_code: record.exit_code.unwrap_or(0),
            limits: Some(ProtoResourceLimits {
                memory_bytes: record.limits.memory_bytes.unwrap_or(0),
                cpu_quota_us: record.limits.cpu_quota_us.unwrap_or(0),
                cpu_period_us: record.limits.cpu_period_us,
                pids_limit: record.limits.pids_limit.unwrap_or(0),
            }),
        }))
    }

    async fn exec(&self, request: Request<ExecRequest>) -> Result<Response<ExecResponse>, Status> {
        let req = request.into_inner();
        let workdir = (!req.workdir.is_empty()).then_some(req.workdir);
        let mgr = Arc::clone(&self.manager);
        let output = tokio::task::spawn_blocking(move || {
            mgr.exec(&req.node_id, req.command, req.env, workdir)
        })
        .await
        .map_err(|e| Status::internal(e.to_string()))?
        .map_err(map_domain_error)?;

        Ok(Response::new(ExecResponse {
            exit_code: output.exit_code,
            stdout: output.stdout,
            stderr: output.stderr,
        }))
    }

    async fn exec_stream(
        &self,
        request: Request<Streaming<ExecStreamInput>>,
    ) -> Result<Response<Self::ExecStreamStream>, Status> {
        use futures_util::StreamExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::process::Command;
        use tokio::sync::mpsc;
        use tokio_stream::wrappers::ReceiverStream;

        use crate::proto::v1::{exec_stream_input, exec_stream_output};
        use crate::sys::runtime::ExecSpec;

        let mut in_stream = request.into_inner();
        let first = in_stream
            .next()
            .await
            .ok_or_else(|| Status::invalid_argument("missing ExecStart message"))??;
        let start = match first.payload {
            Some(exec_stream_input::Payload::Start(s)) => s,
            _ => {
                return Err(Status::invalid_argument(
                    "first ExecStream message must be ExecStart",
                ))
            }
        };

        if start.command.is_empty() {
            return Err(Status::invalid_argument("exec command must not be empty"));
        }

        let mgr = Arc::clone(&self.manager);
        let node_id = start.node_id.clone();
        let node = tokio::task::spawn_blocking(move || mgr.inspect_node(&node_id))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        if node.status != DomainNodeStatus::Running {
            return Err(Status::failed_precondition(format!(
                "cannot exec in non-running node '{}'",
                node.name
            )));
        }
        let target_pid = node
            .pid
            .ok_or_else(|| Status::failed_precondition("running node has no pid"))?;

        let init_bin = std::env::var("RUSCKER_INIT_BIN")
            .map(PathBuf::from)
            .or_else(|_| {
                std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.join("ruscker-init")))
                    .ok_or(())
            })
            .map_err(|_| Status::internal("failed to locate ruscker-init"))?;

        let exec_spec = ExecSpec {
            target_pid,
            command: start.command,
            env: start.env,
            workdir: if start.workdir.is_empty() {
                "/".into()
            } else {
                start.workdir
            },
        };
        let payload =
            serde_json::to_string(&exec_spec).map_err(|e| Status::internal(e.to_string()))?;

        let mut child = Command::new(init_bin)
            .arg("exec")
            .env("RUSCKER_EXEC_SPEC", payload)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| Status::internal(format!("spawn ruscker-init exec: {e}")))?;

        let mut child_stdin = child.stdin.take();
        let mut child_stdout = child.stdout.take();
        let mut child_stderr = child.stderr.take();

        let (tx, rx) = mpsc::channel::<Result<ExecStreamOutput, Status>>(64);

        // Relay client stdin -> child stdin.
        tokio::spawn(async move {
            if let Some(mut stdin) = child_stdin.take() {
                while let Some(Ok(msg)) = in_stream.next().await {
                    if let Some(exec_stream_input::Payload::Stdin(data)) = msg.payload {
                        if stdin.write_all(&data).await.is_err() {
                            break;
                        }
                    }
                }
                let _ = stdin.shutdown().await;
            }
        });

        // Relay child stdout -> gRPC stream.
        let tx_out = tx.clone();
        let out_handle = tokio::spawn(async move {
            if let Some(mut stdout) = child_stdout.take() {
                let mut buf = [0u8; 4096];
                while let Ok(n) = stdout.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let msg = ExecStreamOutput {
                        payload: Some(exec_stream_output::Payload::Stdout(buf[..n].to_vec())),
                    };
                    if tx_out.send(Ok(msg)).await.is_err() {
                        break;
                    }
                }
            }
        });

        // Relay child stderr -> gRPC stream.
        let tx_err = tx.clone();
        let err_handle = tokio::spawn(async move {
            if let Some(mut stderr) = child_stderr.take() {
                let mut buf = [0u8; 4096];
                while let Ok(n) = stderr.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let msg = ExecStreamOutput {
                        payload: Some(exec_stream_output::Payload::Stderr(buf[..n].to_vec())),
                    };
                    if tx_err.send(Ok(msg)).await.is_err() {
                        break;
                    }
                }
            }
        });

        // Wait for process exit and send final exit code after stdout/stderr drain.
        tokio::spawn(async move {
            let _ = out_handle.await;
            let _ = err_handle.await;
            let code = child.wait().await.ok().and_then(|s| s.code()).unwrap_or(1);
            let _ = tx
                .send(Ok(ExecStreamOutput {
                    payload: Some(exec_stream_output::Payload::ExitCode(code)),
                }))
                .await;
        });

        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn stream_logs(
        &self,
        request: Request<StreamLogsRequest>,
    ) -> Result<Response<Self::StreamLogsStream>, Status> {
        use std::io::{Read, Seek, SeekFrom};
        use tokio::sync::mpsc;
        use tokio_stream::wrappers::ReceiverStream;

        let req = request.into_inner();
        let mgr = Arc::clone(&self.manager);
        let node_key = req.node_id.clone();
        let node = tokio::task::spawn_blocking(move || mgr.inspect_node(&node_key))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        let log_dir = self
            .manager
            .log_dir_for(&node.node_id)
            .ok_or_else(|| Status::failed_precondition("log storage not configured"))?;

        let (tx, rx) = mpsc::channel::<Result<LogChunk, Status>>(64);
        let mgr_poll = Arc::clone(&self.manager);
        let node_id = node.node_id.clone();
        let follow = req.follow;

        tokio::spawn(async move {
            let mut out_off: u64 = 0;
            let mut err_off: u64 = 0;

            let read_new = |path: PathBuf, offset: &mut u64| -> Vec<u8> {
                let Ok(mut f) = std::fs::File::open(path) else {
                    return Vec::new();
                };
                if f.seek(SeekFrom::Start(*offset)).is_err() {
                    return Vec::new();
                }
                let mut buf = Vec::new();
                if let Ok(n) = f.read_to_end(&mut buf) {
                    *offset += n as u64;
                }
                buf
            };

            loop {
                let out_bytes = read_new(log_dir.join("stdout.log"), &mut out_off);
                if !out_bytes.is_empty()
                    && tx
                        .send(Ok(LogChunk {
                            data: out_bytes,
                            is_stderr: false,
                        }))
                        .await
                        .is_err()
                {
                    break;
                }

                let err_bytes = read_new(log_dir.join("stderr.log"), &mut err_off);
                if !err_bytes.is_empty()
                    && tx
                        .send(Ok(LogChunk {
                            data: err_bytes,
                            is_stderr: true,
                        }))
                        .await
                        .is_err()
                {
                    break;
                }

                if !follow {
                    break;
                }

                let m = Arc::clone(&mgr_poll);
                let id = node_id.clone();
                let still_running = tokio::task::spawn_blocking(move || {
                    m.inspect_node(&id)
                        .map(|n| n.status == DomainNodeStatus::Running)
                        .unwrap_or(false)
                })
                .await
                .unwrap_or(false);

                if !still_running {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        });

        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn batch_create_nodes(
        &self,
        request: Request<BatchCreateNodesRequest>,
    ) -> Result<Response<BatchCreateNodesResponse>, Status> {
        let req = request.into_inner();
        if req.nodes.is_empty() {
            return Err(Status::invalid_argument(
                "batch_create_nodes requires at least one node",
            ));
        }

        let mgr = Arc::clone(&self.manager);
        let auto_start = req.auto_start;
        let nodes = req.nodes;

        let results = tokio::task::spawn_blocking(move || {
            let mut out = Vec::with_capacity(nodes.len());
            for item in nodes {
                let name = item.name.clone();
                let spec = create_node_req_to_spec(item);
                match mgr.create_node(spec) {
                    Ok(rec) => {
                        if auto_start {
                            match mgr.start_node(&rec.node_id) {
                                Ok(started) => out.push(BatchNodeResult {
                                    name,
                                    node_id: started.node_id,
                                    pid: started.pid.unwrap_or(0),
                                    error: String::new(),
                                }),
                                Err(err) => out.push(BatchNodeResult {
                                    name,
                                    node_id: rec.node_id,
                                    pid: 0,
                                    error: err.to_string(),
                                }),
                            }
                        } else {
                            out.push(BatchNodeResult {
                                name,
                                node_id: rec.node_id,
                                pid: 0,
                                error: String::new(),
                            });
                        }
                    }
                    Err(err) => out.push(BatchNodeResult {
                        name,
                        node_id: String::new(),
                        pid: 0,
                        error: err.to_string(),
                    }),
                }
            }
            out
        })
        .await
        .map_err(|e| Status::internal(e.to_string()))?;

        Ok(Response::new(BatchCreateNodesResponse { results }))
    }

    async fn batch_exec(
        &self,
        request: Request<BatchExecRequest>,
    ) -> Result<Response<BatchExecResponse>, Status> {
        let req = request.into_inner();
        if req.node_ids.is_empty() || req.commands.is_empty() {
            return Err(Status::invalid_argument(
                "batch_exec requires at least one node_id and one command",
            ));
        }

        let workdir = (!req.workdir.is_empty()).then_some(req.workdir);
        let env = req.env;
        let mut join_set = tokio::task::JoinSet::new();
        let mut idx = 0usize;

        for node_id in &req.node_ids {
            for cmd in &req.commands {
                let mgr = Arc::clone(&self.manager);
                let nid = node_id.clone();
                let args = cmd.args.clone();
                let env_c = env.clone();
                let wd_c = workdir.clone();
                let order = idx;
                idx += 1;

                join_set.spawn_blocking(move || {
                    let item = match mgr.exec(&nid, args.clone(), env_c, wd_c) {
                        Ok(res) => BatchExecResult {
                            node_id: nid,
                            command: args,
                            exit_code: res.exit_code,
                            stdout: res.stdout,
                            stderr: res.stderr,
                            error: String::new(),
                        },
                        Err(err) => BatchExecResult {
                            node_id: nid,
                            command: args,
                            exit_code: 125,
                            stdout: Vec::new(),
                            stderr: Vec::new(),
                            error: err.to_string(),
                        },
                    };
                    (order, item)
                });
            }
        }

        let mut indexed = Vec::with_capacity(idx);
        while let Some(res) = join_set.join_next().await {
            let pair = res.map_err(|e| Status::internal(e.to_string()))?;
            indexed.push(pair);
        }
        indexed.sort_by_key(|(order, _)| *order);
        let results = indexed.into_iter().map(|(_, item)| item).collect();

        Ok(Response::new(BatchExecResponse { results }))
    }

    async fn batch_stop_nodes(
        &self,
        request: Request<BatchStopNodesRequest>,
    ) -> Result<Response<BatchStopNodesResponse>, Status> {
        let req = request.into_inner();
        if req.node_ids.is_empty() {
            return Err(Status::invalid_argument(
                "batch_stop_nodes requires at least one node_id",
            ));
        }
        let timeout = if req.timeout_seconds == 0 {
            10
        } else {
            req.timeout_seconds
        };
        let mgr = Arc::clone(&self.manager);
        let node_ids = req.node_ids;

        let results = tokio::task::spawn_blocking(move || {
            node_ids
                .into_iter()
                .map(|node_id| match mgr.stop_node(&node_id, timeout) {
                    Ok(rec) => BatchNodeActionResult {
                        node_id: rec.node_id,
                        error: String::new(),
                    },
                    Err(err) => BatchNodeActionResult {
                        node_id,
                        error: err.to_string(),
                    },
                })
                .collect()
        })
        .await
        .map_err(|e| Status::internal(e.to_string()))?;

        Ok(Response::new(BatchStopNodesResponse { results }))
    }

    async fn batch_remove_nodes(
        &self,
        request: Request<BatchRemoveNodesRequest>,
    ) -> Result<Response<BatchRemoveNodesResponse>, Status> {
        let req = request.into_inner();
        if req.node_ids.is_empty() {
            return Err(Status::invalid_argument(
                "batch_remove_nodes requires at least one node_id",
            ));
        }
        let force = req.force;
        let mgr = Arc::clone(&self.manager);
        let node_ids = req.node_ids;

        let results = tokio::task::spawn_blocking(move || {
            node_ids
                .into_iter()
                .map(|node_id| match mgr.remove_node(&node_id, force) {
                    Ok(id) => BatchNodeActionResult {
                        node_id: id,
                        error: String::new(),
                    },
                    Err(err) => BatchNodeActionResult {
                        node_id,
                        error: err.to_string(),
                    },
                })
                .collect()
        })
        .await
        .map_err(|e| Status::internal(e.to_string()))?;

        Ok(Response::new(BatchRemoveNodesResponse { results }))
    }

    async fn get_node_stats(
        &self,
        request: Request<GetNodeStatsRequest>,
    ) -> Result<Response<GetNodeStatsResponse>, Status> {
        let raw_id = request.into_inner().node_id;
        let filter = (!raw_id.is_empty()).then_some(raw_id);
        let mgr = Arc::clone(&self.manager);

        let pairs = tokio::task::spawn_blocking(move || mgr.get_node_stats(filter.as_deref()))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        let stats = pairs
            .into_iter()
            .map(|(node, s)| NodeStats {
                node_id: node.node_id,
                name: node.name,
                memory_current_bytes: s.memory_current_bytes,
                memory_max_bytes: s.memory_max_bytes,
                cpu_usage_usec: s.cpu_usage_usec,
                pids_current: s.pids_current,
                pids_max: s.pids_max,
            })
            .collect();

        Ok(Response::new(GetNodeStatsResponse { stats }))
    }
}

fn create_node_req_to_spec(req: CreateNodeRequest) -> CreateNodeSpec {
    let limits = req
        .limits
        .map(|l| DomainResourceLimits {
            memory_bytes: (l.memory_bytes > 0).then_some(l.memory_bytes),
            cpu_quota_us: (l.cpu_quota_us > 0).then_some(l.cpu_quota_us),
            cpu_period_us: if l.cpu_period_us > 0 {
                l.cpu_period_us
            } else {
                DEFAULT_CPU_PERIOD_US
            },
            pids_limit: (l.pids_limit > 0).then_some(l.pids_limit),
        })
        .unwrap_or_default();

    CreateNodeSpec {
        name: req.name,
        hostname: (!req.hostname.is_empty()).then_some(req.hostname),
        rootfs: PathBuf::from(req.rootfs),
        image: (!req.image.is_empty()).then_some(req.image),
        command: req.command,
        env: req.env,
        workdir: (!req.workdir.is_empty()).then(|| PathBuf::from(req.workdir)),
        mounts: req
            .mounts
            .into_iter()
            .map(|m| BindMountSpec {
                source: PathBuf::from(m.source),
                target: PathBuf::from(m.target),
                read_only: m.read_only,
            })
            .collect(),
        limits,
    }
}

fn to_proto_status(status: DomainNodeStatus) -> i32 {
    match status {
        DomainNodeStatus::Created => ProtoNodeStatus::Created as i32,
        DomainNodeStatus::Running => ProtoNodeStatus::Running as i32,
        DomainNodeStatus::Stopped => ProtoNodeStatus::Stopped as i32,
        DomainNodeStatus::Failed => ProtoNodeStatus::Failed as i32,
    }
}

fn to_proto_summary(record: &NodeRecord) -> NodeSummary {
    NodeSummary {
        node_id: record.node_id.clone(),
        name: record.name.clone(),
        hostname: record.hostname.clone(),
        status: to_proto_status(record.status),
        pid: record.pid.unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tonic::{Code, Request};

    use super::NodeGrpcService;
    use crate::domain::node::test_support::{FakeRuntime, InMemoryStore, SeqIdGen};
    use crate::domain::node::NodeManager;
    use crate::proto::v1::node_service_server::NodeService;
    use crate::proto::v1::{
        CreateNodeRequest, ExecRequest, InspectNodeRequest, ListNodesRequest, NodeStatus,
        RemoveNodeRequest, StartNodeRequest, StopNodeRequest,
    };

    fn make_service() -> NodeGrpcService<FakeRuntime, InMemoryStore, SeqIdGen> {
        let mgr = Arc::new(NodeManager::new(
            Arc::new(FakeRuntime::new()),
            Arc::new(InMemoryStore::default()),
            Arc::new(SeqIdGen::new()),
        ));
        NodeGrpcService::new(mgr)
    }

    #[tokio::test]
    async fn grpc_node_service_full_lifecycle() {
        let svc = make_service();

        let created = svc
            .create_node(Request::new(CreateNodeRequest {
                name: "demo".into(),
                hostname: "demo-host".into(),
                rootfs: "/tmp/rootfs".into(),
                image: String::new(),
                command: vec!["/bin/sh".into()],
                env: vec!["A=1".into()],
                workdir: "/".into(),
                mounts: vec![],
                limits: None,
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(created.node_id, "node-00000001");

        let started = svc
            .start_node(Request::new(StartNodeRequest {
                node_id: created.node_id.clone(),
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(started.pid, 1000);

        let listed = svc
            .list_nodes(Request::new(ListNodesRequest {
                include_stopped: false,
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(listed.nodes.len(), 1);
        assert_eq!(listed.nodes[0].status, NodeStatus::Running as i32);

        let inspected = svc
            .inspect_node(Request::new(InspectNodeRequest {
                node_id: "demo".into(),
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(inspected.rootfs, "/tmp/rootfs");

        let exec_res = svc
            .exec(Request::new(ExecRequest {
                node_id: "demo".into(),
                command: vec!["hostname".into()],
                env: vec![],
                workdir: String::new(),
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(exec_res.exit_code, 0);
        assert_eq!(exec_res.stdout, b"ok\n");

        svc.stop_node(Request::new(StopNodeRequest {
            node_id: "demo".into(),
            timeout_seconds: 5,
        }))
        .await
        .unwrap();

        svc.remove_node(Request::new(RemoveNodeRequest {
            node_id: "demo".into(),
            force: false,
        }))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn grpc_maps_domain_errors_to_expected_status_codes() {
        let svc = make_service();

        let err = svc
            .create_node(Request::new(CreateNodeRequest {
                name: String::new(),
                hostname: String::new(),
                rootfs: "/tmp/rootfs".into(),
                image: String::new(),
                command: vec!["/bin/sh".into()],
                env: vec![],
                workdir: String::new(),
                mounts: vec![],
                limits: None,
            }))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Code::InvalidArgument);

        let not_found = svc
            .inspect_node(Request::new(InspectNodeRequest {
                node_id: "missing".into(),
            }))
            .await
            .unwrap_err();
        assert_eq!(not_found.code(), Code::NotFound);
    }

    #[tokio::test]
    async fn grpc_batch_create_nodes_and_batch_exec() {
        use crate::proto::v1::{BatchCommand, BatchCreateNodesRequest, BatchExecRequest};

        let svc = make_service();
        let created = svc
            .batch_create_nodes(Request::new(BatchCreateNodesRequest {
                auto_start: true,
                nodes: vec![
                    CreateNodeRequest {
                        name: "n1".into(),
                        hostname: String::new(),
                        rootfs: "/tmp/r".into(),
                        image: String::new(),
                        command: vec!["/bin/sleep".into(), "60".into()],
                        env: vec![],
                        workdir: String::new(),
                        mounts: vec![],
                        limits: None,
                    },
                    CreateNodeRequest {
                        name: "n2".into(),
                        hostname: String::new(),
                        rootfs: "/tmp/r".into(),
                        image: String::new(),
                        command: vec!["/bin/sleep".into(), "60".into()],
                        env: vec![],
                        workdir: String::new(),
                        mounts: vec![],
                        limits: None,
                    },
                ],
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(created.results.len(), 2);
        assert!(created
            .results
            .iter()
            .all(|r| r.error.is_empty() && r.pid > 0));

        let exec = svc
            .batch_exec(Request::new(BatchExecRequest {
                node_ids: vec!["n1".into(), "n2".into()],
                commands: vec![
                    BatchCommand {
                        args: vec!["hostname".into()],
                    },
                    BatchCommand {
                        args: vec!["id".into()],
                    },
                ],
                env: vec![],
                workdir: String::new(),
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(exec.results.len(), 4);
        assert_eq!(exec.results[0].node_id, "n1");
        assert_eq!(exec.results[1].node_id, "n1");
        assert_eq!(exec.results[2].node_id, "n2");
        assert_eq!(exec.results[3].node_id, "n2");
        assert!(exec
            .results
            .iter()
            .all(|r| r.exit_code == 0 && r.error.is_empty()));

        use crate::proto::v1::{BatchRemoveNodesRequest, BatchStopNodesRequest};
        let stopped = svc
            .batch_stop_nodes(Request::new(BatchStopNodesRequest {
                node_ids: vec!["n1".into(), "n2".into()],
                timeout_seconds: 1,
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(stopped.results.len(), 2);
        assert!(stopped.results.iter().all(|r| r.error.is_empty()));

        let removed = svc
            .batch_remove_nodes(Request::new(BatchRemoveNodesRequest {
                node_ids: vec!["n1".into(), "n2".into()],
                force: false,
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(removed.results.len(), 2);
        assert!(removed.results.iter().all(|r| r.error.is_empty()));
    }
}
