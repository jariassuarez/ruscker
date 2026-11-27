use std::io::{self, Write};
use std::path::PathBuf;

use clap::Parser;
use hyper_util::rt::TokioIo;
use tokio::net::UnixStream;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

use ruscker::cli::{parse_bind_mount, Cli, Commands, ImageCommands};
use ruscker::proto::v1::image_service_client::ImageServiceClient;
use ruscker::proto::v1::node_service_client::NodeServiceClient;
use ruscker::proto::v1::{
    CreateNodeRequest, ExecRequest, ImportImageRequest, ListImagesRequest, ListNodesRequest,
    NodeStatus, RemoveImageRequest, RemoveNodeRequest, StartNodeRequest, StopNodeRequest,
};

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let exit_code = match run(cli).await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("ruscker error: {err}");
            125
        }
    };
    std::process::exit(exit_code);
}

async fn connect_channel(endpoint: &str) -> Result<Channel, Box<dyn std::error::Error>> {
    if let Some(socket_path) = endpoint.strip_prefix("unix://") {
        let path = PathBuf::from(socket_path);
        let channel = Endpoint::try_from("http://[::]:50051")?
            .connect_with_connector(service_fn(move |_: Uri| {
                let path = path.clone();
                async move {
                    let stream = UnixStream::connect(path).await?;
                    Ok::<_, std::io::Error>(TokioIo::new(stream))
                }
            }))
            .await?;
        Ok(channel)
    } else {
        Ok(Endpoint::from_shared(endpoint.to_string())?
            .connect()
            .await?)
    }
}

async fn run(cli: Cli) -> Result<i32, Box<dyn std::error::Error>> {
    let channel = connect_channel(&cli.endpoint).await?;

    match cli.command {
        Commands::Run(args) => {
            let mut client = NodeServiceClient::new(channel);
            let mounts = args
                .mounts
                .iter()
                .map(|m| parse_bind_mount(m))
                .collect::<Result<Vec<_>, _>>()?;
            let name = args.name.unwrap_or_else(|| {
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                format!("node-{ts}")
            });

            let created = client
                .create_node(CreateNodeRequest {
                    name,
                    hostname: args.hostname.unwrap_or_default(),
                    rootfs: args
                        .rootfs
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    image: args.image.unwrap_or_default(),
                    command: args.command,
                    env: args.env,
                    workdir: args.workdir.unwrap_or_default(),
                    mounts,
                })
                .await?
                .into_inner();

            let started = client
                .start_node(StartNodeRequest {
                    node_id: created.node_id.clone(),
                })
                .await?
                .into_inner();

            println!("{} (pid {})", started.node_id, started.pid);
            Ok(0)
        }
        Commands::Ps(args) => {
            let mut client = NodeServiceClient::new(channel);
            let res = client
                .list_nodes(ListNodesRequest {
                    include_stopped: args.all,
                })
                .await?
                .into_inner();

            println!(
                "{:<14} {:<18} {:<10} {:<8}",
                "NODE ID", "NAME", "STATUS", "PID"
            );
            for n in res.nodes {
                let status = match NodeStatus::try_from(n.status) {
                    Ok(NodeStatus::Created) => "Created",
                    Ok(NodeStatus::Running) => "Running",
                    Ok(NodeStatus::Stopped) => "Stopped",
                    Ok(NodeStatus::Failed) => "Failed",
                    _ => "Unknown",
                };
                println!(
                    "{:<14} {:<18} {:<10} {:<8}",
                    n.node_id, n.name, status, n.pid
                );
            }
            Ok(0)
        }
        Commands::Exec(args) => {
            let mut client = NodeServiceClient::new(channel);
            let res = client
                .exec(ExecRequest {
                    node_id: args.node,
                    command: args.command,
                    env: args.env,
                    workdir: args.workdir.unwrap_or_default(),
                })
                .await?
                .into_inner();

            io::stdout().write_all(&res.stdout)?;
            io::stderr().write_all(&res.stderr)?;
            Ok(res.exit_code)
        }
        Commands::Stop(args) => {
            let mut client = NodeServiceClient::new(channel);
            let res = client
                .stop_node(StopNodeRequest {
                    node_id: args.node,
                    timeout_seconds: args.time,
                })
                .await?
                .into_inner();
            println!("{}", res.node_id);
            Ok(0)
        }
        Commands::Rm(args) => {
            let mut client = NodeServiceClient::new(channel);
            let res = client
                .remove_node(RemoveNodeRequest {
                    node_id: args.node,
                    force: args.force,
                })
                .await?
                .into_inner();
            println!("{}", res.node_id);
            Ok(0)
        }
        Commands::Image(img) => {
            let mut client = ImageServiceClient::new(channel);
            match img.command {
                ImageCommands::Import { tarball, reference } => {
                    let abs = fs_canonical_or_raw(&tarball);
                    let res = client
                        .import_image(ImportImageRequest {
                            tarball_path: abs.to_string_lossy().into_owned(),
                            reference,
                        })
                        .await?
                        .into_inner();
                    if let Some(info) = res.image {
                        println!(
                            "{}:{} ({} layer(s))",
                            info.name,
                            info.tag,
                            info.layers.len()
                        );
                    }
                    Ok(0)
                }
                ImageCommands::Ls => {
                    let res = client.list_images(ListImagesRequest {}).await?.into_inner();
                    println!("{:<20} {:<12} {:<8}", "NAME", "TAG", "LAYERS");
                    for info in res.images {
                        println!(
                            "{:<20} {:<12} {:<8}",
                            info.name,
                            info.tag,
                            info.layers.len()
                        );
                    }
                    Ok(0)
                }
                ImageCommands::Rm { force, reference } => {
                    let res = client
                        .remove_image(RemoveImageRequest { reference, force })
                        .await?
                        .into_inner();
                    println!("{}", res.reference);
                    Ok(0)
                }
            }
        }
    }
}

fn fs_canonical_or_raw(path: &std::path::Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
