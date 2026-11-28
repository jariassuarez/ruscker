use std::sync::Arc;

use tonic::{Request, Response, Status};

use crate::domain::link::{
    BatchLinkUpdateItem, CreateP2pLinkSpec, LinkImpairmentUpdate, LinkManager,
};
use crate::domain::netem::NetemSpec;
use crate::domain::ports::{
    IdGenerator, LinkKind as DomainLinkKind, LinkRecord, LinkStore, NetOps, NetworkStore, NodeStore,
};
use crate::grpc::map_domain_error;
use crate::proto::v1::link_service_server::LinkService;
use crate::proto::v1::{
    AttachBridgeRequest, AttachBridgeResponse, BatchCreateLinksRequest, BatchCreateLinksResponse,
    BatchDeleteLinkResult, BatchDeleteLinksRequest, BatchDeleteLinksResponse, BatchLinkResult,
    BatchUpdateLinkResult, BatchUpdateLinksRequest, BatchUpdateLinksResponse, CreateLinkRequest,
    CreateLinkResponse, DeleteLinkRequest, DeleteLinkResponse, LinkImpairment,
    LinkKind as ProtoLinkKind, LinkSummary, ListLinksRequest, ListLinksResponse, UpdateLinkRequest,
    UpdateLinkResponse,
};

pub struct LinkGrpcService<LS, NS, NetS, Net, I> {
    manager: Arc<LinkManager<LS, NS, NetS, Net, I>>,
}

impl<LS, NS, NetS, Net, I> LinkGrpcService<LS, NS, NetS, Net, I> {
    pub fn new(manager: Arc<LinkManager<LS, NS, NetS, Net, I>>) -> Self {
        Self { manager }
    }
}

