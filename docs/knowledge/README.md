# Knowledge index

Current product truth is owned by topic. User documentation remains in [guides](../guides/README.md).

| Topic | Owner |
| --- | --- |
| Product direction | [Vision](vision.md), [quality targets](vision/quality-targets.md), [risks](vision/risks.md), [exceptions](vision/exceptions.md) |
| System shape | [Architecture](architecture.md) |
| Detailed component design | [Architecture directory](architecture/000-overview.md) |
| Live progress sites and the feedback lint gate | [Live progress sites](architecture/036-live-progress-sites.md) |
| Interfaces and guarantees | [Contracts](contracts/README.md) |
| Deployment data: seeds, dumps, snapshots and artifact staging (v0.16 replacement for the retired state stack) | [Deployment data workflows](deployment-data-workflows.md) |
| Change-scoped QA (implemented; `stop` and `hard_timeout_ms` wait on 052) | [Bounded QA groups contract](contracts/051-bounded-qa-groups-contract.md) |
| Runtime kernel (session kernel and the guest's local dispatch implemented; the guest-to-host channel, workspace session and guest PTY are retired) | [Runtime kernel contract](contracts/052-runtime-kernel-contract.md) |
| Deliberately fail-closed surfaces held by operator ruling (qa-group `stop`/`hard_timeout_ms`, `deploy apply`/`redeploy`) | [Retained surfaces](retained-surfaces.md) |
| Interpolation custody and recovery (proposed) | [Design](architecture/037-interpolation-custody-proposal.md) |
| Container environments | [Environment reconciler contract](contracts/053-environment-reconciler-contract.md) |
| Releases (config, `status`, `--plan` and the Run with checkpoints and receipts implemented for `tag` and `task` targets; native publish providers are v0.16) | [Release platform contract](contracts/054-release-platform-contract.md) |
| Release procedure | [Release](contracts/release.md) |
| Test fixture ownership | [Fixture hygiene](test-fixture-hygiene.md) |
| Test assurance and suite census | [Test assurance](test-assurance.md) |
| Test and code quality ratings (closed review artifact) | [Quality ratings](quality.md) |
| Cargo routing and its recorded exceptions | [Cargo routes](cargo-routes.md) |
| Domain vocabulary | [Domain](domain/README.md) |
| Open questions | [Questions](questions.md) |
| v0.15 completion gates and sequence (historical, superseded record) | [v0.15 roadmap](v015-roadmap.md) |
