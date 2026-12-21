use super::*;

impl UiState {
    // Drafts belong to individual windows. Never serialize them into daemon state.
    pub(super) fn keep_on_quit(&self) -> bool {
        #[cfg(any(target_os = "linux", windows))]
        if self.panel.updates.busy {
            return true;
        }
        self.draft.offline
            || self.opening_installed_panel
            || self.panel.wizard.is_some()
            || self.setup.switching()
            || self.setup.confirm.is_some()
            || self.panel.uninstall.is_open()
            || self.panel.system.keep_on_quit(&self.snapshot)
            || self.panel.library.edit.is_some()
            || self.panel.sending
            || self.memory.keep_on_quit()
            || self.providers.keep_on_quit()
            || self.tasks.has_drafts()
            || self.chat_attach_clipboard
            || self.chat_attach_screen
            || !self.chat_attach_files.is_empty()
            || self.chat_draft_backup.is_some()
            || self.answers.values().any(|a| !a.text.is_empty())
            || self.panel.handoff.as_ref().is_some_and(|h| !h.text.is_empty())
            || [
                &self.chat_input, &self.pair_link, &self.gate_api_key, &self.remote_tts_api_key,
                &self.vocab_term, &self.vocab_sounds_like,
            ].iter().any(|input| !input.text.is_empty())
            || self.unsaved_settings()
    }

    fn unsaved_settings(&self) -> bool {
        let cfg = &self.snapshot.config;
        let d = &cfg.dictation;
        let t = &cfg.tts;
        let a = &cfg.ambient;
        let v = &cfg.voice;
        // Adding a voice clears both fields even when that voice remains selected.
        let id = self.remote_tts_voice.text.trim();
        let name = self.remote_tts_name.text.trim();
        if (!id.is_empty() || !name.is_empty())
            && (id != t.remote_voice || name != t.remote_voices.get(id).map_or("", String::as_str))
        {
            return true;
        }
        [
            (&self.panel.start_phrases, &d.start_phrases),
            (&self.panel.cancel_phrases, &d.cancel_phrases),
            (&self.panel.delete_phrases, &d.delete_phrases),
            (&self.panel.stop_phrase, &d.stop_phrase),
            (&self.signature, &d.signature_text),
            (&self.send_phrase, &d.send_phrase),
            (&self.wake_phrases, &v.wake_phrases),
            (&self.stop_phrases, &v.stop_phrases),
            (&self.finish_phrases, &v.finish_phrases),
            (&self.address_phrases, &a.address_phrases),
            (&self.gate_base_url, &a.openai_base_url),
            (&self.gate_model_custom, &a.openai_model),
            (&self.remote_tts_url, &t.remote_base_url),
            (&self.remote_tts_model, &t.remote_model),
            (&self.custom_persona_input, &t.custom_persona),
        ].iter().any(|(edit, saved)| edit.text.trim() != saved.trim())
            || [
                (&self.brain_dir, &cfg.brain.project_dir),
                (&self.wake_model_path, &v.wake_word_model),
                (&self.dataset_dir, &a.dataset_dir),
                (&self.models_dir_input, &t.models_dir),
            ].iter().any(|(edit, path)| edit.text != path.to_string_lossy())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected() -> UiState {
        let mut s = UiState::default();
        let mut snap = RuntimeSnapshot::default();
        snap.config.voice.wake_phrases = "Hi there".into();
        snap.config.tts.remote_voice = "voice".into();
        snap.config.tts.remote_voices.insert("voice".into(), "Name".into());
        snap.config.dictation.signature_text = "Thanks".into();
        s.apply_snapshot(snap);
        s
    }

    #[test]
    fn clean_windows_close_but_unsent_work_survives_quit() {
        let mut s = connected();
        assert!(!s.keep_on_quit());
        s.compact_chat = true;
        s.page = NavPage::Chat;
        assert!(!s.keep_on_quit());
        s.chat_input = TextEdit::new("not sent");
        assert!(s.keep_on_quit());
        s.chat_input = TextEdit::default();
        s.chat_attach_screen = true;
        assert!(s.keep_on_quit());
        s.chat_attach_screen = false;
        s.chat_draft_backup = Some("earlier draft".into());
        assert!(s.keep_on_quit());
    }

    #[test]
    fn explicit_quit_protects_setup_and_settings() {
        let mut s = connected();
        s.panel.wizard = Some(1);
        assert!(s.keep_on_quit());
        s.panel.wizard = None;
        s.opening_installed_panel = true;
        assert!(s.keep_on_quit());
        s.opening_installed_panel = false;
        s.remote_tts_api_key = TextEdit::new("unsaved");
        assert!(s.keep_on_quit());
        s.remote_tts_api_key = TextEdit::default();
        assert!(!s.keep_on_quit());
        s.signature = TextEdit::default();
        assert!(s.keep_on_quit());
    }
}
