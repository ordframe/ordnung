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
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Static,
    Llm,
    Repro,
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
}
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Standards {
    pub instructions: String,
    pub rules: BTreeMap<String, String>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmConfig {
    pub base_url: String,
    pub model: String,
    pub api_key_env: String,
    pub max_input_bytes: usize,
    pub max_output_tokens: u32,
    pub timeout_seconds: u64,
    pub reasoning: bool,
    pub require_complete: bool,
}
impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-4.1-nano".into(),
            api_key_env: "ORDNUNG_API_KEY".into(),
            max_input_bytes: 24000,
            max_output_tokens: 1200,
            timeout_seconds: 30,
            reasoning: false,
            require_complete: false,
        }
    }
}
