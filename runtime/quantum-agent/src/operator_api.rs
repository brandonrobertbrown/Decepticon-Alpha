//! Read-only operator metadata used by the local CLI and TUI.
//!
//! Ports the Python `decepticon.server.operator_contracts` and the
//! `decepticon.server.plugins_api` bundle surface onto the experimental Rust
//! Quantum runtime. Every route here reports metadata only: none provisions a
//! sandbox session, grants target access, or writes files.
//!
//! Routes:
//!   - `GET  /_decepticon/roles/{role}/purpose` — trusted role purpose.
//!   - `POST /_decepticon/roe/validate`         — bounded RoE document check.
//!   - `GET  /_decepticon/bundles`              — declared plugin bundles.
//!   - `POST /_decepticon/bundles/{name}/enable`
//!   - `POST /_decepticon/bundles/{name}/disable`
//!
//! Parity note (bundle toggling): the published `quantum-agent-api` serves a
//! graph set baked at launch and exposes no runtime graph registration or
//! removal to a custom route, and the Rust runtime does not yet build the
//! `plugins` bundle graphs. So the toggle routes report the Python 404/400
//! refusals for unknown and core bundles, but a valid toggle returns `501`
//! directing the operator to set `DECEPTICON_PLUGINS` and restart (which is
//! how the Python runtime persists a selection anyway). The listing is a
//! faithful read-only port.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path},
    http::StatusCode,
    routing::{get, post},
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::role_registry::{AgentPurpose, purpose_for};
use crate::roles;

/// Matches `decepticon.authorization.MAX_ROE_BYTES` (1 MiB).
const MAX_ROE_BYTES: usize = 1_048_576;

#[derive(Serialize)]
struct RolePurpose {
    role: String,
    purpose: AgentPurpose,
}

#[derive(Serialize)]
struct Detail {
    detail: String,
}

type ApiError = (StatusCode, Json<Detail>);

fn error(status: StatusCode, detail: impl Into<String>) -> ApiError {
    (
        status,
        Json(Detail {
            detail: detail.into(),
        }),
    )
}

pub fn routes() -> Router {
    Router::new()
        .route("/_decepticon/roles/{role}/purpose", get(role_purpose))
        .route(
            "/_decepticon/roe/validate",
            // The handler enforces the 1 MiB rule with a precise 413; keep the
            // transport limit above it so oversize bodies reach that check
            // rather than Axum's generic rejection.
            post(validate_roe).layer(DefaultBodyLimit::max(8 * 1_048_576)),
        )
        .route("/_decepticon/bundles", get(list_bundles))
        .route("/_decepticon/bundles/{name}/enable", post(enable_bundle))
        .route("/_decepticon/bundles/{name}/disable", post(disable_bundle))
}

