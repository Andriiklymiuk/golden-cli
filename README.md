<div align="center">

<img src="resources/icon.png" width="128" height="128" alt="golden">

# golden

**Run your Postman collections from the terminal: in CI, from an AI agent, or in a TUI.**

[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![Homebrew](https://img.shields.io/badge/install-brew-orange.svg)](#install)

[![CI](https://github.com/Andriiklymiuk/golden-cli/actions/workflows/golden-ci.yml/badge.svg)](https://github.com/Andriiklymiuk/golden-cli/actions/workflows/golden-ci.yml)
[![Release](https://github.com/Andriiklymiuk/golden-cli/actions/workflows/release.yml/badge.svg)](https://github.com/Andriiklymiuk/golden-cli/releases)

[![Reliability Rating](https://sonarcloud.io/api/project_badges/measure?project=Andriiklymiuk_golden-cli&metric=reliability_rating)](https://sonarcloud.io/summary/new_code?id=Andriiklymiuk_golden-cli)
[![Bugs](https://sonarcloud.io/api/project_badges/measure?project=Andriiklymiuk_golden-cli&metric=bugs)](https://sonarcloud.io/summary/new_code?id=Andriiklymiuk_golden-cli)
[![Code Smells](https://sonarcloud.io/api/project_badges/measure?project=Andriiklymiuk_golden-cli&metric=code_smells)](https://sonarcloud.io/summary/new_code?id=Andriiklymiuk_golden-cli)

[![Security Rating](https://sonarcloud.io/api/project_badges/measure?project=Andriiklymiuk_golden-cli&metric=security_rating)](https://sonarcloud.io/summary/new_code?id=Andriiklymiuk_golden-cli)
[![Vulnerabilities](https://sonarcloud.io/api/project_badges/measure?project=Andriiklymiuk_golden-cli&metric=vulnerabilities)](https://sonarcloud.io/summary/new_code?id=Andriiklymiuk_golden-cli)

[![Maintainability Rating](https://sonarcloud.io/api/project_badges/measure?project=Andriiklymiuk_golden-cli&metric=sqale_rating)](https://sonarcloud.io/summary/new_code?id=Andriiklymiuk_golden-cli)
[![Lines of Code](https://sonarcloud.io/api/project_badges/measure?project=Andriiklymiuk_golden-cli&metric=ncloc)](https://sonarcloud.io/summary/new_code?id=Andriiklymiuk_golden-cli)
[![Technical Debt](https://sonarcloud.io/api/project_badges/measure?project=Andriiklymiuk_golden-cli&metric=sqale_index)](https://sonarcloud.io/summary/new_code?id=Andriiklymiuk_golden-cli)

[![Quality Gate Status](https://sonarcloud.io/api/project_badges/measure?project=Andriiklymiuk_golden-cli&metric=alert_status)](https://sonarcloud.io/summary/new_code?id=Andriiklymiuk_golden-cli)
[![Coverage](https://sonarcloud.io/api/project_badges/measure?project=Andriiklymiuk_golden-cli&metric=coverage)](https://sonarcloud.io/summary/new_code?id=Andriiklymiuk_golden-cli)
[![Reliability Rating](https://sonarcloud.io/api/project_badges/measure?project=Andriiklymiuk_golden-cli&metric=reliability_rating)](https://sonarcloud.io/summary/new_code?id=Andriiklymiuk_golden-cli)
[![Maintainability Rating](https://sonarcloud.io/api/project_badges/measure?project=Andriiklymiuk_golden-cli&metric=sqale_rating)](https://sonarcloud.io/summary/new_code?id=Andriiklymiuk_golden-cli)

</div>

A single static binary that runs the Postman v2.1 collections already in your repo. It fires the requests, runs your `pm.*` test scripts, substitutes `.env` vars, and reports pass/fail with a CI/agent-friendly exit code. Run it bare for a full-screen TUI.

It's the command-line sibling of [Golden Retriever](https://github.com/Andriiklymiuk/golden-retriever) (the VS Code extension): **same git-synced `collections/` files**, edited in the editor, run in CI. No export, no second source of truth.

## Quick start

```bash
brew install andriiklymiuk/homebrew-tools/golden   # or see Install below

golden init                 # seed a sample collection under collections/
golden run collections/     # run everything; exit 0=pass 1=fail 2=error
golden doctor               # check the workspace + collections are healthy
golden                       # no args → interactive TUI
```

## Why

- **Gate every PR**: `golden run collections/ --reporter junit --output results.xml`. Non-zero exit fails the build.
- **Drive it from an AI agent**: non-interactive, speaks `--reporter json`, branchable exit codes, and ships a [Claude Code plugin](#drive-it-with-an-ai-agent).
- **One file everywhere**: the same collection runs in your editor, your terminal, CI, and an agent.
- **Nothing to install at runtime**: static musl Linux binaries (rustls, no OpenSSL), native macOS (Intel + Apple Silicon) and Windows.
- **Two binaries, identical:** `golden` and the short alias `gr`.

## Commands

| Command                                           | What it does                                                                         |
| ------------------------------------------------- | ------------------------------------------------------------------------------------ |
| `golden run [PATHS...]`                           | Run collections; reporters, `--filter`, `-X/--method`, `--env`, `--iterations`, `--data`, `--bail`, `--parallel`, `--failed`, `--changed`, `--snapshot`, `--watch`. |
| `golden load [PATHS...]`                          | Run collections with many users at once; throughput and latency percentiles (`--users`, `--duration`, `--max-p95`). |
| `golden list [PATHS...]`                          | List discovered collections + requests (`--filter`, `-X/--method`, `--json`).        |
| `golden send <COLL> <REQ>`                        | Fire one request, print the response.                                                |
| `golden curl <COLL> <REQ>`                        | Print the equivalent `curl` (`--mask` redacts secrets).                              |
| `golden import <SOURCE>`                          | Import Postman / Thunder Client / OpenAPI 3.x / Swagger 2.0 / curl / folder.         |
| `golden openapi [PATHS...]`                       | Export an OpenAPI 3.0 spec from the collections (`-o`, `--title`, `--server`).       |
| `golden init`                                     | Create `collections/` and seed the sample.                                           |
| `golden history <list\|replay N\|on\|off\|clear>` | Persisted request history.                                                           |
| `golden doctor [--fix] [--json]`                  | Health-check the workspace; `--fix` seeds `collections/`, `--json` for a script.     |
| `golden mcp [--read-only]`                        | Serve the collections to an AI agent over MCP (stdio). Off until you add it to a client. |
| `golden upgrade` (alias `update`, `upd`)          | Self-update via your install method (brew / installer).                              |
| `golden completion <shell>`                       | **Dynamic** shell completion: tab-completes collection / request / env names.       |

`--collections <PATH>` (repeatable) and `GOLDEN_COLLECTIONS_PATHS` override discovery on any command. `<COLL>` is a collection's `info.name` or a file path.

## Recipes

```bash
golden run collections/ --env .env.staging            # pick an environment
golden run collections/ --filter 'Auth/*'             # only matching folders/requests
golden run collections/ --parallel 4                  # four collection files at the same time
golden run --failed                                   # only what failed the last time
golden run --changed=origin/main                      # only the requests this branch changed
golden run --snapshot                                 # compare every response with the saved one
golden run --watch                                    # run again on every save
golden run collections/ --retry 2                     # a request that got no answer is sent again
golden load --users 20 --duration 30s                 # 20 users for 30 s: req/s, p50, p95, p99
golden run collections/ -X GET                        # only GETs, a safe read-only sweep (no writes)
golden run collections/ --data users.csv              # data-driven: one iteration per row
golden run collections/ --reporter junit --output results.xml   # CI report
golden run collections/ --reporter json --output run.json       # machine-readable for an agent
golden run collections/ --reporter markdown --output summary.md # totals and every failure with its response
golden run collections/ --reporter html --output report.html    # one file to open or attach: every request, failures explained
golden send "My API" "Login" --env .env.local         # fire one request
golden curl "My API" "Login" --mask                   # safe-to-paste curl
golden import openapi.yaml --from openapi --name "Billing"      # scaffold from a spec
golden import thunder-tests/collections/tc_col_api.json        # Thunder Client collection: tests, auth and all
golden openapi collections/ -o openapi.json --title "My API"    # export an OpenAPI spec
golden run --collections api/collections --collections web/collections   # many services at once
source <(COMPLETE=zsh golden)                         # dynamic tab-completion (add to ~/.zshrc)
```

## In CI

```yaml
- name: API tests
  run: |
    curl --proto '=https' --tlsv1.2 -LsSf \
      https://github.com/Andriiklymiuk/golden-cli/releases/latest/download/golden-cli-installer.sh | sh
    golden run collections/ --reporter junit --output results.xml --timeout 15000
```

Exit code is the contract: **`0`** all passed · **`1`** an assertion failed · **`2`** network/exec error or bad path/name · **`>2`** crash. An HTTP status of 400 or more is a failure (`2`) only on a request with no tests; when a request has tests, they decide, so a `404` your test expects is a pass. A typo'd name is `2` (fails the build), not a silent pass. `golden run --help` prints the same list with examples.

Two reporters are made for a pull request. `markdown` is a report of the totals and of each failure with the response it got; append it to the job summary. `annotations` prints one `::error file=…,line=…::` line per failed test, which marks the line of the collection file in the diff. With `--output`, `pretty` and `annotations` stay on stdout and the file gets the other format:

```yaml
- run: golden run collections/ --reporter annotations --reporter markdown --output "$GITHUB_STEP_SUMMARY"
```

More for a pipeline:

```bash
golden run collections/ --parallel 4                       # many collection files: one per worker, report in file order
golden run collections/ --changed=origin/main              # a pull request runs only the requests it changed (fetch the ref first)
golden run collections/ --snapshot                         # with CI set, a snapshot is never written: a missing one fails
golden load -u 10 -d 1m --max-p95 300 --max-error-rate 1   # a latency gate against a local or private host
```

## Drive it with an AI agent

golden is non-interactive and speaks JSON, so an agent (or any script) can run it and branch on the result. A bundled [Claude Code](https://claude.com/claude-code) plugin teaches one to do it:

```text
/plugin marketplace add Andriiklymiuk/golden-cli
/plugin install golden@golden
```

Using another agent (Cursor, Codex, Copilot, etc.)? Install the skills via [skills.sh](https://www.skills.sh):

```text
npx skills add Andriiklymiuk/golden-cli
```

| Skill · command             | Ask Claude...                                                                   |
| --------------------------- | ------------------------------------------------------------------------------- |
| `create` · `/golden-create` | _"scaffold collections for this corgi stack"_ · _"status check per service"_    |
| `run` · `/golden-run`       | _"run the collections with JUnit output for CI"_ · _"rerun what failed"_        |
| `load` · `/golden-load`     | _"20 users for a minute: what is the p95?"_                                     |
| `test` · `/golden-test`     | _"assert login returns 200 and save the token"_ · _"why is this test failing?"_ |
| `send` · `/golden-send`     | _"give me a masked curl for the create-user request"_                           |
| `import` · `/golden-import` | _"import this OpenAPI spec as Billing API"_                                     |

<details>
<summary>The <code>--reporter json</code> shape an agent parses</summary>

```jsonc
{
  "collections": [
    {
      "name": "Fake APIs Collection",
      "file": "collections/sample-collection.json",
      "iterations": [
        {
          "index": 1,
          "requests": [
            {
              "name": "Get API Root",
              "method": "GET",
              "url": "https://swapi.info/api",
              "status": 200,
              "time_ms": 141,
              "assertions": [
                { "name": "Status code is 200", "passed": true, "error": null }
              ],
              "error": null,
              "passed": true,
              "id": "Films/Get API Root",   // folder path + name: unique in the file
              "path": ["Films"],
              "line": 12                    // where the request starts in the collection file
              // on a failed request only: "failure": { "hint", "request", "response" }
              // with --snapshot: "snapshot": "matched|written|updated|mismatch|missing"
            }
          ]
        }
      ]
    }
  ],
  "totals": {
    "requests": 1,
    "failed_requests": 0,
    "assertions": 2,
    "failed_assertions": 0,
    "total_ms": 141
  }
}
```

Read `.totals.failed_assertions` (or branch on the exit code); drill into `.collections[].iterations[].requests[].assertions[].error` for the exact failure. A failed request also carries `failure`: the request golden sent and the response it got (secrets masked, bodies capped) and a `hint` when golden knows the likely cause, so one read is enough. Fix, then `golden run --failed` reruns only those requests. Every field above the comments was there before 2.2; the rest is new and additive.

`golden list --json` and `golden doctor --json` give the same ids, files and lines without a run. JUnit and TAP reporters are there too; `--output` is written even when the run fails. (Gotcha: a `--filter` matching nothing runs 0 requests and still exits 0. golden says so on stderr; a script checks `.totals.requests`.)

</details>

## MCP server (opt-in)

`golden mcp` lets an agent list, run and send your collections without a shell. Nothing starts it by default: add it to the client you want.

```bash
claude mcp add golden -- golden mcp               # Claude Code
claude mcp add golden -- golden mcp --read-only   # GET, HEAD, OPTIONS only
```

```json
{ "mcpServers": { "golden": { "command": "golden", "args": ["mcp", "--read-only"] } } }
```

Six tools: `list_collections`, `run_collections`, `send_request`, `request_curl`, `check_setup`, `load_test`. Results are built for an agent: a run returns totals and one row per request; a failed row adds the failed tests, the file and line of the request, and the status and body the server answered. `run_collections` also takes `failed_only`, `changed_since`, `snapshots`, `snapshot_ignore` and `parallel`. Credential headers are always masked; bodies and results are size-capped; each request and each call has a timeout. `--read-only` keeps a run to safe methods and refuses a write before it is sent. `load_test` only loads a host on this machine or a private network.

## Snapshots

A test for every endpoint that has none yet. The first run saves each response; later runs compare.

```bash
golden run --snapshot                          # save what is missing, compare the rest
golden run --snapshot --snapshot-ignore updatedAt,items.*.price
golden run --update-snapshots                  # the change is right: accept it
```

Snapshots live next to the collection in `__snapshots__/<file>.snap.json`; commit them. Values that change on every call are saved as a type, not a value: ids as `<uuid>`, times as `<date-time>` or `<timestamp>`, tokens as `<jwt>`. Edit the file by hand to loosen a field (`<any>`, `<string>`, `<number>`, `<boolean>`, `<array>`, `<object>`); an update keeps your markers. A long list keeps its first items and `<and N more items>`. When the `CI` variable is set, golden never writes a snapshot: a missing one fails the run.

## Load

```bash
golden load --users 20 --duration 30s
golden load collections/shop.json -u 50 -d 2m --ramp-up 20s --reporter json
```

Each user runs the collection top to bottom, again and again, with its own cookies, variables and connection. The table has one line per request and one for all: count, req/s, p50, p90, p95, p99, max, errors. Latency is the send-to-answer time of one request; script time is not in it. golden prints what it will do first, and refuses any host that is not this machine or a private network until you name it with `--target <host>`. `--max-p95 <ms>` and `--max-error-rate <percent>` turn it into a gate (exit 1).

## Collections & environments

- **Collections** are Postman v2.1 JSON under `collections/` (also `.golden/`, `.retriever/`), the layout the [Golden Retriever](https://github.com/Andriiklymiuk/golden-retriever) extension reads/writes, so they live in git next to your code.
- **Environments** are `.env` files (`--env <name|path>`); vars substitute into URLs/headers/bodies (`{{baseUrl}}`, `{{token}}`), plus Postman dynamic vars (`{{$guid}}`, `{{$timestamp}}`, `{{$randomEmail}}`, ...).
- **Test scripts** run a `pm.*` / chai sandbox (assertions, `pm.environment.set` chaining, `pm.sendRequest`, `pm.variables.replaceIn`, `pm.iterationData`, `setNextRequest`, crypto, `atob`/`btoa`); a conformance suite diffs golden against newman. Response helpers: `pm.response.to.have.status(n)`, `.to.be.ok` / `.success` / `.notFound` and the other status classes, `.to.have.header(name[, value])`, `.to.have.body(text|regex)`, `.to.have.jsonBody()` and `.to.have.jsonSchema(schema)` (draft-07 subset, local `$ref`). `console.log` lines show under the request in the pretty report and as `logs` in the JSON one. Collections written for other runners mostly run as they are: `:name` path variables, `pm.test.skip`, the legacy `tests[...]` and `responseBody` globals, `setTimeout`, `pm.cookies`, `pm.info`, `pm.execution`, request changes made in a pre-request script, and tests in a pre-request script (they count). A gate with 52 offline requests keeps golden and the reference runner in agreement.
- **Auth** blocks work at collection, folder and request level and inherit down the tree: `bearer`, `basic`, `apikey` (header or query), `oauth2` with a stored `accessToken`, `noauth` to switch it off. A header the request sets itself wins. For a token you have to fetch (OAuth2 client credentials), fetch it once in a collection pre-request script with `pm.sendRequest` and point a `bearer` block at the variable; `golden import` writes that for a Thunder Client collection.
- **Bodies**: `raw`, `graphql`, `formdata` (files too) and `urlencoded`. A raw JSON body gets its `Content-Type` when the request sets none.
- **A dead host fails fast**: golden gives up on a connection after 10 s (`--connect-timeout <ms>`), and `--retry <N>` sends a request again when the server gave no answer. A request the server answered is never repeated.
- **Cookies** are kept for the length of a run, so a login cookie reaches the requests after it; `--no-cookies` switches that off. Connections are reused the same way.
- **Run again faster**: `--failed` (what failed last time; golden remembers it per collection file, outside the repo, `GOLDEN_STATE_DIR` moves it), `--changed[=<ref>]` (what differs from a git ref, plus the requests it needs variables from), `--watch` (on every save of a collection, data file or `.env`).

## Install

```bash
# Homebrew (macOS + Linux)
brew install andriiklymiuk/homebrew-tools/golden

# shell installer (macOS + Linux)
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/Andriiklymiuk/golden-cli/releases/latest/download/golden-cli-installer.sh | sh

# Windows (PowerShell)
irm https://github.com/Andriiklymiuk/golden-cli/releases/latest/download/golden-cli-installer.ps1 | iex

# from source (Rust 1.82+)
cargo install --git https://github.com/Andriiklymiuk/golden-cli golden-cli
```

Then `golden upgrade` keeps it current via whichever method you used.

<details>
<summary>Build, test & release (contributing)</summary>

```bash
git clone https://github.com/Andriiklymiuk/golden-cli && cd golden-cli
cargo build --workspace
cargo test --workspace

# what CI gates on
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p xtask-conformance --release   # newman conformance oracle (needs Node)
make checkSampleCollection                 # embedded sample == on-disk sample
```

**Layout:** `crates/golden-cli` (the `golden`/`gr` binaries + TUI) · `crates/golden-core` (model, HTTP runner, env, `pm.*` sandbox, import) · `xtask-conformance` (newman diff) · `plugins/golden` (Claude Code plugin).

**Release:** `make incrementVersionPatch` (bumps `crates/golden-cli/Cargo.toml` + the plugin) → commit → push. `tag.yml` tags `vX.Y.Z` and dispatches `release.yml`, which builds all five targets with cargo-dist, publishes a GitHub Release (commit history in the notes), and bumps the Homebrew formula. Only secret needed: `HOMEBREW_TAP_TOKEN`. Targets: macOS arm64/x64, Linux arm64/x64 (musl, static), Windows x64.

</details>

## License

MIT © Andrii Klymiuk
