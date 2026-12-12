# CLI API contract 📐

This document describes the stable behavior of version 4 JSON reports for synchronous generation and the durable Batch lifecycle.

## JSON rules

With `--json`, the CLI writes exactly one JSON object and a newline to stdout. Ordinary application errors do not write to stderr in JSON mode. Reports never include an API key, authorization header, prompt body, server body, or base64 image data.

Successful generation reports and errors after provider selection identify the provider; failures before routing may omit it. The following is an example of an explicit direct API generation report. API generation includes a `cost_preview`; Codex generation omits that field because the CLI cannot estimate account-specific subscription usage.

```json
{
   "schema_version": 4,
  "ok": true,
  "status": "success",
  "exit_code": 0,
  "request": {
    "attempted": true,
    "image_count": 1,
    "model": "gpt-image-2.6-flare",
    "provider": "api",
    "request_id": "optional-safe-request-id"
  },
  "http": { "status": 200 },
  "outputs": ["artifacts/design/hero.png"],
  "retained_artifacts": [],
   "possibly_modified_paths": [],
   "cost_preview": {
      "status": "unavailable",
     "currency": "USD",
     "scope": "output_only",
     "total_cost_status": "unknown",
      "model": "gpt-image-2.6-flare",
     "transport": "live",
     "image_count": 1,
     "quality": "medium",
     "size": "1536x1024",
      "pricing_source": "https://developers.openai.com/api/docs/guides/image-generation#calculating-costs",
      "excluded_charges": ["text_input_tokens", "image_input_tokens"],
      "reason": "model_output_token_estimate_unavailable"
   }
}
```

Failure reports add:

```json
"error": {
  "code": "transport_outcome_unknown",
  "message": "The image POST may have been processed ...",
  "automatic_retry_safe": false
}
```

`outputs` is populated only after all requested files are published. `retained_artifacts` lists private backups deliberately retained after a successful overwrite; they are not automatically unlinked because a pathname-only cleanup can race a competing writer. `possibly_modified_paths` lists outputs/private artifacts that need inspection after a failure. The CLI never calls a multi-file result successful after a partial publication.

`request.attempted` indicates that the selected provider operation was started: for API it means the generation POST may have been sent, and for Codex it means the local Codex process was invoked. It is false for dry runs and local failures before provider invocation.

`cost_preview` is a non-binding preflight estimate of direct API image-output charges. Its `scope` is always `output_only` and `total_cost_status` is always `unknown`. It is included in explicit API dry-run, successful generation, and Batch lifecycle reports after request validation. The current `gpt-image-2.6-flare` and `gpt-image-2.5-flare` API models are token-priced; this CLI does not predict their output-token counts, so previews are `unavailable` with reason `model_output_token_estimate_unavailable`. Codex reports omit `cost_preview`: account-specific subscription usage is not priced by the CLI, and the field's absence does not mean zero usage or unlimited entitlement. The historical GPT Image 2 per-image output table remains available only for legacy job reporting. Prompt text and input-image charges are excluded rather than guessed. An unavailable preview is not a safety failure and does not imply zero cost.

`generate --dry-run` validates output-directory/target safety without invoking Codex, reading a key, writing the ledger, or using the network; with `--provider api`, it also validates endpoint policy. `batch submit --dry-run` requires `--provider api` and validates Batch endpoint policy and output safety without reading a key, creating a job file, or using the network. Non-dry-run `generate` at `high`, `xhigh`, or `max` quality requires `--confirm-high-quality`; dry-run may plan these settings without confirmation.

Batch reports add `operation`, job/remote IDs, `remote_status`, `request_counts`, `next_action`, and the same `outputs`, `retained_artifacts`, and `possibly_modified_paths` fields. `batch submit` uploads bounded JSONL input and creates a 24-hour Batch job with output retention configured for 30 days. A newly created Batch may validly report `status: "validating"` with zero request counts while the service parses the input; the client preserves that state and validates counts again once processing begins. `batch status` performs one read and exposes the latest completed/failed/total counts, `batch retrieve` can poll with `--wait` and a bounded `--max-wait-seconds`, `batch cancel` sends one cancellation request, and `batch recover` resumes only a confirmed-safe local state or attaches a manually reconciled remote ID after a read-only verification. Batch is API-only, locally limited to 8 image requests, and its job record never stores the prompt, API key, or image bytes. Remote POST outcomes are never automatically retried. Custom HTTPS and loopback endpoint approvals must be repeated explicitly on each operation; editable job records never grant credential-destination approval.

