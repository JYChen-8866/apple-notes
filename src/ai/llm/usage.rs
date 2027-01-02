//! Port of SSHYard `internal/ai/llm/usage.go`: cumulative wire usage accounting.

use serde::Deserialize;

/// Counts in successive events are cumulative. Options distinguish a replacement count of zero
/// from a field omitted in a later event.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct WireUsage {
    #[serde(default)]
    pub prompt_tokens: Option<i64>,
    #[serde(default)]
    pub completion_tokens: Option<i64>,
    #[serde(default)]
    pub total_tokens: Option<i64>,
    #[serde(default)]
    pub input_tokens: Option<i64>,
    #[serde(default)]
    pub output_tokens: Option<i64>,
    #[serde(default)]
    pub cache_read_input_tokens: Option<i64>,
    #[serde(default)]
    pub cache_creation_input_tokens: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    pub input: i64,
    pub output: i64,
    pub total: i64,
}

impl WireUsage {
    pub fn merge(&mut self, part: &WireUsage) {
        // cmp.Or(part.PromptTokens, part.InputTokens, u.InputTokens)
        self.input_tokens = part.prompt_tokens.or(part.input_tokens).or(self.input_tokens);
        self.output_tokens = part.completion_tokens.or(part.output_tokens).or(self.output_tokens);
        self.total_tokens = part.total_tokens.or(self.total_tokens);
        self.cache_read_input_tokens = part.cache_read_input_tokens.or(self.cache_read_input_tokens);
        self.cache_creation_input_tokens = part.cache_creation_input_tokens.or(self.cache_creation_input_tokens);
    }

    /// Only Anthropic reports cache reads and writes outside the input count.
    fn input(&self, format: &str) -> Option<i64> {
        let mut inputs = vec![self.input_tokens];
        if format == super::FORMAT_ANTHROPIC {
            inputs.push(self.cache_read_input_tokens);
            inputs.push(self.cache_creation_input_tokens);
        }
        let mut input: i64 = 0;
        for n in inputs.into_iter().flatten() {
            if n < 0 || input.checked_add(n).is_none() {
                return None;
            }
            input += n;
        }
        Some(input)
    }

    /// Ignore invalid optional accounting without discarding a valid reply. A partial breakdown
    /// is useful only with a provider-reported total.
    pub fn result(&self, format: &str) -> Option<Usage> {
        let input = self.input(format)?;
        let output = self.output_tokens.unwrap_or(0);
        if output < 0 || input.checked_add(output).is_none() {
            return None;
        }
        let sum = input + output;
        let complete = self.input_tokens.is_some() && self.output_tokens.is_some();
        let total = match self.total_tokens {
            Some(t) => t,
            None if complete => sum,
            None => 0,
        };
        if total <= 0 || total < sum || (complete && total != sum) {
            return None;
        }
        Some(Usage { input, output, total })
    }
}
