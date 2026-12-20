# Brain customization in Kova

Design proposal, paused for later. Start with permissions and access to the configuration folder. No implementation or default changes have been approved.

## Where it belongs

Extend Settings → Brain. Show the active server, agent, project folder and whether Kova manages this installation. Explain which project a change affects. The Brain's home folder can differ from the project it sends work to.

| Section | Controls |
| --- | --- |
| General | Existing server, model, reasoning effort and context limit |
| Permissions | Presets, grouped controls, exceptions and approval behavior |
| Instructions | Personal instructions and behavior, separate from the generated prompt |
| Skills | Browse, install, enable, disable and manage personal skills |
| Integrations | MCP servers and individual tools |
| Memory | Inspect and manage working notes |
| Advanced | Open folders and files, diagnostics and reset |

## First screen

Read the current rules before offering changes. Keep existing installations as configured. A preset fills in the controls for review. Changing a row can produce a Custom configuration. Derive the label from the rules so manual edits are visible.

| Proposed preset | Intent |
| --- | --- |
| OpenCode defaults | Inherit existing rules. Remove only overrides Kova owns. |
| Cautious | Ask before file access, web access or commands. |
| Balanced | Permit routine reading and research. Ask before changes, commands and external folder access. |
| Trusted | Permit routine changes and commands. Explain what can run without a prompt before applying. |
| Custom | Show mixed rules, manual exceptions or individual changes. |

Illustrative Balanced view:

```text
Permissions                          [ Balanced ▾ ]
Read files                           [ Allow ▾ ]
Edit files                           [ Ask ▾ ]
Run terminal commands                [ Ask ▾ ]
Search the web                       [ Allow ▾ ]
Visit websites                       [ Allow ▾ ]
Access external directories          [ Ask ▾ ]
Use skills                           [ Allow ▾ ]
Launch subagents                     [ Ask ▾ ]
External integrations                [ Custom › ]

▸ Advanced permissions
                 [ Reset ] [ Review changes ]
```

Each row offers Inherit, Allow, Ask and Deny. Show Mixed when exceptions matter. A “Why?” disclosure explains the source and exceptions, including saved approvals where available. Distinguish unknown rules from inherited ones. Review changes before saving, especially newly granted access. Reset previews removal of Kova overrides only.

## Advanced permissions

Show ordered rules by action, with resource patterns and effects. Support adding, removing and reordering owned rules. For example:

```text
Terminal commands
  Ask     *
  Allow   git status *
  Allow   git diff *
  Deny    git push *
  + Add rule

External integrations
  GitHub                [ Ask ▾ ]
  Blender               [ Allow ▾ ]
  Browser               [ Ask ▾ ]

[ Open configuration folder ] [ Open agent file ]
```

Use discovered integrations. Show the path and ownership before opening a file. Mark generated content and explain what survives updates. For remote paths offer Copy path when opening locally is impossible.

## Implementation checks

- Use [OpenCode V2 agent permissions](https://opencode.ai/docs/permissions) for the `kova` agent only. Inspect project config and [agent frontmatter](https://opencode.ai/docs/agents). Never edit global settings or other agents. Agent rules append and the last matching rule wins. A broad read allowance can override `.env` prompts. Preserve sensitive exceptions and explain policy restrictions.
- Inspect `crates/kova-app/src/brain_project.rs` and `daemon/managed.rs`. Some sync paths regenerate `.opencode/agents/kova.md`, others preserve it. Avoid storing user choices in replaceable content. Check project `opencode.json` and JSONC handling before adding writes. Never replace malformed config with an empty object. Preserve comments, unknown rules, order, custom prompts and unrelated fields. Detect external edits, back up, save atomically and verify the result.
- Preserve conversational questions and essential Kova tools such as reply and speech. Protect the existing built-in `question` restriction. Keep per-turn screen and clipboard consent separate.
- Show Brain approvals directly in the overlay and control panel. Identify the requesting session and exact action. Offer Approve once, Deny and a clearly scoped persistent approval where appropriate. A blocked Brain cannot reliably handle a prompt asking it to approve itself. Test voice, chat and destructive confirmations.
- Permissions for dispatch, subagents and worker sessions are separate. Shell access can reach files and networks. Automatic grants skip approval-time guardrails. Avoid promises of sandboxing or absolute read-only access.
- Test managed and paired projects, custom rules, restart persistence, concurrent edits, invalid config, reset, and headless layouts before shipping.

## Resume here

Decide whether to add a separate **Kova capabilities** group for settings changes, model downloads, clipboard and screen tools, conversation management and worker dispatch. Decide which require direct user confirmation and prevent the Brain from granting itself more access. Then define the exact preset rules and prototype the read-only view before enabling writes. Instructions and Skills are the next candidates.
