use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    TypeScript,
    JavaScript,
    Php,
    Rust,
    Unknown,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddedLine {
    pub number: u32,
    pub text: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: String,
    pub language: Language,
    pub added: Vec<AddedLine>,
    pub patch: String,
}
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Error,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Static,
    Llm,
    Repro,
}
/// Model review status, not a claim that a test reproduced the finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiVerification {
    Confirmed,
    Unverified,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Finding {
    pub path: String,
    pub line: u32,
    pub severity: Severity,
    pub rule: String,
    pub message: String,
    pub suggestion: Option<String>,
    pub source: Source,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<AiVerification>,
    /// Boundary before trusted test annotations, never derived from model text.
    #[serde(skip)]
    pub test_notes_start: Option<usize>,
}
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Standards {
    pub instructions: String,
    pub rules: BTreeMap<String, String>,
}
/// Optional provider reasoning effort for one LLM stage (`low`, `high` or
/// `max`). Leaving a stage without a value keeps the provider default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    Low,
    High,
    Max,
}

impl ReasoningEffort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::High => "high",
            Self::Max => "max",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmConfig {
    pub base_url: String,
    pub model: String,
    pub api_key_env: String,
    pub max_input_bytes: usize,
    pub max_output_tokens: u32,
    /// Optional token cap only for the verification request; `None` uses
    /// `max_output_tokens` for both stages as before.
    pub verify_max_output_tokens: Option<u32>,
    pub timeout_seconds: u64,
    pub reasoning: bool,
    pub require_complete: bool,
    /// Independently re-check candidates in a fresh request (default). With
    /// `false`, a single request returns findings directly.
    pub verify: bool,
    /// Require structured evidence for confirmed primary findings.
    pub require_evidence: bool,
    pub verify_model: Option<String>,
    /// Optional reasoning effort for the review request; `None` omits
    /// `reasoning_effort` and keeps the provider default.
    pub review_effort: Option<ReasoningEffort>,
    /// Optional reasoning effort for the fresh verification request; `None`
    /// omits `reasoning_effort` and keeps the provider default.
    pub verify_effort: Option<ReasoningEffort>,
    /// Opt-in byte budget for unchanged context excerpts; `0` sends none.
    pub context_bytes: usize,
}
impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-4.1-nano".into(),
            api_key_env: "ORDNUNG_API_KEY".into(),
            max_input_bytes: 24000,
            max_output_tokens: 1200,
            verify_max_output_tokens: None,
            timeout_seconds: 30,
            reasoning: false,
            require_complete: false,
            verify: true,
            require_evidence: false,
            verify_model: None,
            review_effort: None,
            verify_effort: None,
            context_bytes: 0,
        }
    }
}
