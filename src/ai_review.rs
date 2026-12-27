//! Opt-in parallelism. Keep whole files together and join in diff order.
//! One group remains the default so callers and definitions are seen together.
use crate::{config::Config, llm, model::*};
use anyhow::{Result, anyhow};

type ReviewResult = Result<(Vec<Finding>, Vec<String>)>;

pub fn run(
    files: &[FileDiff],
    config: &Config,
    context: &[(String, String)],
    jobs: u8,
) -> Vec<ReviewResult> {
    let review = |group: &[FileDiff]| {
        let standards = config.review_standards(group);
        if context.is_empty() {
            llm::review(group, &standards, &config.llm)
        } else {
            llm::review_with_context(group, &standards, &config.llm, context)
        }
    };
    if jobs <= 1 || files.len() <= 1 {
        return vec![review(files)];
    }
    let count = usize::from(jobs).min(files.len());
    let groups: Vec<_> = (0..count)
        .map(|index| &files[index * files.len() / count..(index + 1) * files.len() / count])
        .collect();
    // A strict first-pass budget failure must not send another group's
    // code first. Stage two cannot be sized until the candidates exist.
    if llm::strict_verification(&config.llm) {
        for group in &groups {
            let standards = config.review_standards(group);
            if let Err(error) = llm::preflight(group, &standards, &config.llm, context) {
                return vec![Err(error)];
            }
        }
    }
    std::thread::scope(|scope| {
        let workers: Vec<_> = groups
            .into_iter()
            .map(|group| std::thread::Builder::new().spawn_scoped(scope, move || review(group)))
            .collect();
        workers
            .into_iter()
            .map(|worker| {
                worker?
                    .join()
                    .map_err(|_| anyhow!("KI-Teilprüfung abgebrochen"))?
            })
            .collect()
    })
}
