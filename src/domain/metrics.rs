//! Pure Prometheus text exposition format (`0.0.4`) renderer for `rusckerd`.

use std::fmt::Write;

use crate::domain::cgroup::CgroupStats;
use crate::domain::ports::{NodeRecord, NodeStatus};

/// Render daemon node counts and per-node `cgroups v2` telemetry in Prometheus text format.
pub fn render_prometheus_metrics(
    all_nodes: &[NodeRecord],
    running_stats: &[(NodeRecord, CgroupStats)],
) -> String {
    let mut running = 0usize;
    let mut stopped = 0usize;
    let mut created = 0usize;
    let mut failed = 0usize;

    for n in all_nodes {
        match n.status {
            NodeStatus::Running => running += 1,
            NodeStatus::Stopped => stopped += 1,
            NodeStatus::Created => created += 1,
            NodeStatus::Failed => failed += 1,
        }
    }

    let mut out = String::new();
    let _ = writeln!(out, "# HELP ruscker_nodes_total Number of nodes by status.");
    let _ = writeln!(out, "# TYPE ruscker_nodes_total gauge");
    let _ = writeln!(out, "ruscker_nodes_total{{status=\"running\"}} {running}");
    let _ = writeln!(out, "ruscker_nodes_total{{status=\"stopped\"}} {stopped}");
    let _ = writeln!(out, "ruscker_nodes_total{{status=\"created\"}} {created}");
    let _ = writeln!(out, "ruscker_nodes_total{{status=\"failed\"}} {failed}");

    let _ = writeln!(
        out,
        "# HELP ruscker_node_memory_bytes Current memory usage in bytes from cgroups v2."
    );
    let _ = writeln!(out, "# TYPE ruscker_node_memory_bytes gauge");
    for (node, s) in running_stats {
        let id = escape_label(&node.node_id);
        let name = escape_label(&node.name);
        let _ = writeln!(
            out,
            "ruscker_node_memory_bytes{{node_id=\"{id}\",name=\"{name}\"}} {}",
            s.memory_current_bytes
        );
    }

    let _ = writeln!(
        out,
        "# HELP ruscker_node_memory_limit_bytes Configured memory limit in bytes (0 = unlimited)."
    );
    let _ = writeln!(out, "# TYPE ruscker_node_memory_limit_bytes gauge");
    for (node, s) in running_stats {
        let id = escape_label(&node.node_id);
        let name = escape_label(&node.name);
        let _ = writeln!(
            out,
            "ruscker_node_memory_limit_bytes{{node_id=\"{id}\",name=\"{name}\"}} {}",
            s.memory_max_bytes
        );
    }

    let _ = writeln!(
        out,
        "# HELP ruscker_node_cpu_usage_usec_total Cumulative CPU usage in microseconds."
    );
    let _ = writeln!(out, "# TYPE ruscker_node_cpu_usage_usec_total counter");
    for (node, s) in running_stats {
        let id = escape_label(&node.node_id);
        let name = escape_label(&node.name);
        let _ = writeln!(
            out,
            "ruscker_node_cpu_usage_usec_total{{node_id=\"{id}\",name=\"{name}\"}} {}",
            s.cpu_usage_usec
        );
    }

    let _ = writeln!(
        out,
        "# HELP ruscker_node_pids_current Current number of processes/threads in the node."
    );
    let _ = writeln!(out, "# TYPE ruscker_node_pids_current gauge");
    for (node, s) in running_stats {
        let id = escape_label(&node.node_id);
        let name = escape_label(&node.name);
        let _ = writeln!(
            out,
            "ruscker_node_pids_current{{node_id=\"{id}\",name=\"{name}\"}} {}",
            s.pids_current
        );
    }

    out
}

fn escape_label(val: &str) -> String {
    val.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::render_prometheus_metrics;
    use crate::domain::cgroup::CgroupStats;
    use crate::domain::ports::{NodeRecord, NodeStatus};

    fn sample_node(id: &str, name: &str, status: NodeStatus) -> NodeRecord {
        NodeRecord {
            node_id: id.into(),
            name: name.into(),
            hostname: name.into(),
            rootfs: PathBuf::from("/tmp/r"),
            image: None,
            overlay_mounted: false,
            limits: Default::default(),
            security: Default::default(),
            command: vec!["/bin/sh".into()],
            env: vec![],
            workdir: PathBuf::from("/"),
            mounts: vec![],
            status,
            pid: (status == NodeStatus::Running).then_some(100),
            exit_code: None,
        }
    }

    #[test]
    fn renders_valid_prometheus_metrics_exposition() {
        let n1 = sample_node("aaa111", "web", NodeStatus::Running);
        let n2 = sample_node("bbb222", "old", NodeStatus::Stopped);
        let stats = vec![(
            n1.clone(),
            CgroupStats {
                memory_current_bytes: 2_097_152,
                memory_max_bytes: 67_108_864,
                cpu_usage_usec: 12_345,
                pids_current: 4,
                pids_max: 64,
            },
        )];
        let text = render_prometheus_metrics(&[n1, n2], &stats);
        assert!(text.contains("ruscker_nodes_total{status=\"running\"} 1"));
        assert!(text.contains("ruscker_nodes_total{status=\"stopped\"} 1"));
        assert!(text.contains("ruscker_node_memory_bytes{node_id=\"aaa111\",name=\"web\"} 2097152"));
        assert!(text
            .contains("ruscker_node_cpu_usage_usec_total{node_id=\"aaa111\",name=\"web\"} 12345"));
        assert!(text.contains("ruscker_node_pids_current{node_id=\"aaa111\",name=\"web\"} 4"));
    }
}
