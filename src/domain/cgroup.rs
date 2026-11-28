use serde::{Deserialize, Serialize};

use crate::domain::error::{DomainError, DomainResult};

pub const DEFAULT_CPU_PERIOD_US: u64 = 100_000;

/// Live resource usage snapshot read from `cgroups v2` for a node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CgroupStats {
    pub memory_current_bytes: u64,
    pub memory_max_bytes: u64,
    pub cpu_usage_usec: u64,
    pub pids_current: u64,
    pub pids_max: u64,
}

/// Parse `usage_usec <N>` from a `cgroups v2` `cpu.stat` file.
pub fn parse_cpu_usage_usec(cpu_stat: &str) -> u64 {
    for line in cpu_stat.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() == Some("usage_usec") {
            if let Some(val) = parts.next() {
                if let Ok(n) = val.parse::<u64>() {
                    return n;
                }
            }
        }
    }
    0
}

/// Parse a `cgroups v2` numeric file (`"max"` or invalid values map to `0`).
pub fn parse_cgroup_u64(raw: &str) -> u64 {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("max") {
        0
    } else {
        t.parse::<u64>().unwrap_or(0)
    }
}

/// Validated `cgroups v2` resource limits for a node (Spec 0005).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceLimits {
    pub memory_bytes: Option<u64>,
    pub cpu_quota_us: Option<u64>,
    #[serde(default = "default_cpu_period")]
    pub cpu_period_us: u64,
    pub pids_limit: Option<u64>,
}

fn default_cpu_period() -> u64 {
    DEFAULT_CPU_PERIOD_US
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            memory_bytes: None,
            cpu_quota_us: None,
            cpu_period_us: DEFAULT_CPU_PERIOD_US,
            pids_limit: None,
        }
    }
}

impl ResourceLimits {
    pub fn is_empty(&self) -> bool {
        self.memory_bytes.is_none() && self.cpu_quota_us.is_none() && self.pids_limit.is_none()
    }

    pub fn validate(&self) -> DomainResult<()> {
        if self.memory_bytes == Some(0) {
            return Err(DomainError::InvalidConfig(
                "memory limit must be > 0 bytes".into(),
            ));
        }
        if self.cpu_quota_us == Some(0) || self.cpu_period_us == 0 {
            return Err(DomainError::InvalidConfig(
                "cpu quota and period must be > 0".into(),
            ));
        }
        if self.pids_limit == Some(0) {
            return Err(DomainError::InvalidConfig("pids limit must be > 0".into()));
        }
        Ok(())
    }
}

/// Parse a memory limit string like `256m`, `1g`, `512k`, or raw bytes.
pub fn parse_memory_limit(input: &str) -> DomainResult<u64> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(DomainError::InvalidConfig(
            "memory limit must not be empty".into(),
        ));
    }

    let (num_str, multiplier) = match trimmed.chars().last() {
        Some('k' | 'K') => (&trimmed[..trimmed.len() - 1], 1024u64),
        Some('m' | 'M') => (&trimmed[..trimmed.len() - 1], 1024u64 * 1024),
        Some('g' | 'G') => (&trimmed[..trimmed.len() - 1], 1024u64 * 1024 * 1024),
        _ => (trimmed, 1u64),
    };

    let value: u64 = num_str.parse().map_err(|_| {
        DomainError::InvalidConfig(format!(
            "invalid memory limit '{input}': expected <N>[k|m|g]"
        ))
    })?;
    if value == 0 {
        return Err(DomainError::InvalidConfig(
            "memory limit must be > 0".into(),
        ));
    }
    value
        .checked_mul(multiplier)
        .ok_or_else(|| DomainError::InvalidConfig(format!("memory limit '{input}' overflows u64")))
}

/// Parse a `--cpus` float (e.g. `0.5`, `2.0`) into `(quota_us, period_us)`.
pub fn parse_cpus_limit(input: &str) -> DomainResult<(u64, u64)> {
    let cpus: f64 = input.trim().parse().map_err(|_| {
        DomainError::InvalidConfig(format!(
            "invalid cpus value '{input}': expected positive float"
        ))
    })?;
    if !cpus.is_finite() || cpus <= 0.0 {
        return Err(DomainError::InvalidConfig(format!(
            "cpus value '{input}' must be finite and > 0"
        )));
    }
    let quota = (cpus * DEFAULT_CPU_PERIOD_US as f64).round() as u64;
    if quota == 0 {
        return Err(DomainError::InvalidConfig(format!(
            "cpus value '{input}' is too small"
        )));
    }
    Ok((quota, DEFAULT_CPU_PERIOD_US))
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use crate::domain::cgroup::ResourceLimits;
    use crate::domain::error::{DomainError, DomainResult};
    use crate::domain::ports::CgroupOps;

    #[derive(Default)]
    pub struct FakeCgroupOps {
        pub applied: Mutex<HashMap<String, (i32, ResourceLimits)>>,
        pub fail_apply: Mutex<bool>,
    }

    impl CgroupOps for FakeCgroupOps {
        fn apply_limits(
            &self,
            node_id: &str,
            pid: i32,
            limits: &ResourceLimits,
        ) -> DomainResult<()> {
            if *self.fail_apply.lock().unwrap() {
                return Err(DomainError::System("cgroup apply failed".into()));
            }
            self.applied
                .lock()
                .unwrap()
                .insert(node_id.to_string(), (pid, limits.clone()));
            Ok(())
        }

        fn remove_cgroup(&self, node_id: &str) -> DomainResult<()> {
            self.applied.lock().unwrap().remove(node_id);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_cpus_limit, parse_memory_limit, ResourceLimits, DEFAULT_CPU_PERIOD_US};
    use crate::domain::error::DomainError;

    #[test]
    fn parses_memory_limits_with_units_and_rejects_invalid() {
        assert_eq!(parse_memory_limit("256m").unwrap(), 256 * 1024 * 1024);
        assert_eq!(parse_memory_limit("1G").unwrap(), 1024 * 1024 * 1024);
        assert_eq!(parse_memory_limit("512k").unwrap(), 512 * 1024);
        assert_eq!(parse_memory_limit("4096").unwrap(), 4096);

        assert!(matches!(
            parse_memory_limit("0"),
            Err(DomainError::InvalidConfig(_))
        ));
        assert!(matches!(
            parse_memory_limit("abc"),
            Err(DomainError::InvalidConfig(_))
        ));
    }

    #[test]
    fn parses_cpus_limit_into_quota_and_period() {
        assert_eq!(
            parse_cpus_limit("0.5").unwrap(),
            (50_000, DEFAULT_CPU_PERIOD_US)
        );
        assert_eq!(
            parse_cpus_limit("2.0").unwrap(),
            (200_000, DEFAULT_CPU_PERIOD_US)
        );
        assert!(matches!(
            parse_cpus_limit("0"),
            Err(DomainError::InvalidConfig(_))
        ));
        assert!(matches!(
            parse_cpus_limit("-1.0"),
            Err(DomainError::InvalidConfig(_))
        ));
    }

    #[test]
    fn validates_resource_limits() {
        let ok = ResourceLimits {
            memory_bytes: Some(64 * 1024 * 1024),
            cpu_quota_us: Some(50_000),
            cpu_period_us: DEFAULT_CPU_PERIOD_US,
            pids_limit: Some(32),
        };
        assert!(ok.validate().is_ok());

        let zero_mem = ResourceLimits {
            memory_bytes: Some(0),
            ..Default::default()
        };
        assert!(matches!(
            zero_mem.validate(),
            Err(DomainError::InvalidConfig(_))
        ));
    }
}
