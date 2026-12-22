//! Project plan settings and the node's read-only discovery report.
use serde::{Deserialize, Serialize};

pub const SCAN_PREFIX: &str = "AgentGrid plan scan: ";
pub const MAX_PLANS: usize = 32;

#[derive(Default, Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct PlanScan {
    pub paths: Vec<String>,
    pub missing: Vec<String>,
    pub truncated: bool,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct ProjectPlans {
    pub revision: String,
    pub manual: Vec<String>,
    pub scan: Option<PlanScan>,
}

pub fn valid_path(path: &str) -> bool {
    path.len() <= 512
        && path.trim() == path
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|c| !matches!(c, "" | "." | "..") && !c.eq_ignore_ascii_case(".git"))
}

pub fn valid_paths(paths: &[String]) -> bool {
    paths.len() <= MAX_PLANS
        && paths
            .iter()
            .enumerate()
            .all(|(i, p)| valid_path(p) && !paths[..i].contains(p))
}
