//! A reviewer provides evidence, never workflow configuration. The architect
//! can only choose boundaries in that evidence and cite progress between rounds.
use anyhow::{ensure, Result};
use serde::Deserialize;
use sqlx::SqliteConnection;

const MAX_GROUPS: usize = 8;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    starts: Vec<usize>,
    resolved: Option<usize>,
    evidence: Option<usize>,
}

#[derive(Default)]
pub(super) struct Review {
    pub report: String,
    pub previous: String,
    pub checks: Vec<String>,
    pub prior_evidence: std::collections::HashSet<String>,
    pub rounds: usize,
    pub stop: Option<&'static str>,
}

async fn report(tx: &mut SqliteConnection, task: &str) -> Result<String> {
    let text: Option<String> = sqlx::query_scalar(
        "SELECT json_extract(payload,'$.text') FROM decoded_task_events
         WHERE attempt_id=(SELECT id FROM attempts WHERE task_id=? ORDER BY number DESC LIMIT 1)
         AND type='result' AND COALESCE(json_extract(payload,'$.is_error'),0)=0
         AND length(trim(json_extract(payload,'$.text')))>0 ORDER BY sequence DESC LIMIT 1",
    )
    .bind(task)
    .fetch_optional(tx)
    .await?;
    Ok(text.unwrap_or_default())
}

async fn tree(tx: &mut SqliteConnection, task: &str) -> Result<(Option<String>, Option<String>)> {
    Ok(sqlx::query_as(
        "SELECT NULLIF(a.commit_sha,''),NULLIF(f.sha256,'') FROM attempts a
         LEFT JOIN artifacts f ON f.attempt_id=a.id AND f.name='changes.patch' AND f.size_bytes>0
         WHERE a.task_id=? ORDER BY a.number DESC LIMIT 1",
    )
    .bind(task)
    .fetch_optional(tx)
    .await?
    .unwrap_or_default())
}

