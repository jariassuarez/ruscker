# ruscker

**ruscker** is a minimal, spec-driven Docker-like container runtime designed in Rust on top of Linux kernel primitives (namespaces, `pivot_root`, `overlayfs`, bridge & point-to-point `veth` networking, and `cgroups v2`), split into a privileged **gRPC daemon (`rusckerd`)** and an unprivileged **CLI client (`ruscker`)**.

> **Status:** Phases 0–6 implemented on `develop` (gRPC daemon & CLI, namespaces + `pivot_root`, content-addressed images + `overlayfs`, bridge & direct P2P `veth` networking via `rtnetlink`, `cgroups v2` + log/exec streaming, `Rusckerfile` builder, and capability/`NO_NEW_PRIVS`/`seccomp` hardening).

## Documentation Index

| Document | Purpose |
| :--- | :--- |
| [AGENTS.md](AGENTS.md) | Normative engineering principles (KISS, DRY, SOLID, SoC, YAGNI), non-negotiables, Rust layering rules, and the 6-stage TDD workflow. |
| [docs/REQUIREMENTS.md](docs/REQUIREMENTS.md) | Functional & non-functional requirements, platform constraints, security model, and explicit non-goals. |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Layered architecture, Mermaid diagrams (components, lifecycle, networking, overlayfs), trait boundaries, on-disk layout, and design tradeoffs. |
| [docs/SPECS.md](docs/SPECS.md) | Detailed technical specifications for the CLI, container runtime, image/layer format, build recipe, networking/IPAM/NAT/DNS, cgroups v2, and state store. |
| [docs/ROADMAP.md](docs/ROADMAP.md) | Phased delivery roadmap (Phases 0–6) with milestones, acceptance criteria, TDD test strategy, and risk register. |
