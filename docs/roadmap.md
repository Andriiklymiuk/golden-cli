# golden roadmap

Written 2026-12-23 from a measured baseline of golden 2.1.5 (CLI) and the editor extension 2.1.6.

## Baseline

Measured on an Apple Silicon laptop against a local server, so the network is not the noise.

| What | Number |
| --- | --- |
| `golden --version` cold start | 4.7 ms |
| `golden doctor` | 6.2 ms |
| `golden list` | 6.7 ms |
| TUI load + first draw, 520 requests | 1.9 ms (+ process start) |
| `golden run`, 520 requests with tests | 8.25 s (15.9 ms per request) |
| `golden run`, 520 requests without scripts | 0.116 s (0.22 ms per request) |
| `golden run` on the seeded sample | 2 min 08 s, 8 of 40 requests fail (one dead host) |
| Feature probe against the reference runner | 17 of 53 checks agree |
| Conformance gate size | 3 fixtures, 4 requests, public hosts |

Where the run time goes: 98% is the script sandbox. Every script builds a new engine and parses the whole assertion library again (the CPU profile is all tokenizer and parser). Startup, parsing collections, reporters and the TUI first paint are already fast and are left alone. The HTTP client is rebuilt for every request, so no connection is ever reused and no cookie survives a request.

Where usefulness breaks, using only `--help`, the error text and `--reporter json`:

- Three requests named `get` in different folders cannot be told apart in the JSON report.
- An assertion failure shows the message but not the response, so finding the cause takes a second command.
- An undefined variable in a URL reports `builder error: relative URL without a base`.
- `--env stagin` (a typo) is silently ignored and the run goes on with the wrong values.
- `run nope/` says `no collections found` and not that the path does not exist.
- `--filter 'Users/*'`, the form the README shows, matches nothing.
- `--help` never states the exit codes. `list` and `doctor` have no machine output.
- The summary prints the sum of request times (`0ms`), never the wall time.

## The 10 we build, in order

Each line: who feels it, how often, the proof, the effort, what could go wrong.

1. **Compile the script sandbox once per run.** Everyone, every run. Proof: 8.25 s for 520 requests, 98% in the parser. Effort: medium. Risk: state leaking from one script into the next, so each script still gets a fresh global scope.
2. **One HTTP client per run: connection reuse and a cookie jar.** Everyone who calls a remote host, every run; everyone whose API logs in with a session cookie. Proof: a client is built per request; the probe request `cookie jar persists` fails. Effort: small. Risk: a cookie now reaches a later request, so `--no-cookies` switches the jar off.
3. **Compatibility pack and an offline conformance gate.** Everyone who brings an existing collection, on day one. Proof: 17 of 53 probe checks agree with the reference runner; path variables, the automatic JSON content type, typed variables, request changes from a pre-request script, legacy `tests[...]` globals, timers and more are missing; the gate covers 4 requests. Effort: large. Risk: a fix changes a result someone depends on, so every change is pinned by a gate fixture that the reference runner also passes.
4. **A failure report you act on in one read.** AI agents and CI readers, at every red run. Proof: the three `get` requests, and the second command needed to see a response. Each failed request gains its folder path, file and line, the response it got, the request it sent (secrets masked) and a hint; `--failed` reruns only what failed last time. The editor's runner shows the same detail. Effort: large. Risk: bigger reports and leaked secrets, so detail is added to failures only, capped and masked.
5. **Guidance: every error says what to do next.** New users and agents, in the first five minutes. Proof: the list above, and the seeded sample that fails 8 of 40. Exit codes and examples in `--help`, JSON output for `list` and `doctor`, path-aware `--filter`, warnings for an unknown `--env` and a filter that matches nothing, a sample that passes. Effort: small. Risk: a warning breaks a script that parses stderr, so warnings go to stderr only and exit codes do not move.
6. **Parallel runs.** CI and anyone with more than one collection, every run. Proof: collections run one after another; the sample waits 2 minutes on one dead host. `--parallel <N>` runs collection files side by side with ordered output; the editor's Run All uses it. Effort: medium. Risk: interleaved output and shared state, so each collection keeps its own scope and reports are written in file order.
7. **Snapshots.** Developers and agents, for every endpoint that has no test yet. Proof: the sample has 40 requests and most assert only the status. `--snapshot` records each response as the expected one and later runs diff against it; `--update-snapshots` accepts a change. The editor's runner gets the same two switches. Effort: large. Risk: values that change on every call, so volatile fields are matched by type and can be ignored by path.
8. **Watch mode.** Developers, all day. Proof: every edit needs a manual rerun. `golden run --watch` reruns when a collection, data file or `.env` changes; the editor reruns the open runner on save. Effort: medium. Risk: rerun storms, so changes are debounced.
9. **Run only what changed.** CI on pull requests and agents after an edit. Proof: a one-request change reruns everything (8 s before item 1). `--changed [<ref>]` runs the requests whose definition differs from a git ref. Effort: medium. Risk: a changed request that needs an earlier login, so collection and folder scripts still run and `--changed` says what it skipped.
10. **Load mode.** Developers before a release, weekly. Proof: nothing answers "how does this endpoint behave under 20 users"; after items 1 and 2 the runner is fast enough to measure a server and not itself. `golden load` runs a collection with `--users` for `--duration` and reports throughput and latency percentiles. Effort: medium. Risk: pointing it at production, so it needs an explicit target and prints what it will do first.

Big ones: 3, 4, 6, 7, 10.

## Shipped after the 10

- `--retry <N>` for a request that got no answer, and a 10 s default connect timeout (`--connect-timeout`).
- The MCP server: failure detail, `failed_only`, `changed_since`, snapshots, `check_setup`, `load_test`.
- The editor's runner: **Run changed**.
- `--reporter markdown` (job summary) and `--reporter annotations` (inline marks on a pull request); `pretty` stays on stdout when `--output` takes another format.
- `--reporter html`: one self-contained report file.
- TUI: the hint for a failed send shows under the error and on the Tests tab.
- A smaller binary: 11.3 MB to 7.6 MB with full link-time optimisation and stripped symbols; run time unchanged (1.49 s and 1.48 s for 520 requests).
- `golden upgrade`: reads the latest version from the release page, so it works when the hourly API limit of a shared address is used up, and it reports the version that is installed after Homebrew ran instead of always saying "Upgraded".
- The release job: both macOS targets build in one job, and the job fails when a target has no archive.
- The job that starts a release also watches it: when no build machine takes a job within 90 seconds it cancels the request and asks again, up to 12 times; a real failure stays red.

## Later

- More auth types: AWS signature v4, digest, OAuth 1, Hawk, JWT bearer, NTLM.
- Vendored script libraries: `moment`, `cheerio`, `xml2Json`.
- Contract check: validate responses against an OpenAPI spec while running.
- Coverage: which operations of an OpenAPI spec no request touches.
- Parallel iterations and data rows inside one collection.
- Typed data-file values (numbers and booleans stay typed).
- `golden diff`: run one collection against two environments and diff the responses.
- A scaffolding command that adds a request without hand-editing JSON.
- A mock server that replays saved examples.
- Binary file bodies, proxy and client certificate flags.
- TUI: snapshot diff and a rerun-failed key.
- Code lenses in collection files to send or run from the JSON.

## Killed

- Faster startup: 4.7 ms already.
- Faster reporters and TUI first paint: under 2 ms already.
- A second script engine: the cost was the repeated parse, not the engine.
- A daemon that keeps a warm process: item 1 removes the need.
- A plugin system for custom reporters: `json-stream` already covers it.
- Cloud sync and accounts: the point of golden is that the files live in git.