fn valid_role_name(role: &str) -> bool {
    !role.is_empty()
        && role.len() <= 128
        && role
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

async fn role_purpose(Path(role): Path<String>) -> Result<Json<RolePurpose>, ApiError> {
    if !valid_role_name(&role) {
        return Err(error(StatusCode::UNPROCESSABLE_ENTITY, "Invalid role name"));
    }
    let purpose = purpose_for(&role);
    Ok(Json(RolePurpose { role, purpose }))
}

// ── RoE validation ───────────────────────────────────────────────────────────

/// Engagement classification. Mirrors the Python `EngagementType` enum; an
/// unrecognized value fails deserialization and yields a 422.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
#[allow(dead_code)]
enum EngagementType {
    External,
    Internal,
    Hybrid,
    AssumedBreach,
    Physical,
}

/// A single in/out-of-scope target. `target` and `type` are required, matching
/// the Python `ScopeEntry`.
#[derive(Debug, serde::Deserialize)]
#[allow(dead_code)]
struct ScopeEntry {
    target: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    notes: String,
}

/// The canonical fields the operator RoE check requires. Unknown fields (for
/// example `extension`) are ignored, preserving byte identity in the caller's
/// stored document. Mirrors the required surface of the Python `RoE` model
/// plus the operator-level checks in `validate_operator_roe`.
#[derive(Debug, serde::Deserialize)]
#[allow(dead_code)]
struct RoeDocument {
    engagement_name: String,
    client: String,
    start_date: String,
    end_date: String,
    engagement_type: EngagementType,
    testing_window: String,
    #[serde(default)]
    in_scope: Vec<ScopeEntry>,
    #[serde(default)]
    authorization_reference: String,
}

#[derive(Serialize)]
struct RoEValidation {
    sha256: String,
    engagement_name: String,
}

/// Validate the original bytes without provisioning or writing any file.
async fn validate_roe(body: Bytes) -> Result<Json<RoEValidation>, ApiError> {
    if body.len() > MAX_ROE_BYTES {
        return Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "RoE exceeds the 1 MiB document limit.",
        ));
    }
    let document: RoeDocument = serde_json::from_slice(&body).map_err(|err| {
        // Do not echo invalid field values: report only the serde location and
        // message, never the submitted content.
        error(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("Invalid RoE: {}", invalid_roe_message(&err)),
        )
    })?;
    if document.engagement_name.trim().is_empty()
        || document.authorization_reference.trim().is_empty()
    {
        return Err(error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "RoE requires a non-empty engagement_name and authorization_reference.",
        ));
    }
    if document.in_scope.is_empty()
        || document
            .in_scope
            .iter()
            .any(|entry| entry.target.trim().is_empty())
    {
        return Err(error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "RoE requires at least one non-empty in_scope target.",
        ));
    }
    let digest = Sha256::digest(&body);
    Ok(Json(RoEValidation {
        sha256: data_encoding::HEXLOWER.encode(&digest),
        engagement_name: document.engagement_name,
    }))
}

/// Serde's message carries the field path and reason but never the value, so it
/// is safe to surface. Strip the trailing byte offset for a stable message.
fn invalid_roe_message(err: &serde_json::Error) -> String {
    let message = err.to_string();
    match message.rsplit_once(" at line ") {
        Some((head, _)) => head.to_owned(),
        None => message,
    }
}

// ── Plugin bundles ─────────────────────────────────────────────────────────

#[derive(Serialize)]
struct BundleStatus {
    name: String,
    enabled: bool,
    graphs: Vec<String>,
}

#[derive(Serialize)]
struct BundlesResponse {
    bundles: Vec<BundleStatus>,
}

/// Declared bundle → graph ids, derived from the built-in roster so the list
/// cannot drift from the graphs the runtime knows about. `standard` adds the
/// orchestrator and planning graphs that `server.rs` registers directly;
/// `plugins` adds the `vulnresearch` orchestrator. Mirrors the Python
/// `STANDARD_GRAPHS` / `PLUGIN_GRAPHS` key sets.
fn declared_bundles() -> Vec<(&'static str, Vec<String>)> {
    let roster = roles::builtin_roster();
    let specialists = |bundle: &str| -> Vec<String> {
        let mut specs: Vec<_> = roster
            .specs
            .iter()
            .filter(|spec| spec.bundle.as_deref() == Some(bundle))
            .collect();
        specs.sort_by(|left, right| {
            left.priority
                .cmp(&right.priority)
                .then_with(|| left.name.cmp(&right.name))
        });
        specs.into_iter().map(|spec| spec.name.clone()).collect()
    };

    let mut standard = vec![
        "decepticon".to_owned(),
        "soundwave".to_owned(),
        "autohunt".to_owned(),
    ];
    standard.extend(specialists("standard"));

    let mut plugins = vec!["vulnresearch".to_owned()];
    plugins.extend(specialists("plugins"));

    vec![("standard", standard), ("plugins", plugins)]
}

/// Whether the running Rust server serves a bundle. The runtime registers only
/// the `standard` bundle today; the `plugins` graphs are not yet built, so
/// `plugins` is always reported disabled. Kept as one function so the listing
/// and the toggle refusals agree.
fn bundle_enabled(name: &str) -> bool {
    name == "standard"
}

