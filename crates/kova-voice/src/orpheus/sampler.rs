use super::{
    CODEBOOK_SIZE, LlamaToken, LlamaTokenDataArray, TOKEN_AUDIO_BASE, VoiceError, fill_candidates,
};
use llama_cpp_2::sampling::LlamaSampler;

pub(super) struct SnacSampler<'a> {
    stops: &'a [i32],
    candidates: LlamaTokenDataArray,
    chain: LlamaSampler,
    recent: [i32; 64],
    cursor: usize,
}

impl<'a> SnacSampler<'a> {
    pub(super) fn new(stops: &'a [i32]) -> Self {
        Self {
            stops,
            candidates: LlamaTokenDataArray::new(
                Vec::with_capacity(CODEBOOK_SIZE as usize + stops.len()),
                false,
            ),
            chain: LlamaSampler::chain_simple([
                LlamaSampler::top_p(0.95, 1),
                LlamaSampler::temp(0.6),
                LlamaSampler::dist(42),
            ]),
            recent: [-1; 64],
            cursor: 0,
        }
    }

    pub(super) fn next(
        &mut self,
        logits: &[f32],
        slot: usize,
    ) -> Result<Option<LlamaToken>, VoiceError> {
        fill_candidates(&mut self.candidates, logits, slot, self.stops)?;
        // Stop tokens are never accepted into the history. Each codebook is
        // contiguous, so visit 64 history entries instead of hashing 4096 IDs.
        let first = TOKEN_AUDIO_BASE + slot as i32 * CODEBOOK_SIZE;
        let codes = self
            .candidates
            .data
            .last_chunk_mut::<{ CODEBOOK_SIZE as usize }>()
            .unwrap();
        for &id in &self.recent {
            if let Some(code) = codes.get_mut((id - first) as usize) {
                // Always use the original logit: duplicates incur the same
                // single repeat penalty as llama.cpp with frequency = 0.
                let score = logits[id as usize];
                code.set_logit(if score <= 0.0 {
                    score * 1.1
                } else {
                    score / 1.1
                });
            }
        }
        self.chain.apply(&mut self.candidates);
        let token = self
            .candidates
            .selected_token()
            .ok_or_else(|| VoiceError::Tts("SNAC sampler selected no token".into()))?;
        if self.stops.contains(&token.0) {
            return Ok(None);
        }
        self.recent[self.cursor] = token.0;
        self.cursor = (self.cursor + 1) % self.recent.len();
        Ok(Some(token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orpheus::{TOKEN_END_OF_SPEECH, TOKEN_EOT, TOKENS_PER_FRAME};

    fn compare(rounds: usize) {
        // The native sampler reads ggml's performance timer. Windows needs
        // backend initialization to populate its counter frequency first.
        #[cfg(windows)]
        crate::orpheus::llama_backend().unwrap();
        let stops = [TOKEN_EOT, TOKEN_END_OF_SPEECH];
        let mut logits =
            vec![-100.; TOKEN_AUDIO_BASE as usize + TOKENS_PER_FRAME * CODEBOOK_SIZE as usize];
        let mut optimized = SnacSampler::new(&stops);
        let mut reference = LlamaSampler::chain_simple([
            LlamaSampler::penalties(logits.len() as i32, 64, 1.1, 0.0, 0.0),
            LlamaSampler::top_p(0.95, 1),
            LlamaSampler::temp(0.6),
            LlamaSampler::dist(42),
        ]);
        let mut candidates = LlamaTokenDataArray::new(Vec::new(), false);
        let mut old = std::time::Duration::ZERO;
        let mut new = std::time::Duration::ZERO;
        let mut seed = 42u32;
        for step in 0..=rounds {
            let slot = step % TOKENS_PER_FRAME;
            let first = TOKEN_AUDIO_BASE as usize + slot * CODEBOOK_SIZE as usize;
            // Alternate diffuse logits, ties and a few repeated codes, with
            // both signs. Cross the 64-token eviction boundary several times.
            for (i, value) in logits[first..first + CODEBOOK_SIZE as usize]
                .iter_mut()
                .enumerate()
            {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                *value = match step / 35 % 4 {
                    0 if i < 4 => -1.0,
                    0 => -50.0,
                    1 => (seed % 64) as f32 / 8.,
                    2 if i < 16 => 12.0 + (seed % 100) as f32 / 100.,
                    _ => seed as f32 / u32::MAX as f32 * 15. - 10.,
                };
            }
            if step == rounds {
                logits[TOKEN_EOT as usize] = 100.;
            }
            let start = std::time::Instant::now();
            fill_candidates(&mut candidates, &logits, slot, &stops).unwrap();
            reference.apply(&mut candidates);
            let token = candidates.selected_token().unwrap();
            reference.accept(token);
            old += start.elapsed();
            let start = std::time::Instant::now();
            let actual = optimized.next(&logits, slot).unwrap();
            new += start.elapsed();
            assert_eq!(actual, (step < rounds).then_some(token));
            assert_eq!(optimized.candidates, candidates);
        }
        eprintln!("{} steps: reference={old:?} optimized={new:?}", rounds + 1);
    }

    #[test]
    fn matches_llama_penalties_and_sampling() {
        compare(210);
    }

    #[test]
    #[ignore = "CPU sampler microbenchmark, run in release mode"]
    fn benchmark_snac_sampler() {
        compare(4200);
    }
}
