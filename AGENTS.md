# Development Guide (`AGENTS.md`)

`ruscker` is a Rust (Edition 2021, MSRV >= 1.78) Linux container runtime with a
gRPC control plane (`rusckerd` daemon, `ruscker` CLI client, and single-threaded
`ruscker-init` helper). Source lives in `src/`, Protobuf schemas in `proto/`,
tests in `src/` (unit) and `tests/` (integration), and documentation in `docs/`.
Development uses `cargo`, `rustfmt`, `clippy`, and `protoc`, and targets the
`develop` branch.

This guide is the working agreement for humans and AI agents. It applies to
every change, including refactors. Specifications and architecture live in
[docs/REQUIREMENTS.md](docs/REQUIREMENTS.md),
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md),
[docs/SPECS.md](docs/SPECS.md), and [docs/ROADMAP.md](docs/ROADMAP.md).

---

## Engineering principles

These principles are normative for every change, including refactors. A pull
request that departs from one must justify the exception in its description.

| Principle | Why it matters for AI coding | What it means in this repository |
| :--- | :--- | :--- |
| **KISS — Keep It Simple** | Prevents unnecessarily complicated implementations. | Choose the smallest design and implementation that satisfies the stated requirement. Prefer standard library and direct kernel wrappers over clever abstractions. |
| **DRY — Don't Repeat Yourself** | Prevents duplicated code and inconsistent behavior. | Keep one authoritative implementation of each rule, constant, validator, syscall wrapper, and test helper; reuse existing domain services, adapters, and test support. |
| **SOLID** | Keeps modules and responsibilities maintainable. | Keep modules and responsibilities behind narrow traits/contracts; extend via composition and trait implementations instead of editing match/type switches in callers. |
| **Separation of concerns** | Prevents CLI, transport, domain logic, and OS/kernel I/O from becoming entangled. | Keep the CLI surface (`cli`), gRPC transport (`grpc`), orchestration/domain logic (`domain`), and OS/kernel I/O (`sys`: namespaces, mounts, netlink, cgroups, filesystem, state store) in their own layers. |
| **YAGNI — You Aren't Gonna Need It** | Prevents AI from building features you haven't requested. | Build only what the active specification requests; record deferred ideas as explicit non-goals in `docs/REQUIREMENTS.md` or `docs/ROADMAP.md`. |

Apply the principles through the six-stage workflow and the rules below: KISS and
YAGNI in design, DRY in reuse and refactoring, SOLID and separation of concerns
in module boundaries, and all five in review and completion.

---

## Non-negotiables

1. **Specification first.** Do not guess requirements. Restate the request,
   acceptance criteria, edge cases, and constraints before writing code. Ask
   when a requirement is ambiguous.
2. **Test-driven development.** Write a failing test before implementation.
   Verify it fails for the expected reason, then make the smallest change that
   passes. Refactor only with tests green.
3. **Small, incremental changes.** Implement one feature at a time. One concern
   per change. Do not mix behavior changes, refactors, formatting, and dependency
   updates, and avoid unrelated changes.
4. **Preserve behavior unless explicitly asked to change it.** Never overwrite
   working functionality unnecessarily; refactors must be behavior-preserving
   and covered by tests before and after.
5. **Never weaken tests to get green.** Do not delete assertions, loosen
   tolerances, add `#[ignore]` skips, or over-mock to make a test pass. Fix the
   cause.
6. **Never claim a check passed without running it.** Report the exact command,
   exit status, and any relevant failure output.
7. **Report unverified assumptions.** If something could not be executed
   locally (`root` namespaces, `overlayfs`, netlink bridges/`veth` pairs,
   `cgroups v2`, `cargo-audit`), say so explicitly.
8. **Review the complete diff before declaring completion.** Include
   architecture tradeoffs and known limitations in the final report.
9. **Apply the engineering principles.** KISS, DRY, SOLID, separation of
   concerns, and YAGNI are mandatory. Do not duplicate business logic, entangle
   layers, or add capabilities the specification does not request.

---

## Branch and pull-request policy

- `develop` is the integration branch. All work starts from an up-to-date
  `develop` and targets `develop` in a pull request.
- `main` is release-only. Do not commit feature work directly to `main`.
- Use short-lived branches:
  `feat/<topic>`, `fix/<topic>`, `refactor/<topic>`, `test/<topic>`,
  `docs/<topic>`, `chore/<topic>`.
- A pull request description states: the specification, the
  engineering-principles check, the RED evidence (failing test and command), the
  implementation summary, validation commands and results, documentation
  updates, architectural tradeoffs, and unverified assumptions.
- Required checks (`cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`,
  `cargo test`, `cargo check --locked`) must pass before merge on `develop` and
  `main`. Do not bypass or disable a gate to land a change.

---

## Six-stage workflow

### 1. Understand

- Restate the requirement and acceptance criteria.
- Read the existing code paths, tests, and documentation that the change
  touches; do not modify code you have not understood.
