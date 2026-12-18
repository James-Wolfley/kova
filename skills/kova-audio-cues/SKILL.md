---
name: kova-audio-cues
description: Direct expressive Kova voiceovers and dialogue. Use for audio cues, emotion tags, laughter, sighs, whispers, pauses, pacing, or natural delivery with Fish S2, Maya1, Orpheus, Kokoro or Qwen3, including remote voices.
---

# Directing speech with Kova

Check `kova tts voices --model <id> --json`. For `remote`, choose the syntax
by `server_model`, not by the speaker's display name. A remote `s2-pro` voice
uses Fish cues. Only add tags if `controls` includes `expressive`.

Pass `--expressive` for a single clip or `"expressive": true` on each tagged
batch item. Otherwise Kova strips cues. Quote the script or use `--input`
so the shell doesn't interpret angle brackets.

Place a cue just before the words it affects. Start with one cue at the
emotional turn. Keep the requested words intact. Leave neutral lines untagged.

## Fish S2

Use square brackets. Short directions like `[warm]`, `[deadpan]`, `[nervous]`,
`[whispering]`, `[excited]`, `[deep sigh]`, `[chuckle]`, `[gasp]`, `[break]`
and `[long-break]` can shape delivery. Free-form cues like `[barely holding
back laughter]` work best when they describe an audible change.

```sh
kova tts generate --model remote --voice sunny --expressive \
  --text '[hushed] Keep walking. [break] I think we lost them.' --output escape.wav
```

Use that example only if the remote model is Fish and `sunny` is listed.

## Orpheus and Maya1

Orpheus accepts only `<laugh>`, `<chuckle>`, `<sigh>`, `<cough>`, `<sniffle>`,
`<groan>`, `<yawn>` and `<gasp>`. Example: `We made it. <sigh> Just barely.`

Maya1 also accepts `<whisper>`, `<scream>`, `<cry>`, `<giggle>`, `<snort>`,
`<sing>`, `<angry>`, `<excited>`, `<sad>`, `<surprised>`, `<sarcastic>` and
`<curious>`. For local Maya1, set the baseline voice with `--description`
and reserve tags for changes within the line.

## Kokoro, Qwen3 and models without inline cues

Use punctuation and sentence breaks. Use `--speed` if listed, or describe
delivery with `--description` for Qwen3 VoiceDesign. Don't insert spoken
stage directions. For exact pauses, render separate clips and add silence
in the edit. Cue timing varies by take. Keep non-vocal effects on separate tracks.