Manifest run reports use `schema_version: 2` and `operation` values `run.plan`, `run.direct`, or `run.batch`. They expose the selected `model`, `plan_digest`, aggregate asset counts, secret-free per-asset direct outcomes or per-shard Batch outcomes, and `next_action`. Current plan digests bind the operation-specific model. `run direct` requires `--run-file` and exact `--approve-plan` for billable execution; it marks each asset `dispatch_in_flight` before its one generation POST. `run batch` persists all shard/job paths before any upload/create POST. `outcome_unknown` and `dispatch_in_flight` entries are never automatically retried. Historical schema-1 model-less plan digests are recognized only against matching durable state and remain recovery-only under `gpt-image-2`: direct runs do not generate again, and Batch runs may inspect/retrieve submitted children but cannot upload or create new jobs. Unstarted work needs a new approved plan and run file. `run direct` exits 5 for unknown outcomes, 10 for definitive failures/stopped work, and 0 only when every asset succeeds; `run batch` exits 8 while child Batches remain pending.

## Cost tracking

Every direct API image POST and every Batch image request gets an immutable local ledger record. A durable `started` record is synchronized before a potentially billable POST; later response/output observations resolve that record without double-counting repeated status, retrieval, or recovery operations. Unknown POST outcomes remain pending/unknown and are never silently treated as zero.

The default ledger is `XDG_STATE_HOME/codex-image/costs.jsonl`, falling back to `XDG_CONFIG_HOME/codex-image/costs.jsonl` and then `$HOME/.local/state/codex-image/costs.jsonl`. It is append-only JSONL protected by a sidecar lock and contains request metadata, safe request IDs, Batch/custom IDs, optional token usage, outcome, and estimate metadata. Prompts, API keys, authorization headers, image bytes, and response bodies are never recorded. Use `--ledger-file FILE` to inspect another ledger.

`cost` never reads a key or uses the network. Dates are inclusive UTC calendar dates. Examples:

```bash
codex-image cost --period today --json
codex-image cost --period week --day-by-day --json
codex-image cost --period month --per-request --json
codex-image cost --period year --day-by-day --per-request --json
codex-image cost --from 2026-08-01 --to 2026-08-08 --day-by-day --per-request --json
```

The report uses cost schema version 2, separates live and Batch totals, and includes requests, image counts, priced/unpriced/pending-known/unknown counts, `estimate_coverage`, day rows, and optional per-request rows. `estimate_coverage` is `complete` only when every non-rejected operation has a usable finalized usage estimate; otherwise it is `partial`. `pending_requests` and `unknown_requests` are disjoint; unknown outcomes may have been billed and must not be auto-retried. Amounts are local estimates in USD, calculated from recorded token usage using `openai-gpt-image-token-rates-2026-12`; OpenAI billing/dashboard records remain authoritative. Per-request rows include the pricing snapshot used, so existing `openai-gpt-image-2-2026-08` records remain auditable. Missing usage is unpriced. Compatible loopback/custom origins are recorded but unpriced because the OpenAI rate card is not assumed for non-canonical endpoints. Batch uses the documented discounted rate card. The CLI does not infer a fixed per-image charge when token usage is absent. `--day-by-day` emits every selected UTC calendar day and rejects ranges longer than 3,700 days instead of silently omitting zero-usage days.

```json
{
   "schema_version": 4,
  "operation": "batch.submit",
  "ok": true,
  "status": "validating",
  "exit_code": 0,
  "job_file": "artifacts/design/job.json",
  "job_id": "job-example",
  "batch_id": "batch_example",
  "input_file_id": "file-example",
  "remote_status": "validating",
  "request_counts": { "completed": 0, "failed": 0, "total": 0 },
   "request": { "attempted": true, "image_count": 2, "model": "gpt-image-2.5-flare", "provider": "api" },
  "http": { "status": 200 },
  "outputs": [],
  "retained_artifacts": [],
  "possibly_modified_paths": [],
  "next_action": "run batch status or batch retrieve with this job file"
}
```

