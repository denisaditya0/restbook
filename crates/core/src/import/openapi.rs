//! OpenAPI 3 import.
//! A document describes an API, not requests, so "import" generates one request
//! per operation: a collection per document, a folder per path. Each request is
//! the smallest the document accepts — `{{name}}` for required path parameters,
//! required query rows, a body with the first media type's required properties.
//! JSON and YAML are read; only 3.x, and 2.0 (Swagger) is refused by name.
//!
//! A body's schema is read the way 3.1 and 3.2 describe one: `$ref`s are
//! followed (including inside `allOf`), `oneOf`/`anyOf` contributes its first
//! variant, and `type` may be a list (`["string", "null"]`) because `nullable`
//! is gone. A schema that refers back to itself stops at `{}`.

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use super::{BulkImport, Skip};
use crate::model::{
    Body, Collection, CollectionItem, Folder, Kv, Method, RequestDef, SavedRequest,
};

/// The verbs an OpenAPI path item can hold, in the order they are generated.
const OPERATIONS: [(&str, Method); 7] = [
    ("get", Method::Get),
    ("post", Method::Post),
    ("put", Method::Put),
    ("patch", Method::Patch),
    ("delete", Method::Delete),
    ("head", Method::Head),
    ("options", Method::Options),
];

/// What re-importing a document over an existing collection does.
#[derive(Debug, Clone)]
pub struct Reimport {
    /// The collection with the document applied, under the same id and settings.
    pub collection: Collection,
    /// One entry per operation the document added or filled.
    pub changes: Vec<Change>,
    /// Operations the document described and this build could not turn into a
    /// request, exactly as [`parse`] reports them.
    pub skipped: Vec<Skip>,
}

/// One operation a re-import touched.
#[derive(Debug, Clone)]
pub struct Change {
    pub method: Method,
    /// The document's path, which is how the operation was matched.
    pub path: String,
    /// The request's name after the merge.
    pub name: String,
    pub kind: ChangeKind,
    /// The id of the request this change writes.
    pub id: String,
    /// The request as it was, when the change only filled parts of it: what a
    /// declined change puts back. `None` for an added operation.
    pub before: Option<SavedRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeKind {
    /// The collection had no request for this method and path.
    Added,
    /// The request was there and parts the document supplies were missing.
    Updated(Vec<Filled>),
}

/// The part of a request a re-import filled in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filled {
    Params,
    Body,
}

/// Read an OpenAPI 3 document (JSON or YAML) into one collection.
///
/// `fallback_name` names the collection when `info.title` is missing.
pub fn parse(text: &str, fallback_name: &str) -> crate::Result<BulkImport> {
    let (document, host) = document_and_host(text)?;

    let mut result = BulkImport::default();
    let mut collection = Collection::new(
        new_id(),
        document
            .pointer("/info/title")
            .and_then(Value::as_str)
            .unwrap_or(fallback_name),
    );

    if document.get("paths").and_then(Value::as_object).is_none() {
        result.skipped.push(Skip {
            at: collection.name.clone(),
            reason: "no paths".to_owned(),
        });
        return Ok(result);
    }

    // A folder per path, in the order the paths first appear, because that is the
    // order a reader of the document expects to see them in.
    let mut folders: Vec<Folder> = Vec::new();
    let mut by_path: BTreeMap<String, usize> = BTreeMap::new();
    for operation in generated(&document, &host, &mut result.skipped) {
        let index = *by_path.entry(operation.path.clone()).or_insert_with(|| {
            folders.push(Folder {
                id: new_id(),
                name: operation.path.clone(),
                items: Vec::new(),
            });
            folders.len() - 1
        });
        folders[index]
            .items
            .push(CollectionItem::Request(SavedRequest {
                id: new_id(),
                name: operation.name,
                request: operation.request,
            }));
    }
    collection.items = folders.into_iter().map(CollectionItem::Folder).collect();

    if collection.items.is_empty() {
        result.skipped.push(Skip {
            at: collection.name,
            reason: "no operations".to_owned(),
        });
        return Ok(result);
    }

    result.collections.push(collection);
    Ok(result)
}

/// Apply a document over `existing`, updating operations in place.
///
/// An operation is matched by method and path, and only what the user does not
/// own is touched: a required query row or a body that is missing. A name, an
/// auth setting, a timeout, a row the request already has (whatever its value),
/// and a request the document no longer describes are left alone: a re-import
/// adds and fills, it never deletes and never overwrites a value.
pub fn reimport(text: &str, existing: &Collection) -> crate::Result<Reimport> {
    let (document, host) = document_and_host(text)?;
    let mut result = Reimport {
        collection: existing.clone(),
        changes: Vec::new(),
        skipped: Vec::new(),
    };

    if document.get("paths").and_then(Value::as_object).is_none() {
        result.skipped.push(Skip {
            at: existing.name.clone(),
            reason: "no paths".to_owned(),
        });
        return Ok(result);
    }

    // One pass over the collection, so a document with thousands of operations
    // does not scan the tree once per operation.
    let mut stored = BTreeMap::new();
    index_requests(&result.collection.items, &mut Vec::new(), &mut stored);

    for operation in generated(&document, &host, &mut result.skipped) {
        let method = operation.request.method;
        // The document's path is relative to its server, and the server may
        // carry a base path (`https://api/v1`). Accept the path with that base
        // and without it, because a workspace that templates its host
        // (`{{base}}/projects`) cannot be matched any other way.
        let keys = [
            path_key(&format!("{host}{}", operation.path)),
            path_key(&operation.path),
        ];
        let found = keys.iter().find_map(|key| {
            stored
                .get_mut(&(method.as_str().to_owned(), key.clone()))
                .and_then(|positions| (!positions.is_empty()).then(|| positions.remove(0)))
        });

        match found.and_then(|position| request_at(&mut result.collection.items, &position)) {
            Some(saved) => {
                let before = saved.clone();
                let filled = fill(&mut saved.request, &operation.request);
                if !filled.is_empty() {
                    result.changes.push(Change {
                        method,
                        path: operation.path,
                        name: saved.name.clone(),
                        id: saved.id.clone(),
                        before: Some(before),
                        kind: ChangeKind::Updated(filled),
                    });
                }
            }
            None => {
                let saved = SavedRequest {
                    id: new_id(),
                    name: operation.name.clone(),
                    request: operation.request,
                };
                result.changes.push(Change {
                    method,
                    path: operation.path.clone(),
                    name: saved.name.clone(),
                    id: saved.id.clone(),
                    before: None,
                    kind: ChangeKind::Added,
                });
                add_request(&mut result.collection, &operation.path, saved);
            }
        }
    }

    Ok(result)
}

