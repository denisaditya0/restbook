//! Insomnia export import: the v4 flat `resources` document and the v5
//! `collection.insomnia.rest/5.0` tree.
//!
//! Both spellings become [`Collection`]s and [`Environment`]s. Sub-environments
//! inherit their parent's variables the way Insomnia resolves them, so each
//! imported environment is flattened: the parent's rows first, the child's own
//! on top. Requests the engine cannot send (gRPC, WebSocket) are a [`Skip`];
//! workspace furniture (cookie jars, saved responses, mocks, tests) is dropped
//! without a row. Insomnia's `{{ _.name }}` references become `{{name}}`,
//! which is how this engine spells a variable.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::{fold_url_query, substitute_path_params, yaml_to_json, BulkImport, Skip};
use crate::model::{
    Auth, Body, Collection, CollectionItem, Environment, Folder, FormPart, Kv, Method, RequestDef,
    SavedRequest,
};

/// Read an Insomnia export, v4 or v5, JSON or YAML.
pub fn parse(text: &str, fallback_name: &str) -> crate::Result<BulkImport> {
    let document: Value = serde_json::from_str(text).or_else(|_| yaml_to_json(text, "insomnia"))?;
    if let Some(resources) = document.get("resources").and_then(Value::as_array) {
        return from_v4(resources, fallback_name);
    }
    if document
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind.contains(".insomnia.rest/"))
        || document.get("collection").is_some()
    {
        return from_v5(&document, fallback_name);
    }
    Err(crate::Error::Other(
        "insomnia: this file is neither a v4 `resources` export nor a v5 `collection` tree"
            .to_owned(),
    ))
}

/// The v4 export: one flat array linked by `parentId`.
fn from_v4(resources: &[Value], fallback_name: &str) -> crate::Result<BulkImport> {
    let mut result = BulkImport::default();
    let index: HashMap<&str, &Value> = resources
        .iter()
        .filter_map(|resource| {
            resource
                .get("_id")
                .and_then(Value::as_str)
                .map(|id| (id, resource))
        })
        .collect();
    let children: HashMap<&str, Vec<&str>> = {
        let mut map: HashMap<&str, Vec<&str>> = HashMap::new();
        for resource in resources {
            if let (Some(id), Some(parent)) = (
                resource.get("_id").and_then(Value::as_str),
                resource.get("parentId").and_then(Value::as_str),
            ) {
                map.entry(parent).or_default().push(id);
            }
        }
        map
    };

    // Environments resolve their own parent chain for inheritance; they are
    // not part of the request walk.
    let environments: Vec<&Value> = resources
        .iter()
        .filter(|resource| resource.get("_type").and_then(Value::as_str) == Some("environment"))
        .collect();
    for environment in &environments {
        let id = environment.get("_id").and_then(Value::as_str).unwrap_or("");
        let rows = inherited_rows(id, &environments);
        result.environments.push(Environment {
            name: environment
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Environment")
                .to_owned(),
            vars: rows,
        });
    }

    let mut visited: HashSet<&str> = HashSet::new();
    let mut collections = Vec::new();
    let workspaces: Vec<&Value> = resources
        .iter()
        .filter(|resource| resource.get("_type").and_then(Value::as_str) == Some("workspace"))
        .collect();
    for workspace in &workspaces {
        let id = workspace.get("_id").and_then(Value::as_str).unwrap_or("");
        let mut collection = Collection::new(
            new_id(),
            workspace
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(fallback_name),
        );
        walk_v4(
            id,
            &index,
            &children,
            &mut visited,
            &mut collection.items,
            &mut result,
        );
        if !collection.items.is_empty() {
            collections.push(collection);
        }
    }

    // A trimmed export can lose the workspace while keeping its requests; an
    // orphaned request still lands instead of vanishing.
    if workspaces.is_empty()
        || resources.iter().any(|resource| {
            let kind = resource.get("_type").and_then(Value::as_str);
            matches!(kind, Some("request" | "request_group"))
                && !visited.contains(resource.get("_id").and_then(Value::as_str).unwrap_or(""))
        })
    {
        let mut collection = Collection::new(new_id(), fallback_name);
        let roots: Vec<&str> = resources
            .iter()
            .filter(|resource| {
                let kind = resource.get("_type").and_then(Value::as_str);
                matches!(kind, Some("request" | "request_group"))
                    && !visited.contains(resource.get("_id").and_then(Value::as_str).unwrap_or(""))
            })
            .filter_map(|resource| resource.get("_id").and_then(Value::as_str))
            .collect();
        for id in roots {
            push_v4_node(
                id,
                &index,
                &children,
                &mut visited,
                &mut collection.items,
                &mut result,
            );
        }
        if !collection.items.is_empty() {
            collections.push(collection);
        }
    }

    if collections.is_empty() && result.environments.is_empty() && result.skipped.is_empty() {
        result.skipped.push(Skip {
            at: fallback_name.to_owned(),
            reason: "no requests or environments in this export".to_owned(),
        });
    }
    result.collections = collections;
    Ok(result)
}

