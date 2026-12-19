---
name: kova-audio-cues
description: Direct expressive Kova voiceovers and dialogue. Use for audio cues, emotion tags, laughter, sighs, whispers, pauses, pacing, or natural delivery with Orpheus or Kokoro, including remote voices.
---

# Directing speech with Kova

Check `kova tts voices --model <id> --json`. For `remote`, choose the syntax
by `server_model`, not by the speaker's display name. Only add tags if `controls` includes `expressive`.

Pass `--expressive` for a single clip or `"expressive": true` on each tagged
batch item. Otherwise Kova strips cues. Quote the script or use `--input`
so the shell doesn't interpret angle brackets.

Place a cue just before the words it affects. Start with one cue at the
emotional turn. Keep the requested words intact. Leave neutral lines untagged.

## Orpheus

Orpheus accepts only `<laugh>`, `<chuckle>`, `<sigh>`, `<cough>`, `<sniffle>`,
`<groan>`, `<yawn>` and `<gasp>`. Example: `We made it. <sigh> Just barely.`

## Kokoro and models without inline cues

Use punctuation and sentence breaks. Use `--speed` if listed. Don't insert spoken
stage directions. For exact pauses, render separate clips and add silence
in the edit. Cue timing varies by take. Keep non-vocal effects on separate tracks.
