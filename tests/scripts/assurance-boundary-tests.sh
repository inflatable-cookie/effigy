#!/usr/bin/env bash
# Membership only; the following matrix members execute each family once.
set -euo pipefail
listing=$(mktemp "${TMPDIR:-/tmp}/effigy-assurance-list.XXXXXX")
trap 'rm -f "$listing"' EXIT
cargo nextest list -p effigy --lib --message-format json > "$listing"
python3 - "$listing" <<'PYTHON'
import json,sys
payload=json.load(open(sys.argv[1]))
actual={name for suite in payload['rust-suites'].values() for name in suite.get('testcases', {})}
required=['runner::exec_command::bounded::capture_deadline_tests::legacy_deadline_bounds_inherited_writer_final_drain']
missing=[name for name in required if name not in actual]
if missing:
    raise SystemExit('required assurance proofs absent: '+', '.join(missing))
print(f'{len(required)} exact required assurance proof names present')
PYTHON
