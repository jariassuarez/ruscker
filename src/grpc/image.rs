use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use futures_util::Stream;
use tonic::{Request, Response, Status};

use crate::domain::image::ImageManager;
use crate::domain::ports::{ImageManifest, ImageStore, NodeStore};
use crate::grpc::map_domain_error;
use crate::proto::v1::image_service_server::ImageService;
use crate::proto::v1::{
    BuildImageRequest, BuildProgress, ImageSummary, ImportImageRequest, ImportImageResponse,
    ListImagesRequest, ListImagesResponse, RemoveImageRequest, RemoveImageResponse,
};

pub struct ImageGrpcService<IS, NS> {
    manager: Arc<ImageManager<IS, NS>>,
}

impl<IS, NS> ImageGrpcService<IS, NS> {
    pub fn new(manager: Arc<ImageManager<IS, NS>>) -> Self {
        Self { manager }
    }
}

#[tonic::async_trait]
impl<IS, NS> ImageService for ImageGrpcService<IS, NS>
where
    IS: ImageStore + 'static,
    NS: NodeStore + 'static,
{
    type BuildImageStream =
        Pin<Box<dyn Stream<Item = Result<BuildProgress, Status>> + Send + 'static>>;

    async fn import_image(
        &self,
        request: Request<ImportImageRequest>,
    ) -> Result<Response<ImportImageResponse>, Status> {
        let req = request.into_inner();
        let mgr = Arc::clone(&self.manager);
        let manifest = tokio::task::spawn_blocking(move || {
            mgr.import_image(&PathBuf::from(req.tarball_path), &req.reference)
        })
        .await
        .map_err(|e| Status::internal(e.to_string()))?
        .map_err(map_domain_error)?;

        Ok(Response::new(ImportImageResponse {
            image: Some(to_proto_summary(manifest)),
        }))
    }

    async fn list_images(
        &self,
        _request: Request<ListImagesRequest>,
    ) -> Result<Response<ListImagesResponse>, Status> {
        let mgr = Arc::clone(&self.manager);
        let manifests = tokio::task::spawn_blocking(move || mgr.list_images())
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(map_domain_error)?;

        Ok(Response::new(ListImagesResponse {
            images: manifests.into_iter().map(to_proto_summary).collect(),
        }))
    }

    async fn remove_image(
        &self,
        request: Request<RemoveImageRequest>,
    ) -> Result<Response<RemoveImageResponse>, Status> {
        let req = request.into_inner();
        let mgr = Arc::clone(&self.manager);
        let reference =
            tokio::task::spawn_blocking(move || mgr.remove_image(&req.reference, req.force))
                .await
                .map_err(|e| Status::internal(e.to_string()))?
                .map_err(map_domain_error)?;

        Ok(Response::new(RemoveImageResponse { reference }))
    }

    async fn build_image(
        &self,
        _request: Request<BuildImageRequest>,
    ) -> Result<Response<Self::BuildImageStream>, Status> {
        Err(Status::unimplemented("build_image not yet implemented"))
    }
}

fn to_proto_summary(m: ImageManifest) -> ImageSummary {
    ImageSummary {
        name: m.name,
        tag: m.tag,
        layers: m.layers,
        created_at: m.created_at,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tonic::{Code, Request};

    use super::ImageGrpcService;
    use crate::domain::image::test_support::InMemoryImageStore;
    use crate::domain::image::ImageManager;
    use crate::domain::node::test_support::InMemoryStore;
    use crate::proto::v1::image_service_server::ImageService;
    use crate::proto::v1::{ImportImageRequest, ListImagesRequest, RemoveImageRequest};

    #[tokio::test]
    async fn grpc_image_service_import_list_remove() {
        let img_store = Arc::new(InMemoryImageStore::with_digest("sha256:1234"));
        let node_store = Arc::new(InMemoryStore::default());
        let svc = ImageGrpcService::new(Arc::new(ImageManager::new(img_store, node_store)));

        let imported = svc
            .import_image(Request::new(ImportImageRequest {
                tarball_path: "/tmp/alpine.tar.gz".into(),
                reference: "alpine:3.24".into(),
            }))
            .await
            .unwrap()
            .into_inner();
        let summary = imported.image.unwrap();
        assert_eq!(summary.name, "alpine");
        assert_eq!(summary.tag, "3.24");

        let listed = svc
            .list_images(Request::new(ListImagesRequest {}))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(listed.images.len(), 1);

        let removed = svc
            .remove_image(Request::new(RemoveImageRequest {
                reference: "alpine:3.24".into(),
                force: false,
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(removed.reference, "alpine:3.24");

        let not_found = svc
            .remove_image(Request::new(RemoveImageRequest {
                reference: "alpine:3.24".into(),
                force: false,
            }))
            .await
            .unwrap_err();
        assert_eq!(not_found.code(), Code::NotFound);
    }
}