`request.provider`, when present, is `api` or `codex`. `request.model` is present only when the provider guarantees the model: direct API generation uses `gpt-image-2.6-flare`, new Batch submissions use `gpt-image-2.5-flare`, and Codex's built-in image model is intentionally not claimed. Existing Batch job reports retain the model recorded in that job file. `http.status` is present only for API responses. Codex process failures may add `process_exit_code`, `process_timed_out`, `diagnostics_bytes`, and `diagnostics_truncated` to `error`.

A cancelled Batch without an output file is a successful terminal observation with `status: "cancelled"` and an empty `outputs` array. If a cancelled Batch has an output file, retrieval uses the same all-or-nothing result validation as other Batch outputs; partial JSONL results are not published.

Terminal `failed` or `expired` Batches are also retrieved when `output_file_id` is present, so available completed results are not discarded. Without an output file, retrieval reports the terminal Batch failure and retains any available error metadata.

## Exit codes

| Code | Status | Provider operation attempted? | Agent behavior |
| ---: | --- | --- | --- |
| 0 | `success` / `dry_run` | yes / no | Consume outputs or planned paths. |
| 2 | `usage_error` | no | Fix flags or prompt; when using `--provider api`, check key presence and endpoint policy. |
| 3 | `preflight_error` | no | Fix directory, symlink, collision, permission, or reservation issue. |
| 4 | `api_rejected` | yes (API only) | Inspect the safe HTTP/request ID information; change input/config if appropriate. |
| 5 | `outcome_indeterminate` | possibly | Do **not** auto-retry; the operation may have completed or consumed usage. API POSTs may have been processed/billed. |
| 6 | `invalid_success_response` | yes | Do **not** auto-retry; provider output was unsafe, malformed, or oversized. |
| 7 | `output_commit_failed` | yes | Do **not** auto-retry; inspect paths and determine whether output is recoverable. |
| 8 | `batch_not_ready` | read-only | The Batch is still processing or the bounded wait elapsed; query it again later. |
| 9 | `batch_observation_failed` | read-only | A Batch read failed; retrying the observation is safe. |
| 10 | `batch_failed` | read-only | The Batch failed, expired, or its output file is unavailable; inspect remote error/output metadata before deciding what to do next. |

A redirect is refused without forwarding credentials, but it is classified as code 5 rather than code 4 because a POST may have been processed before the redirect response arrived.

## GPT Image model compatibility

The direct API uses separate documented model IDs because the latest model does not support every transport. Default Codex generation uses the local Codex image capability and does not claim a model ID:

| Operation | Model | Documented support |
| --- | --- | --- |
| `generate` (default provider) | Codex model unspecified | Authenticated Codex CLI subscription; one PNG per command |
| `generate --provider api`, `run direct` | `gpt-image-2.6-flare` | `POST /v1/images/generations`; Batch unsupported |
| `batch submit`, `run batch` | `gpt-image-2.5-flare` | `POST /v1/images/generations` and Batch |
| Existing Batch job recovery | Persisted job model, including legacy `gpt-image-2` | Read/recover only; new submissions use 2.5 Flare |

`ai-help --json` exposes this matrix. The direct API sends one documented Image API `POST /v1/images/generations` request with:

| Field | Local contract |
| --- | --- |
| `model` | fixed by operation: `gpt-image-2.6-flare` for direct generation, `gpt-image-2.5-flare` for Batch |
| `prompt` | non-empty, ≤32,000 Unicode scalar values; prompt files are bounded to 256 KiB before decoding |
| `n` | 1 for default Codex `generate`; 1–4 for `generate --provider api`; 1–8 for `batch submit` |
| `size` | `1024x1024` by default, or `auto`/dimensions meeting current GPT Image 2.5/2.6 16px/edge/ratio/pixel constraints; >`2560x1440` is experimental for 2.5 |
| `quality` | `low`, `medium`, `high`, `xhigh`, `max`, `auto`; `high`, `xhigh`, and `max` require `--confirm-high-quality` |
| `background` | `auto` or `opaque`; transparent output is not exposed by this CLI |
| `output_format` | `png`, `jpeg`, `webp` |
| `output_compression` | 0–100, only JPEG/WebP |
| `moderation` | `auto`, `low` |