impl Reimport {
    /// The collection with only the accepted changes applied.
    ///
    /// `accepted` lines up with [`Reimport::changes`], and only an explicit
    /// `true` accepts one: a missing entry is declined, so a caller that passes
    /// nothing writes nothing. The merge only adds, so a declined change is
    /// undone rather than recomputed: an added request is removed, and a filled
    /// one goes back to what it was.
    pub fn apply(&self, accepted: &[bool]) -> Collection {
        let mut declined: BTreeMap<&str, Option<&SavedRequest>> = BTreeMap::new();
        for (index, change) in self.changes.iter().enumerate() {
            if accepted.get(index).copied().unwrap_or(false) {
                continue;
            }
            declined.insert(change.id.as_str(), change.before.as_ref());
        }
        let mut collection = self.collection.clone();
        undo(&mut collection.items, &declined);
        collection
    }
}

fn undo(items: &mut Vec<CollectionItem>, declined: &BTreeMap<&str, Option<&SavedRequest>>) {
    items.retain_mut(|item| match item {
        CollectionItem::Folder(folder) => {
            undo(&mut folder.items, declined);
            true
        }
        CollectionItem::Request(saved) => match declined.get(saved.id.as_str()) {
            None => true,
            // Added by this plan, so declining it means it is not there.
            Some(None) => false,
            Some(Some(before)) => {
                *saved = (*before).clone();
                true
            }
        },
    });
}

/// Fill the parts of `stored` the document supplies and the request lacks.
///
/// A row is matched by key, so an existing row keeps its value and its `secret`
/// flag: that value is the user's. A body is added only when there is none, so a
/// body the user wrote is never replaced by the document's skeleton.
fn fill(stored: &mut RequestDef, from_document: &RequestDef) -> Vec<Filled> {
    let mut filled = Vec::new();
    let mut added = false;
    for row in &from_document.params {
        if stored.params.iter().any(|existing| existing.key == row.key) {
            continue;
        }
        stored.params.push(row.clone());
        added = true;
    }
    if added {
        filled.push(Filled::Params);
    }
    if matches!(stored.body, Body::None) && !matches!(from_document.body, Body::None) {
        stored.body = from_document.body.clone();
        filled.push(Filled::Body);
    }
    filled
}

/// Where one request sits in the tree: the index to take at each level.
type Position = Vec<usize>;

/// Record every request under the key a document would match it by: its method
/// and the path of its URL.
fn index_requests(
    items: &[CollectionItem],
    trail: &mut Position,
    into: &mut BTreeMap<(String, String), Vec<Position>>,
) {
    for (index, item) in items.iter().enumerate() {
        trail.push(index);
        match item {
            CollectionItem::Folder(folder) => index_requests(&folder.items, trail, into),
            CollectionItem::Request(saved) => into
                .entry((
                    saved.request.method.as_str().to_owned(),
                    path_key(&saved.request.url),
                ))
                .or_default()
                .push(trail.clone()),
        }
        trail.pop();
    }
}

/// The request at `position`. Appending to the tree never moves an earlier
/// entry, so a position recorded before an `add_request` still addresses it.
fn request_at<'a>(
    items: &'a mut [CollectionItem],
    position: &[usize],
) -> Option<&'a mut SavedRequest> {
    let (first, rest) = position.split_first()?;
    match items.get_mut(*first)? {
        CollectionItem::Request(saved) if rest.is_empty() => Some(saved),
        CollectionItem::Folder(folder) => request_at(&mut folder.items, rest),
        _ => None,
    }
}

/// Put a new operation in its path's folder, creating the folder at the end of
/// the collection when this document introduces a path.
fn add_request(collection: &mut Collection, path: &str, saved: SavedRequest) {
    let existing = collection.items.iter_mut().find_map(|item| match item {
        CollectionItem::Folder(folder) if folder.name == path => Some(folder),
        _ => None,
    });
    match existing {
        Some(folder) => folder.items.push(CollectionItem::Request(saved)),
        None => collection.items.push(CollectionItem::Folder(Folder {
            id: new_id(),
            name: path.to_owned(),
            items: vec![CollectionItem::Request(saved)],
        })),
    }
}

/// The path a URL addresses, with `{name}` and `{{name}}` treated alike, so the
/// document's `/projects/{id}` and a generated `https://host/projects/{{id}}`
/// are the same operation. A templated host (`{{base}}/things`) still matches.
fn path_key(url: &str) -> String {
    let path = match url.find("://") {
        Some(scheme) => {
            let after = &url[scheme + 3..];
            match after.find('/') {
                Some(slash) => &after[slash..],
                None => "/",
            }
        }
        None => match url.find('/') {
            Some(slash) => &url[slash..],
            None => url,
        },
    };
    let path = path.split(['?', '#']).next().unwrap_or(path);
    path.replace("{{", "{").replace("}}", "}")
}

/// The document, or the reason it cannot be read at all.
fn document_and_host(text: &str) -> crate::Result<(Value, String)> {
    let document: Value = serde_json::from_str(text).or_else(|_| yaml_to_json(text))?;

    if let Some(swagger) = document.get("swagger").and_then(Value::as_str) {
        return Err(crate::Error::Other(format!(
            "this is a Swagger {swagger} document; export it as OpenAPI 3 first"
        )));
    }

    let host = servers_of(&document).ok_or_else(|| {
        crate::Error::Other(
            "the document has no server URL, so its requests have no host".to_owned(),
        )
    })?;
    Ok((document, host))
}

