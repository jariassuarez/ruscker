//! Thin gRPC CLI client layer (`ruscker`).
//!
//! Zero syscalls, zero filesystem or netlink logic, zero business rules.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::proto::v1::BindMount;

pub const DEFAULT_ENDPOINT: &str = "unix:///run/ruscker/rusckerd.sock";

#[derive(Debug, Parser)]
#[command(
    name = "ruscker",
    version,
    about = "Thin gRPC CLI client for the rusckerd container runtime"
)]
pub struct Cli {
    /// Daemon gRPC endpoint (e.g. unix:///run/ruscker/rusckerd.sock or http://127.0.0.1:50051)
    #[arg(long, global = true, default_value = DEFAULT_ENDPOINT)]
    pub endpoint: String,

    /// CA certificate PEM path for verifying remote TLS daemon
    #[arg(long, global = true)]
    pub tls_ca: Option<PathBuf>,

    /// Client certificate PEM path for mTLS authentication
    #[arg(long, global = true)]
    pub tls_cert: Option<PathBuf>,

    /// Client private key PEM path for mTLS authentication
    #[arg(long, global = true)]
    pub tls_key: Option<PathBuf>,

    /// Expected TLS server domain name (SNI)
    #[arg(long, global = true)]
    pub tls_domain: Option<String>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Create and start a new isolated node
    Run(RunArgs),
    /// List nodes
    Ps(PsArgs),
    /// Execute a command inside a running node
    Exec(ExecArgs),
    /// Stop a running node
    Stop(StopArgs),
    /// Remove a node
    Rm(RmArgs),
    /// Stream stdout/stderr logs from a node
    Logs(LogsArgs),
    /// Manage local container images
    Image(ImageArgs),
    /// Build a custom image from a Rusckerfile
    Build(BuildArgs),
    /// Manage bridge networks
    Net(NetArgs),
    /// Manage point-to-point veth and bridge links
    Link(LinkArgs),
    /// Deploy or tear down a declarative YAML topology
    Topo(TopoArgs),
}

#[derive(Debug, Args)]
pub struct TopoArgs {
    #[command(subcommand)]
    pub command: TopoCommands,
}

#[derive(Debug, Subcommand)]
pub enum TopoCommands {
    /// Deploy all networks, nodes, and links defined in a YAML topology file
    Up {
        /// Path to topology YAML file
        file: PathBuf,
    },
    /// Tear down all links, nodes, and networks defined in a YAML topology file
    Down {
        /// Path to topology YAML file
        file: PathBuf,
    },
}

#[derive(Debug, Args)]
pub struct BuildArgs {
    /// Target image tag (<name>:<tag>)
    #[arg(short = 't', long = "tag")]
    pub tag: String,

    /// Path to Rusckerfile (defaults to <context_dir>/Rusckerfile)
    #[arg(short = 'f', long = "file")]
    pub file: Option<PathBuf>,

    /// Build context directory
    pub context_dir: PathBuf,
}

#[derive(Debug, Args)]
pub struct NetArgs {
    #[command(subcommand)]
    pub command: NetCommands,
}

#[derive(Debug, Subcommand)]
pub enum NetCommands {
    /// Create a Linux bridge network
    Create {
        /// Network name
        name: String,
        /// Optional IPv4 CIDR subnet (e.g. 172.25.0.0/24)
        #[arg(long)]
        subnet: Option<String>,
        /// Enable outbound NAT masquerading via nftables
        #[arg(long, default_value_t = false)]
        nat: bool,
    },
    /// List bridge networks
    Ls,
    /// Remove a bridge network
    Rm {
        /// Network name
        name: String,
    },
}

#[derive(Debug, Args)]
pub struct LinkArgs {
    #[command(subcommand)]
    pub command: LinkCommands,
}