API responses must contain exactly `n` `data[].b64_json` values. The 32 MiB per-image limit applies to the image file **after** base64 decoding. Codex must produce a regular, non-symlink PNG within the same limit. Every image must match the requested container and decode before any output is published. Images are limited to 3,840 pixels per edge and 8,294,400 pixels total; the decoder also receives a best-effort 128 MiB allocation limit.

For `generate`, a mismatched container is `image_format_mismatch`, a decoding failure is `corrupt_image`, excessive dimensions are `image_dimensions_too_large`, and an oversized file is `image_too_large`. Batch retrieval reports `batch_image_invalid` for an invalid item and publishes no partial results.

## Manifest input

`run plan`, `run direct`, and `run batch` accept bounded UTF-8 JSONL manifests. A record is `{ "id": "safe-id", "prompt": "...", "name": "optional-safe-stem" }`; `name` defaults to `id`. The current local limits are 50,000 assets, 64 MiB per manifest, and 32,000 Unicode scalar values per prompt. IDs and names are unique and ASCII-safe. Blank lines are ignored; unknown fields and malformed records are rejected before key reads or network requests.

Run output directories must already exist as regular non-symlink directories, contain no symlinked path components, and have valid UTF-8 paths.

## Provider/credential policy

- Default `generate` provider: the authenticated Codex CLI subscription. It currently supports one PNG per command and validates the generated bytes before publication; Codex account usage and limits are not verified or estimated locally.
- The direct Image API is opt-in with `--provider api`, using `OPENAI_API_KEY` from the environment.
- Batch commands require `--provider api` and use the durable lifecycle described above.
- Manifest `run direct` and `run batch` are API-only and require the exact approved plan before billable execution.

`ai-help --json` exposes the provider capability matrix. The default Codex provider accepts one PNG request and treats `size` and `quality` as best-effort hints. It rejects compression, non-auto background, and non-auto moderation before starting Codex. The API provider supports the full parameter set below.

- Default origin: `https://api.openai.com/v1`.
- API keys come only from `OPENAI_API_KEY` when `--provider api` is selected.
- Proxies and redirects are disabled.
- Local HTTP requires both a loopback host and `--allow-insecure-localhost`.
- Any non-loopback custom HTTPS origin requires `--dangerously-allow-api-key-to` containing that exact origin.
- URL userinfo, query, fragment, and non-loopback HTTP are rejected before a request.

Batch input upload requires an API key with OpenAI's `api.files.write` scope. A
recognized HTTP 401 response that explicitly reports this missing scope is
returned as the stable `api_files_write_scope_missing` API-rejection code. The
CLI never echoes the server message, never retries the rejected upload, and
does not proceed to Batch creation; grant the scope or use an authorized key
before beginning a fresh explicit submission.

Custom endpoint approval is an explicit trust decision, not a statement of OpenAI compatibility.

## Structured requests

`--request-file FILE` accepts bounded UTF-8 JSON with `schema_version: 1` and a required `prompt`. It may contain `provider`, `n`, `format`, `size`, `quality`, `background`, `compression`, and `moderation`. It is exclusive with those generation flags; output naming, overwrite, endpoint URLs, credential-destination approvals, and insecure-localhost approval remain CLI-only controls. Unknown fields, malformed JSON, stdin (`-`), and oversized files are rejected before key reads, reservation, subprocess creation, or network access.

## Secure output-platform support

Synchronous `generate` currently supports macOS and Linux. Those builds pin every output-directory component with descriptor-relative `openat` operations, reject symlinks, preflight-check final targets, and reserve private stages before invoking the provider (before the billable POST for API), then use atomic no-clobber/exchange publication with identity checks. Batch output reservation happens during retrieval after remote work may have been billed, but uses the same atomic publication protections. Private stages/backups are retained rather than automatically deleted when a name could have been concurrently replaced. On other platforms the CLI fails closed with `secure_output_transactions_unsupported` before invoking the provider; `--dry-run` remains available.
