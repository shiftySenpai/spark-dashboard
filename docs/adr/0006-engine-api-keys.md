# ADR 0006: Engine API keys ride the document and live in their own file

**Status:** accepted (2026-10)

A key-required engine (`strata serve --api-key`, and vLLM/Infernix behind a
bearer token) answers `/health` to anyone and 401s everything else. Detection
therefore succeeds while metrics stay empty and the model name resolves only
from a command-line fallback — the dashboard looked at a running engine and
reported nothing. The token has to become something the dashboard can hold.

## Decision

**Keys are stored per engine endpoint URL, on the host, in
`<state-dir>/engine-keys.json` (mode `0600`), and travel to the browser through
the existing dashboard document transport — masked.**

They resolve in one priority order, evaluated fresh on every detection tick:

1. a key saved in the Settings dialog (this file),
2. the operator's explicit choice: `--engine-api-key` / `SPARK_DASHBOARD_PROVIDER_API_KEY`,
3. a key read off the engine's own launch — its `--api-key` flag, or the config
   file named by `--config` when that key matches the `api_key` the engine
   reports on `/health`.

The dialog keeps a key it cannot read with the same contract the HEC token
already uses (ADR 0005): `GET` answers a stored key masked (`…abcd`), saving
that mask back means "keep it", and an endpoint leaving the saved set revokes
its key. The stored document keeps no `engines` section at all — the key file is
the only place the credential lives.

## Why this and not the alternatives

- **Reusing the operator's `--engine-api-key` for every engine was the old
  behaviour and it is wrong on a mixed host.** An OpenAI key configured for a
  cloud SLO target is not the token a local Strata front expects, so the
  fallback produced a second 401 while looking like it had done something.
- **A separate `/api/settings` endpoint** would be a second config store with
  its own save/load/error path, against ADR 0002's "one document transport".
- **Per-engine IDs** break the moment an engine restarts on a new port or a
  container is recreated, which is exactly when a key must survive. An endpoint
  URL is what the operator sees in the dialog and what the poller dials.
- **Reading the key silently and showing nothing** works until an operator
  wonders whether a key was typed somewhere. So discovery is labelled:
  `/health`-time detection reports `api_key_source`, and the dialog says
  "Read from the engine's own configuration".

Discovery reads a file the engine was started with, so it is held to the
strictest rule: same user only (`open(2)` follows symlinks, so `symlink_metadata`
first), regular file, and nothing is kept unless it matches what the engine's own
`/health` says it uses. The dashboard runs as that same user, so this is not a
privilege boundary — it is the line against grabbing an unrelated secret out of
a config file and sending it over the network to a third party.

## Consequences

- `src/engines/keys.rs` reads and writes inside the document JSON. ADR 0002 says
  the server treats that document as opaque, and this is the second deliberate
  exception after the HEC token: the server still does not *understand* the
  schema — it performs one named surgery on one named path, in both directions,
  and leaves everything else byte-identical. A rename of `engines.endpoints`
  has to change both this module and the frontend schema in the same PR.
- A key is only applied when the collector **rebuilds an adapter** for that
  endpoint, so a save takes effect on the next poll rather than the next restart.
- Adding an engine to the map without a key is still possible, and it saves
  nothing: an endpoint with no key is absent from the document.
- `engine-keys.json` is a new file an operator must back up to keep keys, and
  deleting it revokes every key at once.
- A key entered here is sent to one endpoint only: the URL it is stored under.

## Tests

- Rust: discovery from flag and from `--config` JSON, the `/health` match rule,
  the masked round-trip through the API, keep-on-masked-save, revoke-on-removal,
  accumulate-across-endpoints, `0600` on the key file, and the stored document
  containing neither key.
- Frontend: the engines pane labels each origin, saves a typed key, round-trips
  the mask as "keep", revokes on Remove, and keeps showing a stored key for an
  endpoint that is not currently detected.
