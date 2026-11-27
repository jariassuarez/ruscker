use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::image::parse_image_ref;
use crate::domain::ports::{BuildOps, ImageManifest, ImageStore};

/// Parsed `Rusckerfile` instruction (Spec 0003).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Instruction {
    From(String),
    Workdir(String),
    Env(String, String),
    Copy { src: String, dst: String },
    Run(String),
    Cmd(Vec<String>),
}

/// Parse a `Rusckerfile` into a validated sequence of instructions.
pub fn parse_rusckerfile(contents: &str) -> DomainResult<Vec<Instruction>> {
    let mut instructions = Vec::new();

    for (idx, raw_line) in contents.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let (kw_raw, rest_raw) = line.split_once(char::is_whitespace).ok_or_else(|| {
            DomainError::InvalidConfig(format!(
                "Rusckerfile line {line_no}: missing arguments for '{line}'"
            ))
        })?;
        let kw = kw_raw.to_ascii_uppercase();
        let rest = rest_raw.trim();
        if rest.is_empty() {
            return Err(DomainError::InvalidConfig(format!(
                "Rusckerfile line {line_no}: '{kw}' requires an argument"
            )));
        }

        let instr = match kw.as_str() {
            "FROM" => {
                parse_image_ref(rest).map_err(|e| {
                    DomainError::InvalidConfig(format!("Rusckerfile line {line_no}: {e}"))
                })?;
                Instruction::From(rest.to_string())
            }
            "WORKDIR" => {
                let p = Path::new(rest);
                if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
                    return Err(DomainError::InvalidConfig(format!(
                        "Rusckerfile line {line_no}: WORKDIR '{rest}' must be absolute without '..'"
                    )));
                }
                Instruction::Workdir(rest.to_string())
            }
            "ENV" => {
                let (k, v) = rest.split_once('=').ok_or_else(|| {
                    DomainError::InvalidConfig(format!(
                        "Rusckerfile line {line_no}: ENV must use KEY=VALUE syntax"
                    ))
                })?;
                if k.trim().is_empty() {
                    return Err(DomainError::InvalidConfig(format!(
                        "Rusckerfile line {line_no}: ENV key must not be empty"
                    )));
                }
                Instruction::Env(k.trim().to_string(), v.to_string())
            }
            "COPY" => {
                let mut parts = rest.split_whitespace();
                let src = parts.next().unwrap_or_default();
                let dst = parts.next().ok_or_else(|| {
                    DomainError::InvalidConfig(format!(
                        "Rusckerfile line {line_no}: COPY requires <src> <dst>"
                    ))
                })?;
                if parts.next().is_some() {
                    return Err(DomainError::InvalidConfig(format!(
                        "Rusckerfile line {line_no}: COPY accepts exactly two arguments"
                    )));
                }
                let src_path = Path::new(src);
                if src_path.is_absolute()
                    || src_path
                        .components()
                        .any(|c| matches!(c, Component::ParentDir))
                {
                    return Err(DomainError::InvalidConfig(format!(
                        "Rusckerfile line {line_no}: COPY source '{src}' must be relative without '..'"
                    )));
                }
                let dst_path = Path::new(dst);
                if dst_path
                    .components()
                    .any(|c| matches!(c, Component::ParentDir))
                {
                    return Err(DomainError::InvalidConfig(format!(
                        "Rusckerfile line {line_no}: COPY destination '{dst}' must not contain '..'"
                    )));
                }
                Instruction::Copy {
                    src: src.to_string(),
                    dst: dst.to_string(),
                }
            }
            "RUN" => Instruction::Run(rest.to_string()),
            "CMD" => {
                let cmd: Vec<String> = serde_json::from_str(rest).map_err(|e| {
                    DomainError::InvalidConfig(format!(
                        "Rusckerfile line {line_no}: CMD must be a JSON string array: {e}"
                    ))
                })?;
                if cmd.is_empty() || cmd[0].is_empty() {
                    return Err(DomainError::InvalidConfig(format!(
                        "Rusckerfile line {line_no}: CMD array must not be empty"
                    )));
                }
                Instruction::Cmd(cmd)
            }
            other => {
                return Err(DomainError::InvalidConfig(format!(
                    "Rusckerfile line {line_no}: unsupported instruction '{other}'"
                )));
            }
        };

        instructions.push(instr);
    }

    match instructions.first() {
        Some(Instruction::From(_)) => Ok(instructions),
        _ => Err(DomainError::InvalidConfig(
            "Rusckerfile must start with a FROM instruction".into(),
        )),
    }
}

