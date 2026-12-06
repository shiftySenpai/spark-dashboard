# spark-dashboard — Claude project rules

Project-specific. Global rules in `~/.claude/rules/` still apply.

## Branches & commits

- One remote: `origin` = shiftySenpai/spark-dashboard. This repo **is** the product; the upstream it was forked from (niklasfrick/spark-dashboard) was dropped on 2026-12-05 and is not synced, cherry-picked, or PR'd to any more — do not re-add it. Day-to-day work lands on `main` directly: `<type>/<slug>` branch (`feat/...`, `fix/...`, `docs/...`) → rebase onto `main` → `git merge --ff-only` → `git push origin main`.
- Everything is ours now, including what used to be "fork-only": `Splunk-App/`, `CLAUDE.md`, `docs/repo-graph.md`, the spec files and `graphify-out/`. The HEC export (`docs/adr/0005-splunk-hec-export.md`) is a first-class feature here, not an upstream-rejected side branch.
- Every commit is a valid Conventional Commit (`<type>(<scope>)<!>: <description>`) — it is what the release notes are assembled from, and what tells a reader six months later which change breaks an operator's saved SPL.
- Run the pre-commit checks below before pushing. GitHub Actions has never run on this repo: `.github/workflows/release-please.yml` and `publish.yml` are inert leftovers from the upstream setup, nothing triggers them, and they are not a safety net. (Delete them in a `ci:` commit if you want the tree honest.)

## Releases are hand-managed (since 2026-12-05)

There is no release-please run any more: cut a release yourself, in one commit, then tag it. Commit types still decide the number — that is the only reason they are enforced:

| Type                                                       | Bump (pre-1.0)                  |
| ---------------------------------------------------------- | ------------------------------- |
| `feat:`                                                    | minor                           |
| `fix:`                                                     | patch                           |
| `feat!:` / `BREAKING CHANGE:`                              | minor (we stay pre-1.0 — see below) |
| `chore`, `docs`, `refactor`, `test`, `ci`, `perf`, `style` | none                            |

A release commit is `chore(release): <version>` and touches exactly the version fields release-please used to own, all in step:

1. `version` in `Cargo.toml`, 2. `version` in `frontend/package.json` (use `npm version --no-git-tag-version`, it fixes `frontend/package-lock.json` too), 3. `Cargo.lock` (any `cargo check` after 1 rewrites it), 4. `.release-please-manifest.json`.

Then `git tag spark-dashboard-vX.Y.Z && git push origin main --tags` and `gh release create spark-dashboard-vX.Y.Z --generate-notes` — the GitHub Release is the changelog now. `CHANGELOG.md` is historical: it holds what release-please wrote up to 0.16.0 and is not maintained by hand.

**No crates.io publish.** The `spark-dashboard` name on crates.io belongs to the repo we dropped, and publishing from here would fight it for the name. Deploying means `./deploy-local.sh` on the host (builds the frontend, swaps `/usr/local/bin/spark-dashboard`, restarts the service).

### Propose a version, then ask (standing rule, 2026-10-06)

When a batch of work finishes, **propose the next number and ask the human before anything ships** — never let a bump happen on its own, and never bump to "help" with work still in flight. The proposal states: the number, the commit types that justify it, and whether to batch it with in-flight work instead of dripping minors (every `feat` is a minor, so a release per merge makes the number meaningless).

**We stay on `0.x` indefinitely**: no 1.0.0, so a minor bump carries no promise of stability and the number can never signal breakage. A breaking change is `feat!:`/`BREAKING CHANGE:` → still a minor, and the release notes' BREAKING CHANGES section (written like 0.14.0's: names exactly what an operator loses) is the only upgrade warning. Keep scopes stable and few — `(hec) (gpu) (dashboard) (engines) (metrics) (deploy) (docker) (config) (frontend) (ui)` — that grouping, not the number, is what makes a release readable.

`DASHBOARD_SCHEMA_VERSION` is a **separate axis** (the on-disk document contract, bumped on every shape change including additive, with a migration + version test). Never encode it in the app version; do name it in the release notes, since it decides whether an operator's saved config survives the upgrade.

