---
name: run
description: Use when the user wants to run Postman v2.1 collections with the golden CLI: "run the collection", "run the API tests", "run collections in CI", "run against staging", "run only the auth requests". Runs one/many collections (or a directory) headlessly, picks an environment, filters, repeats, and emits CI-ready reporters (pretty/junit/json/tap) with exit codes a pipeline can branch on. NOT for writing/debugging test scripts (use the test skill), a single request (send skill), or importing sources (import skill).
---

# golden run

Run collections headlessly, local or CI. What to run + how = read from repo (`collections/`, `.env*`, `Makefile`), never hard-coded.

## Resolve intent → command

| Intent | Command |
|--------|---------|
| Run everything | `golden run collections/` |
| One collection | `golden run collections/<name>.json` |
| Pick an environment | `golden run collections/ --env <name\|path>` |
| Only matching requests/folders | `golden run collections/ --filter '<glob>'` |
| Only certain HTTP verbs | `golden run collections/ -X GET` (repeatable, case-insensitive); composes with `--filter` |
| Safe read-only sweep (no writes) | `golden run collections/ -X GET`; never fires POST/PUT/PATCH/DELETE; ideal against staging/prod |
| Repeat N times | `golden run collections/ --iterations <N>` |
| Data-driven (1 iteration per row) | `golden run collections/ --data <file.json\|csv>`; rows overlay vars + feed `pm.iterationData` |
| Stop at first failure | `golden run collections/ --bail` |
| Per-request timeout | `golden run collections/ --timeout <ms>` |
| Skip TLS verification | `golden run collections/ --insecure` |
| Only what failed last time | `golden run --failed`; the loop after a fix |
| Only what a branch changed | `golden run --changed=origin/main` (default ref `HEAD`); also runs the requests the changed ones need variables from |
| Many collection files, faster | `golden run collections/ --parallel 4`; report stays in file order |
| Compare responses with saved ones | `golden run --snapshot`; accept a change with `--update-snapshots`; skip a field with `--snapshot-ignore <field>` |
| Run again on every save | `golden run --watch` (a person at a terminal; never in CI or from an agent: it does not exit) |
| A flaky network | `golden run collections/ --retry 2`; only a request that got no answer is sent again |
| A host that may be down | `--connect-timeout <ms>` (default 10000): fail fast when nothing accepts the connection |
| No cookies between requests | `golden run collections/ --no-cookies` (a run keeps them by default) |
| What is there, without a run | `golden list --json` (ids, methods, URLs, file lines) · `golden doctor --json` (invalid files, variables with no value) |

`--collections <path>` (global, repeatable) or `GOLDEN_COLLECTIONS_PATHS` overrides discovery roots. Names match a collection's `info.name` or a file path.

## Reporters (CI output)

`--reporter <pretty|junit|json|tap|markdown|html|annotations>`: repeatable; `pretty` default. `--output <file>` writes to a file instead of stdout; `pretty` and `annotations` stay on stdout when another format takes the file.

- `markdown`: totals, then each failure with its file:line, failed tests, hint and response. Made for a job summary or a pull request comment.
- `html`: one self-contained file (no scripts, nothing to load) with a row per request and the failure detail under each failed one. Made to open in a browser or keep as a CI artifact.
- `annotations`: one `::error file=…,line=…::` line per failed test; a CI job turns them into marks on the collection file.

```bash
# pretty on stdout for humans + JUnit on disk for the test reporter
golden run collections/ --reporter pretty --reporter junit --output results.xml
```

## Exit codes: DO NOT swallow them

- `0` all passed · `1` an assertion failed · `2` network/exec error OR bad path / no collections found. `>2` = crash.
- A status of 400 or more is a failure (`2`) only on a request with no tests. With tests, they decide: an expected `404` is a pass.
- In CI, let a non-zero exit fail the step; that's the gate.
- Under `bash -eo pipefail`, capture with `code=0; golden run ... || code=$?` so errexit doesn't kill the step on exit 1 before you inspect it.

## Gotchas (verified)

- **Summary line:** `N requests, M failed | X assertions, Y failed | Zms`. Read N: a `--filter` that matches nothing runs **0 requests and still exits 0** (golden warns on stderr). Green ≠ covered; check the count.
- **Read stderr.** Warnings go there and never change the exit code: an `--env` name that matched no file (with the names that exist), a path that does not exist, a filter with no match, what `--changed` skipped, which snapshots were written.
- **A failed request explains itself.** In `--reporter json` it has `id` (folder path + name), `line`, and `failure` with a `hint`, the request sent and the response received (secrets masked). Read that before sending the request again.
- **Snapshots in CI:** with `CI` set, golden never writes one; a request with no snapshot fails. Record them locally and commit `collections/__snapshots__/`.
- **`--changed` needs git history.** In CI fetch the base ref first (`fetch-depth: 0`), or golden exits 2 and says so.
- **`golden init`** seeds `collections/<info.name-slug>.json` (e.g. "Fake APIs Collection" → `fake-apis-collection.json`), NOT `sample-collection.json`. Prefer the `collections/` directory form so the filename never matters.
- `--reporter json` (machine-readable) and `--reporter junit --output results.xml` (the file is written even when the run fails) are the two CI/agent outputs.

## Phases

1. **Locate.** cwd has `collections/` (or `.golden/`/`.retriever/`)? None → tell the user or pass `--collections`. Check `Makefile` for an existing run target the team uses.
2. **Resolve env.** Multiple `.env*`? Ask or use the one named. Confirm it points where intended (local vs staging) before running anything sensitive.
3. **Run.** Build the command above. Long/flaky external APIs → add `--timeout`. CI → add `--reporter junit --output results.xml`.
4. **Report.** Surface pass/fail counts + the exit code. Exit `2` = host/network problem, not a test failure, and say so. Assertion failures → hand to the `test` skill to fix.
5. **After a fix.** `golden run --failed` reruns only what failed; run everything once more before calling it green.

For "how does it behave under load", use the `load` skill.
