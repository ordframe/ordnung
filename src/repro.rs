use crate::{docker, model::*, snapshot};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    id: String,
    image: String,
    script: String,
    timeout_seconds: u64,
    path: Option<String>,
}

fn load(path: &Path, root: &Path) -> Result<Spec> {
    let path = path.canonicalize().context("Repro-Datei fehlt")?;
    ensure!(
        !path.starts_with(root),
        "Repro-Datei muss außerhalb des Git-Arbeitsbaums liegen"
    );
    ensure!(
        path.is_file() && path.metadata()?.len() <= 32768,
        "Ungültige Repro-Datei (max. 32 KiB)"
    );
    let spec: Spec = toml::from_str(&fs::read_to_string(path)?)
        .map_err(|_| anyhow::anyhow!("Ungültige Repro-TOML-Datei"))?;
    ensure!(
        !spec.id.is_empty()
            && spec.id.len() <= 64
            && spec
                .id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
        "Ungültige Repro-ID"
    );
    ensure!(
        regex::Regex::new(r"^[a-z0-9][a-z0-9./:_-]*@sha256:[a-f0-9]{64}$")?.is_match(&spec.image),
        "Docker-Image mit SHA-256-Digest erforderlich"
    );
    ensure!(
        (1..=300).contains(&spec.timeout_seconds),
        "Timeout muss zwischen 1 und 300 Sekunden liegen"
    );
    ensure!(
        !spec.script.trim().is_empty() && !spec.script.contains('\0'),
        "Testskript fehlt oder ist ungültig"
    );
    if let Some(p) = &spec.path {
        ensure!(
            !p.is_empty()
                && !p.contains(['\n', '\r', '\\'])
                && p.split('/').all(|c| !matches!(c, "" | "." | "..")),
            "Ungültiger relativer Testpfad"
        );
    }
    Ok(spec)
}

fn verdict(before: bool, after: bool) -> (&'static str, Severity) {
    match (before, after) {
        (false, true) => ("Behoben laut Test", Severity::Info),
        (true, false) => ("Regression laut Test", Severity::Error),
        (false, false) => ("Weiterhin reproduzierbar", Severity::Error),
        (true, true) => ("Nicht reproduziert", Severity::Info),
    }
}

fn check_pair(
    old: &[u8],
    new: &[u8],
    mut run: impl FnMut(&[u8]) -> Result<bool>,
) -> Result<(bool, bool)> {
    let a = run(old).context("Basis")?;
    let b = run(new).context("HEAD")?;
    // Repeat changes of state in fresh containers before claiming a fix/regression.
    if a != b {
        ensure!(
            run(old).context("Basis (Wiederholung)")? == a
                && run(new).context("HEAD (Wiederholung)")? == b,
            "Widersprüchliche Wiederholung"
        );
    }
    Ok((a, b))
}

pub fn compare(paths: &[PathBuf], commits: &(String, String)) -> Result<(Vec<Finding>, bool)> {
    let root = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()?;
    ensure!(root.status.success(), "Git-Arbeitsbaum fehlt");
    let root =
        Path::new(String::from_utf8(root.stdout)?.trim_end_matches(['\n', '\r'])).canonicalize()?;
    let mut ids = HashSet::new();
    let specs = paths
        .iter()
        .map(|p| {
            let spec = load(p, &root)?;
            ensure!(
                ids.insert(spec.id.clone()),
                "Doppelte Repro-ID: {}",
                spec.id
            );
            Ok(spec)
        })
        .collect::<Result<Vec<_>>>()?;

    let (before, after) = commits;
    let old = snapshot::archive(before)?;
    let new = snapshot::archive(after)?;
    let mut findings = Vec::new();
    let mut failed = false;
    for spec in specs {
        let run = |tar: &[u8]| docker::run(&spec.image, &spec.script, tar, spec.timeout_seconds);
        let pair = check_pair(&old, &new, run);
        let label = |ok| if ok { "PASS" } else { "FAIL" };
        let (message, severity) = match pair {
            Ok((a, b)) => {
                let (status, level) = verdict(a, b);
                (
                    format!(
                        "{status}: {} {} → {} {}.",
                        &before[..12],
                        label(a),
                        &after[..12],
                        label(b)
                    ),
                    level,
                )
            }
            Err(error) => {
                failed = true;
                (format!("Nicht überprüfbar: {error:#}"), Severity::Warning)
            }
        };
        let fingerprint = Sha256::digest(format!("{}\0{}", spec.image, spec.script));
        findings.push(Finding {
            line: u32::from(spec.path.is_some()),
            path: spec.path.unwrap_or_else(|| "Reproduktion".into()),
            severity,
            rule: format!("repro.{}", spec.id),
            message: format!("{message} Test-ID: {:.12}", format!("{fingerprint:x}")),
            suggestion: None,
            source: Source::Repro,
        });
    }
    Ok((findings, failed))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn flaky_fix_is_not_confirmed() {
        let mut statuses = [false, true, false, false].into_iter();
        assert!(check_pair(b"old", b"new", |_| Ok(statuses.next().unwrap())).is_err());
    }

    #[test]
    fn stable_fix_repeats_identical_snapshots() {
        let mut calls = Vec::new();
        let pair = check_pair(b"old", b"new", |input| {
            calls.push(input.to_owned());
            Ok(input == b"new")
        })
        .unwrap();
        assert_eq!(calls, [b"old", b"new", b"old", b"new"]);
        assert_eq!(pair, (false, true));
    }

    #[test]
    fn example_is_a_valid_spec_with_a_digest() {
        let template = include_str!("../examples/repro.toml");
        let spec: Spec =
            toml::from_str(&template.replace("REPLACE_WITH_LOCAL_IMAGE_DIGEST", &"a".repeat(64)))
                .unwrap();
        assert!(spec.script.contains("ORDNUNG:PASS"));
        assert!(spec.script.contains("ORDNUNG:FAIL"));
        assert_eq!(spec.id, "add-zero");
    }
}