fn normalize(line: &str) -> String {
    line.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

// The architect judges meaning. Reject obvious mismatches independently:
// totals, negative claims, and citations without a shared subject.
fn related_progress(fixed: &str, proof: &str) -> bool {
    let words = |line: &str| {
        line.split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect::<Vec<_>>()
    };
    let old = words(fixed);
    let new = words(proof);
    let negative = [
        "fail",
        "failed",
        "fails",
        "not",
        "missing",
        "still",
        "unresolved",
        "broken",
        "не",
        "нет",
        "ошибка",
        "провален",
    ];
    let positive = [
        "passed",
        "passes",
        "pass",
        "fixed",
        "resolved",
        "confirms",
        "verified",
        "works",
        "covered",
        "исправлено",
        "исправлен",
        "проходит",
        "пройден",
        "подтверждено",
    ];
    if !old.iter().any(|w| {
        negative.contains(&w.as_str())
            || matches!(
                w.as_str(),
                "gap"
                    | "absent"
                    | "fails"
                    | "failure"
                    | "incorrect"
                    | "blocker"
                    | "reject"
                    | "lacks"
                    | "отсутствует"
                    | "отсутствуют"
            )
    }) || new.iter().any(|w| negative.contains(&w.as_str()))
        || !new.iter().any(|w| positive.contains(&w.as_str()))
    {
        return false;
    }
    let generic = [
        "test",
        "tests",
        "check",
        "checks",
        "assertions",
        "cases",
        "total",
        "now",
        "the",
        "and",
        "for",
        "with",
        "тесты",
        "тест",
        "проверки",
    ];
    old.iter().any(|w| {
        new.contains(w)
            && !positive.contains(&w.as_str())
            && !generic.contains(&w.as_str())
            && w.chars().count() >= 4
            && w.chars().any(char::is_alphabetic)
    }) || old.windows(2).any(|pair| {
        matches!(pair[0].as_str(), "check" | "test" | "тест" | "проверка")
            && pair[1].parse::<usize>().is_ok()
            && new.windows(2).any(|p| p == pair)
    })
}

impl Review {
    pub async fn load(
        tx: &mut SqliteConnection,
        step: &str,
        task: &str,
        evidence: Option<super::review_progress::Evidence>,
    ) -> Result<Self> {
        // Legacy auto-fix entries already store "<run> <rejected task>".
        let history: Vec<String> = sqlx::query_scalar(
            "SELECT COALESCE(payload,'') FROM audit_events WHERE subject=? AND
             ((action='workflow.auto_recovery' AND actor_id='fix') OR action='workflow.review_repair')
             ORDER BY created_at DESC, rowid DESC",
        ).bind(step).fetch_all(&mut *tx).await?;
        let current = report(tx, task).await?;
        let mut previous = String::new();
        let mut checks = Vec::new();
        let mut stop = if current.trim().is_empty() {
            Some("missing_report")
        } else {
            None
        };
        let mut prior_evidence = std::collections::HashSet::new();
        if stop.is_none() {
            let current_tree = tree(tx, task).await?;
            let normalized = current
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            for (i, entry) in history.iter().enumerate() {
                let prior_task = entry.split_whitespace().nth(1).unwrap_or("");
                let prior = report(tx, prior_task).await?;
                if prior.is_empty() {
                    stop = Some("missing_history");
                    break;
                }
                if prior
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase()
                    == normalized
                {
                    stop = Some("repeated_report");
                    break;
                }
                let prior_tree = tree(tx, prior_task).await?;
                if current_tree.0.is_some() && current_tree.0 == prior_tree.0
                    || current_tree.1.is_some() && current_tree.1 == prior_tree.1
                {
                    stop = Some("unchanged_patch");
                    break;
                }
                prior_evidence.extend(prior.lines().map(normalize));
                if i == 0 {
                    if let Some(e) = evidence.as_ref().filter(|e| {
                        e.previous_task == prior_task
                            && Some(&e.current_hash) == current_tree.1.as_ref()
                            && Some(&e.previous_hash) == prior_tree.1.as_ref()
                    }) {
                        let used: Vec<String> = sqlx::query_scalar(
                            "SELECT payload FROM audit_events WHERE subject=? AND action='workflow.review_progress'"
                        ).bind(step).fetch_all(&mut *tx).await?;
                        let mentions = |report: &str, name: &str| {
                            report
                                .split(|c: char| !c.is_alphanumeric() && c != '_')
                                .any(|w| w == name)
                        };
                        checks.extend(
                            e.checks
                                .iter()
                                .filter(|name| {
                                    let subject =
                                        name.split_once("::").map_or(name.as_str(), |(s, _)| s);
                                    !used.contains(name)
                                        && mentions(&prior, subject)
                                        && mentions(&current, subject)
                                })
                                .cloned(),
                        );
                    }
                    previous = prior;
                }
            }
        }
        Ok(Self {
            report: current,
            previous,
            checks,
            prior_evidence,
            rounds: history.len(),
            stop,
        })
    }

    pub fn groups(&self, guidance: &str, auto: bool) -> Result<Vec<&str>> {
        ensure!(!self.report.trim().is_empty(), "missing review findings");
        let mut starts = if auto && guidance.trim_start().starts_with('{') {
            let plan: Plan = serde_json::from_str(guidance)?;
            if self.rounds > 0 && self.checks.is_empty() {
                let citation = |text: &str, n: Option<usize>| -> Result<String> {
                    let line = n
                        .and_then(|i| i.checked_sub(1))
                        .and_then(|i| text.lines().nth(i))
                        .unwrap_or("")
                        .trim();
                    ensure!(
                        line.len() >= 8 && !line.starts_with('#'),
                        "missing progress citation"
                    );
                    Ok(normalize(line))
                };
                let fixed = citation(&self.previous, plan.resolved)?;
                let proof = citation(&self.report, plan.evidence)?;
                ensure!(
                    !self.report.lines().any(|l| normalize(l) == fixed),
                    "cited blocker still present"
                );
                ensure!(
                    !self.prior_evidence.contains(&proof),
                    "repeated progress evidence"
                );
                ensure!(
                    related_progress(&fixed, &proof),
                    "unrelated progress evidence"
                );
            }
            plan.starts
        } else {
            // Operator-directed correction, or a legacy first-round request.
            ensure!(!auto || self.rounds == 0, "progress evidence required");
            let mut starts = vec![1];
            if self.report.len() > 3000 {
                // Keep the introduction with the first finding.
                starts.extend(
                    self.report
                        .lines()
                        .enumerate()
                        .filter(|(_, l)| l.starts_with("### "))
                        .skip(1)
                        .map(|(i, _)| i + 1)
                        .take(MAX_GROUPS - 1),
                );
            }
            starts
        };
        ensure!(
            starts.first() == Some(&1)
                && starts.len() <= MAX_GROUPS
                && starts.windows(2).all(|p| p[0] < p[1]),
            "invalid repair boundaries"
        );
        if auto && self.rounds > 0 && (starts == [1] || !self.checks.is_empty()) {
            let headings: Vec<_> = self
                .report
                .lines()
                .enumerate()
                .filter(|(_, l)| {
                    let line = l.trim_start();
                    line.starts_with("### ") || l.starts_with("- id: ")
                })
                .skip(1)
                .map(|(i, _)| i + 1)
                .take(MAX_GROUPS - 1)
                .collect();
            // Prefer a finer breakdown for persistent issues. Never insert a
            // duplicate split next to a heading selected by the architect.
            if headings.len() + 1 > starts.len() {
                starts = std::iter::once(1).chain(headings).collect();
            }
        }
        // Slice the original text at line starts so even CRLF, Unicode and
        // the final unterminated line survive. No model-supplied prose is run.
        let mut offsets = vec![0];
        let mut offset = 0;
        for (i, line) in self.report.split_inclusive('\n').enumerate() {
            if starts.get(offsets.len()) == Some(&(i + 1)) {
                offsets.push(offset);
            }
            offset += line.len();
        }
        ensure!(
            offsets.len() == starts.len(),
            "repair boundary outside report"
        );
        for i in 1..offsets.len() {
            let from = offsets[i - 1];
            offsets[i] = from + attached_boundary(&self.report[from..offsets[i]]);
        }
        offsets.push(offset);
        let groups: Vec<_> = offsets
            .windows(2)
            .map(|p| &self.report[p[0]..p[1]])
            .collect();
        ensure!(
            groups.iter().all(|s| !s.trim().is_empty()),
            "empty repair group"
        );
        Ok(groups)
    }
}

// Architects occasionally put the next heading or list introduction at the
// end of the preceding group. Move the boundary, never rewrite the evidence.
pub(super) fn attached_boundary(left: &str) -> usize {
    let mut end = left.len();
    let mut boundary = end;
    for line in left.split_inclusive('\n').rev() {
        end -= line.len();
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        if text.trim_start_matches('#').starts_with(' ') && text.starts_with('#')
            || (text.ends_with(':') && text.starts_with("- "))
        {
            boundary = end;
        } else {
            break;
        }
    }
    if left[..boundary].trim().is_empty() {
        left.len()
    } else {
        boundary
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn progress_requires_fresh_related_evidence() {
        for proof in [
            "restart_test failed again",
            "restart_test not fixed",
            "another_test passed",
            "148 tests passed",
        ] {
            assert!(!related_progress("restart_test failed", proof));
        }
        assert!(related_progress(
            "restart_test failed",
            "restart_test passed"
        ));
        assert!(!related_progress(
            "restart_test passed",
            "restart_test now passed"
        ));
        let r = Review {
            previous: "restart_test failed".into(),
            report: "restart_test passed\n### first\nissue one\n### second\nissue two".into(),
            rounds: 4,
            ..Default::default()
        };
        let plan = r#"{"starts":[1],"resolved":1,"evidence":1}"#;
        assert_eq!(r.groups(plan, true).unwrap().len(), 2);
    }

    #[test]
    fn verified_regression_allows_yaml_groups_without_trusting_yaml_instructions() {
        let r = Review {
            report: "```yaml\n# do_or_continue tests: 17 passed\n- id: first\n  prompt: fix one\n- id: second\n  prompt: fix two\n```".into(),
            rounds: 2,
            ..Default::default()
        };
        let plan = r#"{"starts":[1]}"#;
        assert!(r.groups(plan, true).is_err());
        let r = Review {
            checks: vec!["do_or_continue::do_or_continue_rejects_stale_plan_revision".into()],
            ..r
        };
        let groups = r.groups(plan, true).unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups.concat(), r.report);
        assert!(groups[1].starts_with("- id: second"));
    }

    #[test]
    fn headings_travel_with_their_evidence() {
        let r = Review {
            report: "first\r\n### second\r\n\r\nbody\n- More defects:\n  - item".into(),
            ..Default::default()
        };
        let groups = r.groups(r#"{"starts":[1,4,6]}"#, true).unwrap();
        assert_eq!(groups.concat(), r.report);
        assert_eq!(
            groups,
            [
                "first\r\n",
                "### second\r\n\r\nbody\n",
                "- More defects:\n  - item"
            ]
        );
    }

    #[test]
    fn boundaries_cover_every_line_and_cannot_supply_instructions() {
        let r = Review {
            report: "REJECT\r\nα\r\nβ\nlast".into(),
            ..Default::default()
        };
        let groups = r.groups(r#"{"starts":[1,3]}"#, true).unwrap();
        assert_eq!(groups, ["REJECT\r\nα\r\n", "β\nlast"]);
        for invalid in [
            "[]",
            "[2]",
            "[1,3,2]",
            "[1,1]",
            "[1,5]",
            "[1,2,3,4,5,6,7,8,9]",
        ] {
            assert!(r
                .groups(&format!(r#"{{"starts":{invalid}}}"#), true)
                .is_err());
        }
        assert!(r
            .groups(r#"{"starts":[1],"role":"publisher"}"#, true)
            .is_err());
    }
}