/// Walk one v4 node's children, dispatching by resource type.
fn walk_v4<'a>(
    id: &str,
    index: &HashMap<&'a str, &'a Value>,
    children: &HashMap<&'a str, Vec<&'a str>>,
    visited: &mut HashSet<&'a str>,
    out: &mut Vec<CollectionItem>,
    result: &mut BulkImport,
) {
    let Some(child_ids) = children.get(id) else {
        return;
    };
    for &child_id in child_ids {
        push_v4_node(child_id, index, children, visited, out, result);
    }
}

/// Land one v4 node: a folder walks its children, a request becomes an item.
fn push_v4_node<'a>(
    id: &'a str,
    index: &HashMap<&'a str, &'a Value>,
    children: &HashMap<&'a str, Vec<&'a str>>,
    visited: &mut HashSet<&'a str>,
    out: &mut Vec<CollectionItem>,
    result: &mut BulkImport,
) {
    if !visited.insert(id) {
        return; // a parentId cycle walks each node once
    }
    let Some(child) = index.get(id) else {
        return;
    };
    let name = child
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Untitled");
    match child.get("_type").and_then(Value::as_str) {
        Some("request_group") => {
            let mut folder = Folder {
                id: new_id(),
                name: name.to_owned(),
                items: Vec::new(),
            };
            note_folder_defaults(child, name, &mut result.notes);
            walk_v4(id, index, children, visited, &mut folder.items, result);
            out.push(CollectionItem::Folder(folder));
        }
        Some("request") => match request_of(name, child) {
            Ok((saved, notes)) => {
                out.push(CollectionItem::Request(saved));
                result.notes.extend(notes);
            }
            Err(reason) => result.skipped.push(Skip {
                at: name.to_owned(),
                reason,
            }),
        },
        Some("grpc_request") => result.skipped.push(Skip {
            at: name.to_owned(),
            reason: "gRPC requests are not supported".to_owned(),
        }),
        Some("websocket_request") => result.skipped.push(Skip {
            at: name.to_owned(),
            reason: "WebSocket requests are not supported".to_owned(),
        }),
        // cookie jars, saved responses, mocks, plugins, and tests are
        // workspace furniture, not requests; an unknown type is named
        // rather than dropped.
        Some(kind) if !is_furniture(kind) => result.skipped.push(Skip {
            at: name.to_owned(),
            reason: format!("unsupported resource `{kind}`"),
        }),
        _ => {}
    }
}

/// Resource types that are part of a workspace but are not requests.
fn is_furniture(kind: &str) -> bool {
    matches!(
        kind,
        "cookie_jar" | "api_spec" | "unit test" | "response" | "mock" | "plugin" | "environment"
    )
}

