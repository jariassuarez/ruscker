use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use tokio::net::UnixListener;
use tokio_stream::wrappers::UnixListenerStream;
use tonic::transport::Server;

use ruscker::domain::image::ImageManager;
use ruscker::domain::node::NodeManager;
use ruscker::grpc::image::ImageGrpcService;
use ruscker::grpc::node::NodeGrpcService;
use ruscker::proto::v1::image_service_server::ImageServiceServer;
use ruscker::proto::v1::node_service_server::NodeServiceServer;
use ruscker::sys::id::RandomIdGenerator;
use ruscker::sys::image_store::FsImageStore;
use ruscker::sys::overlay::LinuxOverlayOps;
use ruscker::sys::runtime::LinuxRuntime;
use ruscker::sys::store::JsonNodeStore;

#[derive(Debug, Parser)]
#[command(
    name = "rusckerd",
    version,
    about = "Privileged gRPC daemon for ruscker"
)]
struct DaemonArgs {
    /// Unix domain socket path for gRPC
    #[arg(long, default_value = "/run/ruscker/rusckerd.sock")]
    socket: PathBuf,

    /// Optional TCP bind address (e.g. 127.0.0.1:50051); overrides --socket when set
    #[arg(long)]
    listen: Option<SocketAddr>,

    /// State root directory
    #[arg(long, default_value = "/var/lib/ruscker")]
    root: PathBuf,
}

#[tokio::main]
async fn main() {
    let args = DaemonArgs::parse();
    if let Err(err) = run_daemon(args).await {
        eprintln!("rusckerd error: {err}");
        std::process::exit(1);
    }
}

async fn run_daemon(args: DaemonArgs) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = Arc::new(LinuxRuntime::discover()?);
    let node_store = Arc::new(JsonNodeStore::new(&args.root)?);
    let image_store = Arc::new(FsImageStore::new(&args.root)?);
    let overlay_ops = Arc::new(LinuxOverlayOps::new(&args.root));
    let id_gen = Arc::new(RandomIdGenerator::new());

    let node_manager = Arc::new(
        NodeManager::new(runtime, node_store.clone(), id_gen)
            .with_image_overlay(image_store.clone(), overlay_ops),
    );
    let image_manager = Arc::new(ImageManager::new(image_store, node_store));

    let node_service = NodeServiceServer::new(NodeGrpcService::new(node_manager));
    let image_service = ImageServiceServer::new(ImageGrpcService::new(image_manager));

    if let Some(addr) = args.listen {
        eprintln!("rusckerd listening on tcp://{addr}");
        Server::builder()
            .add_service(node_service)
            .add_service(image_service)
            .serve(addr)
            .await?;
        return Ok(());
    }

    if let Some(parent) = args.socket.parent() {
        fs::create_dir_all(parent)?;
    }
    if args.socket.exists() {
        fs::remove_file(&args.socket)?;
    }

    let listener = UnixListener::bind(&args.socket)?;
    let incoming = UnixListenerStream::new(listener);
    eprintln!("rusckerd listening on unix://{}", args.socket.display());

    Server::builder()
        .add_service(node_service)
        .add_service(image_service)
        .serve_with_incoming(incoming)
        .await?;

    Ok(())
}
