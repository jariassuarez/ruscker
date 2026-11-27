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
    BindMount, CreateNodeRequest, CreateNodeResponse, ExecRequest, ExecResponse, ExecStreamInput,
    ExecStreamOutput, InspectNodeRequest, InspectNodeResponse, ListNodesRequest, ListNodesResponse,
    LogChunk, NodeStatus as ProtoNodeStatus, NodeSummary, RemoveNodeRequest, RemoveNodeResponse,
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
        _request: Request<Streaming<ExecStreamInput>>,
    ) -> Result<Response<Self::ExecStreamStream>, Status> {
        Err(Status::unimplemented("exec_stream not yet implemented"))
    }

    async fn stream_logs(
        &self,
        _request: Request<StreamLogsRequest>,
    ) -> Result<Response<Self::StreamLogsStream>, Status> {
        Err(Status::unimplemented("stream_logs not yet implemented"))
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
}