/// Domain service orchestrating `Rusckerfile` builds into layered `ImageManifest`s.
pub struct ImageBuilder<IS, B> {
    images: Arc<IS>,
    build_ops: Arc<B>,
}

impl<IS, B> ImageBuilder<IS, B>
where
    IS: ImageStore,
    B: BuildOps,
{
    pub fn new(images: Arc<IS>, build_ops: Arc<B>) -> Self {
        Self { images, build_ops }
    }

    pub fn build_image<F>(
        &self,
        context_dir: &Path,
        rusckerfile_contents: &str,
        reference: &str,
        mut on_progress: F,
    ) -> DomainResult<ImageManifest>
    where
        F: FnMut(&str, &str),
    {
        let target_ref = parse_image_ref(reference)?;
        let instructions = parse_rusckerfile(rusckerfile_contents)?;
        let total = instructions.len();

        let mut layers: Vec<String> = Vec::new();
        let mut config = crate::domain::ports::ImageConfig::default();

        for (idx, instr) in instructions.into_iter().enumerate() {
            let step_num = idx + 1;
            match instr {
                Instruction::From(base_raw) => {
                    let step = format!("Step {step_num}/{total} : FROM {base_raw}");
                    on_progress(&step, "");
                    let base_ref = parse_image_ref(&base_raw)?;
                    let base = self.images.get_manifest(&base_ref.name, &base_ref.tag)?;
                    layers = base.layers;
                    config = base.config;
                }
                Instruction::Workdir(dir) => {
                    let step = format!("Step {step_num}/{total} : WORKDIR {dir}");
                    on_progress(&step, "");
                    config.workdir = dir;
                }
                Instruction::Env(k, v) => {
                    let step = format!("Step {step_num}/{total} : ENV {k}={v}");
                    on_progress(&step, "");
                    let prefix = format!("{k}=");
                    config.env.retain(|e| !e.starts_with(&prefix));
                    config.env.push(format!("{k}={v}"));
                }
                Instruction::Copy { src, dst } => {
                    let step = format!("Step {step_num}/{total} : COPY {src} {dst}");
                    let digest =
                        self.build_ops
                            .copy_layer(context_dir, &src, &dst, &config.workdir)?;
                    layers.push(digest.clone());
                    on_progress(&step, &format!("committed layer {digest}\n"));
                }
                Instruction::Run(cmd) => {
                    let step = format!("Step {step_num}/{total} : RUN {cmd}");
                    let lower_dirs: Vec<PathBuf> =
                        layers.iter().map(|d| self.images.layer_path(d)).collect();
                    let (digest, output) = self.build_ops.run_build_step(
                        &lower_dirs,
                        &cmd,
                        &config.env,
                        &config.workdir,
                    )?;
                    layers.push(digest);
                    let log = String::from_utf8_lossy(&output);
                    on_progress(&step, &log);
                }
                Instruction::Cmd(cmd) => {
                    let step = format!("Step {step_num}/{total} : CMD {cmd:?}");
                    on_progress(&step, "");
                    config.cmd = cmd;
                }
            }
        }

        let created_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs().to_string())
            .unwrap_or_else(|_| "0".into());

        let manifest = ImageManifest {
            schema_version: 1,
            name: target_ref.name,
            tag: target_ref.tag,
            created_at,
            layers,
            config,
        };
        self.images.save_manifest(manifest.clone())?;
        Ok(manifest)
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use super::{parse_rusckerfile, ImageBuilder, Instruction};
    use crate::domain::error::{DomainError, DomainResult};
    use crate::domain::image::test_support::InMemoryImageStore;
    use crate::domain::ports::{BuildOps, ImageConfig, ImageManifest, ImageStore};

    struct FakeBuildOps {
        next_layer: Mutex<u32>,
    }

    impl FakeBuildOps {
        fn new() -> Self {
            Self {
                next_layer: Mutex::new(1),
            }
        }
    }

    impl BuildOps for FakeBuildOps {
        fn copy_layer(
            &self,
            _context_dir: &Path,
            _src: &str,
            _dst: &str,
            _workdir: &str,
        ) -> DomainResult<String> {
            let mut n = self.next_layer.lock().unwrap();
            let digest = format!("sha256:copy{:04}", *n);
            *n += 1;
            Ok(digest)
        }

        fn run_build_step(
            &self,
            _lower_dirs: &[PathBuf],
            command: &str,
            _env: &[String],
            _workdir: &str,
        ) -> DomainResult<(String, Vec<u8>)> {
            let mut n = self.next_layer.lock().unwrap();
            let digest = format!("sha256:run{:04}", *n);
            *n += 1;
            Ok((digest, format!("ran: {command}\n").into_bytes()))
        }
    }

    #[test]
    fn parses_valid_rusckerfile_and_reports_line_errors() {
        let content = r#"
            # Comment line
            FROM alpine:3.24
            WORKDIR /app
            ENV APP_ENV=prod
            COPY hello.txt /app/hello.txt
            RUN echo built > /app/built.txt
            CMD ["/bin/cat", "/app/hello.txt"]
        "#;
        let parsed = parse_rusckerfile(content).unwrap();
        assert_eq!(
            parsed,
            vec![
                Instruction::From("alpine:3.24".into()),
                Instruction::Workdir("/app".into()),
                Instruction::Env("APP_ENV".into(), "prod".into()),
                Instruction::Copy {
                    src: "hello.txt".into(),
                    dst: "/app/hello.txt".into(),
                },
                Instruction::Run("echo built > /app/built.txt".into()),
                Instruction::Cmd(vec!["/bin/cat".into(), "/app/hello.txt".into()]),
            ]
        );

        // Missing FROM first
        assert!(matches!(
            parse_rusckerfile("RUN echo hi"),
            Err(DomainError::InvalidConfig(_))
        ));

        // COPY path traversal rejected
        assert!(matches!(
            parse_rusckerfile("FROM alpine:3.24\nCOPY ../secret /app/secret"),
            Err(DomainError::InvalidConfig(_))
        ));

        // Invalid CMD JSON
        assert!(matches!(
            parse_rusckerfile("FROM alpine:3.24\nCMD not-json"),
            Err(DomainError::InvalidConfig(_))
        ));
    }

    #[test]
    fn builds_layered_image_and_saves_manifest() {
        let img_store = Arc::new(InMemoryImageStore::with_digest("sha256:base"));
        img_store
            .save_manifest(ImageManifest {
                schema_version: 1,
                name: "alpine".into(),
                tag: "3.24".into(),
                created_at: "0".into(),
                layers: vec!["sha256:base".into()],
                config: ImageConfig::default(),
            })
            .unwrap();

        let builder = ImageBuilder::new(img_store.clone(), Arc::new(FakeBuildOps::new()));
        let recipe = "\
            FROM alpine:3.24\n\
            WORKDIR /app\n\
            ENV MODE=fast\n\
            COPY app.sh /app/app.sh\n\
            RUN chmod +x /app/app.sh\n\
            CMD [\"/app/app.sh\"]\n";

        let mut steps = Vec::new();
        let manifest = builder
            .build_image(Path::new("/ctx"), recipe, "myapp:v1", |step, _| {
                steps.push(step.to_string())
            })
            .unwrap();

        assert_eq!(manifest.name, "myapp");
        assert_eq!(manifest.tag, "v1");
        assert_eq!(
            manifest.layers,
            vec!["sha256:base", "sha256:copy0001", "sha256:run0002"]
        );
        assert_eq!(manifest.config.workdir, "/app");
        assert_eq!(manifest.config.cmd, vec!["/app/app.sh"]);
        assert!(manifest.config.env.iter().any(|e| e == "MODE=fast"));
        assert!(!steps.is_empty());
        assert!(img_store.get_manifest("myapp", "v1").is_ok());
    }
}