#[tonic::async_trait]
impl<LS, NS, NetS, Net, I> LinkService for LinkGrpcService<LS, NS, NetS, Net, I>
where
    LS: LinkStore + 'static,
    NS: NodeStore + 'static,
    NetS: NetworkStore + 'static,
    Net: NetOps + 'static,
    I: IdGenerator + 'static,
{
    async fn create_link(
        &self,
        request: Request<CreateLinkRequest>,
    ) -> Result<Response<CreateLinkResponse>, Status> {
        let req = request.into_inner();
        let spec = CreateP2pLinkSpec {
            node_a: req.node_a,
            if_a: req.if_a,
            ip_a: (!req.ip_a.is_empty()).then_some(req.ip_a),
            node_b: req.node_b,
            if_b: req.if_b,
            ip_b: (!req.ip_b.is_empty()).then_some(req.ip_b),
            mtu: (req.mtu > 0).then_some(req.mtu),
        };
        let mgr = Arc::clone(&self.manager);
        let record = tokio::task::spawn_blocking(move || mgr.create_p2p_link(spec))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(CreateLinkResponse {
            link: Some(to_proto_link(record)),
        }))
    }

    async fn attach_bridge(
        &self,
        request: Request<AttachBridgeRequest>,
    ) -> Result<Response<AttachBridgeResponse>, Status> {
        let req = request.into_inner();
        let if_name = (!req.if_name.is_empty()).then_some(req.if_name);
        let mgr = Arc::clone(&self.manager);
        let record = tokio::task::spawn_blocking(move || {
            mgr.attach_bridge(
                &req.node_id,
                &req.network_name,
                if_name.as_deref(),
                &req.ports,
            )
        })
        .await
        .map_err(|e| Status::internal(e.to_string()))?
        .map_err(map_domain_error)?;

        Ok(Response::new(AttachBridgeResponse {
            link: Some(to_proto_link(record)),
        }))
    }

    async fn update_link(
        &self,
        request: Request<UpdateLinkRequest>,
    ) -> Result<Response<UpdateLinkResponse>, Status> {
        let req = request.into_inner();
        let update = LinkImpairmentUpdate::resolve(
            req.impairment.map(from_proto_impairment),
            req.impairment_a.map(from_proto_impairment),
            req.impairment_b.map(from_proto_impairment),
        );
        let mgr = Arc::clone(&self.manager);
        let record = tokio::task::spawn_blocking(move || mgr.update_link(&req.link_id, &update))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(UpdateLinkResponse {
            link: Some(to_proto_link(record)),
        }))
    }

    async fn delete_link(
        &self,
        request: Request<DeleteLinkRequest>,
    ) -> Result<Response<DeleteLinkResponse>, Status> {
        let link_id = request.into_inner().link_id;
        let mgr = Arc::clone(&self.manager);
        let deleted = tokio::task::spawn_blocking(move || mgr.delete_link(&link_id))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(DeleteLinkResponse { link_id: deleted }))
    }

    async fn list_links(
        &self,
        request: Request<ListLinksRequest>,
    ) -> Result<Response<ListLinksResponse>, Status> {
        let filter = request.into_inner().node_id;
        let node_filter = (!filter.is_empty()).then_some(filter);
        let mgr = Arc::clone(&self.manager);
        let records = tokio::task::spawn_blocking(move || mgr.list_links(node_filter.as_deref()))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(ListLinksResponse {
            links: records.into_iter().map(to_proto_link).collect(),
        }))
    }

    async fn batch_create_links(
        &self,
        request: Request<BatchCreateLinksRequest>,
    ) -> Result<Response<BatchCreateLinksResponse>, Status> {
        let links = request.into_inner().links;
        if links.is_empty() {
            return Err(Status::invalid_argument(
                "batch_create_links requires at least one link",
            ));
        }

        let mgr = Arc::clone(&self.manager);
        let results = tokio::task::spawn_blocking(move || {
            let mut out = Vec::with_capacity(links.len());
            for req in links {
                let spec = CreateP2pLinkSpec {
                    node_a: req.node_a,
                    if_a: req.if_a,
                    ip_a: (!req.ip_a.is_empty()).then_some(req.ip_a),
                    node_b: req.node_b,
                    if_b: req.if_b,
                    ip_b: (!req.ip_b.is_empty()).then_some(req.ip_b),
                    mtu: (req.mtu > 0).then_some(req.mtu),
                };
                match mgr.create_p2p_link(spec) {
                    Ok(rec) => out.push(BatchLinkResult {
                        link: Some(to_proto_link(rec)),
                        error: String::new(),
                    }),
                    Err(err) => out.push(BatchLinkResult {
                        link: None,
                        error: err.to_string(),
                    }),
                }
            }
            out
        })
        .await
        .map_err(|e| Status::internal(e.to_string()))?;

        Ok(Response::new(BatchCreateLinksResponse { results }))
    }

    async fn batch_delete_links(
        &self,
        request: Request<BatchDeleteLinksRequest>,
    ) -> Result<Response<BatchDeleteLinksResponse>, Status> {
        let link_ids = request.into_inner().link_ids;
        if link_ids.is_empty() {
            return Err(Status::invalid_argument(
                "batch_delete_links requires at least one link_id",
            ));
        }

        let mgr = Arc::clone(&self.manager);
        let results = tokio::task::spawn_blocking(move || {
            link_ids
                .into_iter()
                .map(|link_id| match mgr.delete_link(&link_id) {
                    Ok(deleted) => BatchDeleteLinkResult {
                        link_id: deleted,
                        error: String::new(),
                    },
                    Err(err) => BatchDeleteLinkResult {
                        link_id,
                        error: err.to_string(),
                    },
                })
                .collect()
        })
        .await
        .map_err(|e| Status::internal(e.to_string()))?;

        Ok(Response::new(BatchDeleteLinksResponse { results }))
    }

    async fn batch_update_links(
        &self,
        request: Request<BatchUpdateLinksRequest>,
    ) -> Result<Response<BatchUpdateLinksResponse>, Status> {
        let updates = request.into_inner().updates;
        if updates.is_empty() {
            return Err(Status::invalid_argument(
                "batch_update_links requires at least one update",
            ));
        }

        let items: Vec<BatchLinkUpdateItem> = updates
            .into_iter()
            .map(|spec| BatchLinkUpdateItem {
                link_id: spec.link_id,
                update: LinkImpairmentUpdate::resolve(
                    spec.impairment.map(from_proto_impairment),
                    spec.impairment_a.map(from_proto_impairment),
                    spec.impairment_b.map(from_proto_impairment),
                ),
            })
            .collect();

        let mgr = Arc::clone(&self.manager);
        let outcomes = tokio::task::spawn_blocking(move || mgr.batch_update_links(&items))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        let results = outcomes
            .into_iter()
            .map(|o| match o.result {
                Ok(_) => BatchUpdateLinkResult {
                    link_id: o.link_id,
                    error: String::new(),
                },
                Err(err) => BatchUpdateLinkResult {
                    link_id: o.link_id,
                    error: err.to_string(),
                },
            })
            .collect();

        Ok(Response::new(BatchUpdateLinksResponse { results }))
    }
}

