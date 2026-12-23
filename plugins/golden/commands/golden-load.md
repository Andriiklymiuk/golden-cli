---
description: Load test collections with the golden CLI: many users for a set time, with throughput and latency percentiles, and optional limits that fail the run. Pass what to load in plain words (e.g. "20 users for a minute on the shop collection", "p95 under 300 ms as a CI gate"); empty = 10 users for 30 s on collections/.
---

Run the golden **load** flow for the request in `$ARGUMENTS`.

- `$ARGUMENTS` = plain-words description of the load (users, time, which collection, limits). Empty → `golden load --users 10 --duration 30s`.
- Must run where the collections live (cwd has `collections/`, `.golden/`, or `.retriever/`), else pass `--collections <path>`.

Follow the `load` skill (`plugins/golden/skills/load/SKILL.md`): build the command, never add `--target` unless the user named that host and agreed, run it, then report req/s, p50, p95, p99, errors and the exit code.
