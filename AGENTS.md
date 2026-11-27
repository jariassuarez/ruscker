# AGENTS.md — Engineering Principles & Workflow for `ruscker`

This document is normative for every human and AI contributor working in `ruscker`. Every change—including refactors, bug fixes, and documentation updates—must follow these principles and workflow stages.

---

## 1. Engineering Principles

These principles are normative for every change, including refactors. A pull request that departs from one must justify the exception in its description.

| Principle | Why it matters for AI coding | What it means in this repository |
| :--- | :--- | :--- |
| **KISS — Keep It Simple** | Prevents unnecessarily complicated implementations. | Choose the smallest design and implementation that satisfies the stated requirement. Prefer standard library and direct kernel wrappers over clever abstractions. |
| **DRY — Don't Repeat Yourself** | Prevents duplicated code and inconsistent behavior. | Keep one authoritative implementation of each rule, constant, syscall wrapper, validator, and test helper; reuse existing domain services, adapters, and fixtures. |
| **SOLID** | Keeps modules and responsibilities maintainable. | Keep modules and responsibilities behind narrow traits/contracts; extend via composition and trait implementations instead of editing match/type switches in callers. |
| **Separation of Concerns** | Prevents CLI, domain logic, and kernel/OS I/O from becoming entangled. | Keep the CLI surface (`cli`), orchestration/domain logic (`domain`/`runtime`), and OS/kernel adapters (`sys`: namespaces, mounts, netlink, cgroups, filesystem, state store) in distinct layers. |
| **YAGNI — You Aren't Gonna Need It** | Prevents building features that have not been requested. | Build only what the active specification requests; record deferred ideas as explicit non-goals in `docs/REQUIREMENTS.md` or `docs/ROADMAP.md`. |

Apply the principles across the six-stage workflow:
- **KISS & YAGNI** in design
- **DRY** in reuse and refactoring
- **SOLID & Separation of Concerns** in module boundaries
- **All five** in review and completion

---

## 2. Non-Negotiables

1. **Specification first.** Do not guess requirements. Restate the request, acceptance criteria, edge cases, and constraints before writing code. Ask when a requirement is ambiguous.
2. **Test-driven development (TDD).** Write a failing test before implementation. Verify it fails for the expected reason, then make the smallest change that passes. Refactor only with tests green.
3. **Small, incremental changes.** Implement one feature at a time. One concern per change. Do not mix behavior changes, refactors, formatting, and dependency updates, and avoid unrelated changes.
4. **Preserve behavior unless explicitly asked to change it.** Never overwrite working functionality unnecessarily; refactors must be behavior-preserving and covered by tests before and after.
5. **Never weaken tests to get green.** Do not delete assertions, loosen tolerances, add `#[ignore]` skips, or over-mock to make a test pass. Fix the cause.
6. **Never claim a check passed without running it.** Report the exact command, exit status, and any relevant failure output.
7. **Report unverified assumptions.** If something could not be executed locally (e.g., `root`/privileged namespaces, `overlayfs` mounts, netlink bridge/veth creation, `cgroups v2` writes, external OCI registries), state so explicitly.
8. **Review the complete diff before declaring completion.** Include architecture tradeoffs and known limitations in the final report.
9. **Apply the engineering principles.** KISS, DRY, SOLID, separation of concerns, and YAGNI are mandatory. Do not duplicate business logic, entangle layers, or add capabilities the specification does not request.

---

## 3. Architecture & Layering Rules (Rust)

Dependency direction is strictly **inward** (outer layers depend on inner layers; inner layers never depend on outer layers):

```
CLI / External Clients ──(gRPC/Protobuf)──▶ gRPC Transport Layer (rusckerd) ──▶ Domain / Orchestration Layer ◀── OS / Kernel Adapter Layer (implements domain traits)
```

- **Protocol contract (`proto/`)**: Versioned `.proto` schemas (`NodeService`, `LinkService`, `NetworkService`, `ImageService`) compiled with `tonic-build`/`prost`. Single source of truth for client–daemon communication.
- **CLI / Client layer (`src/cli/`)**: Argument parsing (`clap`), gRPC client calls, output formatting, exit code mapping. Zero syscalls, zero filesystem or netlink logic, zero business rules.
- **gRPC Transport layer (`src/grpc/` in `rusckerd`)**: Thin `tonic` service handlers translating Protobuf requests/responses and mapping domain errors to `tonic::Status`. Zero business logic or direct syscalls.
- **Domain / Orchestration layer (`src/domain/`)**: Node/container lifecycle state machine, image/layer resolution, link topology & IPAM allocation, recipe parsing, cgroup limit validation. Pure Rust logic depending only on narrow traits (ports) for OS/kernel operations—making it 100% unit-testable without `root` or a live daemon.
- **OS / Kernel Adapter layer (`src/sys/`)**: Concrete Linux implementations (`nix`, `rtnetlink`, `mount`/`pivot_root`, `overlayfs`, `cgroups v2`, `nftables`, disk state store, and single-threaded `ruscker-init` helper). All `unsafe` blocks live here, must be minimal, and must carry a `// SAFETY: ...` justification comment.
- **Error handling**: Typed domain errors (`thiserror`) at module boundaries, explicitly mapped to gRPC status codes at the transport boundary; never `unwrap()` or `expect()` in production paths (tests excepted).
- **No hidden global state**: Inject paths (e.g., state root `/var/lib/ruscker`, socket path `/run/ruscker/rusckerd.sock`, cgroup root `/sys/fs/cgroup`), clocks, ID generators, and OS adapters explicitly so tests run in isolated temporary directories.