#[derive(Debug, Subcommand)]
pub enum LinkCommands {
    /// Create a direct point-to-point veth link between two running nodes
    Create {
        /// Endpoint A (<node>:<ifname>, e.g. node-a:eth1)
        endpoint_a: String,
        /// Endpoint B (<node>:<ifname>, e.g. node-b:eth1)
        endpoint_b: String,
        /// Optional IPv4/CIDR for endpoint A (e.g. 10.0.0.1/30)
        #[arg(long)]
        ip_a: Option<String>,
        /// Optional IPv4/CIDR for endpoint B (e.g. 10.0.0.2/30)
        #[arg(long)]
        ip_b: Option<String>,
        /// Optional MTU (e.g. 1500)
        #[arg(long)]
        mtu: Option<u32>,
    },
    /// Attach a running node to a bridge network with IPAM allocation
    Attach {
        /// Node ID or name
        node: String,
        /// Bridge network name
        network: String,
        /// Optional interface name inside node (defaults to eth0)
        #[arg(long)]
        if_name: Option<String>,
        /// Publish host:container TCP ports via nftables DNAT (e.g. -p 8080:80)
        #[arg(short = 'p', long = "publish")]
        ports: Vec<String>,
    },
    /// List active links
    Ls {
        /// Optional node ID or name filter
        #[arg(long)]
        node: Option<String>,
    },
    /// Delete a link
    Rm {
        /// Link ID
        link_id: String,
    },
    /// Apply or clear tc netem impairment (delay, jitter, loss, rate) on a link
    Impair {
        /// Link ID
        link_id: String,
        /// One-way latency in milliseconds
        #[arg(long = "delay-ms", default_value_t = 0.0)]
        delay_ms: f64,
        /// Latency jitter in milliseconds (requires --delay-ms > 0)
        #[arg(long = "jitter-ms", default_value_t = 0.0)]
        jitter_ms: f64,
        /// Packet loss percentage (0..=100)
        #[arg(long = "loss", default_value_t = 0.0)]
        loss_percent: f64,
        /// Bandwidth rate limit in kbit/s
        #[arg(long = "rate-kbit", default_value_t = 0)]
        rate_kbit: u64,
    },
}

#[derive(Debug, Args)]
pub struct ImageArgs {
    #[command(subcommand)]
    pub command: ImageCommands,
}

#[derive(Debug, Subcommand)]
pub enum ImageCommands {
    /// Import a rootfs tarball (.tar or .tar.gz) as a local image
    Import {
        /// Path to the rootfs tarball
        tarball: PathBuf,
        /// Target image reference (<name>:<tag>)
        reference: String,
    },
    /// Pull an OCI image from a remote registry (Docker Hub, GHCR, etc.)
    Pull {
        /// OCI image reference (e.g. alpine:3.21 or ghcr.io/org/app:v1)
        reference: String,
    },
    /// List local images
    Ls,
    /// Remove a local image
    Rm {
        /// Force removal even if referenced by a node
        #[arg(short = 'f', long = "force", default_value_t = false)]
        force: bool,
        /// Image reference (<name>:<tag>)
        reference: String,
    },
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// Node name (defaults to a generated name if omitted)
    #[arg(long)]
    pub name: Option<String>,

    /// Hostname inside the node (defaults to node name)
    #[arg(long)]
    pub hostname: Option<String>,

    /// Path to a raw root filesystem directory (alternative to --image)
    #[arg(long, conflicts_with = "image")]
    pub rootfs: Option<PathBuf>,

    /// Local image reference (<name>:<tag>) mounted via overlayfs
    #[arg(long, conflicts_with = "rootfs")]
    pub image: Option<String>,

    /// Environment variables (KEY=VALUE)
    #[arg(short = 'e', long = "env")]
    pub env: Vec<String>,

    /// Working directory inside the node
    #[arg(short = 'w', long = "workdir")]
    pub workdir: Option<String>,

    /// Bind mounts (SRC:DST[:ro])
    #[arg(short = 'v', long = "volume")]
    pub mounts: Vec<String>,

    /// Memory limit (e.g. 256m, 1g)
    #[arg(long)]
    pub memory: Option<String>,

    /// CPU quota in cores (e.g. 0.5, 2.0)
    #[arg(long)]
    pub cpus: Option<String>,

    /// Maximum number of processes/threads in the node
    #[arg(long = "pids-limit")]
    pub pids_limit: Option<u64>,

    /// Command and arguments to run inside the node (optional when --image defines CMD)
    #[arg(trailing_var_arg = true)]
    pub command: Vec<String>,
}

#[derive(Debug, Args)]
pub struct LogsArgs {
    /// Follow live log output while the node is running
    #[arg(short = 'f', long = "follow", default_value_t = false)]
    pub follow: bool,

    /// Node ID or name
    pub node: String,
}

#[derive(Debug, Args)]
pub struct PsArgs {
    /// Include stopped and created nodes
    #[arg(short = 'a', long = "all", default_value_t = false)]
    pub all: bool,
}

