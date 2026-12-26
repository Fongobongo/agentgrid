//! Reconcile explicit ordering instructions in generated assembly plans before
//! the scheduler sees them. Ordinary user-authored workflows are unchanged.
use agentgrid_common::{WorkflowRole, WorkflowStep, WorkflowTemplate};

pub(super) fn parse(plan: &str) -> Result<Vec<WorkflowStep>, String> {
    let mut steps = agentgrid_common::parse_plan_steps(plan)?;
    let ids: Vec<_> = steps.iter().map(|s| s.id.clone()).collect();
    for (index, step) in steps.iter_mut().enumerate() {
        let prompt = step.prompt.to_lowercase();
        let intro = prompt.lines().take(3).collect::<Vec<_>>().join(" ");
        if step.role == WorkflowRole::Reviewer
            || (step.role == WorkflowRole::Worker
                && (intro.contains("as an independent verifier")
                    || intro.contains("as a verifier")
                    || (intro.starts_with("task: verify ") && intro.contains("do not edit"))))
        {
            step.role = WorkflowRole::Verifier;
        }
        // Only explicit sequencing language is evidence of an edge. A title,
        // a checklist number or a mention in an example is insufficient.
        for clause in intro.split(['.', ';', '!', '?']) {
            let words: Vec<_> = clause
                .split(|c: char| !c.is_alphanumeric() && c != '-')
                .filter(|s| !s.is_empty())
                .collect();
            for (i, word) in words.iter().enumerate() {
                if !matches!(*word, "after" | "после")
                    || (i > 0 && matches!(words[i - 1], "not" | "не"))
                {
                    continue;
                }
                for token in words.iter().skip(i + 1).take(32) {
                    if matches!(*token, "before" | "until" | "without") {
                        break;
                    }
                    if let Some(id) = ids.iter().find(|id| id.as_str() == *token) {
                        if id != &step.id && !step.depends_on.contains(id) {
                            step.depends_on.push(id.clone());
                        }
                    } else if token
                        .strip_prefix('w')
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
                    {
                        return Err(format!(
                            "{} references unknown prerequisite {token}",
                            step.id
                        ));
                    }
                }
            }
        }
        if step.role == WorkflowRole::Verifier && step.depends_on.is_empty() {
            step.depends_on.extend_from_slice(&ids[..index]);
        }
    }
    let template = WorkflowTemplate {
        id: "assembly".into(),
        name: "assembly".into(),
        steps,
        budget: None,
        created_at: String::new(),
    };
    template.validate_dag()?;
    Ok(template.steps)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restores_omitted_edges_and_keeps_unrelated_work_parallel() {
        let s = parse(
            r#"
- id: w1
  prompt: atomic save
- id: w2
  prompt: Work in /ag after the atomic task/message path from w1.
- id: w3
  prompt: Work in /ag after w1 and w2.
  depends_on: [w2]
- id: w4
  prompt: Work as an independent verifier after w1, w2 and w3.
- id: w5
  prompt: Update docs after w4 approves.
- id: w6
  prompt: Build unrelated fixtures.
  depends_on: []
"#,
        )
        .unwrap();
        assert_eq!(s[1].depends_on, ["w1"]);
        assert_eq!(s[2].depends_on, ["w2", "w1"]);
        assert_eq!(s[3].role, WorkflowRole::Verifier);
        assert_eq!(s[3].depends_on, ["w1", "w2", "w3"]);
        assert_eq!(s[4].depends_on, ["w4"]);
        assert!(s[5].depends_on.is_empty());
        assert!(parse("- id: w1\n  prompt: after w2\n- id: w2\n  prompt: after w1").is_err());
        assert!(parse("- id: w1\n  prompt: after w9").is_err());
    }
}