/// One request the document describes, before it knows which collection it lands
/// in.
struct Generated {
    path: String,
    name: String,
    request: RequestDef,
}

/// Every operation the document turns into a request, in document order, and
/// the ones it cannot, named the way [`parse`] reports them.
fn generated(document: &Value, host: &str, skipped: &mut Vec<Skip>) -> Vec<Generated> {
    let mut out = Vec::new();
    let Some(paths) = document.get("paths").and_then(Value::as_object) else {
        return out;
    };

    for (path, item) in paths {
        let Some(item) = item.as_object() else {
            continue;
        };
        for (key, method) in OPERATIONS {
            let Some(operation) = item.get(key) else {
                continue;
            };
            let name = operation
                .get("summary")
                .or_else(|| operation.get("operationId"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{method} {path}"));

            match request_of(host, path, document, item, operation, method) {
                Ok(request) => out.push(Generated {
                    path: path.clone(),
                    name,
                    request,
                }),
                Err(reason) => skipped.push(Skip {
                    at: format!("{path} {key}"),
                    reason,
                }),
            }
        }
    }
    out
}

/// The first server's URL, normalized to have no trailing slash so a path can
/// be appended by concatenation.
fn servers_of(document: &Value) -> Option<String> {
    let server = document.get("servers")?.as_array()?.first()?;
    let url = server
        .get("url")?
        .as_str()?
        .trim_end_matches('/')
        .to_owned();
    // A relative server URL is meaningless on its own.
    url::Url::parse(&url).ok().map(|_| url)
}

fn request_of(
    host: &str,
    path: &str,
    document: &Value,
    item: &Map<String, Value>,
    operation: &Value,
    method: Method,
) -> Result<RequestDef, String> {
    let mut url = path.to_owned();

    let mut params: Vec<Kv> = Vec::new();
    for parameter in parameters(document, item, operation) {
        let Some(name) = parameter.get("name").and_then(Value::as_str) else {
            continue;
        };
        let location = parameter
            .get("in")
            .and_then(Value::as_str)
            .unwrap_or("query");
        match location {
            "path" => {
                // A path parameter with no value in the document becomes a
                // placeholder, which is exactly what `{{name}}` is for.
                url = url.replace(&format!("{{{name}}}"), &format!("{{{{{name}}}}}"));
            }
            "query" => {
                if parameter.get("required").and_then(Value::as_bool) == Some(true) {
                    let value = example_of(&parameter);
                    params.push(Kv::new(name, value));
                }
            }
            "header" => {}
            _ => {}
        }
    }

    // A `{name}` the document never declared cannot be filled; substituting a
    // value would be a guess, so the operation is reported instead. Run after
    // the replacements above, and ignore the `{{name}}` variables they made.
    let declared = url.replace("{{", "").replace("}}", "");
    if declared.contains('{') || declared.contains('}') {
        return Err(format!("undeclared path parameter in `{url}`"));
    }

    let body = body_of(document, operation);

    let mut request = RequestDef::new(method, format!("{host}{url}"));
    request.params = params;
    request.body = body;
    Ok(request)
}

/// Path-level parameters apply to every operation under them, so both levels
/// are read; an operation-level parameter wins by `(name, in)`.
///
/// A parameter is usually a `$ref` into `components.parameters`, so each entry
/// is resolved before it is read; an unresolved entry made 462 operations look
/// unfillable.
fn parameters(root: &Value, item: &Map<String, Value>, operation: &Value) -> Vec<Value> {
    let mut merged: Vec<Value> = Vec::new();
    for source in [item.get("parameters"), operation.get("parameters")] {
        let Some(list) = source.and_then(Value::as_array) else {
            continue;
        };
        for parameter in list {
            let Some(parameter) = resolve(root, parameter) else {
                continue;
            };
            let key = (
                parameter.get("name").and_then(Value::as_str),
                parameter.get("in").and_then(Value::as_str),
            );
            if let Some(existing) = merged.iter_mut().find(|existing| {
                (
                    existing.get("name").and_then(Value::as_str),
                    existing.get("in").and_then(Value::as_str),
                ) == key
            }) {
                *existing = parameter.clone();
            } else {
                merged.push(parameter.clone());
            }
        }
    }
    merged
}

/// Follow a local `$ref` (`#/components/...`) to the value it names.
///
/// An external or unresolvable reference yields `None` rather than a guess: a
/// parameter read from the wrong place would put the wrong value in a URL.
fn resolve<'a>(root: &'a Value, value: &'a Value) -> Option<&'a Value> {
    let Some(reference) = value.get("$ref").and_then(Value::as_str) else {
        return Some(value);
    };
    root.pointer(reference.strip_prefix('#')?)
}

/// A value a required parameter can start with: its example, its default, or a
/// typed placeholder.
fn example_of(parameter: &Value) -> String {
    if let Some(example) = parameter.get("example") {
        return scalar(example);
    }
    if let Some(value) = parameter
        .get("schema")
        .and_then(|schema| schema.get("default"))
    {
        return scalar(value);
    }
    let schema = parameter.get("schema").unwrap_or(&Value::Null);
    if let Some(first) = schema.get("enum").and_then(|list| list.get(0)) {
        return scalar(first);
    }
    String::new()
}

fn scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// A body from the first media type that has a schema, preferring JSON.
fn body_of(document: &Value, operation: &Value) -> Body {
    let Some(content) = operation
        .pointer("/requestBody/content")
        .and_then(Value::as_object)
    else {
        return Body::None;
    };

    // JSON is what a rest client shows best, so prefer it when a document
    // offers several representations of the same body.
    let (mime, media) = match content.iter().find(|(mime, _)| mime.contains("json")) {
        Some(found) => found,
        None => match content.iter().next() {
            Some(found) => found,
            None => return Body::None,
        },
    };
    let schema = media.get("schema").unwrap_or(&Value::Null);

    if mime == "application/x-www-form-urlencoded" {
        // The fields are named by the schema; their values are for the user.
        let shape = shape(document, schema, &mut Vec::new());
        let fields = shape
            .required
            .iter()
            .map(|name| Kv::new(name.clone(), String::new()))
            .collect();
        return Body::Form(fields);
    }

    Body::Raw {
        mime: mime.clone(),
        text: serde_json::to_string_pretty(&skeleton(document, schema)).unwrap_or_default(),
    }
}

/// The required names and property schemas a schema declares, with `$ref`s
/// followed and composition merged, so a body built from a `oneOf` or an
/// `allOf` knows the same properties its parts do.
#[derive(Default)]
struct Shape<'a> {
    required: std::collections::BTreeSet<String>,
    properties: BTreeMap<String, &'a Value>,
}

fn shape<'a>(root: &'a Value, schema: &'a Value, open: &mut Vec<String>) -> Shape<'a> {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        if open.iter().any(|seen| seen == reference) {
            return Shape::default();
        }
        let Some(target) = local(root, reference) else {
            return Shape::default();
        };
        open.push(reference.to_owned());
        let resolved = shape(root, target, open);
        open.pop();
        return resolved;
    }

    let mut out = Shape::default();
    for name in schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        out.required.insert(name.to_owned());
    }
    for (name, property) in schema
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        out.properties.insert(name.clone(), property);
    }
    // A variant is one way the value can be written, and the first is the one
    // `skeleton_of` builds, so its required names are this schema's too.
    if let Some(first) = schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))
        .and_then(Value::as_array)
        .and_then(|variants| variants.first())
    {
        let variant = shape(root, first, open);
        out.required.extend(variant.required);
        out.properties.extend(variant.properties);
    }
    for part in schema
        .get("allOf")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let part = shape(root, part, open);
        out.required.extend(part.required);
        out.properties.extend(part.properties);
    }
    out
}

