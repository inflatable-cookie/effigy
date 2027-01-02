# 019 - Init Foundation

`effigy init` creates a short starter `effigy.toml` with a working task and commented examples. It refuses to overwrite an existing manifest unless `--force` is supplied. `--dry-run` previews the file without writing; `--json` returns `effigy.init.v1`.

```sh
effigy init --dry-run
effigy init
npx skills add inflatable-cookie/effigy -g
```

An agent with the Effigy skill can inspect the project and finish setup with real tasks. Init writes no README, `AGENTS.md`, `.gitignore`, or project skill copy. Existing managed `AGENTS.md` blocks remain in place but are no longer refreshed.

## Related Guides

- [Quick Start and Command Cookbook](021-quick-start-and-command-cookbook.md)
- [Agent and Cross-Repo Adoption](047-agent-and-cross-repo-adoption.md)
