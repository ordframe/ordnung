mod ai_review;
mod checks;
mod config;
mod context;
mod diff;
mod docker;
mod git;
mod llm;
mod model;
mod report;
mod repro;
mod snapshot;

use anyhow::{Context, Result, ensure};
use base64::prelude::*;
use clap::{Args, Parser, Subcommand};
use model::*;
use report::Format;
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

#[derive(Parser)]
#[command(
    version,
    about = "Code-Reviews für TypeScript, JavaScript, Rust und PHP"
)]
struct Cli {
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Coding-Standards und Konfiguration anlegen
    Init,
    /// Geänderte Zeilen prüfen (Standard: Arbeitsbaum gegen HEAD)
    Check(Box<Review>),
    /// Verfügbare lokale Regeln anzeigen
    Rules,
}

#[derive(Args)]
struct Review {
    /// Nur Änderungen im Git-Index
    #[arg(long, group = "input")]
    staged: bool,
    /// HEAD mit dem gemeinsamen Vorfahren dieser Referenz vergleichen
    #[arg(long, group = "input")]
    base: Option<String>,
    /// Regeln und Standards aus diesem Commit laden statt aus der Vergleichsbasis
    #[arg(long, requires = "base", value_name = "SHA")]
    policy_ref: Option<String>,
    /// Statt des aktuellen HEAD diesen Commit prüfen
    #[arg(long, requires = "base", value_name = "SHA")]
    head: Option<String>,
    /// Git Unified Diff (diff --git) aus Datei oder - für stdin
    #[arg(long, group = "input")]
    diff: Option<PathBuf>,
    /// Zusätzlich Diff und Standards an den konfigurierten KI-Anbieter senden
    #[arg(long)]
    llm: bool,
    /// KI-Folgeprüfung seit einem geprüften Commit (nur Text oder HTML)
    #[arg(long, requires_all = ["llm", "base"], value_name = "COMMIT")]
    llm_since: Option<String>,
    /// Parallel geprüfte Dateigruppen (1–4, eigenes Budget je Gruppe)
    #[arg(long, requires = "llm", value_parser = clap::value_parser!(u8).range(1..=4))]
    llm_jobs: Option<u8>,
    /// Externe, vertrauenswürdige Testdefinition für Basis und HEAD (wiederholbar)
    #[arg(long, requires = "base")]
    repro: Vec<PathBuf>,
    /// Passende Tests aus einem vertrauenswürdigen externen Verzeichnis auswählen
    #[arg(long, requires = "base", value_name = "DIR")]
    test_plan: Option<PathBuf>,
    /// Bei fehlender Testabdeckung durch den Plan mit Exit-Code 2 abbrechen
    #[arg(long, requires = "test_plan")]
    require_tests: bool,
    /// Vertrauenswürdige TOML-Datei (Standard: .ordnung.toml)
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "text")]
    format: Format,
    /// Bericht in eine Datei schreiben statt auf stdout
    #[arg(long, short)]
    output: Option<PathBuf>,
    /// Ab dieser Stufe mit Code 1 beenden
    #[arg(long, value_enum)]
    fail_on: Option<Severity>,
}

fn read_diff(reader: impl Read) -> Result<String> {
    const LIMIT: u64 = 32 * 1024 * 1024;
    let input = io::read_to_string(reader.take(LIMIT + 1)).context("Diff als UTF-8 lesen")?;
    ensure!(
        input.len() as u64 <= LIMIT,
        "Diff größer als 32 MiB – bitte aufteilen"
    );
    Ok(input)
}

// Publish only complete reports. Never open an existing output path for
// writing: it may be a symlink or hard link in an untrusted checkout.
fn write_report(path: &Path, report: &str) -> Result<()> {
    let temp = path.with_file_name(format!(".ordnung-{}.tmp", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp).context("Temporären Bericht anlegen")?;
    let result = file.write_all(report.as_bytes());
    drop(file);
    result
        .and_then(|()| fs::rename(&temp, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&temp);
        })
        .context("Bericht speichern")
}

