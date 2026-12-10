# Retained surfaces

Two parsed surfaces stay deliberately fail-closed. They are not retired and
not implemented: the grammar accepts them so the refusal can name the exact
prerequisite before any side effect. Tom ruled **Keep** on both
(2026-12-10). Removing either refusal silently would be worse than the
current honest block, so they stay until their owning design lands.

| Surface | Behavior | Prerequisite |
| --- | --- | --- |
| `effigy tasks qa-group stop <RUN_ID>` and `hard_timeout_ms` | Parsed and validated, then refused with the contract 052 diagnostic | Run-scoped signal attribution: QA-group integration with the owned-run supervision contract [052](contracts/052-runtime-kernel-contract.md), via [051](contracts/051-bounded-qa-groups-contract.md) |
| `effigy deploy apply <ENV>` and `effigy deploy redeploy <ENV>` | Parsed, then refused before manifest/provider resolution with the unexecuted obligations | Full execution design ([Q-003](questions.md#q-003--production-deployment-ownership)) and an external provider adapter |

`tasks qa-group status` and `logs` are implemented and read run evidence
live and after completion; only `stop` waits on 052. Likewise
`deploy model`, `plan`, `status` and `export` work; only execution waits on
Q-003. A definition naming `hard_timeout_ms` fails validation with the same
052 prerequisite diagnostic rather than being ignored.
