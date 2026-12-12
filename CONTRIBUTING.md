# Contributing 🤝

Thanks for improving `codex-image`.

## Local checks

```bash
make check
make e2e
make e2e-batch
```

Local and CI tests use fake providers and loopback endpoints. Keep real API keys out of tests, fixtures, screenshots, issues, and commits.

## Runtime changes

- Preserve zero-interaction behavior: no prompts, no browser auth, no implicit stdin reads.
- Keep API keys environment-only and redacted from every report/error path.
- A generation POST can be billable. Do not add automatic retries without documented, verified server-side idempotency.
- Add unit/integration coverage for endpoint policy, output handling, and JSON/exit-code behavior when changing them.
- Run the local checks above before opening a pull request.
