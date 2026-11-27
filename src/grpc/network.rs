use std::sync::Arc;

use tonic::{Request, Response, Status};

use crate::domain::network::NetworkManager;
use crate::domain::ports::{NetOps, NetworkRecord, NetworkStore};
use crate::grpc::map_domain_error;
use crate::proto::v1::network_service_server::NetworkService;
use crate::proto::v1::{
    CreateNetworkRequest, CreateNetworkResponse, ListNetworksRequest, ListNetworksResponse,
    NetworkSummary, RemoveNetworkRequest, RemoveNetworkResponse,
};

pub struct NetworkGrpcService<NS, Net> {
    manager: Arc<NetworkManager<NS, Net>>,
}

impl<NS, Net> NetworkGrpcService<NS, Net> {
    pub fn new(manager: Arc<NetworkManager<NS, Net>>) -> Self {
        Self { manager }
    }
}

#[tonic::async_trait]
impl<NS, Net> NetworkService for NetworkGrpcService<NS, Net>
where
    NS: NetworkStore + 'static,
    Net: NetOps + 'static,
{
    async fn create_network(
        &self,
        request: Request<CreateNetworkRequest>,
    ) -> Result<Response<CreateNetworkResponse>, Status> {
        let req = request.into_inner();
        let mgr = Arc::clone(&self.manager);
        let subnet = (!req.subnet.is_empty()).then_some(req.subnet);
        let record = tokio::task::spawn_blocking(move || {
            mgr.create_network(&req.name, subnet.as_deref(), req.enable_nat)
        })
        .await
        .map_err(|e| Status::internal(e.to_string()))?
        .map_err(map_domain_error)?;

        Ok(Response::new(CreateNetworkResponse {
            network: Some(to_proto_network(record)),
        }))
    }

    async fn list_networks(
        &self,
        _request: Request<ListNetworksRequest>,
    ) -> Result<Response<ListNetworksResponse>, Status> {
        let mgr = Arc::clone(&self.manager);
        let records = tokio::task::spawn_blocking(move || mgr.list_networks())
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(ListNetworksResponse {
            networks: records.into_iter().map(to_proto_network).collect(),
        }))
    }

    async fn remove_network(
        &self,
        request: Request<RemoveNetworkRequest>,
    ) -> Result<Response<RemoveNetworkResponse>, Status> {
        let name = request.into_inner().name;
        let mgr = Arc::clone(&self.manager);
        let removed = tokio::task::spawn_blocking(move || mgr.remove_network(&name))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(RemoveNetworkResponse { name: removed }))
    }
}

fn to_proto_network(r: NetworkRecord) -> NetworkSummary {
    NetworkSummary {
        name: r.name,
        bridge_name: r.bridge_name,
        subnet: r.subnet,
        gateway: r.gateway.to_string(),
        attached_nodes: r.leases.len() as u32,
        nat_enabled: r.nat_enabled,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tonic::{Code, Request};

    use super::NetworkGrpcService;
    use crate::domain::network::test_support::{FakeNetOps, InMemoryNetworkStore};
    use crate::domain::network::NetworkManager;
    use crate::proto::v1::network_service_server::NetworkService;
    use crate::proto::v1::{CreateNetworkRequest, ListNetworksRequest, RemoveNetworkRequest};

    #[tokio::test]
    async fn grpc_network_service_create_list_remove() {
        let mgr = Arc::new(NetworkManager::new(
            Arc::new(InMemoryNetworkStore::default()),
            Arc::new(FakeNetOps::default()),
        ));
        let svc = NetworkGrpcService::new(mgr);

        let created = svc
            .create_network(Request::new(CreateNetworkRequest {
                name: "labnet".into(),
                subnet: "172.25.0.0/24".into(),
                enable_nat: true,
            }))
            .await
            .unwrap()
            .into_inner();
        let net = created.network.unwrap();
        assert_eq!(net.bridge_name, "rbr-labnet");
        assert_eq!(net.gateway, "172.25.0.1");

        let list = svc
            .list_networks(Request::new(ListNetworksRequest {}))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(list.networks.len(), 1);

        svc.remove_network(Request::new(RemoveNetworkRequest {
            name: "labnet".into(),
        }))
        .await
        .unwrap();

        let err = svc
            .remove_network(Request::new(RemoveNetworkRequest {
                name: "labnet".into(),
            }))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Code::NotFound);
    }
}