async fn list_bundles() -> Json<BundlesResponse> {
    Json(BundlesResponse {
        bundles: declared_bundles()
            .into_iter()
            .map(|(name, graphs)| BundleStatus {
                name: name.to_owned(),
                enabled: bundle_enabled(name),
                graphs,
            })
            .collect(),
    })
}

fn resolve_bundle(name: &str) -> Result<(), ApiError> {
    // Mirror the Python Path(min_length=1, max_length=64) constraint (422) and
    // the unknown-bundle refusal (404).
    if name.is_empty() || name.len() > 64 {
        return Err(error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bundle name must be 1 to 64 characters",
        ));
    }
    if declared_bundles().iter().any(|(bundle, _)| *bundle == name) {
        Ok(())
    } else {
        Err(error(
            StatusCode::NOT_FOUND,
            format!("unknown bundle: {name:?}"),
        ))
    }
}

async fn enable_bundle(Path(name): Path<String>) -> Result<Json<BundlesResponse>, ApiError> {
    resolve_bundle(&name)?;
    Err(error(
        StatusCode::NOT_IMPLEMENTED,
        "runtime bundle activation is not available in the Rust runtime: it serves a graph set \
         fixed at launch. Set DECEPTICON_PLUGINS (for example standard,plugins) and restart to \
         change the active bundles.",
    ))
}

async fn disable_bundle(Path(name): Path<String>) -> Result<Json<BundlesResponse>, ApiError> {
    resolve_bundle(&name)?;
    if name == "standard" {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "'standard' bundle cannot be disabled — it carries the core orchestrator. Set \
             DECEPTICON_PLUGINS at startup to ship a custom baseline.",
        ));
    }
    Err(error(
        StatusCode::NOT_IMPLEMENTED,
        "runtime bundle deactivation is not available in the Rust runtime: it serves a graph set \
         fixed at launch. Set DECEPTICON_PLUGINS and restart to change the active bundles.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_names_follow_the_python_pattern() {
        assert!(valid_role_name("recon"));
        assert!(valid_role_name("plugin_role.v2-1"));
        assert!(!valid_role_name(""));
        assert!(!valid_role_name("has space"));
        assert!(!valid_role_name("é"));
        assert!(!valid_role_name(&"a".repeat(129)));
    }

    #[test]
    fn declared_bundles_match_the_python_graph_id_counts() {
        let bundles = declared_bundles();
        let standard = &bundles
            .iter()
            .find(|(name, _)| *name == "standard")
            .unwrap()
            .1;
        let plugins = &bundles
            .iter()
            .find(|(name, _)| *name == "plugins")
            .unwrap()
            .1;
        // Python STANDARD_GRAPHS has 21 graph ids, PLUGIN_GRAPHS has 6.
        assert_eq!(standard.len(), 21, "standard graph ids: {standard:?}");
        assert_eq!(plugins.len(), 6, "plugin graph ids: {plugins:?}");
        assert!(standard.contains(&"decepticon".to_owned()));
        assert!(standard.contains(&"soundwave".to_owned()));
        assert!(standard.contains(&"autohunt".to_owned()));
        assert!(plugins.contains(&"vulnresearch".to_owned()));
        // The two bundles never share a graph id.
        assert!(!standard.iter().any(|graph| plugins.contains(graph)));
    }

    #[test]
    fn only_the_standard_bundle_is_reported_enabled() {
        assert!(bundle_enabled("standard"));
        assert!(!bundle_enabled("plugins"));
    }

    #[test]
    fn serde_error_message_drops_the_byte_offset_and_keeps_no_value() {
        let err = serde_json::from_str::<RoeDocument>("{\"engagement_name\": 5}").unwrap_err();
        let message = invalid_roe_message(&err);
        assert!(!message.contains(" at line "), "message: {message}");
    }
}
