//! `{{variable}}` interpolation.
//!
//! Scopes are searched last-to-first, so a later pushed scope wins. The app
//! pushes globals, then the collection, then the environment, then per-request
//! overrides — in that order. Two prefixes bypass the scopes entirely, because a
//! user variable must never shadow them: `$` draws a generator, and `chain:`
//! reads a value out of another request's response.

use std::collections::HashMap;

use crate::error::{Error, Result};
use crate::generator::Generators;
use crate::model::{Auth, Body, RequestDef};

/// The token prefix that names a value another request's response supplied.
const CHAIN_PREFIX: &str = "chain:";

#[derive(Debug, Clone, Default)]
pub struct VarContext {
    scopes: Vec<HashMap<String, String>>,
    chain: HashMap<String, String>,
}

impl VarContext {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_scope<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.push_scope(vars);
        self
    }

    pub fn push_scope<I, K, V>(&mut self, vars: I)
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let scope = vars
            .into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect();
        self.scopes.push(scope);
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).map(String::as_str))
    }

    /// Response-derived values, keyed by the reference without its prefix
    /// (`login.token`). Replaced wholesale: a value belongs to the response it
    /// was read from, so it is never merged or edited like a variable.
    pub fn with_chain<I, K, V>(mut self, values: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.set_chain(values);
        self
    }

    pub fn set_chain<I, K, V>(&mut self, values: I)
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.chain = values
            .into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect();
    }

    pub fn chain(&self, reference: &str) -> Option<&str> {
        self.chain.get(reference).map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.chain.is_empty() && self.scopes.iter().all(HashMap::is_empty)
    }
}

/// The reference a `{{chain:…}}` token names, or `None` when the token is a
/// plain variable. The reference is trimmed like the token itself, so
/// `{{ chain: login.token }}` resolves the same way as `{{chain:login.token}}`.
pub fn chain_reference(name: &str) -> Option<&str> {
    name.strip_prefix(CHAIN_PREFIX).map(str::trim)
}

/// Every string in a request that can carry a `{{name}}`, in the order the
/// inspector walks them. Disabled rows are skipped, matching resolution.
///
/// One definition, so the Send guard, the inspector, and the `chain:` scan
/// cannot disagree about where a token may sit.
pub fn reference_fields(request: &RequestDef) -> Vec<String> {
    let mut fields = vec![request.url.clone()];

    for kv in request.params.iter().filter(|kv| kv.enabled) {
        fields.push(kv.key.clone());
        fields.push(kv.value.clone());
    }
    for kv in request.headers.iter().filter(|kv| kv.enabled) {
        fields.push(kv.key.clone());
        fields.push(kv.value.clone());
    }
    if let Body::Raw { text, .. } = &request.body {
        fields.push(text.clone());
    }
    match &request.auth {
        Auth::Basic { username, password } => {
            fields.push(username.clone());
            fields.push(password.clone());
        }
        Auth::Digest { username, password } => {
            fields.push(username.clone());
            fields.push(password.clone());
        }
        Auth::Bearer { token } => fields.push(token.clone()),
        Auth::ApiKey { name, value, .. } => {
            fields.push(name.clone());
            fields.push(value.clone());
        }
        // The token is resolved at send time, but every client setting may hold
        // a `{{var}}` too; the redirect URI is the one that usually does.
        Auth::OAuth2 {
            config,
            access_token,
        } => {
            for value in [
                &config.client_id,
                &config.client_secret,
                &config.auth_url,
                &config.token_url,
                &config.redirect_uri,
            ] {
                fields.push(value.clone());
            }
            fields.extend(config.scopes.iter().cloned());
            if let Some(token) = access_token {
                fields.push(token.clone());
            }
        }
        Auth::None | Auth::Inherit => {}
    }

    fields
}

/// Replaces every `{{name}}` in `input` with the current clock for generators.
/// Unknown variables are an error rather than an empty string: a silently blank
/// URL or credential is worse than a visible failure.
pub fn resolve(input: &str, ctx: &VarContext) -> Result<String> {
    resolve_with(input, ctx, &Generators::now())
}

