//! `experimental.secret.*` (`server/src/handlers/env-secret.ts`, M4): write-only
//! environment secrets behind the location's `experimental.env_secrets` flag.
//!
//! The handlers gate on the flag, then delegate to core's `EnvSecretService` (M4a,
//! `oc_core::env_secret`), which owns storage, validation, the `env_secret.updated`
//! event and the per-project redactor. This module is the thin adapter between the wire
//! types (`oc_server::generated`) and that service; the service's contract, as written
//! against M4a, is:
//!
//! - `EnvSecretService::new(db, bus)` — one service per process (constructed per request
//!   here; the redactor cache lives in the long-lived instance core's `ToolHost` uses).
//! - `list(project_id: Option<&str>) -> Vec<Summary>` — global secrets plus, when given,
//!   that project's; the handler applies the wire `scope`/`projectID` filter on top.
//! - `set(EnvSecretSetInput) -> Result<Summary, InvalidError>` — validates name/value/
//!   scope/project and publishes `env_secret.updated`; never returns the value.
//! - `remove(id: &str) -> bool` — by summary id; the handler resolves name+scope+project
//!   to the id through `list` (upstream removes by name/scope/project in one call).
//! - `resolve(project_id) -> IndexMap<String, String>` and `redactor(project_id)` serve
//!   the shell tool through core's `ToolHost` (see `oc_tools::host::ToolHost`).
//!
//! If M4a's actual signatures differ, this file is the only place to adjust.

use oc_server::ApiError;
use oc_server::generated::{
    EnvSecretScope, EnvSecretSetInput, EnvSecretSummary, ExperimentalSecretListRequest, ExperimentalSecretRemoveRequest, ExperimentalSecretSetRequest,
};

/// The flag gate's message, verbatim from the upstream handler (`ForbiddenError`).
pub(crate) const DISABLED_MESSAGE: &str = "Environment secrets are disabled; enable experimental.env_secrets.";

/// A service validation failure (`EnvSecret.InvalidError` upstream): the handler answers
/// `400 InvalidRequestError{kind: "env_secret_invalid", field?}` with its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Invalid {
    pub message: String,
    pub field: Option<String>,
}

impl Invalid {
    fn to_api(&self) -> ApiError {
        let error = ApiError::invalid_request(self.message.clone()).with_kind("env_secret_invalid");
        match &self.field {
            Some(field) => error.with_field(field.clone()),
            None => error,
        }
    }
}

/// The slice of core's env-secret service the handlers need. The production adapter is
/// [`CoreEnvSecrets`]; tests use a fake.
pub(crate) trait EnvSecretSvc: Send + Sync {
    fn list(&self, project_id: Option<&str>) -> Vec<EnvSecretSummary>;
    fn set(&self, input: EnvSecretSetInput) -> Result<EnvSecretSummary, Invalid>;
    fn remove_by_id(&self, id: &str) -> bool;
}

/// Production adapter over `oc_core::env_secret::EnvSecretService` (M4a contract above).
pub(crate) struct CoreEnvSecrets {
    // The process-wide service (`App.env_secrets`), not a per-request instance: its per-project
    // redactor cache and retired values must see every set/remove (review 2026-12-12, ALTO).
    service: std::sync::Arc<oc_core::env_secret::EnvSecretService>,
}

impl CoreEnvSecrets {
    pub(crate) fn new(service: std::sync::Arc<oc_core::env_secret::EnvSecretService>) -> Self {
        Self { service }
    }
}

impl EnvSecretSvc for CoreEnvSecrets {
    fn list(&self, project_id: Option<&str>) -> Vec<EnvSecretSummary> {
        // The wire `list` carries no error channel for a storage failure; a failed read is
        // logged and answered empty rather than taking the service down.
        let rows = self.service.list_project(project_id).unwrap_or_else(|error| {
            tracing::warn!(error = %error, "failed to list env secrets");
            Vec::new()
        });
        rows.into_iter()
            .map(|summary| crate::util::conv(summary).expect("env secret summary matches the wire schema"))
            .collect()
    }

