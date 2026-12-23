---
name: mcp
description: Use when the user wants an AI agent or MCP client to use golden without a shell: "add golden as an MCP server", "enable the golden MCP", "let Claude Desktop / Cursor run my collections", "golden mcp", "make it read-only for the agent". Explains how to turn the opt-in `golden mcp` stdio server on, what its six tools return, and its safety limits. NOT for running collections from a terminal (use the run skill).
---

# golden mcp

`golden mcp` is an MCP server on stdio. It is **off by default**: nothing starts it until a client config names it. In Claude Code the skills of this plugin already cover the same ground through the shell, so only add the server when the client has no shell (Claude Desktop, Cursor chat) or the user asks for it.

## Turn it on

Claude Code, for the current project:

```bash
claude mcp add golden -- golden mcp
claude mcp add golden -- golden mcp --read-only   # GET, HEAD, OPTIONS only
```

Any client that reads an `mcpServers` block (`.mcp.json`, Claude Desktop, Cursor):

```json
{ "mcpServers": { "golden": { "command": "golden", "args": ["mcp", "--read-only"] } } }
```

Turn it off: `claude mcp remove golden`, or delete the block.

The server runs where the client starts it, so collections are found the same way as in the CLI. Point it elsewhere with `golden --collections <PATH> mcp`, or pass `cwd` on a tool call.

## Tools

- `list_collections`: collections, folders, requests. Start here. `json: true` returns ids, URLs and file lines.
- `check_setup`: which collection files are valid and which variables have no value. Sends nothing. Use it when a run cannot start.
- `run_collections`: runs scripts and tests. Returns totals and one row per request. A failed row adds the failed tests, `at` (file:line), a `hint` and the response status and body. `notes` holds golden's warnings. `verbose: true` returns the full report.
  - `failed_only: true`: only what failed the last time. Use it after a fix.
  - `changed_since: "origin/main"`: only the requests that changed since a git ref.
  - `snapshots: "check"` compares each response with the saved one and saves the ones that have none; `"update"` accepts the new responses; `snapshot_ignore` lists fields to skip.
  - `parallel: 4`: several collection files at the same time.
- `load_test`: several `users` for a `duration`; returns req/s and latency percentiles for each request. Local and private hosts only, at most 64 users.
- `send_request`: one request through the script pipeline. Body comes back as text, cut at `max_body_bytes` (default 20000).
- `request_curl`: the curl of one request.

## Limits it keeps

- Credential headers (`Authorization`, cookies, API keys) are always `***` in results.
- One result is at most 60000 characters; a response body above 16 MB is dropped past that point.
- Each request times out after 30 s (`timeout_ms`), a whole call after 600 s (`max_seconds`); the run is stopped then.
- Every call is a short-lived child process, so the server itself stays small and idle between calls.

## `--read-only`

Use it when the agent may point at a shared or production environment. `run_collections` and `load_test` then keep only `GET`, `HEAD` and `OPTIONS` requests, and `send_request` refuses any other method before it is sent.

## Load stays local

`load_test` cannot name a target. For a host that is not this machine or a private network, golden sends nothing and answers with the command the user runs in a terminal: `golden load --target <host>`. Do not work around it.

It filters the collection's requests. A script that calls `pm.sendRequest` (for example a token fetch) still runs, because safe requests need it.