---

## 4. Six-Stage Workflow

### 1. Understand
- Restate the requirement and acceptance criteria (referencing `docs/REQUIREMENTS.md` and `docs/SPECS.md`).
- Read the existing code paths, tests, and documentation that the change touches; do not modify code you have not understood.
- List edge cases, error paths, and explicit non-goals.
- Identify affected modules, traits/public APIs, CLI flags, on-disk formats, and documentation.
- Name constraints: Rust toolchain/MSRV, Linux kernel version, `cgroups v2` / `overlayfs` / `root` privileges, performance, backwards compatibility.

### 2. Design
- Create a plan for non-trivial changes: identify responsibilities, traits/interfaces, and dependency direction before coding.
- Check the change against the five engineering principles, the architecture rules above, and SOLID responsibilities.
- Prefer the simplest design that satisfies the specification (KISS, YAGNI). Avoid speculative abstractions and new layers without a demonstrated need.
- For cross-module, on-disk state, or CLI-contract changes, document alternatives and tradeoffs before implementation.

### 3. Test (RED)
- Add the smallest tests that express the new behavior:
  - **Unit tests** (unprivileged, fast, deterministic) for domain logic, parsers, validators, IPAM, state transitions, and mocked OS ports.
  - **Integration tests** (explicitly gated/documented when requiring `root` or Linux kernel features) for real kernel boundaries (`unshare`, `pivot_root`, `overlayfs`, `veth`/bridge, `cgroups v2`).
- Run the tests and confirm they fail for the expected reason (not a compile error or typo).
- A bug fix always starts with a test that reproduces the bug.

### 4. Implement (GREEN)
- Write the smallest production change that makes the failing tests pass.
- Do not add unrelated refactors, renames, or formatting churn in the same change.
- Reuse existing domain services, validators, error types, and test helpers (DRY).
- Keep dependencies explicit and injected where an OS/I/O boundary is involved. Do not add a crate to `Cargo.toml` without justification.

### 5. Refactor
- With tests green, remove duplication (DRY), clarify names, and simplify abstractions.
- Re-check SOLID responsibilities and separation of concerns—especially SRP and DIP—without introducing indirection for its own sake.
- Refactoring commits must not change behavior. If behavior must change, return to Stage 3 and add a failing test first.

### 6. Validate
- Run the narrowest relevant tests first, then the full unit test suite:
  - `cargo test <filter>`
  - `cargo test`
  - Privileged integration suite (when kernel boundaries changed and `root` is available): `sudo -E cargo test --test integration -- --ignored` (or report explicitly as unverified if not runnable).
- Run lint, formatting, and static analysis:
  - `cargo fmt --check`
  - `cargo clippy --all-targets --all-features -- -D warnings`
- When dependencies or `Cargo.toml` change:
  - `cargo check --locked` (verify `Cargo.lock` is up to date)
  - `cargo audit` (and/or `cargo deny check`) for known security advisories and license/dependency checks.
- Inspect the complete `git diff` and `git status`, including untracked or generated files.
- Report in the completion summary:
  1. What changed
  2. Exact commands run and their exit statuses
  3. Tests run and results
  4. Documentation updates
  5. Architectural tradeoffs
  6. Known limitations and anything left unverified

---

## 5. Rust-Specific Coding Standards

- **`unsafe` discipline**: Minimize `unsafe` to syscall boundaries (e.g., `setns`, `prctl`, `pre_exec`). Every `unsafe` block requires a `// SAFETY:` comment explaining why invariants hold.
- **No raw `fork()` inside multi-threaded `tokio` daemon**: `rusckerd` runs an async `tonic`/`tokio` runtime and must **never** call `fork()` directly. Spawn a single-threaded `ruscker-init` helper subprocess (via `std::process::Command` / re-exec) to perform `unshare()`, `pivot_root()`, and `exec()`.
- **Resource cleanup**: Prefer RAII guards (`Drop`) for mounts, temporary directories, veth pairs, and cgroup directories so failures do not leak host kernel state.
- **No shelling out when a kernel API exists**: Prefer `nix` / `rtnetlink` / `procfs` over invoking `ip`, `mount`, or `iptables` subprocesses, unless an ADR/spec explicitly documents why a subprocess is used as a temporary MVP step.
- **Determinism**: Never rely on host environment variables, host `/etc/hosts`, or non-deterministic network state in unit tests.
