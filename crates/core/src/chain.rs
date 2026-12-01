//! Response value reuse: `{{chain:<request>.<path>}}`.
//!
//! A target request names a value a *different* request's response carries. When
//! that response has not run yet, the transport has to run the source first —
//! which `prepare()` cannot do, because it performs no I/O. So this module owns
//! the pre-flight: which source requests a target needs, running them, and
//! reading the value out of a JSON body.
//!
//! One context serves every source: the sending tab's scopes. A source is looked
//! up in the sender's own collection (see the app's `saved_named`), so that is
//! the same collection the variables came from.

use std::collections::HashMap;

use crate::error::{Error, Failure, FailureKind};
use crate::model::{Auth, Kv, RequestDef};
use crate::prepare::{prepare, Inherited};
use crate::template::{chain_reference, reference_fields, VarContext};
use crate::transport::{CancelToken, Progress, Transport};

/// One saved request a send has to run before the target, and the references the
/// target reads from its response.
#[derive(Debug, Clone)]
pub struct Source {
    /// The request's name in the tree, as the reference spells it.
    pub name: String,
    pub request: RequestDef,
    /// The source's own collection auth and headers, so it sends what a manual
    /// send of that request would.
    pub auth: Option<Auth>,
    pub headers: Vec<Kv>,
    /// `(reference, path)` pairs — `("login.token", "token")` — in the order the
    /// target mentions them.
    pub values: Vec<(String, String)>,
}

/// Why a reference could not be turned into a source request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Missing {
    /// `login` with no `.path`, or an empty half.
    Malformed(String),
    /// No saved request carries that name where the lookup was allowed to look.
    NoSource(String),
}

/// Why a pre-flight stopped before the target could be prepared.
#[derive(Debug)]
pub enum Unresolved {
    /// The user cancelled, or the tab closed.
    Cancelled,
    /// A source could not be prepared, sent, or read.
    Failed(Failure),
}

/// `login.token` → the request `login` and the path `token`.
///
/// The request name is the first segment and the path is everything after it, so
/// a JSON key may contain a dot as long as the request name does not.
pub fn split_reference(reference: &str) -> Option<(&str, &str)> {
    let (request, path) = reference.split_once('.')?;
    let request = request.trim();
    let path = path.trim();
    (!request.is_empty() && !path.is_empty()).then_some((request, path))
}

/// Every distinct chain reference in a request, in first-seen order.
///
/// The fields and the parser are the ones the Send guard and the inspector use,
/// so a token counts here exactly when they see it.
pub fn references(request: &RequestDef) -> Vec<String> {
    // The parser previews and sends already share, so a token counts here
    // exactly when they see it.
    let parser = crate::vars::ScopedVars::new();
    let mut found: Vec<String> = Vec::new();

    for field in reference_fields(request) {
        for var in parser.preview(&field).vars {
            let Some(reference) = chain_reference(&var.name) else {
                continue;
            };
            if reference.is_empty() || found.iter().any(|each| each == reference) {
                continue;
            }
            found.push(reference.to_owned());
        }
    }

    found
}

/// Group references by the request they name, resolving each request through
/// `lookup`. The first reference to a request fixes its position in the list.
pub fn sources<F>(references: &[String], mut lookup: F) -> std::result::Result<Vec<Source>, Missing>
where
    F: FnMut(&str) -> Option<(RequestDef, Auth, Vec<Kv>)>,
{
    let mut sources: Vec<Source> = Vec::new();

    for reference in references {
        let Some((name, path)) = split_reference(reference) else {
            return Err(Missing::Malformed(reference.clone()));
        };

        let index = match sources.iter().position(|source| source.name == name) {
            Some(index) => index,
            None => {
                let Some((request, auth, headers)) = lookup(name) else {
                    return Err(Missing::NoSource(name.to_owned()));
                };
                sources.push(Source {
                    name: name.to_owned(),
                    request,
                    auth: Some(auth),
                    headers,
                    values: Vec::new(),
                });
                sources.len() - 1
            }
        };

        sources[index]
            .values
            .push((reference.clone(), path.to_owned()));
    }

    Ok(sources)
}

