//! Independent evidence for a partial repair. This can only schedule further
//! corrections. It is never a verdict, a permission or a publication receipt.
use crate::Store;
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Evidence {
    pub previous_task: String,
    pub previous_hash: String,
    pub current_hash: String,
    pub checks: BTreeSet<String>,
}

// Read the two immutable snapshots before acquiring the scheduler write lock.
// Review::load rechecks both hashes and the predecessor under that lock.
pub(super) async fn collect(store: &Store, task: &str) -> Result<Option<Evidence>> {
    let previous: Option<String> = sqlx::query_scalar(
        "SELECT a.payload FROM role_runs rr JOIN tasks t ON t.id=rr.task_id
         JOIN audit_events a ON a.subject=rr.step_run_id
         WHERE rr.task_id=? AND t.error_code='verification_rejected'
         AND ((a.action='workflow.auto_recovery' AND a.actor_id='fix') OR a.action='workflow.review_repair')
         ORDER BY a.created_at DESC,a.rowid DESC LIMIT 1",
    ).bind(task).fetch_optional(&store.pool).await?;
    let Some(prior) = previous
        .as_deref()
        .and_then(|s| s.split_whitespace().nth(1))
    else {
        return Ok(None);
    };
    let mut patches = Vec::new();
    for id in [prior, task] {
        let size: Option<i64> = sqlx::query_scalar(
            "SELECT size_bytes FROM artifacts WHERE name='changes.patch' AND attempt_id=
             (SELECT id FROM attempts WHERE task_id=? ORDER BY number DESC LIMIT 1)",
        )
        .bind(id)
        .fetch_optional(&store.pool)
        .await?;
        if !matches!(size, Some(1..=8388608)) {
            return Ok(None);
        }
        let Some(bytes) = store.read_artifact_bytes(id, "changes.patch").await? else {
            return Ok(None);
        };
        if bytes.len() as i64 != size.unwrap_or_default() {
            return Ok(None);
        }
        patches.push(String::from_utf8(bytes)?);
    }
    let outputs: Vec<String> = sqlx::query_scalar(
        "SELECT substr(CASE json_type(payload,'$.result')
             WHEN 'text' THEN json_extract(payload,'$.result')
             WHEN 'object' THEN (SELECT group_concat(json_extract(block.value,'$.text'),char(10))
                FROM json_each(payload,'$.result.content') block
                WHERE CASE WHEN block.type='object' THEN json_extract(block.value,'$.type')='text' END)
             END,1,65536) AS output
         FROM decoded_task_events
         WHERE attempt_id=(SELECT id FROM attempts WHERE task_id=? ORDER BY number DESC LIMIT 1)
         AND type='tool' AND COALESCE(json_extract(payload,'$.error'),0)=0
         AND COALESCE(json_extract(payload,'$.result.isError'),0)=0
         AND (output LIKE '%passed%' OR output LIKE '% ... ok%' OR output LIKE '%PASS %')
         ORDER BY sequence DESC LIMIT 64",
    )
    .bind(task)
    .fetch_all(&store.pool)
    .await?;
    let previous_task = prior.to_owned();
    Ok(Some(
        tokio::task::spawn_blocking(move || Evidence {
            previous_task,
            previous_hash: agentgrid_common::sha256_hex(patches[0].as_bytes()),
            current_hash: agentgrid_common::sha256_hex(patches[1].as_bytes()),
            checks: changed_checks(&patches[0], &patches[1], &outputs),
        })
        .await?,
    ))
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| w.len() >= 5 && w.len() <= 120)
}