    fn set(&self, input: EnvSecretSetInput) -> Result<EnvSecretSummary, Invalid> {
        let scope = match input.scope {
            EnvSecretScope::Global => oc_core::env_secret::Scope::Global,
            EnvSecretScope::Project => oc_core::env_secret::Scope::Project,
        };
        let core = oc_core::env_secret::SetInput {
            name: input.name,
            value: input.value,
            scope,
            project_id: input.project_id,
        };
        match self.service.set(core) {
            Ok(summary) => Ok(crate::util::conv(summary).expect("env secret summary matches the wire schema")),
            Err(oc_core::env_secret::Error::Invalid(error)) => {
                Err(Invalid { message: error.message, field: error.field })
            }
            Err(oc_core::env_secret::Error::Storage(error)) => Err(Invalid { message: error.to_string(), field: None }),
        }
    }

    fn remove_by_id(&self, id: &str) -> bool {
        self.service.remove_by_id(id).unwrap_or_else(|error| {
            tracing::warn!(error = %error, "failed to remove env secret");
            false
        })
    }
}

fn require_enabled(enabled: bool) -> Result<(), ApiError> {
    if enabled { Ok(()) } else { Err(ApiError::forbidden(DISABLED_MESSAGE)) }
}

/// Upstream `listCondition` applied over the service's list: a `scope` filter, and a
/// `projectID` that (without a scope) means global plus that project's secrets.
fn filter(summaries: Vec<EnvSecretSummary>, req: &ExperimentalSecretListRequest) -> Vec<EnvSecretSummary> {
    summaries
        .into_iter()
        .filter(|s| match (req.scope, req.project_id.as_deref()) {
            (Some(EnvSecretScope::Global), _) => s.scope == EnvSecretScope::Global,
            (Some(EnvSecretScope::Project), Some(project)) => s.scope == EnvSecretScope::Project && s.project_id.as_deref() == Some(project),
            (Some(EnvSecretScope::Project), None) => s.scope == EnvSecretScope::Project,
            (None, Some(project)) => s.scope == EnvSecretScope::Global || (s.scope == EnvSecretScope::Project && s.project_id.as_deref() == Some(project)),
            (None, None) => true,
        })
        .collect()
}

pub(crate) fn list(svc: &dyn EnvSecretSvc, enabled: bool, req: &ExperimentalSecretListRequest) -> Result<Vec<EnvSecretSummary>, ApiError> {
    require_enabled(enabled)?;
    Ok(filter(svc.list(req.project_id.as_deref()), req))
}

pub(crate) fn set(svc: &dyn EnvSecretSvc, enabled: bool, req: &ExperimentalSecretSetRequest) -> Result<EnvSecretSummary, ApiError> {
    require_enabled(enabled)?;
    svc.set(req.body.clone()).map_err(|invalid| invalid.to_api())
}

/// Upstream `validateScope` for removal, answered as `env_secret_invalid` on `projectID`.
fn validate_scope(scope: EnvSecretScope, project_id: Option<&str>) -> Result<(), ApiError> {
    let invalid = |message: &str| ApiError::invalid_request(message).with_kind("env_secret_invalid").with_field("projectID");
    match (scope, project_id) {
        (EnvSecretScope::Project, None) => Err(invalid("projectID is required for project-scoped secrets")),
        (EnvSecretScope::Global, Some(_)) => Err(invalid("projectID must be omitted for global secrets")),
        _ => Ok(()),
    }
}

pub(crate) fn remove(svc: &dyn EnvSecretSvc, enabled: bool, req: &ExperimentalSecretRemoveRequest) -> Result<(), ApiError> {
    require_enabled(enabled)?;
    validate_scope(req.scope, req.project_id.as_deref())?;
    // The service removes by id; resolve (name, scope, project) to it. Removing an absent
    // secret is a no-op upstream (`remove` deletes if present) and still answers 204.
    let found = svc
        .list(req.project_id.as_deref())
        .into_iter()
        .find(|s| s.name == req.name && s.scope == req.scope && s.project_id.as_deref() == req.project_id.as_deref());
    if let Some(summary) = found {
        svc.remove_by_id(&summary.id);
    }
    Ok(())
}

