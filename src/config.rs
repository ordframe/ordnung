use crate::{checks, model::*};
use anyhow::{Context, Result, ensure};
use globset::{Glob, GlobMatcher, GlobSet, GlobSetBuilder};
use regex::Regex;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Write,
    path::Path,
    process::Command,
};

const TEMPLATE: &str = include_str!("../examples/ordnung.toml");
const GUIDE: &str = include_str!("../examples/ORDNUNG.md");
const CONFIG: &str = ".ordnung.toml";
const STANDARDS: &str = "ORDNUNG.md";

pub fn init() -> Result<()> {
    for path in [CONFIG, STANDARDS] {
        ensure!(!Path::new(path).try_exists()?, "{path} existiert bereits");
    }
    for (path, content) in [(CONFIG, TEMPLATE), (STANDARDS, GUIDE)] {
        fs::File::create_new(path)?.write_all(content.as_bytes())?;
    }
    println!("{CONFIG} und {STANDARDS} erstellt.");
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    fail_on: Option<Severity>,
    standards_file: Option<String>,
    exclude: Option<Vec<String>>,
    #[serde(default)]
    rules: BTreeMap<String, String>,
    #[serde(default)]
    llm: LlmConfig,
    #[serde(default)]
    custom: Vec<Custom>,
    #[serde(default)]
    review_note: Vec<ReviewNote>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewNote {
    files: String,
    contract: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Custom {
    id: String,
    files: String,
    pattern: String,
    severity: Severity,
    message: String,
    suggestion: Option<String>,
}

pub struct Config {
    pub threshold: Severity,
    pub standards: Standards,
    pub llm: LlmConfig,
    pub excluded: GlobSet,
    custom: Vec<(Custom, GlobMatcher, Regex)>,
    review_notes: Vec<(GlobMatcher, String)>,
}

// Read the target branch's policy without checking out or executing any PR files.
fn from_base(base: &str, name: &str) -> Result<Option<String>> {
    ensure!(
        !base.is_empty() && !base.starts_with('-') && !base.contains(".."),
        "Ungültige Basis"
    );
    let list = Command::new("git")
        .args([
            "--literal-pathspecs",
            "ls-tree",
            "--name-only",
            base,
            "--",
            name,
        ])
        .output()?;
    ensure!(list.status.success(), "Git-Basis oder Pfad ungültig");
    if list.stdout.is_empty() {
        return Ok(None);
    }
    let blob = Command::new("git")
        .args(["cat-file", "blob", &format!("{base}:{name}")])
        .output()?;
    ensure!(
        blob.status.success(),
        "Datei {name} an der Basis nicht lesbar"
    );
    Ok(Some(String::from_utf8(blob.stdout)?))
}

impl Config {
    pub fn load(path: Option<&Path>, base: Option<&str>, ai: bool) -> Result<Self> {
        let base = base.filter(|_| path.is_none());
        let file = path.unwrap_or(Path::new(CONFIG));
        let raw: Raw = if let Some(base) = base {
            toml::from_str(&from_base(base, CONFIG)?.unwrap_or_default())?
        } else if path.is_some() || file.try_exists()? {
            toml::from_str(&fs::read_to_string(file).with_context(|| file.display().to_string())?)?
        } else {
            toml::from_str("")?
        };
        let mut excluded = GlobSetBuilder::new();
        let defaults: Raw = toml::from_str(TEMPLATE)?;
        for glob in raw.exclude.or(defaults.exclude).unwrap_or_default() {
            excluded.add(Glob::new(&glob)?);
        }
        for (id, level) in &raw.rules {
            ensure!(
                checks::RULES.contains(&id.as_str()),
                "Unbekannte Regel: {id}"
            );
            ensure!(
                matches!(level.as_str(), "off" | "info" | "warning" | "error"),
                "Unbekannte Stufe: {level}"
            );
        }
        let mut custom = Vec::new();
        let mut ids = HashSet::new();
        for rule in raw.custom {
            ensure!(
                rule.id.starts_with("team.")
                    && rule.id.len() > 5
                    && rule
                        .id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                    && ids.insert(rule.id.clone()),
                "Ungültige oder doppelte team.*-Regel: {}",
                rule.id
            );
            let glob = Glob::new(&rule.files)?.compile_matcher();
            let regex = Regex::new(&rule.pattern)?;
            custom.push((rule, glob, regex));
        }
        ensure!(raw.review_note.len() <= 64, "Maximal 64 Review-Notizen");
        let mut review_notes = Vec::new();
        for note in raw.review_note {
            ensure!(
                !note.files.trim().is_empty()
                    && note.files.len() <= 256
                    && !note.contract.trim().is_empty()
                    && note.contract.len() <= 1024,
                "Review-Notiz benötigt files (1–256 Bytes) und contract (1–1024 Bytes)"
            );
            let matcher = Glob::new(&note.files)?.compile_matcher();
            review_notes.push((matcher, note.contract));
        }
        let mut standards = Standards {
            rules: raw.rules,
            ..Default::default()
        };
        if ai {
            ensure!(
                !raw.llm.require_evidence || raw.llm.verify,
                "llm.require_evidence setzt llm.verify = true voraus"
            );
            let guide = file
                .parent()
                .unwrap_or(Path::new("."))
                .join(raw.standards_file.as_deref().unwrap_or(STANDARDS));
            if let Some(base) = base {
                let text = from_base(base, raw.standards_file.as_deref().unwrap_or(STANDARDS))?;
                ensure!(
                    text.is_some() || raw.standards_file.is_none(),
                    "Standards-Datei fehlt an der Basis"
                );
                standards.instructions = text.unwrap_or_default();
            } else if raw.standards_file.is_some() || guide.try_exists()? {
                standards.instructions =
                    fs::read_to_string(&guide).with_context(|| guide.display().to_string())?;
            }
        }
        Ok(Self {
            threshold: raw.fail_on.unwrap_or(Severity::Error),
            standards,
            llm: raw.llm,
            excluded: excluded.build()?,
            custom,
            review_notes,
        })
    }

    /// Only human-reviewed policy can teach the model a local contract.
    /// Add each relevant note once, before normal redaction and budgeting.
    pub fn review_standards(&self, files: &[FileDiff]) -> Standards {
        let mut standards = self.standards.clone();
        for (matcher, contract) in &self.review_notes {
            if files.iter().any(|file| matcher.is_match(&file.path)) {
                standards.instructions.push_str("\n- ");
                standards.instructions.push_str(contract.trim());
            }
        }
        standards
    }

    pub fn check_custom(&self, files: &[FileDiff], out: &mut Vec<Finding>) {
        for (rule, glob, re) in &self.custom {
            for file in files.iter().filter(|f| glob.is_match(&f.path)) {
                for line in file.added.iter().filter(|l| re.is_match(&l.text)) {
                    out.push(Finding {
                        path: file.path.clone(),
                        line: line.number,
                        severity: rule.severity,
                        rule: rule.id.clone(),
                        message: rule.message.clone(),
                        suggestion: rule.suggestion.clone(),
                        source: Source::Static,
                        verification: None,
                        test_notes_start: None,
                    });
                }
            }
        }
    }
}
