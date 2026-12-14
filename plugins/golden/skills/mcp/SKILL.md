---
name: mcp
description: Use when the user wants an AI agent or MCP client to use golden without a shell: "add golden as an MCP server", "enable the golden MCP", "let Claude Desktop / Cursor run my collections", "golden mcp", "make it read-only for the agent". Explains how to turn the opt-in `golden mcp` stdio server on, what its four tools return, and its safety limits. NOT for running collections from a terminal (use the run skill).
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

- `list_collections`: collections, folders, requests. Start here.
- `run_collections`: runs scripts and tests. Returns totals and one row per request; failed assertions, errors and `console.log` lines are attached only where they exist. `verbose: true` returns the full report.
- `send_request`: one request through the script pipeline. Body comes back as text, cut at `max_body_bytes` (default 20000).
- `request_curl`: the curl of one request.

## Limits it keeps

- Credential headers (`Authorization`, cookies, API keys) are always `***` in results.
- One result is at most 60000 characters; a response body above 16 MB is dropped past that point.
- Each request times out after 30 s (`timeout_ms`), a whole call after 600 s (`max_seconds`); the run is stopped then.
- Every call is a short-lived child process, so the server itself stays small and idle between calls.

## `--read-only`

Use it when the agent may point at a shared or production environment. `run_collections` then keeps only `GET`, `HEAD` and `OPTIONS` requests, and `send_request` refuses any other method before it is sent.

It filters the collection's requests. A script that calls `pm.sendRequest` (for example a token fetch) still runs, because safe requests need it.
