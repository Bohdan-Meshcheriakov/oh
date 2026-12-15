# oh

Rust workspace: `router/` (bin `oh`: Jev routing, CLI, Claude Code hook, history, `oh no`/`oh share`) + `engine/` (daemon, candle + llguidance services, rule handlers) + `share/` (`oh share` payload + redaction) + `server/` (bin `oh-server`, receives shares into GCS; not part of cargo-dist releases). See README.md.

Public repo (Apache-2.0): conventional commits (`feat(scope): …`), no secrets, no personal data, no training data.

## Rules

- `just install` to rebuild + install `oh`. `just test`.
- macOS key storage goes through `/usr/bin/security` (no prompts across rebuilds); never read the Keychain unless a Jev call is made.
- Tests that call `oh`: set `XDG_DATA_HOME` to a scratch dir (keeps real history clean), `OH_NO_COPY=1`.
- `services.toml` system prompts and grammars are also the training prompts: changing them affects fine-tuned models.
