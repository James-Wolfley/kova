# Model licenses and credits

Kova offers separate model downloads. Users supply Fish weights, its tokenizer
and any reference recordings themselves. Kova's MIT license
covers its own code. Each model, recording and external helper keeps its own
terms, even when you download it directly from the author. These notices contain
no model weights or audio.

* **Built with Fish Audio** · Fish S2 Pro
* **Built with Llama** · Orpheus 3B

## Choose downloads

[`scripts/fetch-models.sh`](../scripts/fetch-models.sh) installs Sherpa KWS,
Silero VAD, WeSpeaker, Parakeet and SNAC. The script leaves previously installed
files in place. Review the sections below before adding either optional download:

```sh
./scripts/fetch-models.sh --with-openwakeword  # Noncommercial wake model
./scripts/fetch-models.sh --with-orpheus       # Llama-based speech model
```

You can combine the flags. The script does not fetch Kokoro, Fish or reference
voices. The [model catalog](../crates/kova-core/src/models.rs) lists the exact
download URLs. Keep weights, voice packs and external helpers out of Kova
release archives. Before mirroring or modifying an asset, check its upstream
terms and any additional files in the download.

## Wake words, speech detection and recognition

* **Sherpa KWS.** The [sherpa-onnx Zipformer 3.3M archive](https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models/sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01.tar.bz2)
  credits the icefall training pipeline and GigaSpeech XL dataset. Its README
  declares [Apache 2.0](https://www.apache.org/licenses/LICENSE-2.0). Use this
  model for custom wake phrases, including commercial deployments.
* **openWakeWord.** David Scripka and contributors distribute the
  [code under Apache 2.0 and pretrained models under CC BY-NC-SA 4.0](https://github.com/dscripka/openWakeWord#license).
  Treat the Hey Jarvis v0.1 classifier, mel spectrogram and embedding download
  as a noncommercial bundle. [CC BY-NC-SA 4.0](https://creativecommons.org/licenses/by-nc-sa/4.0/)
  requires attribution, a license link, disclosure of changes and ShareAlike
  terms for shared adaptations.
* **Silero VAD.** Copyright (c) 2020-present Silero Team.
  Keep the [MIT copyright and permission notice](https://github.com/snakers4/silero-vad/blob/57053ec6ef95ab4704d380e3ff5b98c2f093586c/LICENSE)
  with copies of the ONNX model.
* **Parakeet TDT 0.6B v2.** NVIDIA trained the
  [original speech recognition model](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v2).
  The sherpa-onnx project exported and quantized the
  [INT8 ONNX version](https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8).
  Both use [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
  NVIDIA does not endorse this package.
* **WeSpeaker.** The WeSpeaker team trained
  [ResNet34-LM on VoxCeleb](https://huggingface.co/WeSpeaker/wespeaker-voxceleb-resnet34-LM).
  Kova uses the [ONNX version hosted by sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/wespeaker_en_voxceleb_resnet34_LM.onnx).
  The [WeSpeaker model terms](https://github.com/wenet-e2e/wespeaker/blob/master/docs/pretrained.md)
  specify [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) for
  VoxCeleb models. Obtain permission before enrolling a speaker.

CC BY 4.0 allows commercial use. When sharing, retain the supplied credits,
link to the source and license, and identify changes, including prior changes.
For Apache 2.0 redistribution, include the license, retain applicable notices
and mark modified files.

## Speech synthesis

### Kokoro

Hexgrad releases [Kokoro-82M v1.0](https://huggingface.co/hexgrad/Kokoro-82M)
under [Apache 2.0](https://www.apache.org/licenses/LICENSE-2.0). The
[sherpa-onnx INT8 package](https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/kokoro-int8-multi-lang-v1_0.tar.bz2)
contains the ONNX conversion and a table of 54 upstream voice embeddings.
Hexgrad credits [Koniwa `tnc`](https://github.com/koniwa/koniwa) under
[CC BY 3.0](https://creativecommons.org/licenses/by/3.0/) and
[SIWIS](https://datashare.ed.ac.uk/handle/10283/2353) under
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) for training audio.

Review the lexicons, dictionaries and `espeak-ng-data` separately before
redistributing the archive. [eSpeak NG](https://github.com/espeak-ng/espeak-ng#license-information)
uses GPLv3 or later. The archive's Apache license alone does not establish the
terms of every supporting file.

### SNAC

Hubert Siuzdak's [SNAC 24 kHz](https://huggingface.co/hubertsiuzdak/snac_24khz)
and the [ONNX Community decoder conversion](https://huggingface.co/onnx-community/snac_24khz-ONNX/tree/f317cdff7efb7b2a63148c9e68bbb0320fe629a1)
use MIT. Preserve the [license and copyright notices](https://github.com/hubertsiuzdak/snac/blob/main/LICENSE)
for Descript (2023) and Hubert Siuzdak (2024). SNAC decodes audio for Orpheus.

### Orpheus 3B

[Canopy Labs](https://huggingface.co/canopylabs/orpheus-3b-0.1-ft) requires
users to agree to share Hugging Face information to access its original files.
The script downloads [Unsloth's public Q4_K_M GGUF](https://huggingface.co/unsloth/orpheus-3b-0.1-ft-GGUF/tree/e2b00302c46af8205f521f60016600aa25a068e6).
Both cards list Apache 2.0 and identify Meta's Llama 3.2 3B Instruct as a base.
Canopy prohibits impersonation without consent, deception and harmful uses.

Review the [Llama 3.2 Community License](model-notices/llama/LICENSE.txt)
and [acceptable use policy](https://www.llama.com/llama3_2/use-policy).
Resolve the base model terms before redistributing Orpheus. Section 1 requires
the agreement, the [Notice](model-notices/llama/Notice.txt) with distributed
copies and prominent "Built with Llama" attribution for covered distributions.
It also requires the "Llama" prefix for AI models you create or improve using
the materials or their outputs and make available. Section 2 specifies when
organizations above the 700 million monthly active user threshold need
separate authorization from Meta.

### Fish S2 Pro

**Built with Fish Audio**

Read the [Fish Audio Research License](model-notices/fish/LICENSE.md) before
accessing the [39 AI, INC. model](https://huggingface.co/fishaudio/s2-pro),
[rodrigomt's GGUF quantizations and tokenizer](https://huggingface.co/rodrigomt/s2-pro-gguf/tree/a7320690b5585b03b20ed6484b55926f3015f48d)
or [Rodrigo Matta's s2.cpp helper](https://github.com/rodrigomatta/s2.cpp/blob/2c33261938da1a41d713768b1b391b4d368d7d2c/LICENSE.md).
All three carry the same March 7, 2026 agreement. Access, use or distribution
constitutes acceptance. The helper installers require `--accept-fish-license`.

* Research and noncommercial use are free under the agreement. **Commercial
  use requires a separate written license** from [Fish Audio](mailto:business@fish.audio).
  This includes commercial internal operations and revenue-generating services.
* Section IV(a) also covers products and services that use the materials.
  Provide the agreement and [Notice.txt](model-notices/fish/Notice.txt),
  display "Built with Fish Audio" prominently and document any modifications
  in the Notice. Separate installation does not remove these requirements.
* Follow Fish Audio's acceptable use policy and applicable law, including for
  outputs. Section IV(b) restricts using the materials or results to create
  or improve other foundational generative AI models.

## Reference recordings

Check the recording source and the
speaker's consent before cloning a voice. Recording licenses do not establish
permission to impersonate someone. For existing presets and cached files:

* Elena, Clara, Marcus and Daniel use Meta's Expresso recordings via
  [Kyutai](https://huggingface.co/kyutai/tts-voices#expresso).
  [CC BY-NC 4.0](https://creativecommons.org/licenses/by-nc/4.0/) permits
  noncommercial use only and requires attribution when sharing.
* Alba uses [Alba MacKenna's Casual recording](https://huggingface.co/kyutai/tts-voices#alba-mackenna)
  under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
* Morgan uses [freeman.wav](https://github.com/ServeurpersoCom/qwentts.cpp/blob/master/examples/freeman.wav).
  Recording rights and speaker consent are unverified. Avoid use or
  redistribution without permission.

Prefer a recording you own with explicit speaker consent or review
[Kyutai's CC0 voice donations](https://huggingface.co/kyutai/tts-voices#voice-donations).
