# Managed OpenCode runtime probe

On 2026-12-17, two Linux OpenCode 2.6.0 servers kept separate sessions, accounts and project settings across restarts. **Private XDG directories alone do not isolate the Brain.** OpenCode read parent configuration, imported a legacy key and passed an explicit server password variable to a local MCP process.

This tests the [managed runtime proposal](opencode-brain-and-workers.md#managed-runtime). Both servers used the same installed executable, SHA-256 `ec9508cf530fc83a9b438eac6e2ce150f8684b557a52c94fa5ee535b4baf26b7`. This identifies the build tested. Release provenance and installer verification remain open.

## Test setup

Bubblewrap ran the probe with `--unshare-all --die-with-parent`, private `/tmp` on tmpfs, fresh `/proc` and `/dev`, and read-only mounts of `/usr`, the executable and the test script. Both servers shared the sandbox's loopback network. Neither could reach the host service, home directory or external providers. The second disposable instance stood in for an existing installation. No prompts or real credentials were used.

To repeat, create two private roots with `umask 077`. For each child, clear the environment and set only the following, substituting its own absolute root for `R`:

```text
PATH=/usr/bin:/bin
HOME=R/home
TMPDIR=R/tmp
XDG_CONFIG_HOME=R/config
XDG_DATA_HOME=R/data
XDG_CACHE_HOME=R/cache
XDG_STATE_HOME=R/state
XDG_RUNTIME_DIR=R/runtime
OPENCODE_SERVER_PASSWORD=<unique random value per launch>
```

Set `update` to `"disable"` in `R/config/opencode/opencode.json`. Run the absolute executable with `serve --hostname 127.0.0.1 --port 0` from `R/assistant`. Use the printed loopback URL directly. Keep startup output private. Omit the password variable for the generated-password test below.

## Observations

| Check | Result |
| --- | --- |
| Startup and authentication | Both servers selected distinct ports. `GET /api/info` returned 401 with missing, incorrect or sibling credentials. HTTP Basic with username `opencode` and the child password returned the expected PID, version, URL and private temp path. `opencode service status` in each private environment reported `stopped` while both endpoints worked. |
| HTTP and events | Opened `/api/event` with `Accept: text/event-stream` and repeated `types` filters for `session.created` and `session.execution.started`. Posted a titled session with `location.directory` to `/api/session` on each server. Each stream delivered its new ID. Each unfiltered session list contained only its own ID. Looking up the sibling ID returned 404 both ways. |
| Storage | Each root contained `data/opencode/opencode.db`, WAL and SHM files, `data/opencode/log/opencode.log`, `cache/opencode/bin` and `state/opencode`. Offline testing covered directory creation only for the cache. |
| Account discovery | Posted a dummy `openai` key with a distinct label to `/api/credential` on each instance. Only A received a fake `GROQ_API_KEY` and `data/opencode/auth.json` containing a fake Anthropic API key. Only A listed Groq and Anthropic providers and an imported Anthropic credential. Both returned `/api/integration/openai` metadata. Credential responses included the raw dummy key. Never log these bodies. |
| Config and extensions | `/api/config` showed the matching private global username, a command from **above** the assistant in `R/opencode.json`, and the assistant config. With `?directory=R/assistant`, each instance listed its own custom OpenAI model, Markdown agent, skill, active local plugin and connected mock stdio MCP server. A `Plugin.define` setup hook in `.opencode/plugins/<name>/index.ts` wrote a marker. The mock answered initialization and tool discovery. |
| Readiness | Early successful inventory responses included empty lists. The project entries appeared later. Model discovery worked offline even though the logs showed a failed catalog refresh at `models.opencode.ai`. Disabling updates does not prevent network attempts. |
| Restart | Sent SIGTERM to each owned child in turn and waited for exit, status 143. The sibling still answered with its original PID. Restarting with the same directories, a new password and a new port restored the original session ID, credential labels and project inventories on both sides. |

### Password handling and orphans

The mock MCP checked for the presence of `OPENCODE_SERVER_PASSWORD`. It was present when supplied to `serve`. In a separate launch without that variable, the server printed `server password <secret>` after the listening URL. That password authenticated successfully and the variable was absent in the mock. Prefer this mode if the pinned build supports it. Capture both output streams privately, redact before logging and drain them throughout the process lifetime. Treat plugins and MCP commands as trusted code.

The launcher exited immediately after spawning the last server. The server survived and accepted authenticated requests. The test harness was a Linux child subreaper, checked the child PID against `/api/info`, then terminated and reaped that known child. This demonstrates the orphan risk. Recovery by a newly started Kova process remains untested.

## Before enabling managed setup

1. Keep the environment allowlist and separate home, temp and XDG roots. Check the entire assistant ancestry for inherited configuration and extensions. The [configuration rules](https://opencode.ai/docs/config/) also give `/etc/opencode` precedence. Surface inherited policy and refuse unexpected executable configuration before launching. Same-user processes can still read accessible files. Test a restricted filesystem view if stronger isolation is required.
2. Pin and verify a release artifact. Test private startup beside a disposable **running shared service**, including stale service registrations and an occupied port. Never fall back to service discovery. Require authenticated child identity, then wait separately for project inventory with a deadline. Report login, catalog and runtime failures separately.
3. Add a supervised process group or cgroup, a per-root lock and bounded retries. Test supervisor crashes after readiness, descendant cleanup, stale PID reuse and recovery without signaling unrelated processes. Never use a stored PID or port alone as ownership evidence.
4. Repeat with `OpenCodeClient` and `run_sse_watcher`. This probe used Python HTTP/SSE against the wire formats in `crates/kova-opencode/src/{client,watcher}.rs`. The isolated worktree lacked `.toolchain/cargo/bin/cargo`, so the Rust client was not executed. Cover reconnect, live MCP tool calls, a mock model turn and upgrade rollback before testing authorized provider login and renewal separately.

References: [V2 API](https://opencode.ai/docs/build/api/), [server plugin lifecycle](https://opencode.ai/docs/build/plugins/server/).
