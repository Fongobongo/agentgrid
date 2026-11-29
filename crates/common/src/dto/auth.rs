//! auth DTOs. Re-exported from `crate`.

use super::*;

/// Stage 4.1: create the first local user (only allowed while no users exist
/// and the one-time bootstrap setup token is presented; hardening P0 closes the
/// open window where anyone reachable could create the first admin).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetupRequest {
    pub username: String,
    pub password: String,
    /// One-time bootstrap setup token printed to the control-plane stdout on
    /// first start (when no users exist). Required whenever a setup token is
    /// active; absent/empty is rejected.
    #[serde(default)]
    pub setup_token: Option<String>,
}

/// Stage 4.1: username + password exchange for a JWT.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

/// Stage 4.1: JWT returned on successful login.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoginResponse {
    pub token: String,
}

/// Plan 5.2: admin creates additional users with a role.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateUserRequest {
    pub username: String,
    pub password: String,
    /// "admin" or "operator"; defaults to "operator".
    #[serde(default = "crate::contracts::default_role")]
    pub role: String,
}

/// Plan 5.2: user entry in the admin users list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserEntry {
    pub username: String,
    pub role: String,
}

/// Finding 7: admin updates an existing account. Both fields are optional and
/// at least one is required; either change invalidates every session issued so
/// far, so a demotion or a password rotation cannot be outlived by a token.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UpdateUserRequest {
    /// "admin" or "operator".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}