/// v5: a `type: collection.insomnia.rest/5.0` document with a nested tree.
fn from_v5(document: &Value, fallback_name: &str) -> crate::Result<BulkImport> {
    let mut result = BulkImport::default();
    let mut collection = Collection::new(
        new_id(),
        document
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(fallback_name),
    );

    if let Some(kind) = document.get("type").and_then(Value::as_str) {
        if kind.starts_with("environment.") {
            // An environment export carries its name and data at the root.
            flatten_v5_environment(document, &[], &mut result.environments);
            return Ok(result);
        }
    }

    if let Some(base) = document
        .get("environments")
        .filter(|value| value.is_object())
    {
        flatten_v5_environment(base, &[], &mut result.environments);
    }

    if let Some(items) = document.get("collection").and_then(Value::as_array) {
        walk_v5(items, &collection.name, &mut collection.items, &mut result);
    }

    if !collection.items.is_empty() {
        result.collections.push(collection);
    }
    if result.collections.is_empty() && result.environments.is_empty() && result.skipped.is_empty()
    {
        result.skipped.push(Skip {
            at: fallback_name.to_owned(),
            reason: "no requests or environments in this export".to_owned(),
        });
    }
    Ok(result)
}

/// Walk one level of a v5 `collection`/`children` array.
fn walk_v5(items: &[Value], path: &str, out: &mut Vec<CollectionItem>, result: &mut BulkImport) {
    for item in items {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("Untitled");
        let here = format!("{path} / {name}");
        let is_folder = item.get("children").is_some()
            || item
                .pointer("/meta/id")
                .and_then(Value::as_str)
                .is_some_and(|id| id.starts_with("fld_"));
        if is_folder {
            let mut folder = Folder {
                id: new_id(),
                name: name.to_owned(),
                items: Vec::new(),
            };
            note_folder_defaults(item, name, &mut result.notes);
            if let Some(children) = item.get("children").and_then(Value::as_array) {
                walk_v5(children, &here, &mut folder.items, result);
            }
            out.push(CollectionItem::Folder(folder));
            continue;
        }
        if item.get("protoFileId").is_some() {
            result.skipped.push(Skip {
                at: here,
                reason: "gRPC requests are not supported".to_owned(),
            });
            continue;
        }
        if item.get("method").is_none() && item.get("url").is_some() {
            result.skipped.push(Skip {
                at: here,
                reason: "WebSocket requests are not supported".to_owned(),
            });
            continue;
        }
        match request_of(name, item) {
            Ok((saved, notes)) => {
                out.push(CollectionItem::Request(saved));
                result.notes.extend(notes);
            }
            Err(reason) => result.skipped.push(Skip { at: here, reason }),
        }
    }
}

/// v5 folders can carry default headers, variables, and auth; a restbook
/// [`Folder`] has none of those, so the folder lands and says what it lost.
fn note_folder_defaults(item: &Value, name: &str, notes: &mut Vec<Skip>) {
    let mut lost = Vec::new();
    if item
        .get("headers")
        .and_then(Value::as_array)
        .is_some_and(|rows| !rows.is_empty())
    {
        lost.push("default headers");
    }
    if item
        .get("environment")
        .is_some_and(|value| !value.as_object().is_none_or(|map| map.is_empty()))
    {
        lost.push("variables");
    }
    if item.get("authentication").is_some_and(|auth| {
        auth.get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| !kind.is_empty() && kind != "none")
    }) {
        lost.push("auth");
    }
    if !lost.is_empty() {
        notes.push(Skip {
            at: name.to_owned(),
            reason: format!("the folder's {} were not imported", lost.join(" and ")),
        });
    }
}

/// A v5 environment and its sub-environments, each flattened onto `inherited`
/// the way Insomnia resolves a selected sub-environment.
fn flatten_v5_environment(node: &Value, inherited: &[Kv], out: &mut Vec<Environment>) {
    let name = node
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Environment")
        .to_owned();
    let mut vars = inherited.to_vec();
    merge_rows(&mut vars, data_rows(node));
    out.push(Environment {
        name,
        vars: vars.clone(),
    });
    if let Some(subs) = node.get("subEnvironments").and_then(Value::as_array) {
        for sub in subs {
            flatten_v5_environment(sub, &vars, out);
        }
    }
}

