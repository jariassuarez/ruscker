use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use tokio::net::UnixListener;
use tokio_stream::wrappers::UnixListenerStream;
use tonic::transport::Server;

use ruscker::domain::image::ImageManager;
use ruscker::domain::link::LinkManager;
use ruscker::domain::network::NetworkManager;
use ruscker::domain::node::NodeManager;
use ruscker::domain::volume::VolumeManager;
use ruscker::grpc::image::ImageGrpcService;
use ruscker::grpc::link::LinkGrpcService;
use ruscker::grpc::network::NetworkGrpcService;
use ruscker::grpc::node::NodeGrpcService;
use ruscker::grpc::tls::{load_server_tls, ServerTlsPaths};
use ruscker::grpc::volume::VolumeGrpcService;
use ruscker::proto::v1::image_service_server::ImageServiceServer;
use ruscker::proto::v1::link_service_server::LinkServiceServer;
use ruscker::proto::v1::network_service_server::NetworkServiceServer;
use ruscker::proto::v1::node_service_server::NodeServiceServer;
use ruscker::proto::v1::volume_service_server::VolumeServiceServer;
use ruscker::sys::builder::LinuxBuildOps;
use ruscker::sys::cgroup::{LinuxCgroupOps, DEFAULT_CGROUP_ROOT};
use ruscker::sys::dns::spawn_bridge_dns_reconciler;
use ruscker::sys::id::RandomIdGenerator;
use ruscker::sys::image_store::FsImageStore;
use ruscker::sys::metrics::spawn_metrics_server;
use ruscker::sys::net_store::{JsonLinkStore, JsonNetworkStore};
use ruscker::sys::network::LinuxNetOps;
use ruscker::sys::oci::OciRegistryClient;
use ruscker::sys::overlay::LinuxOverlayOps;
use ruscker::sys::runtime::LinuxRuntime;
use ruscker::sys::store::JsonNodeStore;
use ruscker::sys::volume_store::FsVolumeStore;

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

    /// Server TLS certificate PEM path (for TCP --listen)
    #[arg(long)]
    tls_cert: Option<PathBuf>,

    /// Server TLS private key PEM path (for TCP --listen)
    #[arg(long)]
    tls_key: Option<PathBuf>,

    /// Client CA certificate PEM path to enforce mutual TLS (mTLS)
    #[arg(long)]
    tls_ca: Option<PathBuf>,

    /// Optional Prometheus HTTP metrics bind address (e.g. 127.0.0.1:9100)
    #[arg(long)]
    metrics_listen: Option<SocketAddr>,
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
    let volume_store = Arc::new(FsVolumeStore::new(&args.root)?);
    let overlay_ops = Arc::new(LinuxOverlayOps::new(&args.root));
    let net_store = Arc::new(JsonNetworkStore::new(&args.root)?);
    let link_store = Arc::new(JsonLinkStore::new(&args.root)?);
    let net_ops = Arc::new(LinuxNetOps::discover()?);
    let cgroup_ops = Arc::new(LinuxCgroupOps::new(std::path::Path::new(
        DEFAULT_CGROUP_ROOT,
    )));
    let id_gen = Arc::new(RandomIdGenerator::new());

    let node_manager = Arc::new(
        NodeManager::new(runtime, node_store.clone(), id_gen.clone())
            .with_image_overlay(image_store.clone(), overlay_ops)
            .with_cgroups(cgroup_ops)
            .with_logs_root(args.root.clone())
            .with_volumes(volume_store.clone()),
    );
    match node_manager.reconcile_on_startup() {
        Ok(0) => {}
        Ok(n) => eprintln!("rusckerd reconciled {n} stopped node(s) on startup"),
        Err(err) => eprintln!("rusckerd startup reconciliation warning: {err}"),
    }
    let image_manager = Arc::new(ImageManager::new(image_store.clone(), node_store.clone()));
    let build_ops = Arc::new(LinuxBuildOps::discover(args.root.clone())?);
    let registry_ops = Arc::new(OciRegistryClient::new(args.root.clone()));
    let network_manager = Arc::new(NetworkManager::new(net_store.clone(), net_ops.clone()));
    let _dns_reconciler = spawn_bridge_dns_reconciler(net_store.clone(), node_store.clone());
    let volume_manager = Arc::new(VolumeManager::new(volume_store, node_store.clone()));
    let link_manager = Arc::new(LinkManager::new(
        link_store, node_store, net_store, net_ops, id_gen,
    ));

    let _metrics_handle = if let Some(metrics_addr) = args.metrics_listen {
        let (bound, handle) = spawn_metrics_server(metrics_addr, Arc::clone(&node_manager)).await?;
        eprintln!("rusckerd metrics listening on http://{bound}/metrics");
        Some(handle)
    } else {
        None
    };

    let node_service = NodeServiceServer::new(NodeGrpcService::new(node_manager));
    let image_service = ImageServiceServer::new(
        ImageGrpcService::new(image_manager)
            .with_builder(image_store, build_ops)
            .with_registry(registry_ops)
            .with_state_root(args.root.clone()),
    );
    let network_service = NetworkServiceServer::new(NetworkGrpcService::new(network_manager));
    let link_service = LinkServiceServer::new(LinkGrpcService::new(link_manager));
    let volume_service = VolumeServiceServer::new(VolumeGrpcService::new(volume_manager));

    if let Some(addr) = args.listen {
        let tls = load_server_tls(&ServerTlsPaths {
            cert: args.tls_cert,
            key: args.tls_key,
            client_ca: args.tls_ca,
        })?;
        let mut builder = Server::builder();
        if let Some(tls_cfg) = tls {
            builder = builder.tls_config(tls_cfg)?;
            eprintln!("rusckerd listening on https://{addr} (TLS/mTLS enabled)");
        } else {
            eprintln!("rusckerd listening on tcp://{addr}");
        }
        builder
            .add_service(node_service)
            .add_service(image_service)
            .add_service(network_service)
            .add_service(link_service)
            .add_service(volume_service)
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
        .add_service(network_service)
        .add_service(link_service)
        .add_service(volume_service)
        .serve_with_incoming(incoming)
        .await?;

    Ok(())
}
