use std::sync::Arc;

use tonic::{Request, Response, Status};

use crate::domain::ports::NodeStore;
use crate::domain::volume::{VolumeManager, VolumeRecord, VolumeStore};
use crate::grpc::map_domain_error;
use crate::proto::v1::volume_service_server::VolumeService;
use crate::proto::v1::{
    CreateVolumeRequest, CreateVolumeResponse, ListVolumesRequest, ListVolumesResponse,
    RemoveVolumeRequest, RemoveVolumeResponse, VolumeSummary,
};

pub struct VolumeGrpcService<VS, NS> {
    manager: Arc<VolumeManager<VS, NS>>,
}

impl<VS, NS> VolumeGrpcService<VS, NS> {
    pub fn new(manager: Arc<VolumeManager<VS, NS>>) -> Self {
        Self { manager }
    }
}

#[tonic::async_trait]
impl<VS, NS> VolumeService for VolumeGrpcService<VS, NS>
where
    VS: VolumeStore + 'static,
    NS: NodeStore + 'static,
{
    async fn create_volume(
        &self,
        request: Request<CreateVolumeRequest>,
    ) -> Result<Response<CreateVolumeResponse>, Status> {
        let name = request.into_inner().name;
        let mgr = Arc::clone(&self.manager);
        let rec = tokio::task::spawn_blocking(move || mgr.create_volume(&name))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(CreateVolumeResponse {
            volume: Some(to_proto_volume(rec)),
        }))
    }

    async fn list_volumes(
        &self,
        _request: Request<ListVolumesRequest>,
    ) -> Result<Response<ListVolumesResponse>, Status> {
        let mgr = Arc::clone(&self.manager);
        let recs = tokio::task::spawn_blocking(move || mgr.list_volumes())
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(ListVolumesResponse {
            volumes: recs.into_iter().map(to_proto_volume).collect(),
        }))
    }

    async fn remove_volume(
        &self,
        request: Request<RemoveVolumeRequest>,
    ) -> Result<Response<RemoveVolumeResponse>, Status> {
        let req = request.into_inner();
        let mgr = Arc::clone(&self.manager);
        let name = tokio::task::spawn_blocking(move || mgr.remove_volume(&req.name, req.force))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(RemoveVolumeResponse { name }))
    }
}

fn to_proto_volume(v: VolumeRecord) -> VolumeSummary {
    VolumeSummary {
        name: v.name,
        mountpoint: v.mountpoint.to_string_lossy().into_owned(),
    }
}
