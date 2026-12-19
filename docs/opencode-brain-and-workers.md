# Kova's OpenCode Brain and worker sessions

Design and implementation plan. The runtime section describes the implementation. The remaining sections include proposed work.

## Connect an existing installation

Setup checks saved connections, the managed installation, `PATH`, common CLI locations and OpenCode's XDG directories. A settings directory alone only means OpenCode has been configured. Kova checks whether the registered local port accepts connections. It ignores the service password and never runs the external CLI during discovery.

Confirm the CLI path to start the service if needed. Kova reuses a matching saved connection or requests a one-time loopback link. It checks the OpenCode V2 API before saving a new pairing. The first server becomes the Brain. For additional servers, choose the Brain explicitly. Existing OpenCode accounts and settings stay on that server. Kova does not update it.

If the CLI is unavailable, run `opencode pair` on the server and use **Pair a server**. Choose a provider and model, then use **Send test message** to check the current conversation.

## Managed runtime on Linux and Windows

Kova pins [OpenCode 2.6.0](https://github.com/anomalyco/opencode/releases/tag/v2.6.0). Linux x86-64 with glibc uses `opencode-linux-x64.tar.gz`. Windows x64 uses `opencode-windows-x64-baseline.zip`, which requires SSE4.2 and POPCNT. The installer checks the archive and executable against compiled-in SHA-256 digests. For offline setup, select the original archive or the extracted executable. Kova verifies the private copy again before every start.

The managed server listens on an ephemeral loopback port. Kova checks authentication, process identity, version and temporary directory before attaching. It allows four launch attempts and resets the retry count after two healthy minutes. A failed launch leaves a previously paired Brain selected. If an already selected managed server fails on restart, Kova waits for recovery or an explicit switch back.

Managed and paired modes retain separate Brain sessions, model choices and local notebooks. The visible Kova Chat log, worker attachments and other Kova preferences remain shared. Switching does not migrate a transcript or authorize access to the other server's provider accounts. Managed mode uses its own home and XDG directories and rejects inherited configuration at startup. Tools and plugins still run with your user permissions. Only install extensions you trust.

On Linux, run `python3 scripts/kova-worker-smoke.py target/release/kova --managed /path/to/opencode` to exercise switching in a disposable Bubblewrap environment without network access or provider credentials.

### Windows verification

Use a disposable standard account on NTFS. Leave provider sign-in empty. Kova stores the private executable under `%LOCALAPPDATA%\kova\runtime\opencode` and the private profile under `%LOCALAPPDATA%\kova\managed`. A junction in either path, an inherited OpenCode project or machine policy can block startup. Use pairing if the machine requires that policy.

1. Run the Windows `kova-opencode` test binary. Set `KOVA_TEST_WINDOWS_ZIP` to the full path of the official baseline archive and `KOVA_TEST_OPENCODE` to its extracted `opencode.exe`. Run the binary again with `--ignored verified_windows_archive private_servers_coexist_and_restart`. This checks the pin, concurrent servers, separate credentials, restart and database location.
2. In Brain settings, try a modified copy of the ZIP. Verify that setup rejects it and keeps the current Brain selected. Then confirm **Download and install**. Check that the assistant folder belongs to the private profile and the provider list loads without importing accounts.
3. End only the private `opencode.exe` identified by its full path. Confirm that Kova starts a new process. End the Kova daemon and verify that the private process exits. An independently running OpenCode service should stay up.
4. Restart Kova, return to paired mode, then resume the managed Brain. Verify the private profile survives. With Kova stopped, rename the private executable. Restart and use **Use local file** to restore it from the official ZIP. Verify that the same assistant folder opens.

## Product decision

Use OpenCode for the Brain in both setup modes. Kova owns voice, Chat, the overlay, user preferences and delegation. OpenCode runs the assistant conversation, chooses tools, manages context and provides models, plugins, agents, skills and MCP servers. Keep a normal, editable assistant project in both modes. Other harnesses can run tasks without becoming alternative Brains.

The Brain and workers can live on different servers. Someone using a managed Brain should be able to pair their development machine and continue a chat they started in OpenCode Desktop. Pairing a worker server must not move the Brain or replace its provider accounts.

## Setup and settings

Offer two choices at first run. Preserve existing paired installations on upgrade.

1. **Managed by Kova** (recommended). Download and verify a compatible official OpenCode executable, start a private instance, prepare the assistant project, connect a provider, select the Brain model and test a reply. Pick a Gatekeeper model separately when ambient listening needs one. Resume interrupted setup without reinstalling or losing accounts.
2. **Connect existing OpenCode**. Redeem an `opencode pair` link, select or create the assistant project on that server, then choose from its available models. Respect existing credentials, configuration and update policy.

Show which instance and project are active. Switching instances should explicitly select a destination project and conversation. Keep the old history accessible at its source. Never silently copy credentials or assume session IDs are portable.

Suggested control panel destinations:

- **Brain:** installation, providers and accounts, model, effort, personality, instructions, skills, agents, plugins, context and history.
- **Integrations:** project MCP servers, connected worker harnesses, paired servers and project defaults.
- **Tasks:** find existing chats, view attached sessions, follow progress, answer questions and manage approvals.
- **System → Updates:** separate Kova and managed OpenCode versions, update controls, release channel and recovery. Paired servers are owner-managed.

## Managed runtime

Use the official executable as a private child process supervised by Kova. Reuse `kova-opencode` for both modes. Avoid adding a JavaScript runtime to the Rust application. Start on Linux.

```text
~/.local/share/kova/
  runtime/opencode/versions/<version>/
  runtime/opencode/current
  managed/{config,data,cache,state}/
  managed/assistant/
    AGENTS.md
    opencode.jsonc
    .opencode/{agents,skills,plugins,tools}/
  assistant/                    existing default paired project
```

Prove isolation before building the wizard. Use process-local environment and explicit paths. Check config discovery up the directory tree, inherited provider variables, legacy credential imports, shared service discovery, database paths, plugins and caches. Run beside an existing OpenCode installation and verify in both directions that sessions, accounts and settings stay separate. Never modify the user's global OpenCode setup.

Test authenticated loopback `opencode serve` with the existing HTTP/SSE client. Verify private startup, readiness, port selection, authentication, shutdown and orphan recovery against the pinned release. Restart failed managed processes with bounded retries. Never stop an independently owned server. Distinguish runtime failure from provider login or model failure in diagnostics.

Install Kova's agent, MCP configuration and bundled skills in the managed project. Preserve personal skills, custom agents, instructions, tools, plugins and MCP entries across updates. Keep adopted projects user-owned. Provide **Open assistant folder** and **Open in OpenCode** against this exact instance so advanced customization never depends on Rune exposing every option.

## Provider authentication and model discovery

OpenCode owns provider-specific login, credential persistence and renewal. Kova presents the methods advertised by the selected server. Do not build a fixed provider catalog, implement provider OAuth separately or read credentials from OpenCode's database.

| User action | OpenCode V2 integration |
| --- | --- |
| Browse providers and sign-in choices | `integration.list`, `integration.get`, `provider.list` |
| Supply a key or use external credentials | `integration.connect.key`, `integration.connect.external` |
| Sign in through the browser | `integration.oauth.connect`, status, completion when requested, cancellation |
| Use a command-based login | `integration.command.connect`, status and cancellation |
| Manage accounts | `/api/credential`, credential activation, rename and removal where supported |
| Choose a model | `/api/model` scoped to the actual project directory |

Render required fields and instructions from method metadata. Handle browser callbacks, device codes, manual completion, cancellation, expiry and retry as applicable. For unfamiliar flows, open the managed instance's own `/connect` UI. Verify that fallback targets the right instance before offering it. Explain where a credential will be stored, particularly for remote servers. Keep secrets out of logs, exports and Kova settings.

Support custom endpoints through OpenCode provider configuration. Refresh inventory after authentication, account changes or explicit refresh. Keep the last successful list visible during refresh, scoped to the same server and project. Preserve independent Brain, Gatekeeper and worker model and effort choices.

## Existing chats as workers

**Acceptance story:** I started this Kova development chat in OpenCode Desktop. I want to say "Kova, follow this chat," later ask "What did it finish?" and then say "Tell it to run the tests." The follow-up appears in the original Desktop thread with its history intact. No new chat appears. My assistant conversation remains separate.

### Existing-chat controls

`search_sessions` searches titles on paired servers, with an optional exact directory and a cursor per server. `inspect_session` reads live status, pending counts and an optional bounded excerpt. `attach_session` saves a local reference. `focus_session` sets the conversational destination and `pin_session` marks an attachment for retention. All attachments currently persist until detached. Only explicit managed dispatch registers the worker MCP.

`send_to_session` verifies the server and project again and posts a plain prompt. Kova tracks the returned inbox ID. Attachment alone never announces work started directly in Desktop. `worker_status` lists saved attachments and focus alongside managed turns. Use `inspect_session` for a fresh status check. `detach_session` leaves the chat and any running turn alone.

Legacy `dispatch_task` requires an explicit session, an eligible project default or `new_session=true`. It still adds reporting instructions for managed work. Separate creation and cancellation tools below remain proposals.

Both send paths default to OpenCode's `steer` mode. An idle chat starts immediately. A busy worker sees corrections before its next model call. A running tool continues until it returns. Use `delivery: "queue"` for separate work that should wait. The `steered` and `queued` flags reflect whether the chat was busy at inspection. Resolve pending questions and approvals before sending an update.

Kova saves each dispatch under its OpenCode inbox ID. Steered updates can share an execution outcome while keeping separate reports. `kova_context` returns the dispatch ID for `report_to_kova`. Kova checks message history before accepting reports and when recovering after a restart. Background notifications preserve ownership. A later Desktop prompt prevents its response from being used as a worker result. Each completion goes to the Brain with a stable message ID so a retry can safely repeat the request.

### First test: start without a session ID

The December 17 baseline found the Kova development thread by title. The first 50 project results included 42 child sessions. Searching for "overlay margin" did not find the discussion. Title search cannot establish which chat contains a specific transcript or which tab is focused.

For a live voice test, use a disposable Desktop-created chat the Brain has never tracked. Keep the ID only as a test oracle. Do not supply a link, use a handoff or preselect the target.

1. Say "Find the Kova chat where we fixed the overlay margin. Tell me which one you found without messaging it." Check whether the Brain searches inventory, asks about ambiguous matches and identifies the correct server and thread.
2. Say "Follow that chat" and "Is it busy?" Check that Kova can inspect activity without posting or announcing direct Desktop completions.
3. Say "Ask it which tests passed." Verify the message lands in the original thread, its settings stay intact and Kova reports the result. Check that no new session was created.

Record discovery, passive monitoring and follow-up separately. A successful lookup and dispatch does not establish that passive attachment works.

### Make discovery, attachment and creation separate actions

| Proposed Brain tool | Contract |
| --- | --- |
| `search_sessions` | Search paired servers by title, project, activity and recency. Return ranked matches with server, directory, title, ID, last activity, status and pagination. |
| `inspect_session` | Verify the exact target and show status, pending requests and a bounded recent excerpt on demand. Do not send a prompt. |
| `attach_session` | Watch an existing chat without posting, changing its settings, injecting instructions or requiring a worker MCP. Return a stable handle. |
| `send_to_session` | Send a follow-up to the resolved thread only. Preserve agent, model, effort and project unless explicitly changed. Never create a session. |
| `worker_status` | Include attached and Kova-created workers, current activity, blockers and latest result. |
| `detach_session` | Stop watching without cancelling, archiving or deleting the original chat. |
| `cancel_turn` | Interrupt only the specified active turn when supported. Distinct from detach. |
| `start_task` | Explicitly create a new worker. Keep legacy dispatch compatible while moving Brain instructions to unambiguous tools. |

Use V2 `GET /api/session` with `search`, `directory`, `project`, `archived`, `limit` and `cursor` as appropriate. Inspect `/api/session/{sessionID}` and page `/message` for recent context. Verify actual search semantics before offering transcript search. Use session and execution events to track progress. An active execution is not proof of the focused Desktop tab.

### Target selection and safety rules

- Prefer a trusted current-session handoff from the OpenCode client, an explicit session link/ID, or an attached handle. Explore an OpenCode command or plugin action **Follow in Kova** that passes the current server and session identity directly. Provide a Tasks picker and paste-ID fallback without a plugin.
- Without a reliable focus signal, "this chat" should prompt for a selection. For "the Kova overlay chat from yesterday," narrow by server, project, title and time. Ask a short clarifying question when multiple matches remain. Never choose solely because a chat was most recently active.
- Bind a handle to backend, server identity and session ID. Verify project/location before sending, including after a move or reconnect. Titles and aliases are display labels. Exclude the Brain itself and hide child sessions by default.
- Resolve "tell it" against the current conversation's selected worker. Show the destination in Tasks. Switching project defaults must not retarget an attachment.
- If a target is missing, archived, inaccessible, offline or ambiguous, explain why and offer to search again. Creating a new chat requires explicit intent. Never replay an uncertain send automatically.
- For a busy worker, report its state and offer supported steering or queueing. Don't interrupt it implicitly. Correlate approvals and questions to the exact server, session and request. Deduplicate replies and completion notifications across Desktop and Kova.
- Restore saved attachments after restart, reconcile status and children, and avoid announcing old completions as new. Read only the context needed for the request. Make clear when a summary or excerpt will cross servers into the Brain.

### Worker integrations beyond OpenCode

Start with native OpenCode. Extract a worker interface for discovery, attachment, creation, follow-ups, progress, questions, approvals, cancellation and results. Advertise capabilities per backend. An ACP adapter can come later. ACP session listing, loading and resumption are optional, and a local agent process may not have access to another client's chats. Disable unsupported actions rather than substituting a fresh session.

## Releases and recovery

Publish a compatibility manifest with minimum, recommended and tested OpenCode versions per Kova release. Pin a known-good runtime. Track upstream API changes and test authentication methods, model discovery, assistant turns, history, plugins, MCP tools and worker attachment before promoting a version. Check paired-server capabilities and explain incompatibilities without updating that server.

Stage verified downloads beside the current executable. Update while idle, stop the managed instance, take a consistent private backup of affected state including SQLite data, then switch versions. Validate startup and migrated data. If validation fails, restore both the previous executable and matching data. Test recovery from failed downloads, interrupted migrations and startup failures. Keep runtime backups separate from portable settings exports.

## Delivery order

Two independent tracks. Existing-session work can ship against today's paired servers without waiting for managed installation.

1. **Workers first slice:** search, inspect, attach, follow up and detach in Tasks and by voice. Test with a real Desktop-created thread, duplicate titles across servers, more than 50 chats, an offline server and a busy thread. Assert zero session creations and no agent/model changes on every continue path.
2. **Runtime experiment:** prove two installations can coexist, including auth, model discovery, project plugins, skills, MCP and restart persistence. Record the launch and isolation requirements.
3. **Managed installation:** add `kova-runtime` for installation, isolation, supervision and recovery. Extend `kova-opencode` for integration methods, accounts and provider discovery.
4. **Setup and settings:** add the two onboarding paths, provider sign-in, model selection, advanced project access and diagnostics. Test upgrades of existing paired users.
5. **Maintenance:** ship compatibility-tested updates and rollback. Expand worker adapters after the native worker contract is proven.

References: [OpenCode V2 API](https://opencode.ai/docs/build/api/), [machine-readable schema](https://opencode.ai/docs/openapi.json), [provider login and storage](https://opencode.ai/docs/cli/providers/), [project configuration](https://opencode.ai/docs/config/), [ACP capabilities](https://agentclientprotocol.com/protocol/overview).