fn passed(outputs: &[String]) -> (BTreeSet<&str>, BTreeSet<&str>) {
    let mut named = BTreeSet::new();
    let mut names = BTreeSet::new();
    for output in outputs {
        let mut command = None;
        let mut success = false;
        for line in output.lines() {
            let line = line.trim();
            if let Some((_, cmd)) = line.split_once("=== CMD: ") {
                // Shell wrappers may omit environment setup in the exit line.
                let cmd = cmd.trim_end_matches(" ===");
                command = Some(cmd);
                success = false;
            } else if let Some((_, cmd)) = line.split_once("=== EXIT: 0 : ") {
                let cmd = cmd.trim_end_matches(" ===");
                let same = command.take().is_some_and(|start| {
                    start == cmd
                        || start.strip_suffix(cmd).is_some_and(|prefix| {
                            prefix.starts_with("env ")
                                && prefix.ends_with(' ')
                                && prefix
                                    .chars()
                                    .all(|c| c.is_alphanumeric() || " _-=".contains(c))
                        })
                });
                if same && success {
                    if let Some(filter) = cmd.rsplit_once(" -- ").map(|(_, filter)| filter) {
                        if !filter.contains(char::is_whitespace) && !filter.starts_with('-') {
                            names.extend(words(filter));
                        }
                    }
                }
            } else if line.contains("=== EXIT:") || line.contains("test result: FAILED") {
                command = None;
                success = false;
            } else if let Some((_, totals)) = line.split_once("test result: ok. ") {
                success = totals.contains(" passed; 0 failed;")
                    && totals
                        .split_whitespace()
                        .next()
                        .and_then(|n| n.parse::<u64>().ok())
                        .is_some_and(|n| n > 0);
            } else if let Some(name) = line
                .strip_prefix("test ")
                .and_then(|l| l.strip_suffix(" ... ok"))
                .or_else(|| {
                    line.split_once(" PASSED").and_then(|(name, tail)| {
                        (tail.trim().is_empty() || tail.trim().starts_with('[')).then_some(name)
                    })
                })
                .or_else(|| {
                    line.strip_prefix("--- PASS: ")
                        .and_then(|l| l.split_whitespace().next())
                })
            {
                if let Some(last) = words(name).last() {
                    names.insert(last);
                    named.insert(last);
                }
            }
        }
    }
    (names, named)
}

// Index added lines by file and enclosing function. A changed helper in the
// same file as an untouched test must not count as a new passing check.
type Section<'a> = (&'a str, bool, &'a str);

fn declaration(line: &str) -> Option<&str> {
    let (prefix, _) = line
        .trim_start_matches("pub(crate) ")
        .trim_start_matches("pub(super) ")
        .split_once('(')?;
    let mut parts = prefix.split_whitespace().rev();
    let name = parts.next()?;
    matches!(
        parts.next()?,
        "fn" | "def" | "func" | "function" | "fun" | "void"
    )
    .then_some(name)
}

fn additions(patch: &str) -> BTreeMap<Section<'_>, BTreeSet<String>> {
    let mut files = BTreeMap::<_, BTreeSet<_>>::new();
    let mut path = None;
    let (mut test_file, mut inline, mut scope) = (false, false, "");
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            path = None;
        }
        if let Some(file) = line.strip_prefix("+++ b/") {
            if [".md", ".txt", ".rst"].iter().any(|e| file.ends_with(e)) {
                path = None;
                continue;
            }
            path = Some(file);
            test_file = file
                .split('/')
                .any(|p| matches!(p, "tests" | "test" | "__tests__" | "spec"))
                || file.contains(".test.")
                || file.contains(".spec.")
                || file.contains("_test.")
                || file.ends_with("tests.rs")
                || file
                    .rsplit('/')
                    .next()
                    .is_some_and(|s| s.starts_with("test_"));
            inline = false;
            scope = "";
            continue;
        }
        let Some(file) = path else { continue };
        if line.starts_with("@@ ") {
            scope = line
                .split_once(" @@ ")
                .and_then(|(_, heading)| declaration(heading))
                .unwrap_or("");
            inline = false;
            continue;
        }
        let Some(code) = line.strip_prefix(['+', ' ']).map(str::trim) else {
            continue;
        };
        if matches!(code, "#[test]" | "#[tokio::test]" | "@Test") {
            inline = true;
            scope = "";
            continue;
        }
        if let Some(name) = declaration(code) {
            if !scope.is_empty() {
                inline = false;
            }
            scope = name;
        }
        if !line.starts_with('+')
            || code.starts_with(['/', '#', '*', '"', '\''])
            || !code.chars().any(char::is_alphabetic)
        {
            continue;
        }
        let test = test_file || inline || scope.starts_with("test_") || scope.starts_with("Test");
        files
            .entry((file, test, scope))
            .or_default()
            .insert(code.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    files
}

