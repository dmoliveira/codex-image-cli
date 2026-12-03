# AI agent guide 🤖

`codex-image` is designed to be called by agents without a terminal prompt, browser, or human confirmation.

## Discover first

```bash
codex-image ai-help --json
codex-image doctor --json
```

`doctor` checks the local Codex executable/login status and API-key presence without generating an image. Its login/key results are non-authoritative and do not verify entitlement, billing, or model access.

Direct API generation uses `gpt-image-2.6-flare`. Batch submission uses
`gpt-image-2.5-flare`, because GPT Image 2.6 does not support Batch. Default
Codex generation does not claim a model ID. `ai-help --json` reports the
model/operation matrix; reports and durable Batch jobs include the model
actually used. Older `gpt-image-2` Batch jobs remain recoverable.

## Safe execution recipe

1. Create a project-owned, non-symlinked directory such as `artifacts/design`.
2. Choose a safe output stem: ASCII letters/digits, then letters/digits/`_`/`-`, 1–80 characters.
3. Run `generate --dry-run --json` and parse its one JSON object. The default provider is the authenticated Codex CLI subscription. Add `--provider api` only when deliberately selecting separately billed direct API usage.
4. Invoke `generate --json` once, or use the explicit Batch lifecycle for asynchronous work.
5. Parse `ok`, `status`, `exit_code`, `outputs`, `retained_artifacts`, `possibly_modified_paths`, `cost_preview` when present, and Batch `request_counts`. Codex subscription usage is account-dependent; no `cost_preview` is reported for Codex and its absence does not mean zero usage.
6. Never auto-retry codes 5–7. Surface the provider/request ID when present and path list to the caller instead.

Generation defaults to one `1024x1024` PNG at `low` quality. Codex treats size and quality as best-effort hints; the API provider supports the documented parameters when explicitly selected.

The required pull-request `live-image` check makes exactly one low-quality,
1024x1024 direct API request and validates the actual generated PNG. It uses
the `OPENAI_API_KEY` secret from the approval-protected
`live-image-generation` GitHub Environment; API billing applies. Set up that
environment secret with a dedicated API key. Offline fixtures prove local
request/response handling but do not prove account access or real generation.
To run the same check locally, use `make live-image-test`; it requires
`OPENAI_API_KEY` and makes one billable request without retrying.

For typed callers, prefer a version 1 `--request-file` JSON request. Omit its `provider` for Codex; set `"provider": "api"` in the file to opt into API billing. Keep output naming and security approvals as separate CLI flags.

```bash
mkdir -p artifacts/design

codex-image generate \
  --prompt "Minimal editorial hero illustration: a robot gardener tending a rust-colored flower" \
  --output-dir artifacts/design \
  --prefix robot-garden \
  --n 1 \
  --format png \
  --quality low \
  --dry-run \
  --json

codex-image generate \
  --prompt "Minimal editorial hero illustration: a robot gardener tending a rust-colored flower" \
  --output-dir artifacts/design \
  --prefix robot-garden \
  --n 1 \
  --format png \
  --quality low \
  --json
```

The direct API dry-run report contains a non-binding `cost_preview`. Codex
reports omit it because subscription usage is account-dependent; absence does
not mean zero usage or unlimited entitlement. GPT Image 2.6/2.5 API models are
token-priced, and this CLI does not predict their output
tokens, so their preview is `unavailable`—unknown, not zero. The older
`gpt-image-2` per-image table is retained only for historical compatibility.
Where an estimate is available it is output-only:
`scope: "output_only"`, `total_cost_status: "unknown"`, and `excluded_charges`
identify charges that are not guessed locally. Custom origins are also
intentionally unpriced. Dry-run validates output collisions without creating
files or reading a key; API dry-run also validates endpoint policy. High, xhigh,
and max quality can be planned without confirmation, while non-dry-run
generation using them requires `--confirm-high-quality`.

For asynchronous API work, persist the job file and never resubmit after an unknown POST outcome:

```bash
codex-image batch submit \
  --provider api \
  --prompt "Minimal editorial hero illustration: a robot gardener tending a rust-colored flower" \
  --output-dir artifacts/design \
  --prefix robot-garden \
  --n 2 \
  --quality low \
  --job-file artifacts/design/robot-garden-job.json \
  --json

codex-image batch retrieve \
  --job-file artifacts/design/robot-garden-job.json \
  --wait \
  --max-wait-seconds 300 \
  --json
```

To inspect local API estimates without a key or network access, use `cost`. Add `--day-by-day` and `--per-request` when a detailed audit is needed:

```bash
codex-image cost --period week --day-by-day --per-request --json
```

For large asset sets, use a bounded manifest run. Plan first, then pass the exact returned digest to the billable command:

```bash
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
  --run-file artifacts/design/run.json \
  --approve-plan <plan-sha256> \
  --shard-size 8 \
  --wait \
  --json
```

The manifest is bounded and contains only `id`, `prompt`, and optional safe `name` fields. Run state stores IDs, paths, shard/job state, and the plan digest, never prompts or credentials. Use `run direct` for bounded parallel synchronous work; its default concurrency is one and it never retries a generation POST.

Manifest runs created by earlier releases with the model-less plan digest are
recognized only when the exact historical digest and state match. They are
recovery-only: direct runs report durable outcomes without generating again,
while Batch runs may inspect or retrieve already-submitted child jobs but never
upload input or create new jobs. Their reports retain `gpt-image-2`; approve a
new plan and use a new run file for any unstarted work.

## Contract for tool authors

- **No interaction:** do not use `stdin`; `--prompt-file -` is deliberately rejected to prevent blocking.
- **No credential argument:** keys belong in the child process environment only.
- **No hidden retry:** one command makes at most one image-generation operation.
- **Batch recovery:** `batch submit` persists a job file; use `batch status`, `batch retrieve`, or `batch cancel` instead of resubmitting an unknown POST.
- **Files permission:** Batch input upload requires OpenAI `api.files.write`. A
  401 `api_files_write_scope_missing` result is terminal for that submission;
  grant the scope or use an authorized key, then start a fresh explicit job.
- **Explicit reconciliation:** use `batch recover` with a manually verified `--input-file-id` or `--batch-id` for unknown POST outcomes. It never retries the unknown POST, and may issue one new creation POST only from the confirmed `input_uploaded` state.
- **Endpoint trust:** repeat exact custom-origin or loopback approval flags on each Batch operation; never treat an editable job file as credential-destination approval.
- **No unsafe cleanup:** synchronous `generate` reserves private stages before invoking the provider, so a known non-overwrite collision yields code 3 and no generation operation. Batch output collisions are checked during retrieval, after remote Batch work may already have been billed; atomic no-clobber publication still protects competing writers.
- **No silent partial success:** every returned image must decode and match the requested PNG/JPEG/WebP container before publishing. Multi-file publishing cannot be atomically visible as a set, so an error reports possibly modified/retained paths instead of claiming success or deleting a concurrent replacement.
- **Provider choice:** default `generate` uses the authenticated Codex CLI and does not fall back to API billing. `--provider api` explicitly selects direct API usage through `OPENAI_API_KEY`. Batch submission and manifest `run direct`/`run batch` are API-only; Batch submission requires `--provider api`, and manifest runs require exact plan approval.
- **Quality gate:** `low` is the default; `--quality high`, `xhigh`, or `max` requires `--confirm-high-quality` after reviewing the provider-specific usage/cost warning.
- **Cost accounting:** `cost` reads only the local append-only ledger; missing token usage and custom origins are unpriced, `estimate_coverage: "partial"` means the displayed amount is not complete, and unknown outcomes are never treated as zero or auto-retried.
- **Preflight cost:** `cost_preview` appears for direct API operations only. It is a planning estimate, not an authoritative bill or spending cap. Codex omits it because subscription usage is account-dependent; omission does not imply zero usage. Keep previews separate from usage-derived `cost` totals and do not infer zero from an unavailable API preview.
- **Large runs:** plan and approve a manifest digest; never edit a manifest or run file after approval, and never resubmit assets marked in-flight or outcome-unknown.

See [API contract](API-CONTRACT.md) for schemas and exit-code semantics.