- List edge cases, error paths, and explicit non-goals.
- Identify affected modules, `.proto` contracts, public APIs, CLI flags,
  on-disk state, and documentation.
- Name constraints: Rust MSRV, Linux kernel features (`overlayfs`, `cgroups v2`,
  `rtnetlink`, `root` privileges), performance, backwards compatibility.

### 2. Design

- Create a plan for non-trivial changes: identify responsibilities, traits, and
  dependency direction before coding.
- Check the change against the engineering principles, the architecture rules
  below, and SOLID responsibilities.
- Prefer the simplest design that satisfies the specification (KISS, YAGNI).
  Avoid speculative abstractions and new layers without a demonstrated need.
- For cross-module, `.proto`, or public-API changes, document alternatives and
  the tradeoff before implementation.

### 3. Test (RED)

- Add the smallest tests that express the new behavior: unprivileged unit tests
  for domain/gRPC/CLI logic, gated `#[ignore]` integration tests where a real
  Linux kernel boundary is under test.
- Run the tests and confirm they fail for the expected reason (not a compile
  error or typo).
- A bug fix starts with a test that reproduces the bug.

### 4. Implement (GREEN)

- Write the smallest production change that makes the failing tests pass.
- Do not add unrelated refactors, renames, or formatting churn in the same
  change.
- Reuse existing domain services, validators, error types, and test support
  (DRY).
- Keep dependencies explicit and injected where a boundary is involved. Do not
  add a crate to `Cargo.toml` without justification and a `Cargo.lock` update.

### 5. Refactor

- With tests green, remove duplication (DRY), clarify names, and simplify
  abstractions.
- Re-check SOLID responsibilities and separation of concerns, especially SRP
  and DIP, without introducing indirection for its own sake.
- Refactoring commits must not change behavior. If behavior must change, go
  back to stage 3 and add a failing test first.

### 6. Validate

- Run the narrowest relevant tests first, then the full suite.
- Run formatting and lint checks (`cargo fmt --check`, `cargo clippy`).
- Run `cargo check --locked` when dependencies change.
- Run dependency/security checks when dependencies or packaging change
  (`cargo audit` / `cargo deny check`), or report explicitly if unavailable.
- Inspect the complete `git diff` and `git status`, including untracked files.
- Report: what changed, commands run and exit statuses, tests and results,
  documentation updates, architectural tradeoffs, known limitations, and
  anything unverified.

---

## Architecture rules

Follow a hexagonal, capability-focused architecture with explicit trait
boundaries, small focused modules, and dependencies pointing strictly inward:

```text
CLI / External Clients ──(gRPC/Protobuf)──▶ gRPC Transport (rusckerd) ──▶ Domain Layer ◀── OS / Kernel Adapters (src/sys)
```

### Boundaries

- `proto/ruscker/v1/` — versioned Protobuf/gRPC contracts (`node.proto`,
  `image.proto`, `network.proto`, `link.proto`). Single source of truth for
  client–daemon communication; never hand-edit generated Rust code in
  `src/proto.rs`.
- `src/cli/` & `src/bin/ruscker.rs` — operator CLI surface (`clap`, gRPC client
  calls, output formatting, exit codes). Validates CLI syntax and delegates;
  zero syscalls, zero filesystem or netlink logic, zero business rules.
- `src/grpc/` — thin `tonic` service handlers translating Protobuf ↔ domain
  types and mapping `DomainError` → `tonic::Status`. Zero business logic or
  direct syscalls.
- `src/domain/` — pure Rust domain models, validators, IPAM, state machines,
  and orchestration services (`NodeManager`, `ImageManager`, `NetworkManager`,
  `LinkManager`). Depends only on `std`, `serde`, `thiserror`, and narrow port
  traits in `src/domain/ports.rs`. Never imports `tonic`, `nix`, or `rtnetlink`.
- `src/sys/` & `src/bin/ruscker-init.rs` — concrete Linux kernel & OS adapters
  (`nix`, `rtnetlink`, `overlayfs`, `cgroups v2`, `nftables`, atomic JSON
  stores, safe tar extraction). All `unsafe` blocks live here, must be minimal,
  and must carry a `// SAFETY: ...` justification comment.
- `src/bin/rusckerd.rs` — composition root wiring `src/sys/` adapters into
  `src/domain/` managers and serving `src/grpc/` over Unix domain socket (or
  optional TCP).

### Separation of concerns

Keep these layers distinct and depend inward:

- **Operator & transport surface:** `src/cli/`, `src/grpc/`, `proto/`. Parses
  requests, maps errors, and delegates; does not implement runtime rules.
- **Orchestration and domain behavior:** `src/domain/`. Owns lifecycle state
  machines, validation, IPAM, and layer/link policies.
- **I/O and kernel access:** `src/sys/`, `src/bin/ruscker-init.rs`. Translates
  Linux kernel APIs and disk persistence behind injected port traits.

