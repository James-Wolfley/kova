---
name: kova-skill-writer
description: Create or revise a personal Kova skill when asked to teach Kova a routine, save a repeatable workflow, or turn a conversation into a skill. For a one-time task or a built-in setting, do that directly instead.
---

Work in the Brain project, not the current worker target. Use the conversation to identify the trigger, required inputs, corrections, desired result and what to do when an input is missing. If a missing decision would change the routine, ask one focused question with `ask_question` and end the turn.

1. Check available skills and inspect `.opencode/skills/personal/` for an existing match. Update the relevant personal skill when requested. Choose a unique lowercase kebab-case ID, at most 64 characters. Avoid `kova-` and `tts-` because OpenCode uses the leaf directory as the ID across all groups.
2. Write `.opencode/skills/personal/<id>/SKILL.md` using project file tools. Leave bundled skills, the generated agent and global configuration alone. If writing is unavailable, provide the proposed file in chat and say it wasn't saved.
3. Use this shape, replacing the example with the user's actual workflow:

```markdown
---
name: shift-summary
description: 'Prepare my shift summary when I say "wrap up my shift" or ask for a shift handoff. Exclude requests to start a new chat.'
---

Use the notes supplied this turn. If none were provided, ask for them.
Group completed work and open issues separately. Include owners only when named.
Post the summary in chat and speak just the open issues if voice is enabled.
```

Check that required tools exist and describe a fallback for missing integrations. Keep credentials out of the file. Respect Kova's output mode, context permissions and confirmation rules. A skill is instructions on demand, not a scheduled job.

Read the saved file back. Check the frontmatter, path and ID. Walk through one realistic trigger, one similar request that should not trigger, and a missing-input case without executing side effects. Tell the user the skill name and a phrase to try. Distinguish a saved file from a verified live run.
