//! `ThinkingSignature` (`session/thinking-signature.ts`, 2.4.5 #68182): routes that rejected a thinking block sent
//! back with an empty signature. Per route, not per session or location: every session on the route shares what
//! one of them learned, for the life of the process.

use oc_ai::catalog::ResolvedModel;
use oc_ai::Compatibility;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use std::collections::HashSet;

static REJECTED: Lazy<Mutex<HashSet<String>>> = Lazy::new(|| Mutex::new(HashSet::new()));

fn key(resolved: &ResolvedModel) -> String {
    let base_url = resolved.language_model.route.endpoint.base_url.as_deref().unwrap_or("");
    format!("{}/{}/{base_url}", resolved.model.provider_id, resolved.model.id)
}

/// `apply`: requires thinking signatures on a route that rejected an empty one, unless the model's compatibility
/// already decides.
pub fn apply(resolved: &mut ResolvedModel) {
    let decided = resolved.language_model.compatibility.as_ref().is_some_and(|c| c.require_signature.is_some());
    if decided || !REJECTED.lock().contains(&key(resolved)) {
        return;
    }
    let required = Compatibility { require_signature: Some(true), ..Default::default() };
    resolved.language_model = resolved.language_model.clone().with_compatibility(required);
}

/// `reject`: records that this route rejected a thinking block sent back with an empty signature.
pub fn reject(resolved: &ResolvedModel) {
    REJECTED.lock().insert(key(resolved));
}
