use std::io::{self, Write};
use std::path::PathBuf;

use clap::Parser;
use hyper_util::rt::TokioIo;
use tokio::net::UnixStream;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

use ruscker::cli::{
    parse_batch_link_spec, parse_bind_mount, parse_link_endpoint, Cli, Commands, ImageCommands,
    LinkCommands, NetCommands, TopoCommands, VolumeCommands,
};
use ruscker::domain::cgroup::{parse_cpus_limit, parse_memory_limit, DEFAULT_CPU_PERIOD_US};
use ruscker::domain::topology::parse_topology_yaml;
use ruscker::grpc::tls::{load_client_tls, ClientTlsPaths};
use ruscker::proto::v1::image_service_client::ImageServiceClient;
use ruscker::proto::v1::link_service_client::LinkServiceClient;
use ruscker::proto::v1::network_service_client::NetworkServiceClient;
use ruscker::proto::v1::node_service_client::NodeServiceClient;
use ruscker::proto::v1::volume_service_client::VolumeServiceClient;
use ruscker::proto::v1::{
    exec_stream_input, exec_stream_output, AttachBridgeRequest, BatchCommand,
    BatchCreateLinksRequest, BatchCreateNodesRequest, BatchDeleteLinksRequest, BatchExecRequest,
    BatchRemoveNodesRequest, BatchStopNodesRequest, BuildImageRequest, CommitNodeRequest,
    CreateLinkRequest, CreateNetworkRequest, CreateNodeRequest, CreateVolumeRequest,
    DeleteLinkRequest, ExecRequest, ExecStart, ExecStreamInput, GetNodeStatsRequest,
    ImportImageRequest, LinkImpairment, LinkKind, ListImagesRequest, ListLinksRequest,
    ListNetworksRequest, ListNodesRequest, ListVolumesRequest, NodeStatus, PullImageRequest,
    RemoveImageRequest, RemoveNetworkRequest, RemoveNodeRequest, RemoveVolumeRequest,
    ResourceLimits, SecurityOptions, StartNodeRequest, StopNodeRequest, StreamLogsRequest,
    UpdateLinkRequest,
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

async fn connect_channel(
    endpoint: &str,
    tls_paths: &ClientTlsPaths,
) -> Result<Channel, Box<dyn std::error::Error>> {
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
        let mut ep = Endpoint::from_shared(endpoint.to_string())?;
        if let Some(tls_cfg) = load_client_tls(tls_paths)? {
            ep = ep.tls_config(tls_cfg)?;
        }
        Ok(ep.connect().await?)
    }
}