/// The rows an environment defines: `kvPairData` when the export carries it
/// (it holds the enabled flags), otherwise the plain `data` map.
fn data_rows(environment: &Value) -> Vec<Kv> {
    if let Some(pairs) = environment.get("kvPairData").and_then(Value::as_array) {
        if !pairs.is_empty() {
            return pairs
                .iter()
                .filter_map(|pair| {
                    let key = pair.get("name").and_then(Value::as_str)?;
                    let value = match pair.get("value") {
                        Some(Value::String(text)) => text.clone(),
                        Some(other) => scalar(other),
                        None => String::new(),
                    };
                    let mut kv = Kv::new(key, value);
                    kv.enabled = pair.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                    Some(kv)
                })
                .collect();
        }
    }
    let Some(data) = environment.get("data").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for (key, value) in data {
        flatten_value(key, value, &mut rows);
    }
    // `confidentialKeys` names the variables Insomnia marks confidential.
    if let Some(confidential) = environment
        .get("confidentialKeys")
        .and_then(Value::as_array)
    {
        for name in confidential.iter().filter_map(Value::as_str) {
            if let Some(row) = rows.iter_mut().find(|row| row.key == name) {
                row.secret = true;
            }
        }
    }
    rows
}

/// A nested environment value becomes `parent.child` rows, which is how the
/// `{{ _.parent.child }}` references in the export resolve here.
fn flatten_value(key: &str, value: &Value, rows: &mut Vec<Kv>) {
    match value {
        Value::Object(map) => {
            for (child, inner) in map {
                flatten_value(&format!("{key}.{child}"), inner, rows);
            }
        }
        other => rows.push(Kv::new(key, scalar(other))),
    }
}

/// Insomnia stores typed scalars; render them the way they read in the file.
fn scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Add `own` on top of `into`, replacing rows the own set names.
fn merge_rows(into: &mut Vec<Kv>, own: Vec<Kv>) {
    for kv in own {
        match into.iter_mut().find(|row| row.key == kv.key) {
            Some(existing) => *existing = kv,
            None => into.push(kv),
        }
    }
}

/// The rows an environment has after inheriting from its parent environment,
/// the parent's values first and the child's own on top.
fn inherited_rows(id: &str, environments: &[&Value]) -> Vec<Kv> {
    let by_id: HashMap<&str, &&Value> = environments
        .iter()
        .map(|environment| {
            (
                environment.get("_id").and_then(Value::as_str).unwrap_or(""),
                environment,
            )
        })
        .collect();
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut current = Some(id);
    while let Some(step) = current {
        if !seen.insert(step) {
            break; // a parentId cycle stops the walk
        }
        let Some(environment) = by_id.get(step) else {
            break; // the parent is the workspace, or missing: no inheritance
        };
        chain.push(*environment);
        current = environment.get("parentId").and_then(Value::as_str);
    }
    chain.reverse(); // root environment first
    let mut rows = Vec::new();
    for environment in chain {
        merge_rows(&mut rows, data_rows(environment));
    }
    rows
}

/// One request resource (v4 or v5 spell the fields the same) as a saved
/// request, plus the notes its unrepresentable parts earned.
fn request_of(name: &str, object: &Value) -> Result<(SavedRequest, Vec<Skip>), String> {
    let mut notes = Vec::new();

    let method = object
        .get("method")
        .and_then(Value::as_str)
        .and_then(Method::parse)
        .ok_or_else(|| {
            object
                .get("method")
                .and_then(Value::as_str)
                .map(|found| format!("unsupported method `{found}`"))
                .unwrap_or_else(|| "no HTTP method".to_owned())
        })?;
    let raw_url = object
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if raw_url.is_empty() {
        return Err("no URL".to_owned());
    }

    let url = template(&raw_url);
    let path_parameters: Vec<(String, String)> = object
        .get("pathParameters")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    Some((
                        row.get("name").and_then(Value::as_str)?.to_owned(),
                        template(&scalar(row.get("value")?)),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let url = substitute_path_params(&url, &path_parameters);

    let mut params: Vec<Kv> = object
        .get("parameters")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let key = row.get("name").and_then(Value::as_str)?;
                    if key.is_empty() {
                        return None;
                    }
                    let mut kv = Kv::new(
                        key,
                        template(&scalar(row.get("value").unwrap_or(&Value::Null))),
                    );
                    kv.enabled = !row
                        .get("disabled")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    Some(kv)
                })
                .collect()
        })
        .unwrap_or_default();
    let url = fold_url_query(&url, &mut params);

    let (auth, auth_note) = auth_of(object.get("authentication"));
    if let Some(reason) = auth_note {
        notes.push(Skip {
            at: name.to_owned(),
            reason,
        });
    }

    let mut request = RequestDef::new(method, url);
    request.name = name.to_owned();
    request.headers = headers_of(object.get("headers"));
    request.params = params;
    request.body = body_of(object.get("body"));
    request.auth = auth;
    request.follow_redirects = redirects_of(object);

    Ok((
        SavedRequest {
            id: new_id(),
            name: name.to_owned(),
            request,
        },
        notes,
    ))
}

