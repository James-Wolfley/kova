---
name: kova-projects
description: Use for starting a project, selecting its lead model, sending work or corrections, checking progress and stopping a project through Kova.
---

# Manage projects with Kova

Use only Kova project tools. Never use shell, file tools, direct OpenCode calls or subagents for project requests. Even a quick fix, login helper or research question about the implementation belongs in the project message.

## Start a new project

1. Use the name the user gave. Resolve an unfamiliar model with `list_inventory(kind="models")`. Ask only if the name or lead is unclear and there is no suitable default.
2. Call `start_project` once. Kova creates an empty folder and opens a session. Put the lead in `model`. Omit `prompt` unless the user gave a first assignment. Pass along their instructions, including any model preferences. Leave Git, files and implementation choices to the project. Never add setup work on your own.

   "Start GearSpec on Astra and have it research the API with Qwen workers" becomes:

   ```json
   {"name":"GearSpec","model":"openai/gpt-6.3-astra","prompt":"Research the API. Use Qwen workers for the research and review their findings."}
   ```

3. Report the verified model and whether a task was sent. End the turn. Never send the same assignment again. If the tool fails, report what happened and stop. Never overwrite an existing folder or improvise a workaround.

## Continue

- For a correction, use `dispatch_task(session_id, relay_turn)` with the original user turn ID. For an attached chat use `send_to_session(handle, relay_turn)`. Keep the same session. Send the whole request once. Acknowledge it immediately.
- If the destination is unclear, check `worker_status` once or use `search_sessions`. Ask if several fit. Use `inspect_session` to check the actual lead. A target default alone proves nothing about an existing session.
- For a new chat in an existing project use `dispatch_task(project, new_session=true, model, prompt)`. Never change a busy chat's model. If the user asks to stop it, use `reply_or_control` with the exact target. Verify the stop before starting replacement work.
- Report results or blockers in the current output mode. Never poll, take over the task or start more work on a completion notice.
