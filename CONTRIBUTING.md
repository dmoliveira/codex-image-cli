# Contributing 🤝

Thanks for improving `codex-image`.

## Local checks

```bash
make check
make e2e
make e2e-batch
```

These checks use local fake endpoints. Keep real API keys out of tests, fixtures, screenshots, issues, and commits.

The required `live-image` PR check runs after the offline tests pass. Review the exact PR revision, including its workflow, build and smoke-test code, before approving the `live-image-generation` environment. Approval gives that revision access to the environment's `OPENAI_API_KEY` for one billable generation. If the key is missing, the check fails before sending a request. Never automatically rerun a job after a possible charge.

## Runtime changes

- Preserve zero-interaction behavior: no prompts, no browser auth, no implicit stdin reads.
- Keep API keys environment-only and redacted from every report/error path.
- A generation POST can be billable. Do not add automatic retries without documented, verified server-side idempotency.
- Add unit/integration coverage for endpoint policy, output handling, and JSON/exit-code behavior when changing them.
- Run the local checks above before opening a pull request.
