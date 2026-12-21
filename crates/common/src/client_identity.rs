//! Client-identity headers for upstream model providers (Stage 24).
//!
//! Some gateways accept only requests that look like a known coding client.
//! AgentRouter is a new-api gateway whose /responses endpoint rejects plain
//! HTTP clients; it accepts the identity a RooCode installation sends. The
//! same header list is shared by the control-plane probe and node-side
//! adapter traffic so a model that passes the probe also works for agents.

pub const ROO_USER_AGENT: &str = "RooCode/3.53.0";
pub const ROO_REFERER: &str = "https://github.com/RooVetGit/Roo-Cline";
pub const ROO_TITLE: &str = "Roo Code";
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Hosts of the AgentRouter gateway. Single source for the CP probe, node
/// env injection, adapters and the Node identity preload.
pub const AGENTROUTER_HOSTS: [&str; 2] = ["agentrouter.org", "agentrouter.ai"];

/// True when a base URL / request URL points at AgentRouter.
pub fn is_agentrouter_url(url: &str) -> bool {
    AGENTROUTER_HOSTS.iter().any(|host| url.contains(host))
}

/// True when the provider needs the RooCode identity.
pub fn needs_roo_identity(provider: &str) -> bool {
    provider.to_ascii_lowercase().starts_with("agentrouter")
}

/// `(name, value)` pairs to add to an HTTP request. Generic on purpose: both
/// reqwest (CP probe) and any HTTP client used in an adapter can apply them.
pub fn provider_identity_headers(provider: &str) -> Vec<(&'static str, &'static str)> {
    if !needs_roo_identity(provider) {
        return Vec::new();
    }
    vec![
        ("User-Agent", ROO_USER_AGENT),
        ("HTTP-Referer", ROO_REFERER),
        ("X-Title", ROO_TITLE),
        ("x-stainless-lang", "js"),
        ("x-stainless-os", "Linux"),
        ("x-stainless-arch", "x64"),
        ("x-stainless-runtime", "node"),
        ("x-stainless-runtime-version", "v22.22.1"),
    ]
}

/// Environment pairs a node adds to an adapter's child process so its HTTP
/// client can present the same identity. Non-secret and documented.
pub fn roo_identity_env(provider: &str) -> Vec<(String, String)> {
    if !needs_roo_identity(provider) {
        return Vec::new();
    }
    vec![
        ("AGENTGRID_PROVIDER_IDENTITY".into(), "roocode".into()),
        ("AGENTGRID_USER_AGENT".into(), ROO_USER_AGENT.into()),
        ("AGENTGRID_HTTP_REFERER".into(), ROO_REFERER.into()),
        ("AGENTGRID_X_TITLE".into(), ROO_TITLE.into()),
    ]
}

/// Detect the provider from adapter env (a base URL) and return the identity
/// pairs the adapter child must see. Used by the node, which has the model
/// config but not the catalog row.
pub fn roo_identity_for_base_url(base_url: Option<&str>) -> Vec<(String, String)> {
    match base_url {
        Some(url) if is_agentrouter_url(url) => roo_identity_env("agentrouter"),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agentrouter_hosts_are_shared() {
        assert!(is_agentrouter_url("https://agentrouter.org/v1"));
        assert!(is_agentrouter_url("https://agentrouter.ai/v1"));
        assert!(!is_agentrouter_url("https://api.openai.com/v1"));
        assert_eq!(ANTHROPIC_VERSION, "2023-06-01");
    }

    #[test]
    fn only_agentrouter_gets_roo_identity() {
        assert!(needs_roo_identity("AgentRouter"));
        assert!(needs_roo_identity("agentrouter-chat"));
        assert!(!needs_roo_identity("nvidia"));
        assert!(!needs_roo_identity("tokenharbor"));
        assert_eq!(roo_identity_env("nvidia"), Vec::new());
        assert_eq!(provider_identity_headers("nvidia"), Vec::new());
        let headers = provider_identity_headers("agentrouter");
        assert!(headers.iter().any(|(k, v)| *k == "User-Agent" && *v == ROO_USER_AGENT));
        let env = roo_identity_env("agentrouter");
        assert!(env.iter().any(|(k, v)| k == "AGENTGRID_USER_AGENT" && v == ROO_USER_AGENT));
        assert!(roo_identity_for_base_url(Some("https://api.openai.com/v1")).is_empty());
        assert_eq!(roo_identity_for_base_url(Some("https://agentrouter.org/v1")).len(), 4);
        assert!(roo_identity_for_base_url(None).is_empty());
    }
}
