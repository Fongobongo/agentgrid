//! Only bounded reason codes are persisted or rendered. Neither a model's
//! prose nor a failed HTTP request body belongs in a recovery notification.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Stop {
    NoTask,
    Policy,
    NoAction,
    NoRoute,
    Auth,
    Interrupted,
    Http(u16),
    Request,
    Response,
    Conflict,
    Delivery,
    MissingReport,
    Start,
    Timeout,
    RateLimit,
    Cancelled,
    Failed,
    Empty,
    Paused,
    Unsafe,
    Contradiction,
    Prerequisite,
    Decision,
    NoProgress,
    Unrelated,
    Malformed,
    Boundary,
    Citation,
    Repeated,
    Unresolved,
    Mismatch,
    Budget,
}

impl Stop {
    pub(super) fn pause(answer: &str) -> Option<Self> {
        let reason = answer.strip_prefix("PAUSE")?;
        Some(match reason.trim_start_matches([' ', ':']) {
            "UNSAFE" => Self::Unsafe,
            "CONFLICT" => Self::Contradiction,
            "PREREQUISITE" => Self::Prerequisite,
            "USER_DECISION" => Self::Decision,
            "NO_PROGRESS" => Self::NoProgress,
            "UNRELATED" => Self::Unrelated,
            _ => Self::Paused,
        })
    }

    pub(super) fn conflict(code: &str) -> Self {
        match code {
            "missing_citation" => Self::Citation,
            "repeated_evidence" => Self::Repeated,
            "unresolved_blocker" => Self::Unresolved,
            "unrelated_evidence" => Self::Mismatch,
            "invalid_boundary" => Self::Boundary,
            "invalid_plan" => Self::Malformed,
            "delivery_pending" => Self::Delivery,
            "policy" => Self::Policy,
            "budget" => Self::Budget,
            _ => Self::Conflict,
        }
    }
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoTask => "No failed assembly task could be identified.",
            Self::Policy => "The control plane does not permit automatic recovery for this step.",
            Self::NoAction => "No permitted automatic action matches this failure.",
            Self::NoRoute => "No alternative model route is available.",
            Self::Auth => "The provider denied access. Check credentials and permissions.",
            Self::Interrupted => "The step was blocked, aborted or interrupted.",
            Self::Http(code) => return write!(f, "Recovery request returned HTTP {code}."),
            Self::Request => "Could not reach the control plane for recovery.",
            Self::Response => "The control plane returned an invalid recovery response.",
            Self::Conflict => "The control plane rejected recovery (HTTP 409) without a recognized reason.",
            Self::Delivery => "The previous assembly report is still awaiting delivery.",
            Self::MissingReport => "The verifier returned no usable report.",
            Self::Start => "The architect task could not be started.",
            Self::Timeout => "The architect exceeded its response deadline.",
            Self::RateLimit => "The architect hit the model rate limit (HTTP 429).",
            Self::Cancelled => "The architect task was cancelled.",
            Self::Failed => "The architect task failed before returning a valid answer.",
            Self::Empty => "The architect returned no final answer.",
            Self::Paused => "The architect replied PAUSE without a recognized reason code.",
            Self::Unsafe => "The architect flagged an unsafe change.",
            Self::Contradiction => "The architect found conflicting requirements.",
            Self::Prerequisite => "The architect reported a missing prerequisite.",
            Self::Decision => "The architect needs a user decision before another repair.",
            Self::NoProgress => "The architect could not confirm a newly resolved finding from the previous review.",
            Self::Unrelated => "The architect found that the passing checks did not address the previous findings.",
            Self::Malformed => "The architect returned an invalid repair plan.",
            Self::Boundary => "The repair plan contains invalid or empty report ranges.",
            Self::Citation => "The plan lacks valid line references to a previous finding and new passing evidence.",
            Self::Repeated => "The cited evidence was already present in an earlier review.",
            Self::Unresolved => "The cited blocker is still present in the new report.",
            Self::Mismatch => "The cited lines do not establish a passing check for the same failure.",
            Self::Budget => "The workflow budget was exhausted.",
        })
    }
}

impl std::error::Error for Stop {}
