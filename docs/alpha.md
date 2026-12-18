# Kova 0.1.0 Alpha 1

This first public test covers OpenCode setup, voice conversations and signed updates.
Use a test project and review requests for permission before approving them.
Provider usage may cost money.

## Windows x64

1. Download `kova-windows-x64-vulkan.zip` from [Releases](https://github.com/James-Wolfley/kova/releases). NVIDIA users can use the same ZIP. Update your graphics driver first.
2. Open PowerShell in your Downloads folder and run `Get-FileHash .\kova-windows-x64-vulkan.zip -Algorithm SHA256`. Compare the result with the SHA-256 digest beside the GitHub asset. Stop if it's missing or different.
3. Choose **Extract All** and use a permanent folder you can write to. Keep the DLLs beside `kova.exe`. Open `kova.exe`.

Windows may warn about the unsigned publisher. Keep security protections enabled. See [Windows troubleshooting](windows.md) for blocked launches or missing runtime files.

## Linux x64

This build needs glibc 2.44 or newer. Check with `ldd --version`.
Download `kova-linux-x86_64`, `LICENSE` and `THIRD-PARTY-NOTICES.txt` from the same release.
Compare `sha256sum kova-linux-x86_64` with GitHub's digest before installing.
For a new installation:

```sh
install -Dm755 kova-linux-x86_64 ~/.local/bin/kova
~/.local/bin/kova
```

## Try a conversation

1. Follow setup. If Kova finds OpenCode, check the address before connecting. Otherwise choose **Managed by Kova** for a private installation.
2. Connect your provider, choose a model and type "What can you help me with?" in **Chat**. Check that a reply appears.
3. Allow microphone access, select your input and output devices and download the speech models you want. Review the model terms first.
4. Preview Kokoro. On a GeForce RTX 3080 Ti, try Orpheus next. A preview works even in Chat Only. Choose spoken replies to hear answers during conversations.
5. Use the wake phrase shown in setup, ask a question, then try a follow-up. Mute Kova and reopen the panel to check that it stays muted.

## Get the next alpha

Open **System → Updates**. Fresh alpha installs start on **Dev**. Choose **Switch to Dev** if you see Release. Select **Check now**, then **Install** and confirm. Restart Kova and its background service after installation. For hands-off downloads, enable **Daily checks** and **Automatic installs**.

Switching to **Release** waits for a newer stable version. To undo an update, use **Roll back**. [Update details](updates.md)

## Report a problem

[Open an issue](https://github.com/James-Wolfley/kova/issues) with your Kova version, OS, GPU, driver, voice, steps and expected result. Mention whether typed chat and voice preview worked separately. Remove tokens, pairing links, personal paths and conversation text from screenshots or logs.