/// The value at a dot path in a JSON body, or why there is none.
///
/// Only a scalar is a value: an object or array is refused rather than rendered,
/// because a reference substitutes into a URL, a header, or a body, and a
/// half-serialized structure there is a silent bug.
pub fn value_at(body: &[u8], path: &str) -> std::result::Result<String, String> {
    let mut current: &serde_json::Value =
        &serde_json::from_slice(body).map_err(|_| "the response body is not JSON".to_owned())?;

    for segment in path.split('.') {
        current = match current {
            serde_json::Value::Object(map) => map
                .get(segment)
                .ok_or_else(|| format!("the response has no `{path}`"))?,
            serde_json::Value::Array(items) => {
                let index = segment
                    .parse::<usize>()
                    .map_err(|_| format!("`{segment}` is not an index into `{path}`"))?;
                items
                    .get(index)
                    .ok_or_else(|| format!("the response has no `{path}`"))?
            }
            _ => {
                return Err(format!(
                    "`{path}` runs through something that is not an object"
                ))
            }
        };
    }

    match current {
        serde_json::Value::String(text) => Ok(text.clone()),
        serde_json::Value::Number(number) => Ok(number.to_string()),
        serde_json::Value::Bool(flag) => Ok(flag.to_string()),
        serde_json::Value::Null => Err(format!("`{path}` is null")),
        _ => Err(format!("`{path}` is an object or array, not a value")),
    }
}

/// Every scalar leaf path in a JSON body, depth first, as `a.b.0.c`.
///
/// The picker lists these, and `value_at` reads them back, so the two cannot
/// disagree about what a path is. A `null` is not a leaf: it has no value to
/// put in a header, and `value_at` refuses it too.
pub fn paths(body: &[u8]) -> std::result::Result<Vec<String>, String> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| "the response body is not JSON".to_owned())?;
    let mut found = Vec::new();
    walk(&value, "", &mut found);
    Ok(found)
}

fn walk(value: &serde_json::Value, prefix: &str, found: &mut Vec<String>) {
    let joined = |segment: &str| {
        if prefix.is_empty() {
            segment.to_owned()
        } else {
            format!("{prefix}.{segment}")
        }
    };

    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                walk(child, &joined(key), found);
            }
        }
        serde_json::Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                walk(child, &joined(&index.to_string()), found);
            }
        }
        serde_json::Value::Null => {}
        _ => found.push(prefix.to_owned()),
    }
}

/// Run every source in order and collect the values the target asked for.
///
/// The source responses are not returned: history records what the user sent,
/// and only the target was sent by the user.
pub async fn resolve(
    transport: &dyn Transport,
    context: &VarContext,
    sources: Vec<Source>,
    cancel: CancelToken,
) -> std::result::Result<HashMap<String, String>, Unresolved> {
    let mut values = HashMap::new();

    for source in sources {
        if cancel.is_cancelled() {
            return Err(Unresolved::Cancelled);
        }

        let prepared = prepare(
            &source.request,
            context,
            Inherited {
                auth: source.auth.as_ref(),
                headers: source.headers.as_slice(),
            },
        )
        .map_err(|error| failed(&source.name, error))?;

        let response = transport
            .execute_with_progress(prepared, cancel.clone(), Progress::new())
            .await
            .map_err(|error| match error {
                Error::Cancelled => Unresolved::Cancelled,
                other => failed(&source.name, other),
            })?;

        for (reference, path) in source.values {
            let value = value_at(response.body.as_bytes(), &path).map_err(|reason| {
                Unresolved::Failed(Failure::new(
                    FailureKind::Unresolved,
                    format!("no response value for `{{{{chain:{reference}}}}}`: {reason}"),
                ))
            })?;
            values.insert(reference, value);
        }
    }

    Ok(values)
}