fn changed_checks(old: &str, new: &str, outputs: &[String]) -> BTreeSet<String> {
    let (successful, named) = passed(outputs);
    if successful.is_empty() {
        return BTreeSet::new();
    }
    let prior = additions(old);
    let mut code = BTreeSet::new();
    let mut tests = BTreeSet::new();
    let mut changed_functions = BTreeSet::new();
    let mut regressions = BTreeSet::new();
    for (key, lines) in additions(new) {
        let (_, is_test, scope) = key;
        if !lines
            .iter()
            .any(|l| !prior.get(&key).is_some_and(|p| p.contains(l)))
        {
            continue;
        }
        if !is_test {
            changed_functions.insert(scope);
        }
        let new_regression = is_test
            && named.contains(scope)
            && !prior.contains_key(&key)
            && lines
                .iter()
                .any(|line| line.starts_with("assert") || line.starts_with("self.assert"));
        // A named test may exercise a differently named production function.
        // Match actual calls in that test, or a filter shared with the code.
        for symbol in lines
            .iter()
            .flat_map(|l| {
                l.match_indices('(').filter_map(|(i, _)| {
                    let prefix = &l[..i];
                    prefix
                        .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                        .next()
                })
            })
            .chain(std::iter::once(scope))
            .filter(|n| n.len() >= 5 && n.len() <= 120)
        {
            if is_test {
                if successful.contains(scope)
                    || successful.contains(symbol) && scope.contains(symbol)
                {
                    tests.insert(symbol.to_owned());
                    // A previously credited function may have several distinct
                    // regressions. Require a *new* named test that directly calls
                    // the function and passed by name, never a suite total.
                    if new_regression
                        && scope
                            .strip_prefix(symbol)
                            .is_some_and(|tail| tail.starts_with('_'))
                    {
                        regressions.insert((symbol.to_owned(), scope));
                    }
                }
            } else {
                code.insert(symbol.to_owned());
            }
        }
    }
    let mut checks: BTreeSet<_> = tests.intersection(&code).cloned().collect();
    for (symbol, test) in regressions {
        if changed_functions.contains(symbol.as_str()) {
            checks.insert(format!("{symbol}::{test}"));
        }
    }
    checks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_related_positive_run_and_new_implementation_and_test_count() {
        let old = "+++ b/src/worker.rs\n+pub(crate) async fn save_item() {\n+    save(1);\n+++ b/tests/restart.rs\n+fn save_item_restart() {\n+    save_item(1);";
        let new = old.replace("(1)", "(2)");
        let log = "1:=== CMD: env -u HOME cargo test -- save_item ===\n25:test result: ok. 1 passed; 0 failed;\n27:=== EXIT: 0 : cargo test -- save_item ===";
        let checks = |patch: &str, log: &str| changed_checks(old, patch, &[log.to_string()]);
        assert_eq!(checks(&new, log), BTreeSet::from(["save_item".into()]));
        for patch in [
            old.to_string(),
            old.replacen("(1)", "(2)", 1),
            old.replace("save_item(1)", "save_item(2)"),
            format!("{old}\n+// save_item(2)"),
            format!("{old}\n+fn unrelated() {{ save_item(2); }}"),
        ] {
            assert!(checks(&patch, log).is_empty());
        }
        for bad in [
            log.replace("1 passed", "0 passed"),
            log.replace("EXIT: 0", "EXIT: 1"),
            log.replace("save_item", "other_test"),
            "test result: ok. 100 passed; 0 failed;".into(),
        ] {
            assert!(checks(&new, &bad).is_empty());
        }
    }

    #[test]
    fn new_named_regression_on_an_already_credited_function() {
        let old = "+++ b/src/lib.rs\n+fn resume_work() {\n+    lookup(1);";
        let new = format!(
            "{}\n+#[test]\n+fn resume_work_cancelled() {{\n+    assert!(resume_work());",
            old.replace("(1)", "(2)")
        );
        let pass = "test tests::resume_work_cancelled ... ok".to_string();
        let key = "resume_work::resume_work_cancelled";
        assert!(changed_checks(old, &new, std::slice::from_ref(&pass)).contains(key));
        for other in [
            new.replace("(2)", "(1)"),
            new.replace("resume_work()", "unrelated()"),
            new.replace("assert!", "log!"),
        ] {
            assert!(!changed_checks(old, &other, std::slice::from_ref(&pass)).contains(key));
        }
        assert!(
            !changed_checks(old, &new, &["test result: ok. 17 passed; 0 failed;".into()])
                .contains(key)
        );
        assert!(!changed_checks(&new, &new.replace("(2)", "(3)"), &[pass]).contains(key));
    }

    #[test]
    fn named_tests_can_exercise_a_differently_named_function() {
        let new = "+++ b/parser.py\n+def parse_value(x):\n+    return x.strip()\n+++ b/tests/test_parser.py\n+def test_whitespace():\n+    assert parse_value(' a ') == 'a'";
        let checks = changed_checks(
            "",
            new,
            &["tests/test_parser.py::test_whitespace PASSED".into()],
        );
        assert_eq!(checks, BTreeSet::from(["parse_value".into()]));
    }
}
