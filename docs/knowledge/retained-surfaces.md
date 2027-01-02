# Retained surfaces

One parsed surface stays deliberately fail-closed. It is not retired and not
implemented: the grammar accepts it so the refusal can name the exact
prerequisite before any side effect. Tom ruled **Keep** on it (2026-12-10).
Removing the refusal silently would be worse than the current honest block, so
it stays until its owning design lands.

| Surface | Behavior | Prerequisite |
| --- | --- | --- |
| `effigy tasks qa-group stop <RUN_ID>` and `hard_timeout_ms` | Parsed and validated, then refused with the contract 052 diagnostic | Run-scoped signal attribution: QA-group integration with the owned-run supervision contract [052](contracts/052-runtime-kernel-contract.md), via [051](contracts/051-bounded-qa-groups-contract.md) |

`tasks qa-group status` and `logs` are implemented and read run evidence
live and after completion; only `stop` waits on 052. A definition naming
`hard_timeout_ms` fails validation with the same 052 prerequisite diagnostic
rather than being ignored.

`effigy deploy` (`model`, `export`, `plan`, `apply`, `status`, `history`,
`redeploy`) was removed on Tom's ruling (2027-01-01, [Q-003](questions.md#q-003--production-deployment-ownership)):
deployment belongs in each project's own scripts, and a project may define its
own `[tasks.deploy]` task.