/// Insomnia keeps query in `parameters` and may repeat it in the URL; a
/// `Cookie` header would race the live jar the same way a Postman one does.
fn headers_of(headers: Option<&Value>) -> Vec<Kv> {
    headers
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let key = row.get("name").and_then(Value::as_str)?;
                    let value = row.get("value").and_then(Value::as_str).unwrap_or("");
                    if key.is_empty() && value.is_empty() {
                        return None;
                    }
                    if key.eq_ignore_ascii_case("cookie") {
                        return None;
                    }
                    let mut kv = Kv::new(template(key), template(value));
                    kv.enabled = !row
                        .get("disabled")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    Some(kv)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The body as it would go on the wire: the mime type and bytes come from the
/// file, except that Insomnia uses `application/graphql` as an editor marker
/// and sends the JSON envelope underneath it as `application/json`.
fn body_of(body: Option<&Value>) -> Body {
    let Some(body) = body else {
        return Body::None;
    };
    let mime = body
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let base = mime.split(';').next().unwrap_or("").to_ascii_lowercase();

    if base == "application/octet-stream" {
        return match body.get("fileName").and_then(Value::as_str) {
            Some(path) => Body::Binary {
                path: path.to_owned(),
            },
            None => Body::None,
        };
    }
    if base == "application/x-www-form-urlencoded" {
        return Body::Form(form_rows(body));
    }
    if base == "multipart/form-data" {
        return Body::Multipart(multipart_parts(body));
    }

    let text = body.get("text").and_then(Value::as_str).unwrap_or("");
    if !text.is_empty() {
        let mime = if base == "application/graphql" && text.trim_start().starts_with('{') {
            "application/json"
        } else if mime.is_empty() {
            "text/plain"
        } else {
            mime
        };
        return Body::Raw {
            mime: mime.to_owned(),
            text: template(text),
        };
    }
    Body::None
}

fn form_rows(body: &Value) -> Vec<Kv> {
    body.get("params")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let key = row.get("name").and_then(Value::as_str)?;
                    let mut kv = Kv::new(
                        key,
                        template(&scalar(row.get("value").unwrap_or(&Value::Null))),
                    );
                    kv.enabled = !row
                        .get("disabled")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    Some(kv)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn multipart_parts(body: &Value) -> Vec<FormPart> {
    body.get("params")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let name = row.get("name").and_then(Value::as_str)?;
                    Some(FormPart {
                        name: name.to_owned(),
                        value: scalar(row.get("value").unwrap_or(&Value::Null)),
                        file: row
                            .get("fileName")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        mime: row
                            .get("contentType")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        enabled: !row
                            .get("disabled")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The authentication block. `basic` and `bearer` are the shapes Insomnia's own
/// exports and Yaak's importer agree on; anything else arrives without its
/// credentials and says so, rather than sending an unauthenticated request
/// without a word.
fn auth_of(auth: Option<&Value>) -> (Auth, Option<String>) {
    let Some(auth) = auth else {
        return (Auth::None, None);
    };
    if auth.get("disabled").and_then(Value::as_bool) == Some(true) {
        return (Auth::None, None);
    }
    let read = |field: &str| -> String {
        match auth.get(field) {
            Some(Value::String(text)) => template(text),
            Some(other) => scalar(other),
            None => String::new(),
        }
    };
    match auth.get("type").and_then(Value::as_str).unwrap_or("") {
        "" | "none" => (Auth::None, None),
        "basic" => (
            Auth::Basic {
                username: read("username"),
                password: read("password"),
            },
            None,
        ),
        "bearer" => (
            Auth::Bearer {
                token: read("token"),
            },
            None,
        ),
        "digest" => (
            Auth::Digest {
                username: read("username"),
                password: read("password"),
            },
            None,
        ),
        "apikey" => {
            let location = if read("placement").eq_ignore_ascii_case("query") {
                crate::model::ApiKeyLocation::Query
            } else {
                crate::model::ApiKeyLocation::Header
            };
            (
                Auth::ApiKey {
                    name: read("key"),
                    value: read("value"),
                    location,
                },
                None,
            )
        }
        other => (
            Auth::None,
            Some(format!("the `{other}` authentication was not imported")),
        ),
    }
}

/// `settingFollowRedirects` (v4) and `settings.followRedirects` (v5) are a
/// bool or the string `global`; `global` means "use the app default", which is
/// no override at all.
fn redirects_of(object: &Value) -> Option<bool> {
    let raw = object
        .get("settingFollowRedirects")
        .or_else(|| object.pointer("/settings/followRedirects"))?;
    match raw {
        Value::Bool(value) => Some(*value),
        Value::String(value) if value == "global" => None,
        Value::String(value) => value.parse().ok(),
        _ => None,
    }
}

/// Insomnia writes `{{ _.name }}` and `{{ _['name'] }}`; this engine resolves
/// `{{name}}`. Everything else — dynamic tags, filters, other engines' syntax —
/// is left verbatim: converting it would mean guessing at meaning.
fn template(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let Some(end) = rest[start + 2..].find("}}") else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..start]);
        let inner = &rest[start + 2..start + 2 + end];
        out.push_str("{{");
        out.push_str(strip_reference(inner));
        out.push_str("}}");
        rest = &rest[start + 2 + end + 2..];
    }
    out.push_str(rest);
    out
}

/// The variable name inside a `{{ … }}` token: `_.name` or `_['name']` is an
/// Insomnia environment reference; anything else is already spelled the way
/// this engine reads it.
fn strip_reference(inner: &str) -> &str {
    let trimmed = inner.trim();
    if let Some(name) = trimmed.strip_prefix("_.") {
        return name.trim();
    }
    if trimmed.starts_with("_['") || trimmed.starts_with("_[\"") {
        let quote = &trimmed[2..3];
        if let Some(end) = trimmed[3..].find(quote) {
            return trimmed[3..3 + end].trim();
        }
    }
    trimmed
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape Insomnia writes when a user exports a collection as JSON
    /// (v4), trimmed to one folder, one request, and its environments.
    const V4: &str = r#"{
      "_type": "export",
      "__export_format": 4,
      "resources": [
        {
          "_id": "req_1",
          "parentId": "fld_1",
          "url": "{{ _.BASE_URL }}/foo/:id",
          "name": "New Request",
          "method": "GET",
          "parameters": [
            { "name": "query", "value": "qqq", "disabled": false }
          ],
          "headers": [
            { "name": "Content-Type", "value": "application/json" },
            { "name": "Cookie", "value": "stale=pair" }
          ],
          "pathParameters": [{ "name": "id", "value": "iii" }],
          "authentication": { "type": "basic", "username": "user", "password": "pass" },
          "settingFollowRedirects": "global",
          "_type": "request"
        },
        {
          "_id": "fld_1",
          "parentId": "wrk_1",
          "name": "Top Level",
          "environment": {},
          "_type": "request_group"
        },
        {
          "_id": "wrk_1",
          "parentId": null,
          "name": "Dummy",
          "_type": "workspace"
        },
        {
          "_id": "env_base",
          "parentId": "wrk_1",
          "name": "Base Environment",
          "data": { "BASE_VAR": "hello" },
          "_type": "environment"
        },
        {
          "_id": "env_prod",
          "parentId": "env_base",
          "name": "Production",
          "data": { "BASE_URL": "https://api.yaak.app" },
          "_type": "environment"
        },
        {
          "_id": "jar_1",
          "parentId": "wrk_1",
          "name": "Default Jar",
          "_type": "cookie_jar"
        },
        {
          "_id": "grpc_1",
          "parentId": "wrk_1",
          "name": "Say Hello",
          "_type": "grpc_request"
        }
      ]
    }"#;

    /// The shape Insomnia writes today (v5), as YAML, trimmed the same way.
    const V5: &str = r#"
type: collection.insomnia.rest/5.0
name: Dummy
meta:
  id: wrk_1
environments:
  name: Base Environment
  data:
    BASE_VAR: hello
  confidentialKeys:
    - BASE_VAR
  subEnvironments:
    - name: Production
      data:
        BASE_URL: https://api.yaak.app
collection:
  - name: Top Level
    meta:
      id: fld_1
    headers:
      - name: foo
        value: bar
    environment:
      folder_var: testing
    children:
      - name: New Request
        meta:
          id: req_1
        method: GET
        url: "{{ _.BASE_URL }}/foo/:id"
        authentication:
          type: bearer
          token: "{{ _.token }}"
        settings:
          followRedirects: false
"#;

    #[test]
    fn a_v4_export_becomes_a_collection_with_its_environments() {
        let import = parse(V4, "export.json").unwrap();
        assert_eq!(import.collections.len(), 1);
        let collection = &import.collections[0];
        assert_eq!(collection.name, "Dummy");

        let CollectionItem::Folder(folder) = &collection.items[0] else {
            panic!("expected the folder");
        };
        assert_eq!(folder.name, "Top Level");
        let CollectionItem::Request(saved) = &folder.items[0] else {
            panic!("expected the request");
        };
        let request = &saved.request;
        assert_eq!(request.method, Method::Get);
        assert_eq!(
            request.url, "{{BASE_URL}}/foo/iii",
            "the reference resolves and the path parameter is in the URL"
        );
        assert_eq!(
            request.params,
            vec![Kv::new("query", "qqq")],
            "query rides in params, not twice in the URL"
        );
        assert!(
            request
                .headers
                .iter()
                .any(|header| header.key == "Content-Type"),
            "headers land"
        );
        assert!(
            !request
                .headers
                .iter()
                .any(|header| header.key.eq_ignore_ascii_case("cookie")),
            "a Cookie header would race the live jar"
        );
        assert!(matches!(request.auth, Auth::Basic { ref username, .. } if username == "user"));
        assert_eq!(request.follow_redirects, None, "`global` means no override");
    }

    #[test]
    fn a_v4_sub_environment_inherits_its_parent() {
        let import = parse(V4, "export.json").unwrap();
        let names: Vec<&str> = import
            .environments
            .iter()
            .map(|environment| environment.name.as_str())
            .collect();
        assert_eq!(names, ["Base Environment", "Production"]);

        let base = &import.environments[0];
        assert_eq!(base.vars, vec![Kv::new("BASE_VAR", "hello")]);

        let production = &import.environments[1];
        assert_eq!(
            production
                .vars
                .iter()
                .map(|kv| kv.key.as_str())
                .collect::<Vec<_>>(),
            ["BASE_VAR", "BASE_URL"],
            "the child carries the parent's rows under its own"
        );
    }

    #[test]
    fn a_v4_cookie_jar_is_furniture_and_a_grpc_request_is_named() {
        let import = parse(V4, "export.json").unwrap();
        assert_eq!(import.skipped.len(), 1);
        assert_eq!(import.skipped[0].at, "Say Hello");
        assert_eq!(import.skipped[0].reason, "gRPC requests are not supported");
    }

    #[test]
    fn a_v5_tree_becomes_a_collection_and_its_base_environment() {
        let import = parse(V5, "export.yaml").unwrap();
        assert_eq!(import.collections.len(), 1);
        assert_eq!(import.collections[0].name, "Dummy");

        let CollectionItem::Folder(folder) = &import.collections[0].items[0] else {
            panic!("expected the folder");
        };
        assert_eq!(
            folder.name, "Top Level",
            "a folder is a folder by its meta id when children are absent"
        );
        let CollectionItem::Request(saved) = &folder.items[0] else {
            panic!("expected the request");
        };
        assert_eq!(
            saved.request.follow_redirects,
            Some(false),
            "v5 spells followRedirects under settings"
        );
        assert!(matches!(saved.request.auth, Auth::Bearer { ref token } if token == "{{token}}"));

        assert!(
            import.notes.iter().any(|note| note.at == "Top Level"),
            "a folder that carried headers or variables says so: {:?}",
            import.notes
        );
    }

    #[test]
    fn a_v5_environment_marks_its_confidential_rows_and_flattens_sub_environments() {
        let import = parse(V5, "export.yaml").unwrap();
        let names: Vec<&str> = import
            .environments
            .iter()
            .map(|environment| environment.name.as_str())
            .collect();
        assert_eq!(names, ["Base Environment", "Production"]);

        let base = &import.environments[0];
        assert!(
            base.vars[0].secret,
            "confidentialKeys marks the secret flag"
        );

        let production = &import.environments[1];
        assert_eq!(
            production
                .vars
                .iter()
                .map(|kv| kv.key.as_str())
                .collect::<Vec<_>>(),
            ["BASE_VAR", "BASE_URL"],
            "a sub-environment inherits the base's rows"
        );
    }

    #[test]
    fn an_environment_only_file_lands_its_environments() {
        let text = "type: environment.insomnia.rest/5.0\nname: Global\n\
                    data:\n  host: https://example.com\n";
        let import = parse(text, "env.yaml").unwrap();
        assert!(import.collections.is_empty());
        assert_eq!(import.environments.len(), 1);
        assert_eq!(import.environments[0].name, "Global");
        assert_eq!(
            import.environments[0].vars,
            vec![Kv::new("host", "https://example.com")]
        );
    }

    #[test]
    fn a_file_that_is_neither_format_is_refused() {
        let error = parse(r#"{"hello": "world"}"#, "x.json").unwrap_err();
        assert!(error.to_string().contains("neither"), "{error}");
    }

    #[test]
    fn an_unsupported_authentication_is_named_not_silent() {
        let text = r#"{
          "_type": "export",
          "resources": [
            { "_id": "wrk_1", "parentId": null, "name": "W", "_type": "workspace" },
            { "_id": "req_1", "parentId": "wrk_1", "name": "R", "method": "GET",
              "url": "https://x.test", "_type": "request",
              "authentication": { "type": "oauth2", "accessTokenUrl": "https://x.test/token" } }
          ]
        }"#;
        let import = parse(text, "x.json").unwrap();
        let CollectionItem::Request(saved) = &import.collections[0].items[0] else {
            panic!("expected the request");
        };
        assert!(matches!(saved.request.auth, Auth::None));
        let note = import
            .notes
            .iter()
            .find(|note| note.at == "R")
            .expect("the oauth2 note");
        assert!(note.reason.contains("oauth2"), "{}", note.reason);
    }

    #[test]
    fn a_request_without_a_workspace_still_lands() {
        let text = r#"{
          "_type": "export",
          "resources": [
            { "_id": "req_1", "parentId": "gone", "name": "R", "method": "GET",
              "url": "https://x.test", "_type": "request" }
          ]
        }"#;
        let import = parse(text, "trimmed.json").unwrap();
        assert_eq!(import.collections.len(), 1);
        assert_eq!(import.collections[0].name, "trimmed.json");
        assert_eq!(import.collections[0].items.len(), 1);
    }

    #[test]
    fn an_export_with_nothing_to_import_says_so() {
        let text = r#"{
          "_type": "export",
          "resources": [
            { "_id": "jar_1", "parentId": null, "name": "Jar", "_type": "cookie_jar" }
          ]
        }"#;
        let import = parse(text, "x.json").unwrap();
        assert!(import.collections.is_empty());
        assert_eq!(
            import.skipped[0].reason,
            "no requests or environments in this export"
        );
    }
}
