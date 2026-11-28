use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use futures_util::Stream;
use tonic::{Request, Response, Status};

use crate::domain::builder::ImageBuilder;
use crate::domain::image::ImageManager;
use crate::domain::ports::{BuildOps, ImageManifest, ImageStore, NodeStore, RegistryOps};
use crate::grpc::map_domain_error;
use crate::proto::v1::image_service_server::ImageService;
use crate::proto::v1::{
    BuildImageRequest, BuildProgress, CommitNodeRequest, CommitNodeResponse, ImageSummary,
    ImportImageRequest, ImportImageResponse, ListImagesRequest, ListImagesResponse,
    PullImageRequest, PullImageResponse, RemoveImageRequest, RemoveImageResponse,
};

pub struct ImageGrpcService<IS, NS> {
    manager: Arc<ImageManager<IS, NS>>,
    build_ops: Option<Arc<dyn BuildOps>>,
    registry_ops: Option<Arc<dyn RegistryOps>>,
    image_store: Option<Arc<IS>>,
    state_root: Option<PathBuf>,
}

impl<IS, NS> ImageGrpcService<IS, NS> {
    pub fn new(manager: Arc<ImageManager<IS, NS>>) -> Self {
        Self {
            manager,
            build_ops: None,
            registry_ops: None,
            image_store: None,
            state_root: None,
        }
    }

    pub fn with_builder(mut self, image_store: Arc<IS>, build_ops: Arc<dyn BuildOps>) -> Self {
        self.image_store = Some(image_store);
        self.build_ops = Some(build_ops);
        self
    }

    pub fn with_registry(mut self, registry_ops: Arc<dyn RegistryOps>) -> Self {
        self.registry_ops = Some(registry_ops);
        self
    }

    pub fn with_state_root(mut self, state_root: PathBuf) -> Self {
        self.state_root = Some(state_root);
        self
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

    async fn pull_image(
        &self,
        request: Request<PullImageRequest>,
    ) -> Result<Response<PullImageResponse>, Status> {
        let reference = request.into_inner().reference;
        let img_store = self
            .image_store
            .clone()
            .ok_or_else(|| Status::failed_precondition("image store not configured"))?;
        let registry = self
            .registry_ops
            .clone()
            .ok_or_else(|| Status::failed_precondition("OCI registry client not configured"))?;

        let manifest = tokio::task::spawn_blocking(move || {
            registry.pull_image(&reference, img_store.as_ref())
        })
        .await
        .map_err(|e| Status::internal(e.to_string()))?
        .map_err(map_domain_error)?;

        Ok(Response::new(PullImageResponse {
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
        request: Request<BuildImageRequest>,
    ) -> Result<Response<Self::BuildImageStream>, Status> {
        use tokio::sync::mpsc;
        use tokio_stream::wrappers::ReceiverStream;

        let req = request.into_inner();
        let img_store = self
            .image_store
            .clone()
            .ok_or_else(|| Status::failed_precondition("image builder not configured"))?;
        let build_ops = self
            .build_ops
            .clone()
            .ok_or_else(|| Status::failed_precondition("image builder not configured"))?;

        let ctx_dir = PathBuf::from(&req.context_dir);
        let recipe_path = if req.rusckerfile_path.is_empty() {
            ctx_dir.join("Rusckerfile")
        } else {
            PathBuf::from(&req.rusckerfile_path)
        };
        let recipe_contents = std::fs::read_to_string(&recipe_path).map_err(|e| {
            Status::invalid_argument(format!(
                "failed to read Rusckerfile '{}': {e}",
                recipe_path.display()
            ))
        })?;

        let (tx, rx) = mpsc::channel::<Result<BuildProgress, Status>>(32);
        let reference = req.reference;

        tokio::task::spawn_blocking(move || {
            let builder = ImageBuilder::new(img_store, Arc::new(DynBuildOps(build_ops)));
            let res = builder.build_image(&ctx_dir, &recipe_contents, &reference, |step, log| {
                let _ = tx.blocking_send(Ok(BuildProgress {
                    step: step.to_string(),
                    log: log.to_string(),
                    done: false,
                    image: None,
                }));
            });

            match res {
                Ok(manifest) => {
                    let _ = tx.blocking_send(Ok(BuildProgress {
                        step: "Successfully built image".into(),
                        log: String::new(),
                        done: true,
                        image: Some(to_proto_summary(manifest)),
                    }));
                }
                Err(err) => {
                    let _ = tx.blocking_send(Err(map_domain_error(err)));
                }
            }
        });

        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn commit_node(
        &self,
        request: Request<CommitNodeRequest>,
    ) -> Result<Response<CommitNodeResponse>, Status> {
        let req = request.into_inner();
        let root = self
            .state_root
            .clone()
            .ok_or_else(|| Status::failed_precondition("state root not configured"))?;
        let mgr = Arc::clone(&self.manager);

        let manifest = tokio::task::spawn_blocking(move || {
            mgr.commit_node(&req.node_id, &req.reference, &root)
        })
        .await
        .map_err(|e| Status::internal(e.to_string()))?
        .map_err(map_domain_error)?;

        Ok(Response::new(CommitNodeResponse {
            image: Some(to_proto_summary(manifest)),
        }))
    }
}

struct DynBuildOps(Arc<dyn BuildOps>);

impl BuildOps for DynBuildOps {
    fn copy_layer(
        &self,
        context_dir: &std::path::Path,
        src: &str,
        dst: &str,
        workdir: &str,
    ) -> crate::domain::error::DomainResult<String> {
        self.0.copy_layer(context_dir, src, dst, workdir)
    }

    fn run_build_step(
        &self,
        lower_dirs: &[PathBuf],
        command: &str,
        env: &[String],
        workdir: &str,
    ) -> crate::domain::error::DomainResult<(String, Vec<u8>)> {
        self.0.run_build_step(lower_dirs, command, env, workdir)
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