Dependency changes to `Cargo.toml`/`frontend/package.json` are fine when driven through the proper tooling (`cargo update`/`cargo add`, `npm install`/`npm update` — which also rewrite `Cargo.lock`/`frontend/package-lock.json`); only the `version` fields move in a `chore(release):` commit.

## Pre-commit checks (run before pushing)

Rust changes (`src/`, `Cargo.*`):

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

Frontend changes (`frontend/`):

```bash
cd frontend && npm run lint && npm run build && npm test -- --run

# only when a *.browser.test.tsx changed (one-time: npx playwright install chromium)
cd frontend && npm run test:browser
```

`npm run lint` is enforced by the `frontend` CI job and the baseline is clean — a new error fails the build, so don't let one land.

Vitest runs two projects, so `npm test` alone does not cover both. `npm test` is `unit` (jsdom); specs named `*.browser.test.tsx` belong to `browser`, run in headless chromium, and are enforced by the `frontend-browser` CI job. Put a spec there only when it depends on real layout or CSS — jsdom measures every box as 0×0 — and keep that project small, since it costs a browser download.

If both stacks changed, run both blocks. If embedded assets changed, build the frontend first (`rust-embed` needs `frontend/dist/`).

Docker changes (`deploy/docker/Dockerfile`, `deploy/docker/docker-compose*.yml`):

```bash
./dev/docker-dev.sh --build-local   # buildx multi-stage build smoke test (no GPU)
```

## Dependencies — pick the latest stable

When a dependency is **introduced or selected for the first time** — a crate, npm
package, Docker base image, GitHub Action, toolchain version, anything pinned —
check its newest/latest **stable** release first and pin to that, rather than
copying an older version from memory or an existing line. Verify against the
source of truth (crates.io / npm / the registry's tags / upstream releases), not
training-data recall.

Pick the latest stable available for that distribution channel — and actually
look it up. (Lesson learned the hard way: Google distroless's newest Debian
variant is `-debian13`/trixie, which is also its default — not `-debian12`, which
recall wrongly insisted was the newest. The registry/README is the source of
truth.) State the version you picked and why in the PR/commit.

## Metrics contract (Rust ↔ frontend)

When you change `MemoryMetrics`/`GpuMetrics`/`CpuMetrics` shape, serde names, display logic, or fields — update all of these in the same PR:

1. Rust unit tests in `src/metrics/`
2. TS types in `frontend/src/types/metrics.ts`
3. Formatters in `frontend/src/lib/format.ts`
4. Vitest specs in `frontend/src/__tests__/`
5. Components in `frontend/src/components/`

If one is genuinely N/A, say so in the commit.

## Dashboard schema versioning

`DASHBOARD_SCHEMA_VERSION` (`frontend/src/lib/dashboard/schema.ts`) is bumped for **every** document-shape change — additive ones included (policy adopted with upstream v0.14.0). A bump without a migration protects the new field from an older build's lossy save. In the same PR: the version bump, a migration step in `migrations.ts` (identity for additive changes), and a version test in `schema.test.ts`.

## Tests ship with the change

No behavior change merges without test coverage in the same PR. Rust branches → `#[cfg(test)]`. Frontend components/formatters → Vitest. New API field → both sides.

## Agent skills

### Issue tracker

Issues live in GitHub Issues (`gh` CLI); external PRs are also a triage surface. See `docs/agents/issue-tracker.md`.

### Triage labels

Default vocabulary (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`); existing `wontfix` label reused. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `CONTEXT.md` + `docs/adr/` at the repo root. See `docs/agents/domain.md`.

## graphify

This project has a knowledge graph at graphify-out/ with god nodes, community structure, and cross-file relationships.

Rules:
- For codebase questions, first run `graphify query "<question>"` when graphify-out/graph.json exists. Use `graphify path "<A>" "<B>"` for relationships and `graphify explain "<concept>"` for focused concepts. These return a scoped subgraph, usually much smaller than GRAPH_REPORT.md or raw grep output.
- If graphify-out/wiki/index.md exists, use it for broad navigation instead of raw source browsing.
- Read graphify-out/GRAPH_REPORT.md only for broad architecture review or when query/path/explain do not surface enough context.
- After modifying code, run `graphify update .` to keep the graph current (AST-only, no API cost).