### SOLID, pragmatically

- **Single responsibility:** one reason to change per module/service. Split by
  capability (`node`, `image`, `network`, `link`, `cgroup`), not by line count.
- **Open/closed:** extend via trait implementations and composition rather than
  editing match/type switches in callers.
- **Liskov substitution:** trait implementations (real Linux adapters and test
  fakes) honor the documented contract, including error variants and return
  values.
- **Interface segregation:** keep port traits in `src/domain/ports.rs` narrow
  and capability-specific (`RuntimeOps`, `NodeStore`, `ImageStore`,
  `OverlayOps`, `NetOps`, `NetworkStore`, `LinkStore`).
- **Dependency inversion:** domain services depend on port traits, injected at
  `rusckerd` startup and substituted with fakes in unit tests.
- Apply the **rule of three** before extracting a shared abstraction. Do not
  add a layer, factory, or plugin system without a concrete second use case.

### Rust & Linux runtime standards

- **No raw `fork()` in multi-threaded `tokio` daemon:** `rusckerd` must never
  call `fork()` or `setns()` directly; delegate to the single-threaded
  `ruscker-init` subprocess.
- **No `unwrap()` / `expect()` in production paths:** propagate typed
  `DomainError` values explicitly (tests excepted).
- **RAII / rollback cleanup:** roll back partial mounts, veth pairs, IP leases,
  and cgroups on failure so host kernel state is never leaked.
- **Prefer kernel APIs over shelling out:** use `nix` / `rtnetlink` / `procfs`
  over invoking `ip` or `mount` subprocesses unless documented as an explicit
  MVP tradeoff.

---

## Testing rules

- Unit tests live alongside modules (`#[cfg(test)]`) and run fast,
  deterministically, and without `root` privileges.
- Mock at external port boundaries (`RuntimeOps`, `NodeStore`, `ImageStore`,
  `OverlayOps`, `NetOps`), not at internal domain logic.
- Reuse shared test fakes (`test_support` modules) rather than duplicating
  harness code.
- Privileged Linux kernel integration tests live in `tests/integration.rs`, are
  explicitly marked `#[ignore = "requires root: ..."]`, and must fail clearly
  when prerequisites are missing (never silently skip).
- Test behavior and contracts, not implementation details.
- Every bug fix includes a regression test.
- Run targeted tests during iteration and the full suite before completion.

---

## Quality and security rules

- Handle errors explicitly; never swallow errors or return success when a
  kernel/OS operation failed.
- Validate all boundary inputs (CLI flags, gRPC requests, paths, tar entries,
  CIDRs, interface names) with clear `DomainError::InvalidConfig` errors.
- Reject path traversal (`..`) in workdirs, bind-mount targets, and tar layers.
- Never hardcode secrets, tokens, or credentials; do not log sensitive values.
- Never add a crate to `Cargo.toml` without justification and an updated
  `Cargo.lock`.

---

## Required commands

Run from the repository root:

```bash
cargo fmt --check                                         # format check
cargo clippy --all-targets --all-features -- -D warnings  # lint / static analysis
cargo test                                                # full unprivileged unit suite
cargo test <filter>                                       # targeted tests
cargo check --locked                                      # verify Cargo.lock
cargo audit                                               # dependency advisories (when deps change)
# Privileged kernel integration suite (builds as user, runs test binary as root):
cargo test --test integration --no-run
sudo <compiled-integration-binary> --ignored --nocapture
```

Notes:
- Keep `#[allow(clippy::...)]` scoped strictly to generated protobuf modules
  (`src/proto.rs`), never crate-wide.
- Privileged kernel tests (`overlayfs`, namespaces, netlink) may not be
  runnable in unprivileged/sandboxed environments; report that explicitly
  instead of treating it as a pass.

---

## Definition of done

- [ ] Specification and acceptance criteria are stated.
- [ ] RED test was added and observed failing for the expected reason.
- [ ] Implementation is the smallest change that satisfies the tests.
- [ ] Tests remain green; no test was weakened or skipped to achieve it.
- [ ] Targeted tests and the full suite were run, with results reported.
- [ ] `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, and `cargo check --locked` pass.
- [ ] Dependency/security checks (`cargo audit`) run when dependencies changed, or explicitly reported as unavailable.
- [ ] Documentation is updated for public API, configuration, or behavior changes.
- [ ] The complete diff was reviewed; unrelated changes were removed.
- [ ] Architecture tradeoffs and unverified assumptions are reported.
- [ ] Engineering-principles check: KISS/YAGNI (no unrequested feature or speculative abstraction), DRY (no duplicated business logic or constants), and SOLID/separation of concerns (no layer entanglement).
- [ ] Errors are handled explicitly, boundary inputs are validated, and no secrets or credentials were added.
- [ ] The completion report explains what changed, lists tests executed and their results, identifies known limitations, and notes documentation updates.