#[derive(Debug, Args)]
pub struct ExecArgs {
    /// Stream stdin/stdout/stderr over bidirectional gRPC ExecStream
    #[arg(short = 'i', long = "interactive", default_value_t = false)]
    pub interactive: bool,

    /// Environment variables (KEY=VALUE)
    #[arg(short = 'e', long = "env")]
    pub env: Vec<String>,

    /// Working directory inside the node
    #[arg(short = 'w', long = "workdir")]
    pub workdir: Option<String>,

    /// Node ID or name
    pub node: String,

    /// Command and arguments to execute
    #[arg(required = true, trailing_var_arg = true)]
    pub command: Vec<String>,
}

#[derive(Debug, Args)]
pub struct StopArgs {
    /// Grace period in seconds before SIGKILL
    #[arg(short = 't', long = "time", default_value_t = 10)]
    pub time: u32,

    /// Node ID or name
    pub node: String,
}

#[derive(Debug, Args)]
pub struct RmArgs {
    /// Force removal of a running node
    #[arg(short = 'f', long = "force", default_value_t = false)]
    pub force: bool,

    /// Node ID or name
    pub node: String,
}

/// Parse a `-v SRC:DST[:ro|rw]` bind mount flag into a Protobuf `BindMount`.
pub fn parse_bind_mount(spec: &str) -> Result<BindMount, String> {
    let parts: Vec<&str> = spec.split(':').collect();
    match parts.as_slice() {
        [src, dst] if !src.is_empty() && !dst.is_empty() => Ok(BindMount {
            source: (*src).to_string(),
            target: (*dst).to_string(),
            read_only: false,
        }),
        [src, dst, mode] if !src.is_empty() && !dst.is_empty() => {
            let read_only = match *mode {
                "ro" => true,
                "rw" => false,
                other => return Err(format!("invalid mount mode '{other}': expected ro or rw")),
            };
            Ok(BindMount {
                source: (*src).to_string(),
                target: (*dst).to_string(),
                read_only,
            })
        }
        _ => Err(format!(
            "invalid bind mount '{spec}': expected SRC:DST[:ro|rw]"
        )),
    }
}

/// Parse a `<node>:<ifname>` link endpoint argument.
pub fn parse_link_endpoint(spec: &str) -> Result<(String, String), String> {
    let Some((node, ifname)) = spec.split_once(':') else {
        return Err(format!(
            "invalid link endpoint '{spec}': expected <node>:<ifname>"
        ));
    };
    if node.is_empty() || ifname.is_empty() || ifname.contains(':') {
        return Err(format!(
            "invalid link endpoint '{spec}': expected <node>:<ifname>"
        ));
    }
    Ok((node.to_string(), ifname.to_string()))
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{parse_bind_mount, parse_link_endpoint, Cli, Commands, DEFAULT_ENDPOINT};

    #[test]
    fn parses_run_subcommand_with_flags() {
        let cli = Cli::try_parse_from([
            "ruscker",
            "run",
            "--name",
            "n1",
            "--rootfs",
            "/tmp/rootfs",
            "-e",
            "A=1",
            "-v",
            "/host:/mnt:ro",
            "/bin/sh",
            "-c",
            "echo hi",
        ])
        .unwrap();

        assert_eq!(cli.endpoint, DEFAULT_ENDPOINT);
        match cli.command {
            Commands::Run(args) => {
                assert_eq!(args.name.as_deref(), Some("n1"));
                assert_eq!(args.env, vec!["A=1"]);
                assert_eq!(args.mounts, vec!["/host:/mnt:ro"]);
                assert_eq!(args.command, vec!["/bin/sh", "-c", "echo hi"]);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parses_bind_mount_modes_and_rejects_invalid() {
        let rw = parse_bind_mount("/a:/b").unwrap();
        assert!(!rw.read_only);
        assert_eq!(rw.source, "/a");
        assert_eq!(rw.target, "/b");

        let ro = parse_bind_mount("/a:/b:ro").unwrap();
        assert!(ro.read_only);

        assert!(parse_bind_mount("/only_one").is_err());
        assert!(parse_bind_mount("/a:/b:invalid").is_err());
    }

    #[test]
    fn parses_link_endpoint_and_rejects_invalid() {
        assert_eq!(
            parse_link_endpoint("node-a:eth1").unwrap(),
            ("node-a".into(), "eth1".into())
        );
        assert!(parse_link_endpoint("missing_colon").is_err());
        assert!(parse_link_endpoint(":eth1").is_err());
        assert!(parse_link_endpoint("a:b:c").is_err());
    }
}