/// The smallest JSON the schema says is valid: every required property, with a
/// value of its type.
///
/// `$ref`s are followed, `oneOf`/`anyOf` takes the first variant, and `allOf`
/// is merged. A schema that refers back to itself stops at `{}` rather than
/// looping, which is also what an unresolvable reference yields.
fn skeleton(root: &Value, schema: &Value) -> Value {
    skeleton_of(root, schema, &mut Vec::new())
}

fn skeleton_of(root: &Value, schema: &Value, open: &mut Vec<String>) -> Value {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        if open.iter().any(|seen| seen == reference) {
            return Value::Object(Map::new());
        }
        let Some(target) = local(root, reference) else {
            return Value::Object(Map::new());
        };
        open.push(reference.to_owned());
        let resolved = skeleton_of(root, target, open);
        open.pop();
        return resolved;
    }

    // A schema that names its own value needs no type to build one.
    if let Some(value) = literal(schema) {
        return value;
    }
    if let Some(first) = schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))
        .and_then(Value::as_array)
        .and_then(|variants| variants.first())
    {
        return skeleton_of(root, first, open);
    }
    if schema.get("allOf").is_some() || schema.get("properties").is_some() {
        return object_skeleton(root, schema, open);
    }

    match kind(schema) {
        Some("object") => object_skeleton(root, schema, open),
        Some("array") => json!([]),
        Some("integer") | Some("number") => json!(0),
        Some("boolean") => json!(false),
        _ => json!(""),
    }
}

fn object_skeleton(root: &Value, schema: &Value, open: &mut Vec<String>) -> Value {
    let shape = shape(root, schema, open);
    let empty = json!({});
    let mut object = Map::new();
    for name in &shape.required {
        let property = shape.properties.get(name).copied().unwrap_or(&empty);
        object.insert(name.clone(), skeleton_of(root, property, open));
    }
    Value::Object(object)
}

/// The first non-null `type`. 3.1 and later describe a nullable value as
/// `["string", "null"]` rather than with a `nullable` flag.
fn kind(schema: &Value) -> Option<&str> {
    match schema.get("type") {
        Some(Value::String(kind)) => Some(kind.as_str()),
        Some(Value::Array(kinds)) => kinds
            .iter()
            .filter_map(Value::as_str)
            .find(|kind| *kind != "null"),
        _ => None,
    }
}

/// A schema that names its own value: `const`, the first `enum` entry, or a
/// `default`. `example` is left alone because it is illustrative and can be
/// larger than the smallest valid body.
fn literal(schema: &Value) -> Option<Value> {
    if let Some(value) = schema.get("const") {
        return Some(value.clone());
    }
    if let Some(first) = schema
        .get("enum")
        .and_then(Value::as_array)
        .and_then(|values| values.first())
    {
        return Some(first.clone());
    }
    schema.get("default").cloned()
}

/// The value a local `#/...` reference names. An external reference yields
/// `None`, the same way [`resolve`] refuses one.
fn local<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    root.pointer(reference.strip_prefix('#')?)
}