impl Review {
    fn run(self) -> Result<u8> {
        // The machine-readable formats lack a scope marker. An empty partial
        // report must never be published as a resolution of previous findings.
        ensure!(
            self.llm_since.is_none() || matches!(self.format, Format::Text | Format::Html),
            "--llm-since erzeugt nur Teilberichte. Für JSON, GitHub und GitLab vollständig prüfen"
        );
        let base_commit = self
            .base
            .as_deref()
            .map(|rev| git::resolve_commit(rev, "Basis"))
            .transpose()?;
        let head_commit = self
            .head
            .as_deref()
            .map(|rev| git::resolve_commit(rev, "Head-Angabe"))
            .transpose()?;
        let policy_commit = self
            .policy_ref
            .as_deref()
            .map(|rev| git::resolve_commit(rev, "Policy-Referenz"))
            .transpose()?;
        let current_head = if self.diff.is_none() && self.head.is_none() {
            git::head_commit()?
        } else {
            None
        };
        let cfg = config::Config::load(
            self.config.as_deref(),
            policy_commit.as_deref().or(base_commit.as_deref()),
            self.llm,
        )?;
        let pair = if self.repro.is_empty() && self.test_plan.is_none() {
            None
        } else {
            let base = base_commit.as_deref().context("--base fehlt")?;
            Some(match head_commit.as_deref() {
                Some(head) => snapshot::resolve_with_head(base, head)?,
                None => snapshot::resolve(base)?,
            })
        };
        let mut changed_paths = Vec::new();
        let input = if let Some(path) = &self.diff {
            if path.as_os_str() == "-" {
                read_diff(io::stdin().lock())?
            } else {
                read_diff(fs::File::open(path).with_context(|| path.display().to_string())?)?
            }
        } else if let Some((before, after)) = &pair {
            git::diff_with_paths(
                git::DiffRequest::Commits {
                    from: before,
                    to: after,
                },
                self.test_plan.as_ref().map(|_| &mut changed_paths),
            )?
        } else if let Some(base) = &base_commit {
            let target = head_commit
                .as_deref()
                .or(current_head.as_deref())
                .context("HEAD fehlt oder noch kein Commit")?;
            let merge_base = git::merge_base(base, target)?;
            git::diff(git::DiffRequest::Commits {
                from: &merge_base,
                to: target,
            })?
        } else if self.staged {
            git::diff(git::DiffRequest::Staged {
                head: current_head.as_deref(),
            })?
        } else {
            git::diff(git::DiffRequest::Worktree {
                head: current_head.as_deref(),
            })?
        };
        let mut files = diff::parse(&input)?;
        files.retain(|f| {
            f.language != Language::Unknown
                && !f.added.is_empty()
                && !cfg.excluded.is_match(&f.path)
        });
        let revision = pair.as_ref().map(|(_, head)| head.as_str()).or_else(|| {
            base_commit
                .as_ref()
                .and(head_commit.as_deref().or(current_head.as_deref()))
        });
        let mut findings = if self.diff.is_some() {
            checks::run(&files, &cfg.standards)
        } else {
            checks::run_with_source(&files, &cfg.standards, |path| {
                git::source_at(revision, self.staged, path)
            })
        };
        cfg.check_custom(&files, &mut findings);
        let mut warnings = Vec::new();
        let mut failed = false;
        let changed_since = self
            .llm_since
            .as_deref()
            .map(|previous| {
                git::followup_paths(
                    base_commit.as_deref().context("--base fehlt")?,
                    previous,
                    revision.context("HEAD fehlt")?,
                )
            })
            .transpose()?;
        // Keep all PR files for static checks, test selection and report totals.
        // A follow-up still sends all PR additions in each affected file.
        let total_files = files.len();
        if let Some(paths) = changed_since {
            files.retain(|file| paths.contains(&file.path));
            warnings.push(format!(
                "KI-Folgeprüfung: {} von {total_files} PR-Dateien. Frühere KI-Befunde sind nicht im Bericht enthalten. Vor dem Merge vollständig prüfen.",
                files.len()
            ));
        }
        if self.llm && !files.is_empty() {
            let budget = cfg.llm.context_bytes;
            let context = if budget == 0 {
                Vec::new()
            } else if self.diff.is_some() {
                warnings.push("Externer Diff: Projektkontext wird nicht aus dem lokalen Arbeitsverzeichnis ergänzt.".into());
                Vec::new()
            } else {
                let (context, notes) =
                    context::collect(&files, revision, self.staged, &cfg.excluded, budget);
                warnings.extend(notes);
                context
            };
            let reviews = ai_review::run(&files, &cfg, &context, self.llm_jobs.unwrap_or(1));
            if reviews.len() > 1 {
                warnings.push(format!("{} getrennte KI-Prüfungen mit eigenem Budget; gruppenübergreifende Fehler können unentdeckt bleiben.", reviews.len()));
            }
            for review in reviews {
                match review {
                    Ok((extra, notes)) => {
                        findings.extend(extra);
                        warnings.extend(notes);
                    }
                    Err(e) => {
                        warnings.push(format!("KI-Review fehlgeschlagen: {e}"));
                        failed = true;
                    }
                }
            }
        }
        let mut tests_run = false;
        if let Some(pair) = &pair {
            let mut paths = self.repro;
            if let Some(dir) = self.test_plan.as_deref() {
                match repro::select_plan(dir, &changed_paths, &findings) {
                    Ok(selected) => {
                        if selected.is_empty() {
                            failed |= self.require_tests;
                            warnings.push(
                                "Kein passender Test im Testplan; keine zusätzliche Bestätigung."
                                    .into(),
                            );
                        }
                        for path in selected {
                            if !paths.contains(&path) {
                                paths.push(path);
                            }
                        }
                    }
                    Err(error) => {
                        warnings.push(format!("Testplan nicht überprüfbar: {error:#}"));
                        failed = true;
                    }
                }
            }
            tests_run = !paths.is_empty();
            let comparison = if tests_run {
                repro::compare(&paths, pair, &mut findings)
            } else {
                Ok((vec![], false))
            };
            match comparison {
                Ok((results, incomplete)) => {
                    failed |= incomplete;
                    if matches!(self.format, Format::Gitlab) {
                        for item in &results {
                            eprintln!("{}: {}", item.rule, item.message);
                        }
                    }
                    findings.extend(results);
                }
                Err(e) => {
                    let message = format!("Reproduktion nicht überprüfbar: {e:#}");
                    warnings.push(message.clone());
                    findings.push(Finding {
                        path: "Reproduktion".into(),
                        line: 0,
                        severity: Severity::Warning,
                        source: Source::Repro,
                        verification: None,
                        test_notes_start: None,
                        rule: "repro.setup".into(),
                        message,
                        suggestion: None,
                    });
                    failed = true;
                }
            }
        }
        for warning in &warnings {
            eprintln!("ordnung: {}", warning.replace(['\r', '\n'], " "));
        }
        findings.sort_by(|a, b| {
            (&a.path, a.line, &a.rule, std::cmp::Reverse(a.severity)).cmp(&(
                &b.path,
                b.line,
                &b.rule,
                std::cmp::Reverse(b.severity),
            ))
        });
        // The AI verifier can distinguish different failure modes on the
        // same line. Do not collapse its decisions by location alone.
        findings.dedup_by(|a, b| {
            a.path == b.path
                && a.line == b.line
                && a.rule == b.rule
                && a.source == b.source
                && (!matches!(a.source, Source::Llm) || a.message == b.message)
        });
        let rendered = if matches!(self.format, Format::Html) {
            let mode = if failed {
                "Unvollständig"
            } else if self.llm_since.is_some() {
                "KI-Folgeprüfung · Teilbericht"
            } else if self.llm && !files.is_empty() && cfg.llm.verify {
                "Lokal + KI mit Gegenprüfung"
            } else if self.llm && !files.is_empty() {
                "Lokal + KI"
            } else {
                "Lokal"
            };
            let mode = if tests_run {
                format!("{mode} + Repro")
            } else {
                mode.into()
            };
            let data = serde_json::json!({"findings":findings,"files":total_files,"mode":mode,"warnings":warnings,"incomplete":failed});
            let logo = BASE64_STANDARD.encode(include_bytes!("../assets/logo.svg"));
            include_str!("report.html")
                .replace("__LOGO__", &format!("data:image/svg+xml;base64,{logo}"))
                .replace("__DATA__", &data.to_string().replace('<', "\\u003c"))
        } else if self.llm_since.is_some() {
            format!(
                "KI-Folgeprüfung · Teilbericht, keine Merge-Freigabe\n{}",
                report::render(&findings, self.format)?
            )
        } else {
            report::render(&findings, self.format)?
        };
        if let Some(path) = self.output {
            write_report(&path, &rendered)?;
        } else {
            writeln!(io::stdout().lock(), "{rendered}")?;
        }
        let threshold = self.fail_on.unwrap_or(cfg.threshold);
        Ok(if failed {
            2
        } else {
            u8::from(findings.iter().any(|f| {
                f.severity >= threshold
                    && !(matches!(f.source, Source::Repro) && f.severity == Severity::Info)
            }))
        })
    }
}

fn main() -> ExitCode {
    let result = match Cli::parse().action {
        Action::Init => config::init().map(|_| 0),
        Action::Check(opts) => opts.run(),
        Action::Rules => {
            println!("{}", checks::RULES.join("\n"));
            Ok(0)
        }
    };
    match result {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("ordnung: {}", format!("{e:#}").replace(['\r', '\n'], " "));
            ExitCode::from(2)
        }
    }
}
