//! Link impairment (`tc netem`) specification, validation, and command argument builder.

use serde::{Deserialize, Serialize};

use crate::domain::error::{DomainError, DomainResult};

/// Validated `tc netem` link impairment parameters.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NetemSpec {
    pub delay_ms: f64,
    pub jitter_ms: f64,
    pub loss_percent: f64,
    pub rate_kbit: u64,
}

impl NetemSpec {
    pub fn validate(&self) -> DomainResult<()> {
        if !self.delay_ms.is_finite() || self.delay_ms < 0.0 {
            return Err(DomainError::InvalidConfig(
                "delay_ms must be finite and >= 0".into(),
            ));
        }
        if !self.jitter_ms.is_finite() || self.jitter_ms < 0.0 {
            return Err(DomainError::InvalidConfig(
                "jitter_ms must be finite and >= 0".into(),
            ));
        }
        if self.jitter_ms > 0.0 && self.delay_ms == 0.0 {
            return Err(DomainError::InvalidConfig(
                "jitter_ms requires delay_ms > 0".into(),
            ));
        }
        if !self.loss_percent.is_finite() || !(0.0..=100.0).contains(&self.loss_percent) {
            return Err(DomainError::InvalidConfig(
                "loss_percent must be between 0 and 100".into(),
            ));
        }
        Ok(())
    }

    pub fn is_clear(&self) -> bool {
        self.delay_ms == 0.0
            && self.jitter_ms == 0.0
            && self.loss_percent == 0.0
            && self.rate_kbit == 0
    }
}

/// Build `tc` CLI arguments for applying (or clearing) a `netem` qdisc on `if_name`.
pub fn build_tc_netem_args(if_name: &str, spec: &NetemSpec) -> Vec<String> {
    if spec.is_clear() {
        return vec![
            "qdisc".into(),
            "del".into(),
            "dev".into(),
            if_name.into(),
            "root".into(),
        ];
    }

    let mut args = vec![
        "qdisc".into(),
        "replace".into(),
        "dev".into(),
        if_name.into(),
        "root".into(),
        "netem".into(),
    ];

    if spec.delay_ms > 0.0 {
        args.push("delay".into());
        args.push(format!("{:.3}ms", spec.delay_ms));
        if spec.jitter_ms > 0.0 {
            args.push(format!("{:.3}ms", spec.jitter_ms));
        }
    }
    if spec.loss_percent > 0.0 {
        args.push("loss".into());
        args.push(format!("{:.3}%", spec.loss_percent));
    }
    if spec.rate_kbit > 0 {
        args.push("rate".into());
        args.push(format!("{}kbit", spec.rate_kbit));
    }

    args
}

#[cfg(test)]
mod tests {
    use super::{build_tc_netem_args, NetemSpec};
    use crate::domain::error::DomainError;

    #[test]
    fn validates_netem_bounds_and_builds_tc_args() {
        let spec = NetemSpec {
            delay_ms: 25.0,
            jitter_ms: 5.0,
            loss_percent: 1.5,
            rate_kbit: 10_000,
        };
        spec.validate().unwrap();
        let args = build_tc_netem_args("eth1", &spec);
        assert_eq!(
            args,
            vec![
                "qdisc",
                "replace",
                "dev",
                "eth1",
                "root",
                "netem",
                "delay",
                "25.000ms",
                "5.000ms",
                "loss",
                "1.500%",
                "rate",
                "10000kbit"
            ]
        );

        let clear = build_tc_netem_args("eth1", &NetemSpec::default());
        assert_eq!(clear, vec!["qdisc", "del", "dev", "eth1", "root"]);

        // Jitter without delay rejected
        let bad_jitter = NetemSpec {
            jitter_ms: 5.0,
            ..Default::default()
        };
        assert!(matches!(
            bad_jitter.validate(),
            Err(DomainError::InvalidConfig(_))
        ));

        // Loss > 100% rejected
        let bad_loss = NetemSpec {
            loss_percent: 120.0,
            ..Default::default()
        };
        assert!(matches!(
            bad_loss.validate(),
            Err(DomainError::InvalidConfig(_))
        ));
    }
}