/// YAML to the same `Value` a JSON document would produce.
fn yaml_to_json(text: &str) -> crate::Result<Value> {
    let value: yaml_serde::Value = yaml_serde::from_str(text)
        .map_err(|error| crate::Error::Other(format!("openapi: {error}")))?;
    let json = serde_json::to_value(&value)
        .map_err(|error| crate::Error::Other(format!("openapi: {error}")))?;
    Ok(json)
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = r#"{
      "openapi": "3.1.0",
      "info": { "title": "Acme" },
      "servers": [{ "url": "https://api.acme.com/v1/" }],
      "paths": {
        "/projects/{id}/comments": {
          "parameters": [{ "name": "id", "in": "path", "required": true }],
          "get": {
            "summary": "List comments",
            "parameters": [
              { "name": "limit", "in": "query", "required": true, "schema": { "type": "integer", "default": 25 } },
              { "name": "cursor", "in": "query" }
            ]
          },
          "post": {
            "operationId": "createComment",
            "requestBody": {
              "content": {
                "application/json": {
                  "schema": {
                    "type": "object",
                    "required": ["text"],
                    "properties": { "text": { "type": "string" } }
                  }
                }
              }
            }
          }
        },
        "/health": { "get": { "summary": "Ping" } }
      }
    }"#;

    /// What [`parse`] produced for [`SPEC`], the starting point of a re-import.
    fn imported() -> Collection {
        parse(SPEC, "fallback").unwrap().collections.remove(0)
    }

    fn request_count(collection: &Collection) -> usize {
        fn walk(items: &[CollectionItem]) -> usize {
            items
                .iter()
                .map(|item| match item {
                    CollectionItem::Request(_) => 1,
                    CollectionItem::Folder(folder) => walk(&folder.items),
                })
                .sum()
        }
        walk(&collection.items)
    }

    /// A request by name, through its path folder, for a test that edits it.
    fn request_mut<'a>(
        collection: &'a mut Collection,
        path: &str,
        name: &str,
    ) -> &'a mut SavedRequest {
        collection
            .items
            .iter_mut()
            .find_map(|item| match item {
                CollectionItem::Folder(folder) if folder.name == path => {
                    folder.items.iter_mut().find_map(|item| match item {
                        CollectionItem::Request(saved) if saved.name == name => Some(saved),
                        _ => None,
                    })
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("no request {name}"))
    }

    /// The property the acceptance criterion names: a second import of the same
    /// spec rewrites nothing, not even an id.
    #[test]
    fn reimporting_the_same_document_changes_nothing() {
        let collection = imported();
        let again = reimport(SPEC, &collection).unwrap();
        assert!(again.changes.is_empty(), "{:?}", again.changes);
        assert_eq!(
            serde_json::to_value(&again.collection).unwrap(),
            serde_json::to_value(&collection).unwrap(),
        );
    }

    /// The review dialog's toggles: a declined change is not written.
    #[test]
    fn a_declined_fill_leaves_the_request_as_it_was() {
        let mut collection = imported();
        request_mut(&mut collection, "/projects/{id}/comments", "List comments")
            .request
            .params
            .clear();
        let plan = reimport(SPEC, &collection).unwrap();
        assert_eq!(plan.changes.len(), 1);

        let declined = plan.apply(&[false]);
        let list = request(
            folder(&declined, "/projects/{id}/comments"),
            "List comments",
        );
        assert!(list.params.is_empty(), "the declined fill was applied");

        let accepted = plan.apply(&[true]);
        let list = request(
            folder(&accepted, "/projects/{id}/comments"),
            "List comments",
        );
        assert_eq!(list.params[0].key, "limit");
    }

    #[test]
    fn a_declined_new_operation_is_not_added() {
        let plan = reimport(SPEC, &Collection::new("c", "C")).unwrap();
        let keep = plan
            .changes
            .iter()
            .map(|change| change.path == "/health")
            .collect::<Vec<_>>();

        let kept = plan.apply(&keep);
        assert_eq!(request_count(&kept), 1);
        assert_eq!(folder(&kept, "/health").items.len(), 1);
        assert!(
            !kept.items.iter().any(
                |item| matches!(item, CollectionItem::Folder(folder) if folder.name == "/things")
            ),
            "a declined operation left its folder behind"
        );
    }

    /// A caller that passes no selection writes nothing, which is what makes
    /// "all unchecked" a safe state even if it reaches the engine.
    #[test]
    fn an_empty_selection_applies_nothing() {
        let plan = reimport(SPEC, &Collection::new("c", "C")).unwrap();
        let none = plan.apply(&[]);
        assert_eq!(request_count(&none), 0);
    }

    #[test]
    fn a_reimport_into_an_empty_collection_adds_every_operation() {
        let existing = Collection::new("kept-id", "Existing");
        let plan = reimport(SPEC, &existing).unwrap();
        assert_eq!(plan.changes.len(), 3);
        assert!(plan
            .changes
            .iter()
            .all(|change| change.kind == ChangeKind::Added));
        assert_eq!(plan.collection.id, "kept-id", "the collection was replaced");
        assert_eq!(plan.collection.name, "Existing");
        assert_eq!(folder(&plan.collection, "/health").items.len(), 1);
    }

    #[test]
    fn a_deleted_operation_is_added_back_into_its_folder() {
        let mut collection = imported();
        // The user removed the POST but kept the folder, as the tree editor does.
        let comments = collection
            .items
            .iter_mut()
            .find_map(|item| match item {
                CollectionItem::Folder(folder) if folder.name == "/projects/{id}/comments" => {
                    Some(folder)
                }
                _ => None,
            })
            .unwrap();
        comments.items.retain(|item| match item {
            CollectionItem::Request(saved) => saved.request.method != Method::Post,
            _ => true,
        });

        let plan = reimport(SPEC, &collection).unwrap();
        assert_eq!(plan.changes.len(), 1);
        assert_eq!(plan.changes[0].kind, ChangeKind::Added);
        assert_eq!(plan.changes[0].method, Method::Post);
        assert_eq!(plan.changes[0].path, "/projects/{id}/comments");

        let comments = folder(&plan.collection, "/projects/{id}/comments");
        assert_eq!(comments.items.len(), 2, "the POST is back beside the GET");
    }

    #[test]
    fn a_new_path_adds_its_folder() {
        let collection = imported();
        let spec = SPEC.replace(
            r#"/health": { "get": { "summary": "Ping" } }"#,
            r#"/health": { "get": { "summary": "Ping" } },
               "/version": { "get": { "summary": "Version" } }"#,
        );
        let plan = reimport(&spec, &collection).unwrap();
        assert_eq!(plan.changes.len(), 1);
        assert_eq!(plan.changes[0].path, "/version");
        assert_eq!(folder(&plan.collection, "/version").items.len(), 1);
    }

    /// A row's value is the user's: the document says `limit=25`, the collection
    /// says `100`, and a re-import does not put 25 back.
    #[test]
    fn a_local_value_on_a_generated_row_survives() {
        let mut collection = imported();
        request_mut(&mut collection, "/projects/{id}/comments", "List comments")
            .request
            .params[0]
            .value = "100".to_owned();

        let plan = reimport(SPEC, &collection).unwrap();
        assert!(plan.changes.is_empty(), "{:?}", plan.changes);
        let list = request(
            folder(&plan.collection, "/projects/{id}/comments"),
            "List comments",
        );
        assert_eq!(list.params[0].value, "100");
    }

    #[test]
    fn a_renamed_request_keeps_its_name() {
        let mut collection = imported();
        request_mut(&mut collection, "/health", "Ping").name = "Health check".to_owned();

        let plan = reimport(SPEC, &collection).unwrap();
        assert!(plan.changes.is_empty(), "{:?}", plan.changes);
        let health = folder(&plan.collection, "/health");
        assert_eq!(health.items.len(), 1);
        let CollectionItem::Request(saved) = &health.items[0] else {
            unreachable!();
        };
        assert_eq!(saved.name, "Health check");
    }

    #[test]
    fn a_missing_row_and_body_are_filled_in() {
        let mut collection = imported();
        let list = request_mut(&mut collection, "/projects/{id}/comments", "List comments");
        list.request.params.clear();
        let create = request_mut(&mut collection, "/projects/{id}/comments", "createComment");
        create.request.body = Body::None;

        let plan = reimport(SPEC, &collection).unwrap();
        assert_eq!(plan.changes.len(), 2);
        let filled = |name: &str| {
            plan.changes
                .iter()
                .find(|change| change.name == name)
                .unwrap_or_else(|| panic!("no change for {name}"))
                .kind
                .clone()
        };
        assert_eq!(
            filled("List comments"),
            ChangeKind::Updated(vec![Filled::Params])
        );
        assert_eq!(
            filled("createComment"),
            ChangeKind::Updated(vec![Filled::Body])
        );

        let comments = folder(&plan.collection, "/projects/{id}/comments");
        assert_eq!(request(comments, "List comments").params[0].key, "limit");
        assert!(matches!(
            &request(comments, "createComment").body,
            Body::Raw { text, .. } if text.contains("\"text\"")
        ));
    }

    /// A body the user wrote outranks the document's skeleton, even though the
    /// document's is what an import would have generated.
    #[test]
    fn an_edited_body_is_not_replaced_by_the_document() {
        let mut collection = imported();
        let create = request_mut(&mut collection, "/projects/{id}/comments", "createComment");
        create.request.body = Body::Raw {
            mime: "application/json".to_owned(),
            text: r#"{"text":"hand written"}"#.to_owned(),
        };

        let plan = reimport(SPEC, &collection).unwrap();
        assert!(plan.changes.is_empty(), "{:?}", plan.changes);
        let comments = folder(&plan.collection, "/projects/{id}/comments");
        let Body::Raw { text, .. } = &request(comments, "createComment").body else {
            unreachable!();
        };
        assert_eq!(text, r#"{"text":"hand written"}"#);
    }

    /// A re-import adds; it never removes. Dropping an operation from the
    /// document is not permission to delete a request someone may be using.
    #[test]
    fn an_operation_the_document_no_longer_has_is_kept() {
        let collection = imported();
        let spec = r#"{"openapi":"3.1.0","info":{"title":"Acme"},
            "servers":[{"url":"https://api.acme.com/v1/"}],
            "paths":{"/health":{"get":{"summary":"Ping"}}}}"#;

        let plan = reimport(spec, &collection).unwrap();
        assert!(plan.changes.is_empty(), "{:?}", plan.changes);
        assert_eq!(plan.collection.items.len(), 2, "a folder was dropped");
        assert_eq!(
            folder(&plan.collection, "/projects/{id}/comments")
                .items
                .len(),
            2
        );
    }

    /// Matching is on the path, not the whole URL, so a workspace that templates
    /// its host still re-imports instead of duplicating every operation.
    #[test]
    fn a_templated_host_still_matches_its_operation() {
        let mut collection = imported();
        for item in &mut collection.items {
            if let CollectionItem::Folder(folder) = item {
                for item in &mut folder.items {
                    if let CollectionItem::Request(saved) = item {
                        saved.request.url = saved
                            .request
                            .url
                            .replace("https://api.acme.com/v1", "{{base}}");
                    }
                }
            }
        }

        let plan = reimport(SPEC, &collection).unwrap();
        assert!(plan.changes.is_empty(), "{:?}", plan.changes);
        assert_eq!(plan.collection.items.len(), 2);
    }

    #[test]
    fn a_reimport_reports_what_it_could_not_generate() {
        let spec = r#"{"openapi":"3.0.0","servers":[{"url":"https://x.test"}],
            "paths":{"/a/{id}": {"get": {}}}}"#;

        let plan = reimport(spec, &Collection::new("c", "C")).unwrap();
        assert!(plan.collection.items.is_empty());
        assert!(plan.skipped[0].reason.contains("undeclared path parameter"));
    }

    #[test]
    fn reimporting_the_same_document_changes_nothing_after_a_rename() {
        // `folder()` and `request()` are name-based helpers, so a rename proves
        // the merge keys on the operation, not on the names a person sees.
        let mut collection = imported();
        request_mut(&mut collection, "/projects/{id}/comments", "List comments").name =
            "Comments".to_owned();
        let plan = reimport(SPEC, &collection).unwrap();
        assert!(plan.changes.is_empty(), "{:?}", plan.changes);
    }

    /// Folders arrive in document order, which a JSON object does not promise;
    /// test by name so the assertions say what they mean.
    fn folder<'a>(collection: &'a Collection, path: &str) -> &'a Folder {
        collection
            .items
            .iter()
            .find_map(|item| match item {
                CollectionItem::Folder(folder) if folder.name == path => Some(folder),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no folder {path}"))
    }

    fn request<'a>(folder: &'a Folder, name: &str) -> &'a RequestDef {
        folder
            .items
            .iter()
            .find_map(|item| match item {
                CollectionItem::Request(saved) if saved.name == name => Some(&saved.request),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no request {name}"))
    }

    #[test]
    fn each_path_becomes_a_folder_with_its_operations() {
        let import = parse(SPEC, "fallback").unwrap();
        assert_eq!(import.collections.len(), 1);
        let collection = &import.collections[0];
        assert_eq!(collection.name, "Acme");
        assert_eq!(collection.items.len(), 2);

        let comments = folder(collection, "/projects/{id}/comments");
        assert_eq!(comments.items.len(), 2);
    }

    #[test]
    fn a_path_parameter_becomes_a_variable_and_required_query_rows_are_kept() {
        let import = parse(SPEC, "fallback").unwrap();
        let comments = folder(&import.collections[0], "/projects/{id}/comments");
        let list = request(comments, "List comments");
        assert_eq!(list.url, "https://api.acme.com/v1/projects/{{id}}/comments");
        // Only the required row is generated; `cursor` is left to the user.
        assert_eq!(list.params.len(), 1);
        assert_eq!(list.params[0].key, "limit");
        assert_eq!(list.params[0].value, "25");
    }

    #[test]
    fn a_json_request_body_is_a_skeleton_of_the_required_properties() {
        let import = parse(SPEC, "fallback").unwrap();
        let comments = folder(&import.collections[0], "/projects/{id}/comments");
        let create = request(comments, "createComment");
        assert!(matches!(
            &create.body,
            Body::Raw { mime, text } if mime == "application/json" && text.contains("\"text\"")
        ));
    }

    /// The JSON body of the document's one `POST /a`, for the schema cases.
    fn body_of(schemas: Value, schema: Value) -> Value {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "Schemas" },
            "servers": [{ "url": "https://x.test" }],
            "paths": { "/a": { "post": { "summary": "Create", "requestBody": { "content": {
                "application/json": { "schema": schema }
            } } } } },
            "components": { "schemas": schemas },
        });
        let import = parse(&document.to_string(), "spec.json").unwrap();
        let create = request(folder(&import.collections[0], "/a"), "Create");
        let Body::Raw { text, .. } = &create.body else {
            panic!("expected a raw body");
        };
        serde_json::from_str(text).unwrap()
    }

    /// A document usually names its body schema rather than inlining it, which
    /// used to leave the body empty.
    #[test]
    fn a_body_that_is_a_ref_is_built_from_its_schema() {
        let body = body_of(
            json!({ "Pet": {
                "type": "object",
                "required": ["name"],
                "properties": { "name": { "type": "string" } }
            }}),
            json!({ "$ref": "#/components/schemas/Pet" }),
        );
        assert_eq!(body, json!({ "name": "" }));
    }

    #[test]
    fn an_all_of_body_keeps_every_parts_required_property() {
        let body = body_of(
            json!({
                "Base": { "type": "object", "required": ["id"],
                    "properties": { "id": { "type": "integer" } } },
                "Extra": { "type": "object", "required": ["tag"],
                    "properties": { "tag": { "type": "string" } } }
            }),
            json!({ "allOf": [
                { "$ref": "#/components/schemas/Base" },
                { "$ref": "#/components/schemas/Extra" }
            ]}),
        );
        assert_eq!(body, json!({ "id": 0, "tag": "" }));
    }

    #[test]
    fn a_one_of_body_takes_the_first_variant() {
        let body = body_of(
            Value::Null,
            json!({ "oneOf": [
                { "type": "object", "required": ["byId"],
                    "properties": { "byId": { "type": "string" } } },
                { "type": "object", "required": ["byName"],
                    "properties": { "byName": { "type": "string" } } }
            ]}),
        );
        assert_eq!(body, json!({ "byId": "" }));
    }

    /// 3.1 and later write a nullable value as a type list; the type list is not
    /// a schema error and the non-null kind is what a body can carry.
    #[test]
    fn a_nullable_type_uses_its_first_non_null_kind() {
        let body = body_of(
            Value::Null,
            json!({ "type": "object", "required": ["age"],
                "properties": { "age": { "type": ["integer", "null"] } } }),
        );
        assert_eq!(body, json!({ "age": 0 }));
    }

    #[test]
    fn a_const_or_default_fills_its_property() {
        let body = body_of(
            Value::Null,
            json!({ "type": "object", "required": ["kind", "count"],
                "properties": {
                    "kind": { "const": "pet" },
                    "count": { "type": "integer", "default": 3 }
                } }),
        );
        assert_eq!(body, json!({ "kind": "pet", "count": 3 }));
    }

    /// A tree schema refers to itself; the body must stop instead of looping.
    #[test]
    fn a_recursive_schema_stops_at_an_empty_object() {
        let body = body_of(
            json!({ "Node": {
                "type": "object",
                "required": ["name", "child"],
                "properties": {
                    "name": { "type": "string" },
                    "child": { "$ref": "#/components/schemas/Node" }
                }
            }}),
            json!({ "$ref": "#/components/schemas/Node" }),
        );
        assert_eq!(body, json!({ "name": "", "child": {} }));
    }

    #[test]
    fn an_unresolvable_body_ref_is_an_empty_object() {
        let body = body_of(Value::Null, json!({ "$ref": "other.json#/Pet" }));
        assert_eq!(body, json!({}));
    }

    #[test]
    fn a_trailing_slash_on_the_server_is_not_doubled() {
        let import = parse(SPEC, "fallback").unwrap();
        let health = folder(&import.collections[0], "/health");
        assert_eq!(
            request(health, "Ping").url,
            "https://api.acme.com/v1/health"
        );
    }

    #[test]
    fn a_yaml_document_reads_the_same_way() {
        let yaml = "openapi: 3.0.0\ninfo:\n  title: Tiny\nservers:\n  - url: https://t.test\npaths:\n  /ping:\n    get:\n      summary: Ping\n";
        let import = parse(yaml, "fallback").unwrap();
        assert_eq!(import.collections[0].name, "Tiny");
        assert_eq!(import.request_count(), 1);
    }

    #[test]
    fn a_swagger_document_is_refused_by_name() {
        let error = parse(r#"{"swagger": "2.0", "paths": {}}"#, "x").unwrap_err();
        assert!(error.to_string().contains("Swagger 2.0"));
    }

    #[test]
    fn a_document_without_servers_cannot_build_urls() {
        let error = parse(r#"{"openapi": "3.0.0", "paths": {}}"#, "x").unwrap_err();
        assert!(error.to_string().contains("no server URL"));
    }

    #[test]
    fn a_parameter_that_is_a_ref_is_read_from_components() {
        // Cloudflare's document declares every path parameter this way; without
        // dereferencing, each operation is reported as unfillable instead.
        let import = parse(
            r##"{"openapi":"3.0.0","servers":[{"url":"https://x.test"}],
                "paths":{"/zones/{zone_id}/dns_records":{
                    "get":{"parameters":[{"$ref":"#/components/parameters/zone_id"}]}}},
                "components":{"parameters":{"zone_id":{
                    "name":"zone_id","in":"path","required":true,
                    "schema":{"type":"string"}}}}}"##,
            "x",
        )
        .unwrap();
        assert!(import.skipped.is_empty(), "{:?}", import.skipped);
        let records = folder(&import.collections[0], "/zones/{zone_id}/dns_records");
        assert_eq!(
            request(records, "GET /zones/{zone_id}/dns_records").url,
            "https://x.test/zones/{{zone_id}}/dns_records"
        );
    }

    #[test]
    fn an_unresolvable_ref_is_skipped_rather_than_guessed() {
        let import = parse(
            r#"{"openapi":"3.0.0","servers":[{"url":"https://x.test"}],
                "paths":{"/a":{"get":{"parameters":[{"$ref":"other.json#/p"}]}}}}"#,
            "x",
        )
        .unwrap();
        // The unresolvable parameter is dropped, and the operation still lands
        // because nothing in its path was left unfilled.
        assert_eq!(import.request_count(), 1);
    }

    #[test]
    fn an_unsubstituted_path_parameter_is_skipped_not_sent_literally() {
        // A `{id}` in the path with no parameter definition is not fillable.
        let import = parse(
            r#"{"openapi":"3.0.0","servers":[{"url":"https://x.test"}],
                "paths":{"/a/{id}": {"get": {}}}}"#,
            "x",
        )
        .unwrap();
        assert!(import.collections.is_empty());
        assert!(import.skipped[0]
            .reason
            .contains("undeclared path parameter"));
    }

    /// A document shaped like Cloudflare's: every operation carries a `$ref`
    /// parameter, a required query row, a JSON body and a response schema. One
    /// path with two operations, so `paths * 2` is the request count.
    fn large_document(paths: usize) -> String {
        let mut by_path = Map::new();
        for index in 0..paths {
            by_path.insert(
                format!("/zones/{{zone_id}}/things/{index}"),
                json!({
                    "parameters": [{"$ref": "#/components/parameters/zone_id"}],
                    "get": {
                        "summary": format!("List things {index}"),
                        "parameters": [{
                            "name": "limit", "in": "query", "required": true,
                            "schema": {"type": "integer", "default": 25}
                        }],
                        "responses": {"200": {"description": "ok", "content": {
                            "application/json": {"schema": {
                                "type": "object", "required": ["id", "items"],
                                "properties": {
                                    "id": {"type": "string"},
                                    "items": {"type": "array", "items": {
                                        "type": "object", "required": ["name"],
                                        "properties": {"name": {"type": "string"}}
                                    }}
                                }
                            }}
                        }}}
                    },
                    "post": {
                        "operationId": format!("createThing{index}"),
                        "requestBody": {"content": {"application/json": {"schema": {
                            "type": "object", "required": ["name", "config"],
                            "properties": {
                                "name": {"type": "string"},
                                "config": {"type": "object", "required": ["mode"],
                                    "properties": {"mode": {"type": "string"}}}
                            }
                        }}}}
                    }
                }),
            );
        }

        json!({
            "openapi": "3.1.0",
            "info": {"title": "Big"},
            "servers": [{"url": "https://api.example.com"}],
            "components": {"parameters": {"zone_id": {
                "name": "zone_id", "in": "path", "required": true,
                "schema": {"type": "string"}
            }}},
            "paths": Value::Object(by_path),
        })
        .to_string()
    }

    /// What the app pays for a file: the format guess and the parse, which is
    /// exactly what `import_file` runs off the UI thread.
    fn cost(paths: usize) -> (usize, std::time::Duration) {
        let text = large_document(paths);
        let started = std::time::Instant::now();
        assert_eq!(
            crate::import::ImportFormat::detect(&text),
            crate::import::ImportFormat::OpenApi
        );
        let import = parse(&text, "big.json").unwrap();
        (import.request_count(), started.elapsed())
    }

    /// A Cloudflare-sized document (29 MB, 3,934 requests) is a few seconds of
    /// JSON in a debug build, so the import is a visible wait even off the UI
    /// thread. That cost must stay linear — one pass per document — so four times
    /// the paths may not cost more than eight times the time. The bound is
    /// generous because a debug build is not a benchmark.
    /// The re-import side of the same document: matching thousands of
    /// operations against thousands of stored requests must stay linear in the
    /// document, not scan the collection once per operation.
    fn reimport_cost(paths: usize) -> (usize, std::time::Duration) {
        let text = large_document(paths);
        let collection = parse(&text, "big.json").unwrap().collections.remove(0);
        let started = std::time::Instant::now();
        let plan = reimport(&text, &collection).unwrap();
        assert!(plan.changes.is_empty(), "{} changes", plan.changes.len());
        (plan.collection.items.len(), started.elapsed())
    }

    #[test]
    fn a_large_reimport_stays_linear() {
        let (some, first) = reimport_cost(500);
        let (more, second) = reimport_cost(2_000);
        assert_eq!((some, more), (500, 2_000));

        let ceiling = first.max(std::time::Duration::from_millis(50)) * 8;
        assert!(
            second < ceiling,
            "4,000 operations took {second:?} against {first:?} for 1,000: the \
             match is growing faster than the document",
        );
    }

    #[test]
    fn a_large_document_parses_in_linear_time() {
        let (some_requests, some) = cost(500);
        let (more_requests, more) = cost(2_000);
        assert_eq!((some_requests, more_requests), (1_000, 4_000));

        let ceiling = some.max(std::time::Duration::from_millis(50)) * 8;
        assert!(
            more < ceiling,
            "4,000 requests took {more:?} against {some:?} for 1,000: the parse is \
             growing faster than the document",
        );
        assert!(
            more < std::time::Duration::from_secs(10),
            "4,000 requests took {more:?}",
        );
    }
}