/// Replaces every `{{name}}` in `input`. A token starting with `$` is always a
/// generator and one starting with `chain:` is always a response value, so a
/// user variable can never shadow either; everything else is a scope lookup.
pub fn resolve_with(input: &str, ctx: &VarContext, generators: &Generators) -> Result<String> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);

        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            // Unterminated braces are literal text, not a variable.
            out.push_str(&rest[start..]);
            return Ok(out);
        };

        let name = after[..end].trim();
        if name.is_empty() {
            return Err(Error::UnknownVariable(String::new()));
        }

        if name.starts_with('$') {
            match generators.call(name) {
                Some(value) => out.push_str(&value),
                None => return Err(Error::UnknownGenerator(name.to_owned())),
            }
        } else if let Some(reference) = chain_reference(name) {
            match ctx.chain(reference) {
                Some(value) => out.push_str(value),
                None => return Err(Error::UnknownChain(reference.to_owned())),
            }
        } else {
            match ctx.get(name) {
                Some(value) => out.push_str(value),
                None => return Err(Error::UnknownVariable(name.to_owned())),
            }
        }

        rest = &after[end + 2..];
    }

    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::FailureKind;

    fn ctx() -> VarContext {
        VarContext::new()
            .with_scope([("host", "api.example.com")])
            .with_scope([("token", "abc123")])
    }

    #[test]
    fn resolves_known_variables() {
        let resolved = resolve("https://{{host}}/v1?t={{ token }}", &ctx()).unwrap();
        assert_eq!(resolved, "https://api.example.com/v1?t=abc123");
    }

    #[test]
    fn later_scope_wins() {
        let mut context = VarContext::new();
        context.push_scope([("host", "first")]);
        context.push_scope([("host", "second")]);
        assert_eq!(resolve("{{host}}", &context).unwrap(), "second");
    }

    #[test]
    fn unknown_variable_is_an_error() {
        let error = resolve("{{missing}}", &ctx()).unwrap_err();
        assert!(matches!(error, Error::UnknownVariable(name) if name == "missing"));
    }

    #[test]
    fn text_without_variables_is_untouched() {
        assert_eq!(resolve("plain text", &ctx()).unwrap(), "plain text");
        assert_eq!(
            resolve("{{ unterminated", &ctx()).unwrap(),
            "{{ unterminated"
        );
    }

    fn fixed() -> Generators {
        let now = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        Generators::at(now, 42)
    }

    #[test]
    fn generators_resolve_in_place() {
        let resolved = resolve_with("{{$uuid}}", &ctx(), &fixed()).unwrap();
        assert_eq!(
            uuid::Uuid::parse_str(&resolved).unwrap().get_version_num(),
            4
        );

        // Whitespace inside the braces is trimmed, the same way for generators.
        assert_eq!(
            resolve_with("{{ $timestamp }}", &ctx(), &fixed()).unwrap(),
            "1700000000"
        );
    }

    #[test]
    fn unknown_generator_is_an_error() {
        let error = resolve_with("{{$nope}}", &ctx(), &fixed()).unwrap_err();
        assert!(matches!(error, Error::UnknownGenerator(name) if name == "$nope"));
    }

    #[test]
    fn a_variable_cannot_shadow_a_generator() {
        let context = VarContext::new().with_scope([("$uuid", "shadow")]);
        let resolved = resolve_with("{{$uuid}}", &context, &fixed()).unwrap();
        assert_ne!(resolved, "shadow");
        assert!(uuid::Uuid::parse_str(&resolved).is_ok());
    }

    #[test]
    fn plain_variables_still_resolve_without_generators() {
        assert_eq!(resolve("{{token}}", &ctx()).unwrap(), "abc123");
    }

    #[test]
    fn a_chain_value_resolves_in_place() {
        let context = VarContext::new().with_chain([("login.token", "abc")]);
        let resolved = resolve("Bearer {{ chain: login.token }}", &context).unwrap();
        assert_eq!(resolved, "Bearer abc");
    }

    #[test]
    fn an_unresolved_chain_names_the_source() {
        let error = resolve("{{chain:login.token}}", &VarContext::new()).unwrap_err();
        assert!(matches!(
            &error,
            Error::UnknownChain(reference) if reference == "login.token"
        ));
        assert_eq!(error.failure_kind(), FailureKind::Unresolved);
    }

    #[test]
    fn a_variable_cannot_shadow_a_chain_reference() {
        // The `chain:` prefix wins over a scope that happens to use the same
        // text, the same way `$` beats a variable named `$uuid`.
        let context = VarContext::new()
            .with_scope([("chain:login.token", "spoofed")])
            .with_chain([("login.token", "real")]);
        assert_eq!(resolve("{{chain:login.token}}", &context).unwrap(), "real");
    }

    #[test]
    fn only_the_prefix_makes_a_chain_token() {
        assert_eq!(chain_reference("chain:a.b"), Some("a.b"));
        assert_eq!(chain_reference("chain: a.b"), Some("a.b"));
        assert_eq!(chain_reference("chainly"), None);
        assert_eq!(chain_reference("a.chain:b"), None);
        assert_eq!(chain_reference("$chain:a"), None);
    }

    #[test]
    fn a_chain_value_is_not_a_scope() {
        // A plain name resolves from scopes only; the chain map is not a scope
        // and must not answer one.
        let context = VarContext::new().with_chain([("token", "abc")]);
        assert!(context.chain("token").is_some());
        assert!(matches!(
            resolve("{{token}}", &context).unwrap_err(),
            Error::UnknownVariable(name) if name == "token"
        ));
    }
}
