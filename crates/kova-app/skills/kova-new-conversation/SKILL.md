---
name: kova-new-conversation
description: Start a fresh Kova Brain chat, optionally handing off the current task. Use for "new chat" or "continue this in a fresh conversation", not a new worker or a request for a summary alone.
---

Call `new_conversation` once. Use the requested title if given.

- For a clean start, omit `handoff`. The previous conversation stays in OpenCode.
- For continuity, summarize the goal, confirmed decisions, unresolved work, and next step. Include relevant worker IDs or file paths. Omit credentials, raw transcripts and unrelated personal context.

After success, confirm the switch in the active output mode and end the turn. The next user message receives the handoff. Starting a conversation does not start another worker. If the tool fails, report the error instead of claiming the switch succeeded.