/// A source's own failure, named so the message says which request stopped the
/// send instead of blaming the one the user pressed Send on.
fn failed(name: &str, error: Error) -> Unresolved {
    let failure = error.failure();
    Unresolved::Failed(Failure::new(
        failure.kind,
        format!("{name} failed: {}", failure.message),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Body, Method};
    use crate::testing::{FakeTransport, Reply};

    fn request() -> RequestDef {
        RequestDef::new(Method::Get, "https://api.test/profile")
    }

    #[test]
    fn a_reference_splits_at_the_first_dot() {
        assert_eq!(split_reference("login.token"), Some(("login", "token")));
        assert_eq!(
            split_reference("login.data.token"),
            Some(("login", "data.token"))
        );
        assert_eq!(split_reference("login"), None);
        assert_eq!(split_reference(".token"), None);
        assert_eq!(split_reference("login."), None);
    }

    #[test]
    fn references_come_from_every_field_once_in_order() {
        let mut request = request();
        request.url = "https://api.test/{{chain:login.token}}/me".to_owned();
        request
            .headers
            .push(Kv::new("Authorization", "Bearer {{chain:login.token}}"));
        request
            .headers
            .push(Kv::new("X-Other", "{{chain:refresh.id}}"));
        request.body = Body::Raw {
            mime: "application/json".to_owned(),
            text: "{\"id\":\"{{chain:login.token}}\"}".to_owned(),
        };

        assert_eq!(
            references(&request),
            vec!["login.token".to_owned(), "refresh.id".to_owned()]
        );
    }

    #[test]
    fn a_request_without_a_chain_token_asks_for_nothing() {
        let mut request = request();
        request.url = "https://api.test/{{base}}/me".to_owned();
        assert!(references(&request).is_empty());
    }

    #[test]
    fn sources_group_by_request_and_keep_the_paths() {
        let references = [
            "login.token".to_owned(),
            "refresh.id".to_owned(),
            "login.user.name".to_owned(),
        ];

        let sources = sources(&references, |name| {
            Some((
                RequestDef::new(Method::Post, format!("https://api.test/{name}")),
                Auth::None,
                Vec::new(),
            ))
        })
        .unwrap();

        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].name, "login");
        assert_eq!(
            sources[0].values,
            vec![
                ("login.token".to_owned(), "token".to_owned()),
                ("login.user.name".to_owned(), "user.name".to_owned()),
            ]
        );
        assert_eq!(sources[1].name, "refresh");
    }

    #[test]
    fn an_unknown_source_is_named() {
        let error = sources(&["login.token".to_owned()], |_| None).unwrap_err();
        assert_eq!(error, Missing::NoSource("login".to_owned()));
    }

    #[test]
    fn a_reference_without_a_path_is_malformed() {
        let error = sources(&["login".to_owned()], |_| None).unwrap_err();
        assert_eq!(error, Missing::Malformed("login".to_owned()));
    }

    #[test]
    fn a_path_walks_objects_arrays_and_scalars() {
        let body = br#"{"token":"abc","n":42,"ok":true,"data":{"items":[{"id":"first"}]}}"#;

        assert_eq!(value_at(body, "token").unwrap(), "abc");
        assert_eq!(value_at(body, "n").unwrap(), "42");
        assert_eq!(value_at(body, "ok").unwrap(), "true");
        assert_eq!(value_at(body, "data.items.0.id").unwrap(), "first");
    }

    #[test]
    fn a_path_that_cannot_reach_a_scalar_says_why() {
        let body = br#"{"data":{"items":[1]},"empty":null,"obj":{"a":1}}"#;

        assert!(value_at(body, "missing").unwrap_err().contains("has no"));
        assert!(value_at(body, "data.items.9")
            .unwrap_err()
            .contains("has no"));
        assert!(value_at(body, "data.items.x")
            .unwrap_err()
            .contains("not an index"));
        assert!(value_at(body, "empty").unwrap_err().contains("null"));
        assert!(value_at(body, "obj").unwrap_err().contains("not a value"));
        assert!(value_at(b"not json", "token")
            .unwrap_err()
            .contains("not JSON"));
        assert!(value_at(body, "token.a").unwrap_err().contains("has no"));
        assert!(value_at(body, "obj.a.b")
            .unwrap_err()
            .contains("is not an object"));
    }

    #[test]
    fn every_scalar_leaf_is_a_path_and_nothing_else_is() {
        let body = br#"{"token":"abc","data":{"items":[{"id":1},{"id":2}]},"off":null}"#;

        let mut paths = paths(body).unwrap();
        paths.sort();
        assert_eq!(paths, vec!["data.items.0.id", "data.items.1.id", "token"]);
    }

    #[test]
    fn a_paths_and_a_value_at_agree() {
        let body = br#"{"a":{"b":[true]}}"#;
        let paths = paths(body).unwrap();
        assert_eq!(paths, vec!["a.b.0"]);
        assert_eq!(value_at(body, &paths[0]).unwrap(), "true");
    }

    fn source(values: Vec<(&str, &str)>) -> Source {
        Source {
            name: "login".to_owned(),
            request: RequestDef::new(Method::Post, "https://api.test/login"),
            auth: None,
            headers: Vec::new(),
            values: values
                .into_iter()
                .map(|(reference, path)| (reference.to_owned(), path.to_owned()))
                .collect(),
        }
    }

    #[tokio::test]
    async fn a_source_runs_before_the_target_and_yields_its_values() {
        let transport = FakeTransport::always(Reply::Json(r#"{"token":"abc"}"#.to_owned()));

        let values = resolve(
            transport.as_ref(),
            &VarContext::new(),
            vec![source(vec![("login.token", "token")])],
            CancelToken::new(),
        )
        .await
        .unwrap();

        assert_eq!(values.get("login.token").map(String::as_str), Some("abc"));
        assert_eq!(transport.send_count(), 1, "the source ran once");
        let sent = transport.sent();
        assert_eq!(sent[0].url.path(), "/login");
    }

    #[tokio::test]
    async fn a_source_error_names_the_source() {
        let transport = FakeTransport::always(Reply::Error("boom".to_owned()));

        let error = resolve(
            transport.as_ref(),
            &VarContext::new(),
            vec![source(vec![("login.token", "token")])],
            CancelToken::new(),
        )
        .await
        .unwrap_err();

        let Unresolved::Failed(failure) = error else {
            panic!("a transport error is a failure, not a cancel");
        };
        assert!(
            failure.message.starts_with("login failed:"),
            "{}",
            failure.message
        );
    }

    #[tokio::test]
    async fn a_missing_value_names_the_reference_and_the_reason() {
        let transport = FakeTransport::always(Reply::Json(r#"{"other":1}"#.to_owned()));

        let error = resolve(
            transport.as_ref(),
            &VarContext::new(),
            vec![source(vec![("login.token", "token")])],
            CancelToken::new(),
        )
        .await
        .unwrap_err();

        let Unresolved::Failed(failure) = error else {
            panic!("a missing value is a failure");
        };
        assert_eq!(failure.kind, FailureKind::Unresolved);
        assert!(
            failure.message.contains("{{chain:login.token}}"),
            "{}",
            failure.message
        );
    }

    #[tokio::test]
    async fn a_cancelled_pre_flight_sends_nothing() {
        let transport = FakeTransport::always(Reply::Json(r#"{"token":"abc"}"#.to_owned()));
        let cancel = CancelToken::new();
        cancel.cancel();

        let error = resolve(
            transport.as_ref(),
            &VarContext::new(),
            vec![source(vec![("login.token", "token")])],
            cancel,
        )
        .await
        .unwrap_err();

        assert!(matches!(error, Unresolved::Cancelled));
        assert_eq!(transport.send_count(), 0);
    }
}