async fn run(cli: Cli) -> Result<i32, Box<dyn std::error::Error>> {
    let tls_paths = ClientTlsPaths {
        ca: cli.tls_ca,
        cert: cli.tls_cert,
        key: cli.tls_key,
        domain: cli.tls_domain,
    };
    let channel = connect_channel(&cli.endpoint, &tls_paths).await?;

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

            let memory_bytes = match args.memory.as_deref() {
                Some(m) => parse_memory_limit(m)?,
                None => 0,
            };
            let (cpu_quota_us, cpu_period_us) = match args.cpus.as_deref() {
                Some(c) => parse_cpus_limit(c)?,
                None => (0, DEFAULT_CPU_PERIOD_US),
            };
            let pids_limit = args.pids_limit.unwrap_or(0);
            let limits = (memory_bytes > 0 || cpu_quota_us > 0 || pids_limit > 0).then_some(
                ResourceLimits {
                    memory_bytes,
                    cpu_quota_us,
                    cpu_period_us,
                    pids_limit,
                },
            );

            let security =
                (!args.cap_add.is_empty() || !args.cap_drop.is_empty() || args.seccomp_unconfined)
                    .then_some(SecurityOptions {
                        cap_add: args.cap_add,
                        cap_drop: args.cap_drop,
                        seccomp_unconfined: args.seccomp_unconfined,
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
                    limits,
                    security,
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
        Commands::CreateMany(args) => {
            let mut client = NodeServiceClient::new(channel);
            let memory_bytes = match args.memory.as_deref() {
                Some(m) => parse_memory_limit(m)?,
                None => 0,
            };
            let (cpu_quota_us, cpu_period_us) = match args.cpus.as_deref() {
                Some(c) => parse_cpus_limit(c)?,
                None => (0, DEFAULT_CPU_PERIOD_US),
            };
            let pids_limit = args.pids_limit.unwrap_or(0);
            let limits = (memory_bytes > 0 || cpu_quota_us > 0 || pids_limit > 0).then_some(
                ResourceLimits {
                    memory_bytes,
                    cpu_quota_us,
                    cpu_period_us,
                    pids_limit,
                },
            );
            let rootfs = args
                .rootfs
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let image = args.image.unwrap_or_default();
            let workdir = args.workdir.unwrap_or_default();

            let nodes = args
                .names
                .into_iter()
                .map(|name| CreateNodeRequest {
                    name,
                    hostname: String::new(),
                    rootfs: rootfs.clone(),
                    image: image.clone(),
                    command: args.command.clone(),
                    env: args.env.clone(),
                    workdir: workdir.clone(),
                    mounts: Vec::new(),
                    limits,
                    security: None,
                })
                .collect();

            let res = client
                .batch_create_nodes(BatchCreateNodesRequest {
                    nodes,
                    auto_start: !args.no_start,
                })
                .await?
                .into_inner();

            let mut failed = false;
            for r in res.results {
                if r.error.is_empty() {
                    println!("{} -> {} (pid {})", r.name, r.node_id, r.pid);
                } else {
                    eprintln!("{} -> ERROR: {}", r.name, r.error);
                    failed = true;
                }
            }
            Ok(if failed { 1 } else { 0 })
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
            if args.interactive {
                use futures_util::StreamExt;
                use tokio::io::AsyncReadExt;
                use tokio::sync::mpsc;
                use tokio_stream::wrappers::ReceiverStream;

                let (tx, rx) = mpsc::channel::<ExecStreamInput>(32);
                tx.send(ExecStreamInput {
                    payload: Some(exec_stream_input::Payload::Start(ExecStart {
                        node_id: args.node,
                        command: args.command,
                        env: args.env,
                        workdir: args.workdir.unwrap_or_default(),
                    })),
                })
                .await?;

                tokio::spawn(async move {
                    let mut stdin = tokio::io::stdin();
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = stdin.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        if tx
                            .send(ExecStreamInput {
                                payload: Some(exec_stream_input::Payload::Stdin(buf[..n].to_vec())),
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                });

                let mut stream = client
                    .exec_stream(ReceiverStream::new(rx))
                    .await?
                    .into_inner();
                let mut exit_code = 0;
                while let Some(msg) = stream.next().await {
                    match msg?.payload {
                        Some(exec_stream_output::Payload::Stdout(data)) => {
                            io::stdout().write_all(&data)?;
                            io::stdout().flush()?;
                        }
                        Some(exec_stream_output::Payload::Stderr(data)) => {
                            io::stderr().write_all(&data)?;
                            io::stderr().flush()?;
                        }
                        Some(exec_stream_output::Payload::ExitCode(code)) => {
                            exit_code = code;
                        }
                        None => {}
                    }
                }
                return Ok(exit_code);
            }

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
        Commands::ExecMany(args) => {
            let mut client = NodeServiceClient::new(channel);
            let commands = args
                .commands
                .into_iter()
                .map(|cmd| BatchCommand {
                    args: vec!["/bin/sh".into(), "-c".into(), cmd],
                })
                .collect();
            let res = client
                .batch_exec(BatchExecRequest {
                    node_ids: args.nodes,
                    commands,
                    env: args.env,
                    workdir: args.workdir.unwrap_or_default(),
                })
                .await?
                .into_inner();

            let mut worst_code = 0;
            for r in res.results {
                let display_cmd = r.command.last().cloned().unwrap_or_default();
                println!("==> [{}] $ {}", r.node_id, display_cmd);
                if !r.error.is_empty() {
                    eprintln!("ERROR: {}", r.error);
                    worst_code = 125;
                } else {
                    io::stdout().write_all(&r.stdout)?;
                    io::stderr().write_all(&r.stderr)?;
                    if r.exit_code != 0 && worst_code == 0 {
                        worst_code = r.exit_code;
                    }
                }
            }
            Ok(worst_code)
        }
        Commands::Logs(args) => {
            use futures_util::StreamExt;
            let mut client = NodeServiceClient::new(channel);
            let mut stream = client
                .stream_logs(StreamLogsRequest {
                    node_id: args.node,
                    follow: args.follow,
                })
                .await?
                .into_inner();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk?;
                if chunk.is_stderr {
                    io::stderr().write_all(&chunk.data)?;
                    io::stderr().flush()?;
                } else {
                    io::stdout().write_all(&chunk.data)?;
                    io::stdout().flush()?;
                }
            }
            Ok(0)
        }
        Commands::Stats(args) => {
            let mut client = NodeServiceClient::new(channel);
            let res = client
                .get_node_stats(GetNodeStatsRequest {
                    node_id: args.node.unwrap_or_default(),
                })
                .await?
                .into_inner();

            println!(
                "{:<14} {:<16} {:<22} {:<14} {:<12}",
                "NODE ID", "NAME", "MEM USAGE / LIMIT", "CPU (ms)", "PIDS / MAX"
            );
            for s in res.stats {
                let mem_lim = if s.memory_max_bytes > 0 {
                    format!("{:.1}MiB", s.memory_max_bytes as f64 / (1024.0 * 1024.0))
                } else {
                    "unlimited".into()
                };
                let mem = format!(
                    "{:.1}MiB / {}",
                    s.memory_current_bytes as f64 / (1024.0 * 1024.0),
                    mem_lim
                );
                let cpu_ms = format!("{:.2}", s.cpu_usage_usec as f64 / 1000.0);
                let pids = if s.pids_max > 0 {
                    format!("{} / {}", s.pids_current, s.pids_max)
                } else {
                    format!("{} / max", s.pids_current)
                };
                println!(
                    "{:<14} {:<16} {:<22} {:<14} {:<12}",
                    s.node_id, s.name, mem, cpu_ms, pids
                );
            }
            Ok(0)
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
        Commands::StopMany(args) => {
            let mut client = NodeServiceClient::new(channel);
            let res = client
                .batch_stop_nodes(BatchStopNodesRequest {
                    node_ids: args.nodes,
                    timeout_seconds: args.time,
                })
                .await?
                .into_inner();
            let mut failed = false;
            for r in res.results {
                if r.error.is_empty() {
                    println!("stopped {}", r.node_id);
                } else {
                    eprintln!("{} -> ERROR: {}", r.node_id, r.error);
                    failed = true;
                }
            }
            Ok(if failed { 1 } else { 0 })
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
        Commands::RmMany(args) => {
            let mut client = NodeServiceClient::new(channel);
            let res = client
                .batch_remove_nodes(BatchRemoveNodesRequest {
                    node_ids: args.nodes,
                    force: args.force,
                })
                .await?
                .into_inner();
            let mut failed = false;
            for r in res.results {
                if r.error.is_empty() {
                    println!("removed {}", r.node_id);
                } else {
                    eprintln!("{} -> ERROR: {}", r.node_id, r.error);
                    failed = true;
                }
            }
            Ok(if failed { 1 } else { 0 })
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
                ImageCommands::Pull { reference } => {
                    let res = client
                        .pull_image(PullImageRequest { reference })
                        .await?
                        .into_inner();
                    if let Some(info) = res.image {
                        println!(
                            "Pulled {}:{} ({} layer(s))",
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
        Commands::Build(args) => {
            use futures_util::StreamExt;
            let mut client = ImageServiceClient::new(channel);
            let ctx = fs_canonical_or_raw(&args.context_dir);
            let file = args
                .file
                .map(|p| fs_canonical_or_raw(&p).to_string_lossy().into_owned())
                .unwrap_or_default();

            let mut stream = client
                .build_image(BuildImageRequest {
                    context_dir: ctx.to_string_lossy().into_owned(),
                    rusckerfile_path: file,
                    reference: args.tag,
                })
                .await?
                .into_inner();

            while let Some(progress) = stream.next().await {
                let p = progress?;
                if !p.step.is_empty() {
                    println!("{}", p.step);
                }
                if !p.log.is_empty() {
                    print!("{}", p.log);
                }
                if p.done {
                    if let Some(img) = p.image {
                        println!(
                            "Built {}:{} ({} layer(s))",
                            img.name,
                            img.tag,
                            img.layers.len()
                        );
                    }
                }
            }
            Ok(0)
        }
        Commands::Commit(args) => {
            let mut client = ImageServiceClient::new(channel);
            let res = client
                .commit_node(CommitNodeRequest {
                    node_id: args.node,
                    reference: args.reference,
                })
                .await?
                .into_inner();
            if let Some(img) = res.image {
                println!(
                    "Committed {}:{} ({} layer(s))",
                    img.name,
                    img.tag,
                    img.layers.len()
                );
            }
            Ok(0)
        }
        Commands::Net(net) => {
            let mut client = NetworkServiceClient::new(channel);
            match net.command {
                NetCommands::Create { name, subnet, nat } => {
                    let res = client
                        .create_network(CreateNetworkRequest {
                            name,
                            subnet: subnet.unwrap_or_default(),
                            enable_nat: nat,
                        })
                        .await?
                        .into_inner();
                    if let Some(n) = res.network {
                        println!("{} ({}, {})", n.name, n.bridge_name, n.subnet);
                    }
                    Ok(0)
                }
                NetCommands::Ls => {
                    let res = client
                        .list_networks(ListNetworksRequest {})
                        .await?
                        .into_inner();
                    println!(
                        "{:<16} {:<16} {:<18} {:<8}",
                        "NAME", "BRIDGE", "SUBNET", "NODES"
                    );
                    for n in res.networks {
                        println!(
                            "{:<16} {:<16} {:<18} {:<8}",
                            n.name, n.bridge_name, n.subnet, n.attached_nodes
                        );
                    }
                    Ok(0)
                }
                NetCommands::Rm { name } => {
                    let res = client
                        .remove_network(RemoveNetworkRequest { name })
                        .await?
                        .into_inner();
                    println!("{}", res.name);
                    Ok(0)
                }
            }
        }
        Commands::Link(link) => {
            let mut client = LinkServiceClient::new(channel);
            match link.command {
                LinkCommands::Create {
                    endpoint_a,
                    endpoint_b,
                    ip_a,
                    ip_b,
                    mtu,
                } => {
                    let (node_a, if_a) = parse_link_endpoint(&endpoint_a)?;
                    let (node_b, if_b) = parse_link_endpoint(&endpoint_b)?;
                    let res = client
                        .create_link(CreateLinkRequest {
                            node_a,
                            if_a,
                            ip_a: ip_a.unwrap_or_default(),
                            node_b,
                            if_b,
                            ip_b: ip_b.unwrap_or_default(),
                            mtu: mtu.unwrap_or(0),
                        })
                        .await?
                        .into_inner();
                    if let Some(l) = res.link {
                        println!("{}", l.link_id);
                    }
                    Ok(0)
                }
                LinkCommands::CreateMany { specs, mtu } => {
                    let mut links = Vec::with_capacity(specs.len());
                    for raw in specs {
                        let p = parse_batch_link_spec(&raw)?;
                        links.push(CreateLinkRequest {
                            node_a: p.node_a,
                            if_a: p.if_a,
                            ip_a: p.ip_a,
                            node_b: p.node_b,
                            if_b: p.if_b,
                            ip_b: p.ip_b,
                            mtu: mtu.unwrap_or(0),
                        });
                    }
                    let res = client
                        .batch_create_links(BatchCreateLinksRequest { links })
                        .await?
                        .into_inner();

                    let mut failed = false;
                    for r in res.results {
                        if r.error.is_empty() {
                            if let Some(l) = r.link {
                                println!(
                                    "{} ({}:{} <-> {}:{})",
                                    l.link_id, l.node_a, l.if_a, l.node_b, l.if_b
                                );
                            }
                        } else {
                            eprintln!("ERROR: {}", r.error);
                            failed = true;
                        }
                    }
                    Ok(if failed { 1 } else { 0 })
                }
                LinkCommands::Attach {
                    node,
                    network,
                    if_name,
                    ports,
                } => {
                    let res = client
                        .attach_bridge(AttachBridgeRequest {
                            node_id: node,
                            network_name: network,
                            if_name: if_name.unwrap_or_default(),
                            ports,
                        })
                        .await?
                        .into_inner();
                    if let Some(l) = res.link {
                        println!("{} ({})", l.link_id, l.ip_a);
                    }
                    Ok(0)
                }
                LinkCommands::Ls { node } => {
                    let res = client
                        .list_links(ListLinksRequest {
                            node_id: node.unwrap_or_default(),
                        })
                        .await?
                        .into_inner();
                    println!(
                        "{:<14} {:<8} {:<24} {:<24}",
                        "LINK ID", "KIND", "END A", "END B"
                    );
                    for l in res.links {
                        let kind = match LinkKind::try_from(l.kind) {
                            Ok(LinkKind::P2pVeth) => "p2p",
                            Ok(LinkKind::Bridge) => "bridge",
                            _ => "unknown",
                        };
                        let end_a = format!("{}:{} ({})", l.node_a, l.if_a, l.ip_a);
                        let end_b = if kind == "bridge" {
                            l.network_name
                        } else {
                            format!("{}:{} ({})", l.node_b, l.if_b, l.ip_b)
                        };
                        println!("{:<14} {:<8} {:<24} {:<24}", l.link_id, kind, end_a, end_b);
                    }
                    Ok(0)
                }
                LinkCommands::Rm { link_id } => {
                    let res = client
                        .delete_link(DeleteLinkRequest { link_id })
                        .await?
                        .into_inner();
                    println!("{}", res.link_id);
                    Ok(0)
                }
                LinkCommands::RmMany { link_ids } => {
                    let res = client
                        .batch_delete_links(BatchDeleteLinksRequest { link_ids })
                        .await?
                        .into_inner();
                    let mut failed = false;
                    for r in res.results {
                        if r.error.is_empty() {
                            println!("removed {}", r.link_id);
                        } else {
                            eprintln!("{} -> ERROR: {}", r.link_id, r.error);
                            failed = true;
                        }
                    }
                    Ok(if failed { 1 } else { 0 })
                }
                LinkCommands::Impair {
                    link_id,
                    delay_ms,
                    jitter_ms,
                    loss_percent,
                    rate_kbit,
                } => {
                    let res = client
                        .update_link(UpdateLinkRequest {
                            link_id,
                            impairment: Some(LinkImpairment {
                                delay_ms,
                                jitter_ms,
                                loss_percent,
                                rate_kbit,
                            }),
                            impairment_a: None,
                            impairment_b: None,
                        })
                        .await?
                        .into_inner();
                    if let Some(l) = res.link {
                        println!("updated {}", l.link_id);
                    }
                    Ok(0)
                }
            }
        }
        Commands::Topo(topo) => match topo.command {
            TopoCommands::Up { file } => {
                let yaml = std::fs::read_to_string(&file)?;
                let spec = parse_topology_yaml(&yaml)?;
                let mut net_client = NetworkServiceClient::new(channel.clone());
                let mut node_client = NodeServiceClient::new(channel.clone());
                let mut link_client = LinkServiceClient::new(channel);

                for (net_name, net_cfg) in &spec.networks {
                    let res = net_client
                        .create_network(CreateNetworkRequest {
                            name: net_name.clone(),
                            subnet: net_cfg.subnet.clone().unwrap_or_default(),
                            enable_nat: net_cfg.nat,
                        })
                        .await?
                        .into_inner();
                    if let Some(n) = res.network {
                        println!("network {} ({})", n.name, n.subnet);
                    }
                }

                for (node_name, node_cfg) in &spec.nodes {
                    let memory_bytes = match node_cfg.memory.as_deref() {
                        Some(m) => parse_memory_limit(m)?,
                        None => 0,
                    };
                    let (cpu_quota_us, cpu_period_us) = match node_cfg.cpus.as_deref() {
                        Some(c) => parse_cpus_limit(c)?,
                        None => (0, DEFAULT_CPU_PERIOD_US),
                    };
                    let pids_limit = node_cfg.pids_limit.unwrap_or(0);
                    let limits = (memory_bytes > 0 || cpu_quota_us > 0 || pids_limit > 0)
                        .then_some(ResourceLimits {
                            memory_bytes,
                            cpu_quota_us,
                            cpu_period_us,
                            pids_limit,
                        });

                    let created = node_client
                        .create_node(CreateNodeRequest {
                            name: node_name.clone(),
                            hostname: node_cfg.hostname.clone().unwrap_or_default(),
                            rootfs: String::new(),
                            image: node_cfg.image.clone(),
                            command: node_cfg.command.clone(),
                            env: node_cfg.env.clone(),
                            workdir: node_cfg.workdir.clone().unwrap_or_default(),
                            mounts: Vec::new(),
                            limits,
                            security: None,
                        })
                        .await?
                        .into_inner();

                    let started = node_client
                        .start_node(StartNodeRequest {
                            node_id: created.node_id.clone(),
                        })
                        .await?
                        .into_inner();
                    println!(
                        "node {} -> {} (pid {})",
                        node_name, started.node_id, started.pid
                    );

                    for attach in &node_cfg.networks {
                        let att = link_client
                            .attach_bridge(AttachBridgeRequest {
                                node_id: started.node_id.clone(),
                                network_name: attach.network.clone(),
                                if_name: attach.if_name.clone().unwrap_or_default(),
                                ports: attach.ports.clone(),
                            })
                            .await?
                            .into_inner();
                        if let Some(l) = att.link {
                            println!(
                                "  attached {} to {} ({})",
                                node_name, attach.network, l.ip_a
                            );
                        }
                    }
                }

                for link in &spec.links {
                    let (node_a, if_a) = parse_link_endpoint(&link.a)?;
                    let (node_b, if_b) = parse_link_endpoint(&link.b)?;
                    let res = link_client
                        .create_link(CreateLinkRequest {
                            node_a,
                            if_a,
                            ip_a: link.ip_a.clone().unwrap_or_default(),
                            node_b,
                            if_b,
                            ip_b: link.ip_b.clone().unwrap_or_default(),
                            mtu: link.mtu.unwrap_or(0),
                        })
                        .await?
                        .into_inner();
                    if let Some(l) = res.link {
                        println!("link {} ({} <-> {})", l.link_id, link.a, link.b);
                        if let Some(ref netem) = link.netem {
                            if !netem.is_clear() {
                                link_client
                                    .update_link(UpdateLinkRequest {
                                        link_id: l.link_id.clone(),
                                        impairment: Some(LinkImpairment {
                                            delay_ms: netem.delay_ms,
                                            jitter_ms: netem.jitter_ms,
                                            loss_percent: netem.loss_percent,
                                            rate_kbit: netem.rate_kbit,
                                        }),
                                        impairment_a: None,
                                        impairment_b: None,
                                    })
                                    .await?;
                                println!(
                                    "  impaired {} (delay={}ms, jitter={}ms, loss={}%, rate={}kbit)",
                                    l.link_id,
                                    netem.delay_ms,
                                    netem.jitter_ms,
                                    netem.loss_percent,
                                    netem.rate_kbit
                                );
                            }
                        }
                    }
                }

                println!("Topology '{}' is up.", spec.name);
                Ok(0)
            }
            TopoCommands::Down { file } => {
                let yaml = std::fs::read_to_string(&file)?;
                let spec = parse_topology_yaml(&yaml)?;
                let mut net_client = NetworkServiceClient::new(channel.clone());
                let mut node_client = NodeServiceClient::new(channel.clone());
                let mut link_client = LinkServiceClient::new(channel);

                for node_name in spec.nodes.keys() {
                    if let Ok(resp) = link_client
                        .list_links(ListLinksRequest {
                            node_id: node_name.clone(),
                        })
                        .await
                    {
                        for l in resp.into_inner().links {
                            let _ = link_client
                                .delete_link(DeleteLinkRequest { link_id: l.link_id })
                                .await;
                        }
                    }
                    let _ = node_client
                        .remove_node(RemoveNodeRequest {
                            node_id: node_name.clone(),
                            force: true,
                        })
                        .await;
                    println!("removed node {node_name}");
                }

                for net_name in spec.networks.keys() {
                    let _ = net_client
                        .remove_network(RemoveNetworkRequest {
                            name: net_name.clone(),
                        })
                        .await;
                    println!("removed network {net_name}");
                }

                println!("Topology '{}' is down.", spec.name);
                Ok(0)
            }
            TopoCommands::Status { file } => {
                let yaml = std::fs::read_to_string(&file)?;
                let spec = parse_topology_yaml(&yaml)?;
                let mut node_client = NodeServiceClient::new(channel.clone());
                let mut link_client = LinkServiceClient::new(channel);

                let all_nodes = node_client
                    .list_nodes(ListNodesRequest {
                        include_stopped: true,
                    })
                    .await?
                    .into_inner()
                    .nodes;

                println!("Topology: {}", spec.name);
                println!(
                    "{:<18} {:<14} {:<10} {:<8}",
                    "NODE", "NODE ID", "STATUS", "PID"
                );
                for node_name in spec.nodes.keys() {
                    if let Some(n) = all_nodes.iter().find(|n| &n.name == node_name) {
                        let status = match NodeStatus::try_from(n.status) {
                            Ok(NodeStatus::Created) => "Created",
                            Ok(NodeStatus::Running) => "Running",
                            Ok(NodeStatus::Stopped) => "Stopped",
                            Ok(NodeStatus::Failed) => "Failed",
                            _ => "Unknown",
                        };
                        println!(
                            "{:<18} {:<14} {:<10} {:<8}",
                            node_name, n.node_id, status, n.pid
                        );
                    } else {
                        println!("{:<18} {:<14} {:<10} {:<8}", node_name, "-", "Absent", 0);
                    }
                }

                let links = link_client
                    .list_links(ListLinksRequest {
                        node_id: String::new(),
                    })
                    .await?
                    .into_inner()
                    .links;
                let topo_links: Vec<_> = links
                    .into_iter()
                    .filter(|l| {
                        spec.nodes.contains_key(&l.node_a) || spec.nodes.contains_key(&l.node_b)
                    })
                    .collect();
                if !topo_links.is_empty() {
                    println!(
                        "\n{:<14} {:<8} {:<24} {:<24}",
                        "LINK ID", "KIND", "END A", "END B"
                    );
                    for l in topo_links {
                        let kind = match LinkKind::try_from(l.kind) {
                            Ok(LinkKind::P2pVeth) => "p2p",
                            Ok(LinkKind::Bridge) => "bridge",
                            _ => "unknown",
                        };
                        let end_a = format!("{}:{} ({})", l.node_a, l.if_a, l.ip_a);
                        let end_b = if kind == "bridge" {
                            l.network_name
                        } else {
                            format!("{}:{} ({})", l.node_b, l.if_b, l.ip_b)
                        };
                        println!("{:<14} {:<8} {:<24} {:<24}", l.link_id, kind, end_a, end_b);
                    }
                }
                Ok(0)
            }
            TopoCommands::Exec {
                file,
                commands,
                env,
                workdir,
            } => {
                let yaml = std::fs::read_to_string(&file)?;
                let spec = parse_topology_yaml(&yaml)?;
                let mut client = NodeServiceClient::new(channel);
                let node_ids: Vec<String> = spec.nodes.keys().cloned().collect();
                let batch_cmds = commands
                    .into_iter()
                    .map(|cmd| BatchCommand {
                        args: vec!["/bin/sh".into(), "-c".into(), cmd],
                    })
                    .collect();
                let res = client
                    .batch_exec(BatchExecRequest {
                        node_ids,
                        commands: batch_cmds,
                        env,
                        workdir: workdir.unwrap_or_default(),
                    })
                    .await?
                    .into_inner();

                let mut worst_code = 0;
                for r in res.results {
                    let display_cmd = r.command.last().cloned().unwrap_or_default();
                    println!("==> [{}] $ {}", r.node_id, display_cmd);
                    if !r.error.is_empty() {
                        eprintln!("ERROR: {}", r.error);
                        worst_code = 125;
                    } else {
                        io::stdout().write_all(&r.stdout)?;
                        io::stderr().write_all(&r.stderr)?;
                        if r.exit_code != 0 && worst_code == 0 {
                            worst_code = r.exit_code;
                        }
                    }
                }
                Ok(worst_code)
            }
        },
        Commands::Volume(vol) => {
            let mut client = VolumeServiceClient::new(channel);
            match vol.command {
                VolumeCommands::Create { name } => {
                    let res = client
                        .create_volume(CreateVolumeRequest { name })
                        .await?
                        .into_inner();
                    if let Some(v) = res.volume {
                        println!("{} ({})", v.name, v.mountpoint);
                    }
                    Ok(0)
                }
                VolumeCommands::Ls => {
                    let res = client
                        .list_volumes(ListVolumesRequest {})
                        .await?
                        .into_inner();
                    println!("{:<20} MOUNTPOINT", "NAME");
                    for v in res.volumes {
                        println!("{:<20} {}", v.name, v.mountpoint);
                    }
                    Ok(0)
                }
                VolumeCommands::Rm { force, name } => {
                    let res = client
                        .remove_volume(RemoveVolumeRequest { name, force })
                        .await?
                        .into_inner();
                    println!("{}", res.name);
                    Ok(0)
                }
            }
        }
    }
}

fn fs_canonical_or_raw(path: &std::path::Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
