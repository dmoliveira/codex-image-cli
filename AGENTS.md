# `codex-image` agent guide 🤖🖼️

`codex-image` is a zero-interaction Rust CLI for the documented OpenAI GPT Image API.

Direct Image API generation uses `gpt-image-2.6-flare`; new Batch jobs use
`gpt-image-2.5-flare` because GPT Image 2.6 does not support Batch. See
`ai-help --json` for the operation/model matrix. Existing `gpt-image-2` Batch
jobs remain supported for recovery.

## Non-negotiable safety rules

- A ChatGPT/Codex subscription and API billing are separate. Key presence does **not** prove entitlement, billing, organization verification, or model access.
- Never put keys in flags, prompts, files committed to git, URLs, process output, or chat logs.
- Never retry exit codes `5`, `6`, or `7` automatically: the operation may have completed or consumed API/subscription usage even when no usable output arrived.
- This CLI has no interactive mode. Provide every input through flags, an existing UTF-8 prompt file, and environment variables.

## Agent-first workflow

```bash
# Discover the stable machine contract; no API call is made.
codex-image ai-help --json

# Check local Codex/API configuration; this does not generate an image.
codex-image doctor --json

# Validate parameters/names without reading a key, reserving files, or using a network.
codex-image generate \
  --prompt "<prompt>" \
  --output-dir ./artifacts/design \
  --prefix hero \
  --n 1 \
  --dry-run \
  --json

# Generate through the authenticated Codex CLI subscription by default.
codex-image generate \
  --prompt "<prompt>" \
  --output-dir ./artifacts/design \
  --prefix hero \
  --n 1 \
  --json
```

Omitting `--provider` uses the authenticated Codex CLI and does not fall back to API billing. Use `--provider api` only to explicitly select direct Image API usage with `OPENAI_API_KEY`. Codex subscription usage and limits depend on the account and are not guaranteed to be unlimited or free. Batch submission and manifest runs remain API-only; Batch requires `--provider api`, and manifest runs require an exact plan approval. Prefer `--request-file FILE` for typed generation parameters; keep endpoint and overwrite approvals as separate CLI flags. Use `batch recover` for explicit reconciliation of unknown Batch POST outcomes; it never retries an unknown POST and may create once only from a confirmed uploaded-input state.

Create `--output-dir` explicitly. It must exist and contain no symlinked path components. Use `--name` only for a single image; use `--prefix` for deterministic multi-image names. Parse `retained_artifacts` and `possibly_modified_paths` before taking any cleanup action; the CLI deliberately avoids unsafe automatic deletion in a concurrently writable directory.

Read [`docs/AI-AGENT-GUIDE.md`](docs/AI-AGENT-GUIDE.md) and [`docs/API-CONTRACT.md`](docs/API-CONTRACT.md) before changing runtime behavior.