/// Applies `experimental.env_secrets` from a config patch to the global config file
/// (`Config.update`'s `applyPatch`, upstream core `config.ts`). `oc_config::load::Patch`
/// has no experimental fields yet (M4a), so the backend edits the same file `load::update`
/// targets — last existing of `opencode.json`/`opencode.jsonc`, else `opencode.jsonc` —
/// through `oc_config::jsonc_edit`, preserving comments. Idempotent once `load::Patch`
/// grows the field and both apply the same value.
pub(crate) fn apply_env_secrets_patch(directory: &std::path::Path, value: bool) -> std::io::Result<()> {
    let file = oc_config::discovery::NAMES
        .iter()
        .map(|n| directory.join(n))
        .filter(|p| p.is_file())
        .last()
        .unwrap_or_else(|| directory.join("opencode.jsonc"));
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied) => "{}\n".to_string(),
        Err(e) => return Err(e),
    };
    let segments = [
        oc_config::jsonc_edit::Segment::from("experimental"),
        oc_config::jsonc_edit::Segment::from("env_secrets"),
    ];
    let edits = oc_config::jsonc_edit::modify(
        &text,
        &segments,
        Some(&serde_json::json!(value)),
        &oc_config::jsonc_edit::ModifyOptions::formatted(),
    )
    .map_err(std::io::Error::other)?;
    let updated = oc_config::jsonc_edit::apply_edits(&text, &edits).map_err(std::io::Error::other)?;
    let updated = if updated.ends_with('\n') { updated } else { format!("{updated}\n") };
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&file, updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        items: Mutex<Vec<EnvSecretSummary>>,
        removed: Mutex<Vec<String>>,
        invalid: Mutex<Option<Invalid>>,
    }

    impl Fake {
        fn seeded() -> Self {
            let fake = Self::default();
            let mut items = fake.items.lock().unwrap_or_else(|e| e.into_inner());
            for (id, name, scope, project_id) in [
                ("sec_1", "GLOBAL_KEY", EnvSecretScope::Global, None),
                ("sec_2", "PROJ_KEY", EnvSecretScope::Project, Some("prj_a")),
                ("sec_3", "OTHER_KEY", EnvSecretScope::Project, Some("prj_b")),
            ] {
                items.push(EnvSecretSummary {
                    id: id.into(),
                    name: name.into(),
                    scope,
                    project_id: project_id.map(str::to_string),
                    time_created: 1,
                    time_updated: 1,
                });
            }
            drop(items);
            fake
        }
    }

    impl EnvSecretSvc for Fake {
        fn list(&self, project_id: Option<&str>) -> Vec<EnvSecretSummary> {
            // Mirror the service contract: globals plus the given project's secrets,
            // or every secret when no project is given.
            self.items
                .lock().unwrap_or_else(|e| e.into_inner())
                .iter()
                .filter(|s| project_id.is_none() || s.scope == EnvSecretScope::Global || project_id == s.project_id.as_deref())
                .cloned()
                .collect()
        }

        fn set(&self, input: EnvSecretSetInput) -> Result<EnvSecretSummary, Invalid> {
            if let Some(invalid) = self.invalid.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                return Err(invalid);
            }
            let summary = EnvSecretSummary {
                id: "sec_new".into(),
                name: input.name,
                scope: input.scope,
                project_id: input.project_id,
                time_created: 2,
                time_updated: 2,
            };
            self.items.lock().unwrap_or_else(|e| e.into_inner()).push(summary.clone());
            Ok(summary)
        }

        fn remove_by_id(&self, id: &str) -> bool {
            self.removed.lock().unwrap_or_else(|e| e.into_inner()).push(id.into());
            let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
            let before = items.len();
            items.retain(|s| s.id != id);
            items.len() != before
        }
    }

    fn names(summaries: &[EnvSecretSummary]) -> Vec<&str> {
        summaries.iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn disabled_flag_forbids_all_three_operations() {
        let svc = Fake::seeded();
        let list_req = ExperimentalSecretListRequest::default();
        let err = list(&svc, false, &list_req).unwrap_err();
        assert_eq!((err.status(), err.tag()), (axum::http::StatusCode::FORBIDDEN, Some("ForbiddenError")));
        assert!(err.to_string().contains(DISABLED_MESSAGE), "{err}");
        let set_req = ExperimentalSecretSetRequest {
            body: EnvSecretSetInput {
                name: "K".into(),
                value: "v".into(),
                scope: EnvSecretScope::Global,
                project_id: None,
            },
        };
        assert_eq!(set(&svc, false, &set_req).unwrap_err().status(), axum::http::StatusCode::FORBIDDEN);
        let remove_req = ExperimentalSecretRemoveRequest {
            name: "GLOBAL_KEY".into(),
            scope: EnvSecretScope::Global,
            project_id: None,
        };
        assert_eq!(remove(&svc, false, &remove_req).unwrap_err().status(), axum::http::StatusCode::FORBIDDEN);
    }

    #[test]
    fn list_applies_scope_and_project_filters() {
        let svc = Fake::seeded();
        let all = list(&svc, true, &ExperimentalSecretListRequest::default()).unwrap();
        assert_eq!(names(&all), ["GLOBAL_KEY", "PROJ_KEY", "OTHER_KEY"]);
        let by_project = list(
            &svc,
            true,
            &ExperimentalSecretListRequest {
                project_id: Some("prj_a".into()),
                scope: None,
            },
        )
        .unwrap();
        assert_eq!(names(&by_project), ["GLOBAL_KEY", "PROJ_KEY"]);
        let globals = list(
            &svc,
            true,
            &ExperimentalSecretListRequest {
                project_id: Some("prj_a".into()),
                scope: Some(EnvSecretScope::Global),
            },
        )
        .unwrap();
        assert_eq!(names(&globals), ["GLOBAL_KEY"]);
        let projects = list(
            &svc,
            true,
            &ExperimentalSecretListRequest {
                project_id: None,
                scope: Some(EnvSecretScope::Project),
            },
        )
        .unwrap();
        assert_eq!(names(&projects), ["PROJ_KEY", "OTHER_KEY"]);
        let one_project = list(
            &svc,
            true,
            &ExperimentalSecretListRequest {
                project_id: Some("prj_b".into()),
                scope: Some(EnvSecretScope::Project),
            },
        )
        .unwrap();
        assert_eq!(names(&one_project), ["OTHER_KEY"]);
    }

    #[test]
    fn set_never_returns_the_value_and_maps_invalid_errors() {
        let svc = Fake::seeded();
        let req = ExperimentalSecretSetRequest {
            body: EnvSecretSetInput {
                name: "NEW_KEY".into(),
                value: "do-not-echo-this".into(),
                scope: EnvSecretScope::Project,
                project_id: Some("prj_a".into()),
            },
        };
        let summary = set(&svc, true, &req).unwrap();
        let rendered = serde_json::to_string(&summary).unwrap();
        assert!(!rendered.contains("do-not-echo-this"), "{rendered}");
        assert_eq!((summary.name.as_str(), summary.scope), ("NEW_KEY", EnvSecretScope::Project));

        *svc.invalid.lock().unwrap_or_else(|e| e.into_inner()) = Some(Invalid {
            message: "Environment variable name is reserved: PATH".into(),
            field: Some("name".into()),
        });
        let err = set(&svc, true, &req).unwrap_err();
        assert!(err.to_string().contains("reserved"), "{err}");
    }

    #[test]
    fn remove_resolves_name_scope_project_to_the_id() {
        let svc = Fake::seeded();
        let req = ExperimentalSecretRemoveRequest {
            name: "PROJ_KEY".into(),
            scope: EnvSecretScope::Project,
            project_id: Some("prj_a".into()),
        };
        remove(&svc, true, &req).unwrap();
        assert_eq!(*svc.removed.lock().unwrap_or_else(|e| e.into_inner()), ["sec_2"]);

        // Absent secret: still Ok (204), nothing removed.
        let req = ExperimentalSecretRemoveRequest {
            name: "PROJ_KEY".into(),
            scope: EnvSecretScope::Project,
            project_id: Some("prj_a".into()),
        };
        remove(&svc, true, &req).unwrap();
        assert_eq!(svc.removed.lock().unwrap_or_else(|e| e.into_inner()).len(), 1);

        // Scope validation mirrors upstream `validateScope`.
        let bad = ExperimentalSecretRemoveRequest {
            name: "X".into(),
            scope: EnvSecretScope::Project,
            project_id: None,
        };
        let err = remove(&svc, true, &bad).unwrap_err();
        assert!(err.to_string().contains("projectID is required"), "{err}");
        let bad = ExperimentalSecretRemoveRequest {
            name: "X".into(),
            scope: EnvSecretScope::Global,
            project_id: Some("prj_a".into()),
        };
        let err = remove(&svc, true, &bad).unwrap_err();
        assert!(err.to_string().contains("must be omitted"), "{err}");
    }

    #[test]
    fn env_secrets_patch_writes_the_flag_into_the_config_file() {
        let dir = tempfile::tempdir().unwrap();
        apply_env_secrets_patch(dir.path(), true).unwrap();
        let text = std::fs::read_to_string(dir.path().join("opencode.jsonc")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["experimental"]["env_secrets"], serde_json::json!(true));
        // Toggling back edits in place.
        apply_env_secrets_patch(dir.path(), false).unwrap();
        let text = std::fs::read_to_string(dir.path().join("opencode.jsonc")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["experimental"]["env_secrets"], serde_json::json!(false));
    }
}
