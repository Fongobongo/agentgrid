//! A reviewer provides evidence, never workflow configuration. The architect
//! can only choose boundaries in that evidence and cite progress between rounds.
use anyhow::{ensure, Result};
use serde::Deserialize;
use sqlx::SqliteConnection;

pub(super) const MAX_ROUNDS: usize = 3;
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
    pub rounds: usize,
    pub stop: Option<&'static str>,
}

async fn report(tx: &mut SqliteConnection, task: &str) -> Result<String> {
    let text: Option<String> = sqlx::query_scalar(
        "SELECT json_extract(payload,'$.text') FROM task_events
         WHERE attempt_id=(SELECT id FROM attempts WHERE task_id=? ORDER BY number DESC LIMIT 1)
         AND type='result' AND COALESCE(json_extract(payload,'$.is_error'),0)=0
         AND length(trim(json_extract(payload,'$.text')))>0 ORDER BY sequence DESC LIMIT 1",
    )
    .bind(task)
    .fetch_optional(tx)
    .await?;
    Ok(text.unwrap_or_default())
}

impl Review {
    pub async fn load(tx: &mut SqliteConnection, step: &str, task: &str) -> Result<Self> {
        // Legacy auto-fix entries already store "<run> <rejected task>".
        let history: Vec<String> = sqlx::query_scalar(
            "SELECT COALESCE(payload,'') FROM audit_events WHERE subject=? AND
             ((action='workflow.auto_recovery' AND actor_id='fix') OR action='workflow.review_repair')
             ORDER BY created_at DESC, rowid DESC LIMIT 3",
        ).bind(step).fetch_all(&mut *tx).await?;
        let current = report(tx, task).await?;
        let mut previous = String::new();
        let mut stop = if current.trim().is_empty() {
            Some("missing_report")
        } else if history.len() >= MAX_ROUNDS {
            Some("round_limit")
        } else {
            None
        };
        if stop.is_none() {
            let normalized = current
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            for (i, entry) in history.iter().enumerate() {
                let prior = report(tx, entry.split_whitespace().nth(1).unwrap_or("")).await?;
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
                if i == 0 {
                    previous = prior;
                }
            }
        }
        Ok(Self {
            report: current,
            previous,
            rounds: history.len(),
            stop,
        })
    }

    pub fn groups(&self, guidance: &str, auto: bool) -> Result<Vec<&str>> {
        ensure!(!self.report.trim().is_empty(), "missing review findings");
        let starts = if auto && guidance.trim_start().starts_with('{') {
            let plan: Plan = serde_json::from_str(guidance)?;
            if self.rounds > 0 {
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
                    Ok(line.to_lowercase())
                };
                let fixed = citation(&self.previous, plan.resolved)?;
                let proof = citation(&self.report, plan.evidence)?;
                ensure!(
                    !self.report.to_lowercase().contains(&fixed)
                        && !self.previous.to_lowercase().contains(&proof),
                    "unchanged evidence"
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