fn from_proto_impairment(p: LinkImpairment) -> NetemSpec {
    NetemSpec {
        delay_ms: p.delay_ms,
        jitter_ms: p.jitter_ms,
        loss_percent: p.loss_percent,
        rate_kbit: p.rate_kbit,
    }
}

fn to_proto_impairment(spec: NetemSpec) -> LinkImpairment {
    LinkImpairment {
        delay_ms: spec.delay_ms,
        jitter_ms: spec.jitter_ms,
        loss_percent: spec.loss_percent,
        rate_kbit: spec.rate_kbit,
    }
}

fn to_proto_link(r: LinkRecord) -> LinkSummary {
    let kind = match r.kind {
        DomainLinkKind::P2pVeth => ProtoLinkKind::P2pVeth as i32,
        DomainLinkKind::Bridge => ProtoLinkKind::Bridge as i32,
    };
    LinkSummary {
        link_id: r.link_id,
        kind,
        node_a: r.node_a,
        if_a: r.if_a,
        ip_a: r.ip_a.unwrap_or_default(),
        node_b: r.node_b.unwrap_or_default(),
        if_b: r.if_b.unwrap_or_default(),
        ip_b: r.ip_b.unwrap_or_default(),
        network_name: r.network_name.unwrap_or_default(),
        mtu: r.mtu.unwrap_or(0),
        ports: r.ports,
        impairment_a: r.impairment_a.map(to_proto_impairment),
        impairment_b: r.impairment_b.map(to_proto_impairment),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use tonic::Request;

    use super::LinkGrpcService;
    use crate::domain::link::LinkManager;
    use crate::domain::network::test_support::{
        FakeNetOps, InMemoryLinkStore, InMemoryNetworkStore,
    };
    use crate::domain::node::test_support::{InMemoryStore, SeqIdGen};
    use crate::domain::ports::{NodeRecord, NodeStatus, NodeStore};
    use crate::proto::v1::link_service_server::LinkService;
    use crate::proto::v1::{CreateLinkRequest, DeleteLinkRequest, LinkKind, ListLinksRequest};

    #[tokio::test]
    async fn grpc_link_service_p2p_lifecycle() {
        let nodes = Arc::new(InMemoryStore::default());
        for (id, name, pid) in [("n1", "r1", 101), ("n2", "r2", 102)] {
            nodes
                .insert(NodeRecord {
                    node_id: id.into(),
                    name: name.into(),
                    hostname: name.into(),
                    rootfs: PathBuf::from("/tmp/r"),
                    image: None,
                    overlay_mounted: false,
                    limits: Default::default(),
                    security: Default::default(),
                    command: vec!["/bin/sleep".into(), "60".into()],
                    env: vec![],
                    workdir: PathBuf::from("/"),
                    mounts: vec![],
                    status: NodeStatus::Running,
                    pid: Some(pid),
                    exit_code: None,
                })
                .unwrap();
        }

        let mgr = Arc::new(LinkManager::new(
            Arc::new(InMemoryLinkStore::default()),
            nodes,
            Arc::new(InMemoryNetworkStore::default()),
            Arc::new(FakeNetOps::default()),
            Arc::new(SeqIdGen::new()),
        ));
        let svc = LinkGrpcService::new(mgr);

        let created = svc
            .create_link(Request::new(CreateLinkRequest {
                node_a: "r1".into(),
                if_a: "eth1".into(),
                ip_a: "10.0.0.1/30".into(),
                node_b: "r2".into(),
                if_b: "eth1".into(),
                ip_b: "10.0.0.2/30".into(),
                mtu: 1500,
            }))
            .await
            .unwrap()
            .into_inner();
        let link = created.link.unwrap();
        assert_eq!(link.kind, LinkKind::P2pVeth as i32);

        let list = svc
            .list_links(Request::new(ListLinksRequest {
                node_id: "r1".into(),
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(list.links.len(), 1);

        svc.delete_link(Request::new(DeleteLinkRequest {
            link_id: link.link_id,
        }))
        .await
        .unwrap();

        use crate::proto::v1::{BatchCreateLinksRequest, BatchDeleteLinksRequest};
        let batch_created = svc
            .batch_create_links(Request::new(BatchCreateLinksRequest {
                links: vec![CreateLinkRequest {
                    node_a: "r1".into(),
                    if_a: "eth2".into(),
                    ip_a: "10.0.1.1/30".into(),
                    node_b: "r2".into(),
                    if_b: "eth2".into(),
                    ip_b: "10.0.1.2/30".into(),
                    mtu: 1500,
                }],
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(batch_created.results.len(), 1);
        let lid = batch_created.results[0]
            .link
            .as_ref()
            .unwrap()
            .link_id
            .clone();

        let batch_deleted = svc
            .batch_delete_links(Request::new(BatchDeleteLinksRequest {
                link_ids: vec![lid, "nonexistent".into()],
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(batch_deleted.results.len(), 2);
        assert!(batch_deleted.results[0].error.is_empty());
        assert!(!batch_deleted.results[1].error.is_empty());
    }

    #[tokio::test]
    async fn grpc_update_link_supports_symmetric_and_asymmetric_impairment() {
        use crate::domain::netem::NetemSpec;
        use crate::proto::v1::{LinkImpairment, UpdateLinkRequest};

        let nodes = Arc::new(InMemoryStore::default());
        for (id, name, pid) in [("n1", "sat", 301), ("n2", "gs", 302)] {
            nodes
                .insert(NodeRecord {
                    node_id: id.into(),
                    name: name.into(),
                    hostname: name.into(),
                    rootfs: PathBuf::from("/tmp/r"),
                    image: None,
                    overlay_mounted: false,
                    limits: Default::default(),
                    security: Default::default(),
                    command: vec!["/bin/sleep".into(), "60".into()],
                    env: vec![],
                    workdir: PathBuf::from("/"),
                    mounts: vec![],
                    status: NodeStatus::Running,
                    pid: Some(pid),
                    exit_code: None,
                })
                .unwrap();
        }

        let net_ops = Arc::new(FakeNetOps::default());
        let mgr = Arc::new(LinkManager::new(
            Arc::new(InMemoryLinkStore::default()),
            nodes,
            Arc::new(InMemoryNetworkStore::default()),
            net_ops.clone(),
            Arc::new(SeqIdGen::new()),
        ));
        let svc = LinkGrpcService::new(mgr);

        let link_id = svc
            .create_link(Request::new(CreateLinkRequest {
                node_a: "sat".into(),
                if_a: "eth1".into(),
                ip_a: "10.0.0.1/30".into(),
                node_b: "gs".into(),
                if_b: "eth1".into(),
                ip_b: "10.0.0.2/30".into(),
                mtu: 1500,
            }))
            .await
            .unwrap()
            .into_inner()
            .link
            .unwrap()
            .link_id;

        // 1. Backward-compatible symmetric update (only `impairment` set)
        let sym_resp = svc
            .update_link(Request::new(UpdateLinkRequest {
                link_id: link_id.clone(),
                impairment: Some(LinkImpairment {
                    delay_ms: 25.0,
                    jitter_ms: 2.0,
                    loss_percent: 0.5,
                    rate_kbit: 50_000,
                }),
                impairment_a: None,
                impairment_b: None,
            }))
            .await
            .unwrap()
            .into_inner()
            .link
            .unwrap();

        {
            let calls = net_ops.netem_calls.lock().unwrap();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0].0, 301);
            assert_eq!(calls[0].1, "eth1");
            assert_eq!(calls[0].2.rate_kbit, 50_000);
            assert_eq!(calls[1].0, 302);
            assert_eq!(calls[1].1, "eth1");
            assert_eq!(calls[1].2.rate_kbit, 50_000);
        }
        assert_eq!(sym_resp.impairment_a.as_ref().unwrap().rate_kbit, 50_000);
        assert_eq!(sym_resp.impairment_b.as_ref().unwrap().rate_kbit, 50_000);

        // 2. Asymmetric per-direction update (distinct downlink vs uplink rate_kbit)
        net_ops.netem_calls.lock().unwrap().clear();
        let asym_resp = svc
            .update_link(Request::new(UpdateLinkRequest {
                link_id: link_id.clone(),
                impairment: None,
                impairment_a: Some(LinkImpairment {
                    delay_ms: 12.0,
                    jitter_ms: 0.0,
                    loss_percent: 0.0,
                    rate_kbit: 100_000,
                }),
                impairment_b: Some(LinkImpairment {
                    delay_ms: 12.0,
                    jitter_ms: 0.0,
                    loss_percent: 1.0,
                    rate_kbit: 10_000,
                }),
            }))
            .await
            .unwrap()
            .into_inner()
            .link
            .unwrap();

        {
            let calls = net_ops.netem_calls.lock().unwrap();
            assert_eq!(calls.len(), 2);
            assert_eq!(
                calls[0],
                (
                    301,
                    "eth1".into(),
                    NetemSpec {
                        delay_ms: 12.0,
                        jitter_ms: 0.0,
                        loss_percent: 0.0,
                        rate_kbit: 100_000,
                    }
                )
            );
            assert_eq!(
                calls[1],
                (
                    302,
                    "eth1".into(),
                    NetemSpec {
                        delay_ms: 12.0,
                        jitter_ms: 0.0,
                        loss_percent: 1.0,
                        rate_kbit: 10_000,
                    }
                )
            );
        }
        assert_eq!(asym_resp.impairment_a.as_ref().unwrap().rate_kbit, 100_000);
        assert_eq!(asym_resp.impairment_b.as_ref().unwrap().rate_kbit, 10_000);

        // 3. Partial override: impairment_a overrides shared impairment, end_b falls back to shared
        net_ops.netem_calls.lock().unwrap().clear();
        svc.update_link(Request::new(UpdateLinkRequest {
            link_id: link_id.clone(),
            impairment: Some(LinkImpairment {
                delay_ms: 5.0,
                jitter_ms: 0.0,
                loss_percent: 0.0,
                rate_kbit: 20_000,
            }),
            impairment_a: Some(LinkImpairment {
                delay_ms: 8.0,
                jitter_ms: 0.0,
                loss_percent: 0.0,
                rate_kbit: 80_000,
            }),
            impairment_b: None,
        }))
        .await
        .unwrap();
        {
            let calls = net_ops.netem_calls.lock().unwrap();
            assert_eq!(calls[0].2.rate_kbit, 80_000);
            assert_eq!(calls[1].2.rate_kbit, 20_000);
        }

        // 4. ListLinks reports the applied per-end impairment profiles
        let listed = svc
            .list_links(Request::new(ListLinksRequest {
                node_id: "sat".into(),
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(listed.links.len(), 1);
        assert_eq!(
            listed.links[0].impairment_a.as_ref().unwrap().rate_kbit,
            80_000
        );
        assert_eq!(
            listed.links[0].impairment_b.as_ref().unwrap().rate_kbit,
            20_000
        );

        // 5. Omitting all impairment fields clears both ends
        net_ops.netem_calls.lock().unwrap().clear();
        let cleared = svc
            .update_link(Request::new(UpdateLinkRequest {
                link_id,
                impairment: None,
                impairment_a: None,
                impairment_b: None,
            }))
            .await
            .unwrap()
            .into_inner()
            .link
            .unwrap();
        assert!(cleared.impairment_a.is_none());
        assert!(cleared.impairment_b.is_none());
        {
            let calls = net_ops.netem_calls.lock().unwrap();
            assert_eq!(calls.len(), 2);
            assert!(calls[0].2.is_clear());
            assert!(calls[1].2.is_clear());
        }
    }

    #[tokio::test]
    async fn grpc_batch_update_links_validates_preserves_order_and_scales() {
        use crate::proto::v1::{BatchUpdateLinksRequest, LinkImpairment, LinkUpdateSpec};

        let nodes = Arc::new(InMemoryStore::default());
        for (id, name, pid) in [("n1", "sat", 401), ("n2", "gs", 402)] {
            nodes
                .insert(NodeRecord {
                    node_id: id.into(),
                    name: name.into(),
                    hostname: name.into(),
                    rootfs: PathBuf::from("/tmp/r"),
                    image: None,
                    overlay_mounted: false,
                    limits: Default::default(),
                    security: Default::default(),
                    command: vec!["/bin/sleep".into(), "60".into()],
                    env: vec![],
                    workdir: PathBuf::from("/"),
                    mounts: vec![],
                    status: NodeStatus::Running,
                    pid: Some(pid),
                    exit_code: None,
                })
                .unwrap();
        }

        let net_ops = Arc::new(FakeNetOps::default());
        let mgr = Arc::new(LinkManager::new(
            Arc::new(InMemoryLinkStore::default()),
            nodes,
            Arc::new(InMemoryNetworkStore::default()),
            net_ops.clone(),
            Arc::new(SeqIdGen::new()),
        ));
        let svc = LinkGrpcService::new(mgr);

        // Empty batch rejected with INVALID_ARGUMENT
        let empty_err = svc
            .batch_update_links(Request::new(BatchUpdateLinksRequest { updates: vec![] }))
            .await
            .unwrap_err();
        assert_eq!(empty_err.code(), tonic::Code::InvalidArgument);

        // Create two links
        let l1 = svc
            .create_link(Request::new(CreateLinkRequest {
                node_a: "sat".into(),
                if_a: "eth1".into(),
                ip_a: String::new(),
                node_b: "gs".into(),
                if_b: "eth1".into(),
                ip_b: String::new(),
                mtu: 0,
            }))
            .await
            .unwrap()
            .into_inner()
            .link
            .unwrap()
            .link_id;
        let l2 = svc
            .create_link(Request::new(CreateLinkRequest {
                node_a: "sat".into(),
                if_a: "eth2".into(),
                ip_a: String::new(),
                node_b: "gs".into(),
                if_b: "eth2".into(),
                ip_b: String::new(),
                mtu: 0,
            }))
            .await
            .unwrap()
            .into_inner()
            .link
            .unwrap()
            .link_id;

        // Mixed batch: valid asymmetric, missing link, invalid netem, valid symmetric
        let resp = svc
            .batch_update_links(Request::new(BatchUpdateLinksRequest {
                updates: vec![
                    LinkUpdateSpec {
                        link_id: l1.clone(),
                        impairment: None,
                        impairment_a: Some(LinkImpairment {
                            delay_ms: 10.0,
                            jitter_ms: 0.0,
                            loss_percent: 0.0,
                            rate_kbit: 50_000,
                        }),
                        impairment_b: Some(LinkImpairment {
                            delay_ms: 10.0,
                            jitter_ms: 0.0,
                            loss_percent: 0.0,
                            rate_kbit: 5_000,
                        }),
                    },
                    LinkUpdateSpec {
                        link_id: "nonexistent".into(),
                        impairment: Some(LinkImpairment {
                            delay_ms: 5.0,
                            ..Default::default()
                        }),
                        impairment_a: None,
                        impairment_b: None,
                    },
                    LinkUpdateSpec {
                        link_id: l2.clone(),
                        impairment: Some(LinkImpairment {
                            delay_ms: 0.0,
                            jitter_ms: 5.0, // invalid: jitter without delay
                            loss_percent: 0.0,
                            rate_kbit: 0,
                        }),
                        impairment_a: None,
                        impairment_b: None,
                    },
                    LinkUpdateSpec {
                        link_id: l2.clone(),
                        impairment: Some(LinkImpairment {
                            delay_ms: 15.0,
                            jitter_ms: 1.0,
                            loss_percent: 0.0,
                            rate_kbit: 25_000,
                        }),
                        impairment_a: None,
                        impairment_b: None,
                    },
                ],
            }))
            .await
            .unwrap()
            .into_inner();

        assert_eq!(resp.results.len(), 4);
        assert_eq!(resp.results[0].link_id, l1);
        assert!(resp.results[0].error.is_empty());
        assert_eq!(resp.results[1].link_id, "nonexistent");
        assert!(!resp.results[1].error.is_empty());
        assert_eq!(resp.results[2].link_id, l2);
        assert!(!resp.results[2].error.is_empty());
        assert_eq!(resp.results[3].link_id, l2);
        assert!(resp.results[3].error.is_empty());

        // Large batch (1,000 updates in one request)
        let large_updates: Vec<LinkUpdateSpec> = (0..1_000)
            .map(|i| LinkUpdateSpec {
                link_id: if i % 2 == 0 { l1.clone() } else { l2.clone() },
                impairment: None,
                impairment_a: Some(LinkImpairment {
                    delay_ms: 5.0,
                    jitter_ms: 0.0,
                    loss_percent: 0.0,
                    rate_kbit: 10_000 + i as u64,
                }),
                impairment_b: Some(LinkImpairment {
                    delay_ms: 5.0,
                    jitter_ms: 0.0,
                    loss_percent: 0.0,
                    rate_kbit: 1_000 + i as u64,
                }),
            })
            .collect();
        let large_resp = svc
            .batch_update_links(Request::new(BatchUpdateLinksRequest {
                updates: large_updates,
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(large_resp.results.len(), 1_000);
        assert!(large_resp.results.iter().all(|r| r.error.is_empty()));
    }
}
