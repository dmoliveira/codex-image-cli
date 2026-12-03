<p align="center">
  <img src="assets/hero-banner.svg" alt="Codex Image CLI hero banner showing an AI image pipeline" width="100%" />
</p>

# Codex Image CLI 🖼️⚡

> A safe, non-interactive Rust CLI for generating current OpenAI GPT Image assets from any terminal or AI agent.

[![CI](https://github.com/dmoliveira/codex-image-cli/actions/workflows/ci.yml/badge.svg)](https://github.com/dmoliveira/codex-image-cli/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/dmoliveira/codex-image-cli?display_name=tag&sort=semver)](https://github.com/dmoliveira/codex-image-cli/releases)
[![Rust 1.86+](https://img.shields.io/badge/Rust-1.86%2B-dea584?logo=rust)](https://www.rust-lang.org/)
[![GPT Image 2.6 and 2.5](https://img.shields.io/badge/OpenAI-GPT%20Image%202.6%20%2F%202.5-412991?logo=openai&logoColor=white)](https://developers.openai.com/api/docs/guides/image-generation)
[![License: MIT](https://img.shields.io/badge/License-MIT-f0c674.svg)](LICENSE)
[![Support via Stripe](https://img.shields.io/badge/support-stripe-635bff?logo=stripe&logoColor=white)](https://buy.stripe.com/8x200i8bSgVe3Vl3g8bfO00)

**[Read the friendly documentation site →](https://dmoliveira.github.io/codex-image-cli/)**

## Why this exists 🎯

AI tools such as OpenCode need a small, predictable image command—not a browser flow or an interactive wizard. `codex-image` provides:

- 🤖 **Agent-ready JSON** via `ai-help --json`, `doctor --json`, and `generate --json`
- 🧾 **One explicit generation operation** per command; no automatic retry of billable image requests
- 📁 **Safe deterministic files** with collision protection, staged writes, and controlled `--overwrite`
- 🔒 **Subscription-first generation**: authenticated Codex CLI by default; direct Image API only with `--provider api`
- ⏳ **Durable Batch lifecycle**: submit, inspect, retrieve, and cancel bounded API jobs without hidden retries
- 🧭 **Manifest runs**: plan, resume, shard, and execute large asset sets with bounded direct concurrency or durable Batch children
- 🧪 **Layered validation**: unit tests and fake-API offline E2E, plus a required live API image-generation check on pull requests

## Important account reality ⚠️

Default `generate` calls use the locally authenticated Codex CLI and fully decode the resulting PNG before publishing it. They do not read `OPENAI_API_KEY` or fall back to the direct API. Use `--provider api` to explicitly select direct Image API billing; that path reads `OPENAI_API_KEY` only from the environment.

ChatGPT/Codex subscriptions and API billing remain separate. Codex subscription usage and limits depend on the account and are not guaranteed to be unlimited or free. API access can also require billing setup and [organization verification](https://help.openai.com/en/articles/10910291-api-organization-verification).

Direct API generation uses `gpt-image-2.6-flare`; default Codex generation
does not claim a model ID. New Batch jobs use `gpt-image-2.5-flare`, because
GPT Image 2.6 does not support the Batch endpoint. Reports and Batch job
records expose the model where known; legacy `gpt-image-2` jobs remain
readable for recovery.

## Install from any terminal 🚀

The binary builds where Rust builds. For the public release, **real generation is supported on macOS and Linux** through a descriptor-pinned secure output backend. Other platforms can use `--dry-run`; they fail closed before any API request rather than falling back to racy filesystem operations.

### Install a tagged release with Cargo

```bash
cargo install --git https://github.com/dmoliveira/codex-image-cli.git \
  --tag v0.1.0 \
  --locked \
  codex-image-cli
```

The `codex-image` binary is placed in Cargo's bin directory (normally `~/.cargo/bin`). Ensure that directory is on `PATH`:

```bash
export PATH="$HOME/.cargo/bin:$PATH"
codex-image --help
```

### Install a local checkout

```bash
git clone https://github.com/dmoliveira/codex-image-cli.git
cd codex-image-cli
cargo install --path . --locked
```

### Update deliberately

Install a specific [released version](https://github.com/dmoliveira/codex-image-cli/releases) rather than silently tracking a branch:

```bash
cargo install --git https://github.com/dmoliveira/codex-image-cli.git \
  --tag vX.Y.Z \
  --locked \
  --force \
  codex-image-cli
```

Verify the published checksum from the release before installing artifacts directly. Cargo builds source from the named tag.

## Fast start ✨

```bash
# 1. Check local providers without generating an image.
codex-image doctor --json

# 2. Prepare an explicit output directory and validate the plan.
mkdir -p artifacts/design
codex-image generate \
  --prompt "A warm editorial illustration of a rust-orange fox using a terminal" \
  --output-dir artifacts/design \
  --prefix fox-terminal \
  --n 1 \
  --size 1024x1024 \
  --quality low \
  --dry-run \
  --json

# 3. Generate through the authenticated Codex CLI subscription by default.
codex-image generate \
  --prompt "A warm editorial illustration of a rust-orange fox using a terminal" \
  --output-dir artifacts/design \
  --prefix fox-terminal \
  --n 1 \
  --size 1536x1024 \
  --quality low \
  --json
```

The dry-run does not invoke Codex, read an API key, reserve files, create a
Batch job, or contact the network. Codex reports omit `cost_preview` because
subscription usage is account-dependent; omission does not mean zero usage.
Explicit API requests include a non-binding `cost_preview`, which is
`unavailable` for current token-priced models until actual token usage is
returned.

That writes `fox-terminal.png` after the generated PNG has passed full decoding.

When selected with `--provider api`, direct generation uses GPT Image 2.6 Flare. The default Codex provider supports one PNG per command and does not claim a specific model ID. Batch commands and manifest `run` execution remain API-only; Batch jobs use GPT Image 2.5 Flare, and manifest execution requires an exact plan approval before billable work.

## For AI agents 🤖

Ask the installed binary for its machine contract:

```bash
codex-image ai-help --json
```

Required facts for an agent:

| Need | Safe action |
| --- | --- |
| Prompt | `--prompt TEXT` or `--prompt-file FILE` (UTF-8 file; `-`/stdin is refused) |
| Structured request | `--request-file FILE` with versioned JSON; exclusive with generation flags |
| Provider | Omit `--provider` to use the authenticated Codex CLI subscription; use `--provider api` to opt into direct Image API billing |
| Capabilities | `codex-image ai-help --json` returns supported, best-effort, and unsupported fields per provider |
| Output directory | Create it first; it must be non-symlinked and already exist |
| One output | `--name hero` with `--n 1` |
| Several outputs | `--provider api --prefix hero --n 3` → `hero-01.png` … `hero-03.png` |
| Dry-run planning | Add `--dry-run --json`; it validates output safety without invoking Codex or opening a network connection. Only direct API dry-runs return an output-cost preview; its absence on Codex is not a zero-usage estimate. |
| Result parsing | Use `--json`; stdout contains exactly one JSON document |

Read the full [AI agent guide](docs/AI-AGENT-GUIDE.md) and [JSON/exit-code contract](docs/API-CONTRACT.md).

## Parameters 🛠️

```text
codex-image generate --prompt <TEXT> [OPTIONS]
```

| Option | Default | Notes |
| --- | --- | --- |
| `--prompt TEXT` | required* | Prompt text. Use a UTF-8 `--prompt-file FILE` up to 256 KiB for long local prompts. |
| `--request-file FILE` | — | Version 1 JSON generation request; cannot be combined with generation-setting flags. |
| `--provider` | `codex` | Omit it for the authenticated Codex CLI subscription; use `api` to opt into separately billed direct API usage. |
| `--n COUNT` | `1` | Codex supports one image; the direct API supports 1–4. |
| `--output-dir DIR` | `.` | Existing, non-symlink directory. The CLI never creates it implicitly. |
| `--name STEM` | — | Exact safe stem for one image only: `hero` → `hero.png`. |
| `--prefix STEM` | `codex-image` | Safe stem for one/many images: `hero` + 3 → `hero-01.png` … |
| `--format` | `png` | Codex supports PNG; the direct API also supports JPEG/WebP. Every response is fully decoded before publication. |
| `--size` | `1024x1024` | Codex treats this as a best-effort hint; the direct API accepts `auto` or `WIDTHxHEIGHT` within current GPT Image constraints. |
| `--quality` | `low` | Codex treats supported quality as a best-effort hint; the direct API supports `low`, `medium`, `high`, `xhigh`, `max`, or `auto`. High-quality requests require `--confirm-high-quality` where supported. |
| `--background` | `auto` | Direct API supports `auto` or `opaque`; Codex supports only `auto`. Transparent output is not exposed. |
| `--compression` | — | Direct API only; 0–100 for JPEG/WebP. |
| `--moderation` | `auto` | Direct API supports `auto` or `low`; Codex supports only `auto`. |
| `--overwrite` | off | Atomically exchanges a regular target, then validates that the displaced identity matches preflight. A mismatch is never called success; successful replacements retain a private backup listed in `retained_artifacts`. |
| `--timeout-seconds` | `180` | 1–300 seconds, one request only. |
| `--dry-run` | off | Validates output targets without invoking Codex or making network requests. For API, it also validates endpoint policy and may return a non-binding cost preview. Codex omits `cost_preview`; omission does not mean zero subscription usage. High, xhigh, and max quality may be planned without `--confirm-high-quality`. |
| `--json` | off | Stable JSON schema on stdout; diagnostics are not mixed in. |

`*` Exactly one of `--prompt` and `--prompt-file` is required.

### Structured request file

Use a request file when an agent already has typed parameters:

```json
{
  "schema_version": 1,
  "prompt": "A warm editorial illustration of a rust-orange fox using a terminal",
  "size": "1024x1024",
  "quality": "medium"
}
```

```bash
codex-image generate \
  --request-file request.json \
  --output-dir artifacts/design \
  --name fox-terminal \
  --dry-run \
  --json
```

The file cannot authorize overwrites, custom endpoints, API-key destinations, or insecure HTTP. Use CLI flags for those explicit trust decisions.
Omitting `provider` uses Codex. To opt into API billing with a request file, set `"provider": "api"` in the JSON; the `--request-file` option cannot be combined with `--provider`.

### Batch lifecycle

Batch is an explicit API-only workflow. It accepts at most 8 image requests locally, writes a durable job record, and never silently resubmits an upload or creation POST:

```bash
codex-image batch submit \
  --provider api \
  --prompt "A warm editorial illustration of a rust-orange fox using a terminal" \
   --output-dir artifacts/design \
   --prefix fox-batch \
   --n 2 \
   --quality low \
   --job-file artifacts/design/fox-batch-job.json \
  --json

codex-image batch status \
  --job-file artifacts/design/fox-batch-job.json \
  --json

codex-image batch retrieve \
  --job-file artifacts/design/fox-batch-job.json \
  --wait \
  --max-wait-seconds 300 \
  --json
```

Use `batch cancel --job-file FILE --json` when cancellation is appropriate. The job record contains remote IDs and recovery state but never stores the prompt, API key, or image data. Batch output is configured to expire after 30 days; retrieve results before expiry. Inspect `retained_artifacts` and `possibly_modified_paths` before any cleanup.

For a custom endpoint, repeat its exact `--dangerously-allow-api-key-to ORIGIN` approval on each status/retrieve/cancel/recover command. For loopback test endpoints, repeat `--allow-insecure-localhost`; trust approvals are intentionally not taken from an editable job file.

Use `batch recover --job-file FILE --json` for a job left in the safe `input_uploaded` state. For an unknown upload outcome, first inspect the remote Files API and pass `--input-file-id FILE_ID`; for an unknown create outcome, inspect the remote Batches API and pass `--batch-id BATCH_ID`. These explicit reconciliation flags never cause an automatic upload or duplicate creation.

### Large manifest runs

Use a bounded JSONL manifest for a large, parameterized asset set. Each non-empty line contains `id`, `prompt`, and an optional safe output `name` stem:

```jsonl
{"id":"hero-001","prompt":"A warm editorial hero image","name":"hero-001"}
{"id":"hero-002","prompt":"A cool editorial hero image","name":"hero-002"}
```

Plan before spending credits. Direct runs use `gpt-image-2.6-flare`; Batch
runs use `gpt-image-2.5-flare`. The plan digest binds the selected model, the
manifest, parameters, output directory, endpoint, and worker/shard settings;
reports and run files never contain prompts or keys:

```bash
codex-image run plan \
  --manifest assets.jsonl \
  --output-dir artifacts/design \
  --mode direct \
  --parallelism 2 \
  --json

codex-image run direct \
  --manifest assets.jsonl \
  --output-dir artifacts/design \
  --run-file artifacts/design/run.json \
  --approve-plan <plan-sha256> \
  --max-concurrency 2 \
  --json

# For Batch, obtain a separate digest with matching Batch settings first:
codex-image run plan \
  --manifest assets.jsonl \
  --output-dir artifacts/design \
  --mode batch \
  --parallelism 8 \
  --max-active-batches 1 \
  --wait \
  --max-wait-seconds 300 \
  --poll-interval-seconds 10 \
  --json

codex-image run batch \
  --manifest assets.jsonl \
  --output-dir artifacts/design \
  --run-file artifacts/design/batch-run.json \
  --approve-plan <plan-sha256> \
  --shard-size 8 \
  --wait \
  --json
```

`run direct` is API-only, defaults to one worker, and never retries generation POSTs. A definitive failure stops new dispatches unless `--continue-on-error` is explicit; ambiguous or invalid billed outcomes always stop. `run batch` persists its complete shard map before upload/create, allows bounded active child jobs, and never resubmits an in-flight or unknown child job. Resume the same run with the same approved settings after read-only Batch work completes. See [the run manifest contract](docs/specs/run-manifest.md).

### Endpoint overrides (advanced) 🔐

The default is exactly `https://api.openai.com/v1`. For a local fake API, use loopback HTTP only with an explicit acknowledgement:

```bash
codex-image generate ... \
  --api-base-url http://127.0.0.1:8080/v1 \
  --allow-insecure-localhost
```

Any custom **HTTPS** origin additionally requires an exact credential-destination acknowledgement:

```bash
codex-image generate ... \
  --api-base-url https://images.example.test/v1 \
  --dangerously-allow-api-key-to https://images.example.test
```

The CLI rejects non-loopback HTTP, embedded URL credentials, query/fragment URLs, redirects, and proxy use. Treat a custom origin as a deliberate decision to send your API key to that service.

### Cost reports 💰

API image requests are recorded locally without prompts, keys, image bytes, or response bodies. Inspect the current day, calendar week/month/year, or an explicit UTC range without a network call:

```bash
codex-image cost --period today --json
codex-image cost --period week --day-by-day --json
codex-image cost --period month --per-request --json
codex-image cost --period year --day-by-day --per-request --json
codex-image cost --from 2026-08-01 --to 2026-08-08 --day-by-day --per-request --json
```

Reports separate live and Batch requests and show priced, unpriced, pending-known, and unknown outcomes plus `estimate_coverage` (`complete` or `partial`). Amounts are local USD estimates from returned token usage and the versioned GPT Image token-rate snapshot; OpenAI billing records remain authoritative. Missing usage and compatible custom/loopback origins are recorded but unpriced. The append-only ledger defaults to `XDG_STATE_HOME/codex-image/costs.jsonl`, with documented fallbacks in [the API contract](docs/API-CONTRACT.md).

Before direct API usage, parse `cost_preview` from `generate --provider api --dry-run --json` or `batch submit --provider api --dry-run --json`. Codex subscription usage is account-dependent and has no local dollar estimate; absence of `cost_preview` does not mean zero usage. The historical GPT Image 2 per-image table is retained for old job records, but current API models are token-priced and this CLI does not predict their output-token counts; their preflight estimate is therefore `unavailable`, not zero. Treat any preview as a planning signal, not a quote or billing record.

## Cost and failure safety 🧯

`codex-image` never retries the API POST. It uses these stable exit codes:

| Code | Status | Meaning |
| ---: | --- | --- |
| 0 | `success` / `dry_run` | All requested outputs were published, or no-op planning succeeded. |
| 2 | `usage_error` | Fix local flags or prompt; for `--provider api`, check key presence and endpoint policy. |
| 3 | `preflight_error` | Output directory/path reservation failed; no POST was attempted. |
| 4 | `api_rejected` | A definitive 4xx API response arrived. |
| 5 | `outcome_indeterminate` | The operation may have completed; for API, the POST may have been processed. **Do not retry automatically.** |
| 6 | `invalid_success_response` | A successful provider result could not safely produce files. **Do not retry automatically.** |
| 7 | `output_commit_failed` | Valid returned data could not be completely published. **Do not retry automatically.** |
| 8 | `batch_not_ready` | A Batch job is still processing or exceeded its bounded wait. Query it again later. |
| 9 | `batch_observation_failed` | A read-only Batch status or output observation failed; retrying the observation is safe. |
| 10 | `batch_failed` | A Batch reached a failed or expired terminal state, or its output expired; inspect its error/output file before deciding what to do next. |

For codes 5–7, do not retry; inspect the reported provider and any `possibly_modified_paths`, and check API activity or account usage as applicable. Successful overwrites expose private backup paths in `retained_artifacts`; error paths retain only private transaction artifacts rather than performing unsafe pathname cleanup. Batch submission and cancellation outcomes are also never automatically retried. See [the complete contract](docs/API-CONTRACT.md).

## Quality checks ✅

```bash
make help
make check
make e2e
make live-image-test
```

`make e2e` starts a local fake Image API in a detached `tmux` session, closes stdin, generates a PNG through the real binary, validates the image/JSON, asserts one request, verifies the test key was not logged, and cleans up. The required `live-image` pull-request check separately makes one real, low-quality API request and fully decodes the returned PNG. It uses a key stored in the approval-protected `live-image-generation` GitHub Environment and incurs API billing. `make live-image-test` runs the same check locally; it is deliberately excluded from `make check` because it is billable.

## Support this project 💛

This is MIT-licensed software; voluntary support never unlocks or restricts CLI features.

- [Support via Stripe](https://buy.stripe.com/8x200i8bSgVe3Vl3g8bfO00)
- [Open a GitHub issue](https://github.com/dmoliveira/codex-image-cli/issues) for bugs and ideas

## Security and contribution 📚

- [Security policy](SECURITY.md)
- [Contributing](CONTRIBUTING.md)
- [Changelog](CHANGELOG.md)
- [API contract](docs/API-CONTRACT.md)
- [AI agent guide](docs/AI-AGENT-GUIDE.md)

`codex-image-cli` is an independent open-source project and is not affiliated with or endorsed by OpenAI.
