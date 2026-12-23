---
name: load
description: Use when the user wants to know how an API behaves under load with the golden CLI: "load test this collection", "how many requests per second", "what is the p95", "run 20 users for a minute", "add a latency gate to CI". Runs collections with many users at once and reports throughput and latency percentiles. NOT for a normal functional run (use the run skill) or for writing tests (test skill).
---

# golden load

`golden load` runs the collections with `--users` at the same time for `--duration`. Each user goes top to bottom, again and again, with its own cookies, variables and connection. Scripts and tests run as in `golden run`.

## Resolve intent → command

| Intent | Command |
|--------|---------|
| A first look | `golden load --users 10 --duration 30s` |
| One collection | `golden load collections/<name>.json -u 20 -d 1m` |
| Start gently | add `--ramp-up 20s` |
| Only reads | add `-X GET` |
| A gate | add `--max-p95 300 --max-error-rate 1` (exit 1 when passed) |
| For a script | add `--reporter json` |
| A host that is not local | `--target <host>`; only when the user named that host and said yes |

## Safety: never pick the target yourself

golden prints the plan first, then refuses any host that is not this machine or a private network until that host is named with `--target`. That flag is the user's decision. If golden refuses, show the user the message and the command; do not add `--target` on your own. Check `--env` too: an environment file can point `baseUrl` at production.

## Read the result

```text
request          count    req/s      p50      p90      p95      p99      max  errors
user             11003   2194.0      0.9      4.8     10.1     37.1    189.6       0
all requests     11003   2194.0      0.9      4.8     10.1     37.1    189.6       0
```

- Latency is in ms: the send-to-answer time of one request. Script time is not in it.
- `errors` counts requests that failed: a network error, or a failed test.
- JSON: `users`, `duration_ms`, `passes`, `totals`, `requests[]` (each with `id`, `requests`, `errors`, `failed_checks`, `throughput_rps`, `latency_ms.{min,mean,p50,p90,p95,p99,max}`, `statuses`), `limits[]`.
- Exit `0` clean · `1` a request failed or a limit was passed · `2` the load could not start.

## Gotchas

- One number is noise. Run twice, and say so when the two disagree.
- A collection that creates data creates it thousands of times. Prefer `-X GET` or a throwaway environment.
- The client machine is part of the result. Past a few hundred users on a laptop, golden measures the laptop.
