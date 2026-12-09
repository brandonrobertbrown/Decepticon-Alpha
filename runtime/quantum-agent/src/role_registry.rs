//! Process-wide role-purpose registry.
//!
//! Mirrors the Python `decepticon_core.registry.RoleRegistry` purpose
//! contract so the operator role-purpose route reports trusted metadata for
//! plugin-declared roles. Only the purpose dimension of the Python
//! `RoleSpec` is carried here: the Rust runtime builds its middleware stack
//! and model profiles elsewhere, and the read-only operator API only needs
//! to answer "what authorization does this role require?".
//!
//! Like the Python registry this is a process-wide singleton. Plugins that
//! register a graph also declare its purpose here; built-in roles fall back
//! to [`default_role_purpose`]. Registration is idempotent on an identical
//! purpose and refuses a silent change, matching spec §16.4 #3.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

use serde::Serialize;

/// Authorization a role requires. Matches the Python
/// `AgentPurpose = Literal["execution", "planning", "observation"]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentPurpose {
    Execution,
    Planning,
    Observation,
}

/// Undeclared roles require execution authorization unless explicitly
/// registered. The two built-in exceptions mirror
/// `decepticon_core.registry.roles.default_role_purpose`.
pub fn default_role_purpose(name: &str) -> AgentPurpose {
    match name {
        "soundwave" => AgentPurpose::Planning,
        "blue_cell" => AgentPurpose::Observation,
        _ => AgentPurpose::Execution,
    }
}

fn store() -> &'static RwLock<HashMap<String, AgentPurpose>> {
    static REGISTRY: OnceLock<RwLock<HashMap<String, AgentPurpose>>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Explicitly declare a role's purpose.
///
/// Idempotent on an identical purpose (multi-call startup is safe);
/// re-declaring a different purpose returns `Err` rather than silently
/// changing trusted metadata. Call [`unregister`] first to intentionally
/// replace a declaration.
pub fn register(name: &str, purpose: AgentPurpose) -> Result<(), String> {
    let mut entries = store().write().expect("role registry lock poisoned");
    match entries.get(name) {
        Some(existing) if *existing == purpose => Ok(()),
        Some(existing) => Err(format!(
            "role {name:?} already declared with purpose {existing:?}; \
             unregister it first to declare {purpose:?}"
        )),
        None => {
            entries.insert(name.to_owned(), purpose);
            Ok(())
        }
    }
}

/// Remove a declaration. No-op if the role was never declared.
pub fn unregister(name: &str) {
    store()
        .write()
        .expect("role registry lock poisoned")
        .remove(name);
}

/// The explicitly declared purpose for `name`, if any.
pub fn declared_purpose(name: &str) -> Option<AgentPurpose> {
    store()
        .read()
        .expect("role registry lock poisoned")
        .get(name)
        .copied()
}

/// Trusted purpose for `name`: the declared purpose, else the built-in
/// default. This is the single source the operator API answers with.
pub fn purpose_for(name: &str) -> AgentPurpose {
    declared_purpose(name).unwrap_or_else(|| default_role_purpose(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_and_builtin_roles_use_the_default_purpose() {
        assert_eq!(default_role_purpose("soundwave"), AgentPurpose::Planning);
        assert_eq!(default_role_purpose("blue_cell"), AgentPurpose::Observation);
        assert_eq!(default_role_purpose("recon"), AgentPurpose::Execution);
        assert_eq!(
            default_role_purpose("anything-else"),
            AgentPurpose::Execution
        );
        // No declaration => default.
        assert_eq!(purpose_for("recon"), AgentPurpose::Execution);
    }

    #[test]
    fn declaration_is_idempotent_and_cannot_silently_change() {
        let name = "fixture-registry-planner";
        unregister(name);
        assert_eq!(register(name, AgentPurpose::Planning), Ok(()));
        // Identical re-declaration is a silent no-op.
        assert_eq!(register(name, AgentPurpose::Planning), Ok(()));
        assert_eq!(purpose_for(name), AgentPurpose::Planning);
        // A different purpose is refused rather than silently applied.
        assert!(register(name, AgentPurpose::Execution).is_err());
        assert_eq!(purpose_for(name), AgentPurpose::Planning);
        unregister(name);
        assert_eq!(purpose_for(name), default_role_purpose(name));
    }

    #[test]
    fn purpose_serializes_to_the_python_lowercase_wire_form() {
        assert_eq!(
            serde_json::to_string(&AgentPurpose::Observation).unwrap(),
            "\"observation\""
        );
    }
}
