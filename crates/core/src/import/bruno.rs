//! Bruno import: one request file (YAML or the `.bru` text shape), a bundled
//! `opencollection` document, or a whole collection directory.
//!
//! A Bruno collection is a folder behind a `bruno.json` or `opencollection.yml`
//! marker: a file per request, a file per folder, and `environments/` for the
//! variable files. [`parse`] reads any one of those files on its own;
//! [`parse_collection`] reads the directory as one collection, because a
//! collection's requests sit in sub-folders a single-file pick never sees.

use std::collections::HashMap;

use serde_json::Value;

use super::{yaml_to_json, BulkImport, Skip};
use crate::model::{
    ApiKeyLocation, Auth, Body, Collection, CollectionItem, Environment, Folder, FormPart, Kv,
    Method, RequestDef, SavedRequest,
};

/// Read one Bruno file: a `.bru` request, a YAML request, a bundled
/// `opencollection` document, or an `environments/*.bru` variable file.
///
/// `fallback_name` names the request when the file carries none, which is what
/// the file picker passes.
pub fn parse(text: &str, fallback_name: &str) -> crate::Result<BulkImport> {
    // The picker passes the file name; `get` reads better in a collection list
    // than `get.bru` does.
    let fallback_name = fallback_name
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .filter(|stem| !stem.is_empty())
        .unwrap_or(fallback_name);
    if looks_like_bru(text) {
        return parse_bru(text, fallback_name);
    }
    let document: Value = serde_json::from_str(text).or_else(|_| yaml_to_json(text, "bruno"))?;
    if document.get("opencollection").is_some() {
        return parse_opencollection(&document, fallback_name);
    }
    if let Some(block) = document
        .get("http")
        .or_else(|| document.get("graphql"))
        .filter(|block| block.is_object())
    {
        return Ok(one_request(&document, block, fallback_name));
    }
    if document.pointer("/info/type").and_then(Value::as_str) == Some("folder") {
        return Err(crate::Error::Other(
            "bruno: a folder file names a folder, not a request".to_owned(),
        ));
    }
    if document.get("variables").is_some() {
        return Ok(BulkImport {
            environments: vec![environment_of(&document, fallback_name)],
            ..BulkImport::default()
        });
    }
    Err(crate::Error::Other(
        "bruno: the file has no http request".to_owned(),
    ))
}

/// Whether `text` is the `.bru` text shape: a block header at column 0 ending
/// in `{`, closed by a `}` at column 0. JSON opens with a line that is just
/// `{`, and no YAML key ends in one.
pub(super) fn looks_like_bru(text: &str) -> bool {
    let first = text
        .lines()
        .map(str::trim_end)
        .find(|line| !line.is_empty() && !line.starts_with('#'));
    first.is_some_and(|line| line.ends_with('{') && line != "{")
        && text.lines().any(|line| line == "}")
}

/// One `name { … }` block of a `.bru` file. The header and its closing `}`
/// sit at column 0, so a body written flush left would end the block early —
/// Bruno indents everything inside one.
struct Section {
    name: String,
    disabled: bool,
    lines: Vec<String>,
}

fn sections(text: &str) -> Vec<Section> {
    let mut out: Vec<Section> = Vec::new();
    let mut open = false;
    for line in text.lines() {
        if open {
            if line == "}" {
                open = false;
            } else if let Some(section) = out.last_mut() {
                section.lines.push(line.to_owned());
            }
            continue;
        }
        let trimmed = line.trim_end();
        if line.starts_with(|character: char| character.is_whitespace())
            || !trimmed.ends_with('{')
            || trimmed == "{"
        {
            continue;
        }
        let head = trimmed[..trimmed.len() - 1].trim();
        let (disabled, name) = match head.strip_prefix('~') {
            Some(rest) => (true, rest.trim()),
            None => (false, head),
        };
        out.push(Section {
            name: name.to_owned(),
            disabled,
            lines: Vec::new(),
        });
        open = true;
    }
    out
}

/// One `key: value` line of a settings-style block (`meta`, `get`, `settings`).
fn field(section: &Section, key: &str) -> Option<String> {
    section.lines.iter().find_map(|line| {
        let trimmed = line.trim();
        let (found, value) = trimmed.split_once(':')?;
        (found.trim() == key).then(|| value.trim().to_owned())
    })
}

/// The `key: value` rows of a `headers`, `params`, or `vars` block. A leading
/// `~` is the row Bruno disabled; an `@` line is an attribute, not a row.
fn kv_pairs(section: &Section) -> Vec<Kv> {
    section
        .lines
        .iter()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('@') || trimmed.starts_with('#') {
                return None;
            }
            let (disabled, row) = match trimmed.strip_prefix('~') {
                Some(rest) => (true, rest.trim()),
                None => (false, trimmed),
            };
            let (key, value) = row.split_once(':')?;
            let key = key.trim();
            if key.is_empty() {
                return None;
            }
            let mut kv = Kv::new(key, value.trim());
            kv.enabled = !disabled;
            Some(kv)
        })
        .collect()
}

/// A block's text with Bruno's indent removed, so a body lands the way it
/// reads in the file. `'''` wraps a value that would otherwise be ambiguous.
fn block_text(section: &Section) -> String {
    let mut lines: Vec<&str> = section.lines.iter().map(String::as_str).collect();
    while lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    let indent = lines
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut text = String::new();
    for line in lines {
        let mut rest = line;
        let mut stripped = 0;
        while stripped < indent && rest.starts_with(' ') {
            rest = &rest[1..];
            stripped += 1;
        }
        text.push_str(rest);
        text.push('\n');
    }
    let text = text.trim();
    text.strip_prefix("'''")
        .and_then(|rest| rest.strip_suffix("'''"))
        .map(str::trim)
        .unwrap_or(text)
        .to_owned()
}

/// One `.bru` file as a single-request collection, or as an environment when
/// it is an `environments/*.bru` variable file.
fn parse_bru(text: &str, fallback_name: &str) -> crate::Result<BulkImport> {
    let blocks = sections(text);
    let meta = blocks.iter().find(|section| section.name == "meta");
    let name = meta
        .and_then(|section| field(section, "name"))
        .unwrap_or_else(|| fallback_name.to_owned());
    let kind = meta
        .and_then(|section| field(section, "type"))
        .unwrap_or_default();

    if let Some(method) = blocks
        .iter()
        .find(|section| !section.disabled && Method::parse(&section.name).is_some())
    {
        return request_bru(&name, &blocks, method);
    }
    if let Some(vars) = blocks
        .iter()
        .find(|section| section.name == "vars" && !section.disabled)
    {
        return Ok(BulkImport {
            environments: vec![Environment {
                name,
                vars: kv_pairs(vars),
            }],
            ..BulkImport::default()
        });
    }
    // A `folder.bru` is a name block and nothing to send; Bruno leaves the
    // `type` off it, so the absence of one is what says folder.
    if meta.is_some() && kind != "http" && kind != "graphql" {
        return Err(crate::Error::Other(
            "bruno: a folder file names a folder, not a request".to_owned(),
        ));
    }
    // A `collection.bru` sets defaults for the whole collection rather than
    // describing one request.
    let configured = blocks.iter().any(|section| {
        section.name == "headers"
            || section.name == "auth"
            || section.name.starts_with("auth:")
            || section.name.starts_with("vars:")
    });
    if configured {
        return Err(crate::Error::Other(
            "bruno: this is a collection configuration file, not a request".to_owned(),
        ));
    }
    Err(crate::Error::Other(
        "bruno: the file has no HTTP method".to_owned(),
    ))
}

fn request_bru(
    name: &str,
    blocks: &[Section],
    method_block: &Section,
) -> crate::Result<BulkImport> {
    let mut result = BulkImport::default();
    let method = Method::parse(&method_block.name).expect("the caller matched it");
    let Some(url) = field(method_block, "url").filter(|url| !url.is_empty()) else {
        result.skipped.push(Skip {
            at: name.to_owned(),
            reason: "no URL".to_owned(),
        });
        return Ok(result);
    };

    let mut request = RequestDef::new(method, url);
    request.name = name.to_owned();
    request.headers = rows_of(blocks, "headers");
    request.params = rows_of(blocks, "params");
    let (body, body_note) = body_of_bru(blocks, method_block);
    request.body = body;
    let (auth, auth_note) = auth_from(blocks, field(method_block, "auth"));
    request.auth = auth;

    if let Some(settings) = blocks
        .iter()
        .find(|section| section.name == "settings" && !section.disabled)
    {
        request.timeout_ms = field(settings, "timeout")
            .and_then(|value| value.parse().ok())
            .filter(|timeout| *timeout > 0);
        request.follow_redirects =
            field(settings, "followRedirects").and_then(|value| value.parse().ok());
    }

    result.collections.push(Collection {
        items: vec![CollectionItem::Request(SavedRequest {
            id: new_id(),
            name: name.to_owned(),
            request,
        })],
        ..Collection::new(new_id(), name)
    });
    for reason in [body_note, auth_note].into_iter().flatten() {
        result.notes.push(Skip {
            at: name.to_owned(),
            reason,
        });
    }
    Ok(result)
}

/// The rows of the one block with this name, none when it is absent or the
/// file disabled it.
fn rows_of(blocks: &[Section], name: &str) -> Vec<Kv> {
    blocks
        .iter()
        .find(|section| section.name == name && !section.disabled)
        .map(kv_pairs)
        .unwrap_or_default()
}

/// The body and, when the kind is one this build cannot send, what the report
/// should say it lost. The request still lands without its body.
fn body_of_bru(blocks: &[Section], method: &Section) -> (Body, Option<String>) {
    let block = blocks
        .iter()
        .find(|section| section.name.starts_with("body:") && !section.disabled);
    let kind = block
        .map(|section| section.name[5..].to_ascii_lowercase())
        .or_else(|| field(method, "body").map(|kind| kind.to_ascii_lowercase()))
        .unwrap_or_default();
    let text = block.map(block_text).unwrap_or_default();
    let body = match kind.as_str() {
        "json" => Body::Raw {
            mime: "application/json".to_owned(),
            text,
        },
        "xml" => Body::Raw {
            mime: "application/xml".to_owned(),
            text,
        },
        "text" => Body::Raw {
            mime: "text/plain".to_owned(),
            text,
        },
        "graphql" => Body::Raw {
            mime: "application/graphql".to_owned(),
            text,
        },
        "form-urlencoded" => Body::Form(block.map(kv_pairs).unwrap_or_default()),
        "multipart-form" => Body::Multipart(
            block
                .map(kv_pairs)
                .unwrap_or_default()
                .into_iter()
                .map(|kv| FormPart {
                    name: kv.key,
                    value: kv.value,
                    file: None,
                    mime: None,
                    enabled: kv.enabled,
                })
                .collect(),
        ),
        "file" | "binary" if !text.is_empty() => Body::Binary { path: text },
        "" | "none" => Body::None,
        other => {
            return (
                Body::None,
                Some(format!("the `{other}` body was not imported")),
            )
        }
    };
    (body, None)
}

/// The credentials a `.bru` file carries. An `auth:<mode>` block holds the
/// values; without one the `auth:` field on the request names a mode whose
/// credentials were never written down.
fn auth_from(blocks: &[Section], mode: Option<String>) -> (Auth, Option<String>) {
    let block = blocks
        .iter()
        .find(|section| section.name.starts_with("auth:") && !section.disabled);
    let mode = block
        .map(|section| section.name[5..].to_ascii_lowercase())
        .or_else(|| mode.map(|mode| mode.to_ascii_lowercase()))
        .unwrap_or_default();
    if block.is_none() && matches!(mode.as_str(), "basic" | "bearer" | "digest" | "apikey") {
        return (
            Auth::None,
            Some(format!("the {mode} credentials were not in the file")),
        );
    }
    let mut object = serde_json::Map::new();
    object.insert("mode".to_owned(), Value::String(mode));
    for kv in block.map(kv_pairs).unwrap_or_default() {
        object.insert(kv.key, Value::String(kv.value));
    }
    auth_of(&Value::Object(object))
}

/// Credentials as a `{ mode, … }` object, which is how the YAML spellings
/// write them. A mode that nests its fields (`apikey`) reads them from there.
fn auth_of(value: &Value) -> (Auth, Option<String>) {
    let Some(object) = value.as_object() else {
        return (Auth::None, None);
    };
    let mode = object
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("none")
        .to_ascii_lowercase();
    let source = object
        .get(&mode)
        .filter(|found| found.is_object())
        .unwrap_or(value);
    let text = |key: &str| {
        source
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    match mode.as_str() {
        "" | "none" => (Auth::None, None),
        "inherit" => (Auth::Inherit, None),
        "basic" => (
            Auth::Basic {
                username: text("username"),
                password: text("password"),
            },
            None,
        ),
        "bearer" => (
            Auth::Bearer {
                token: text("token"),
            },
            None,
        ),
        "digest" => (
            Auth::Digest {
                username: text("username"),
                password: text("password"),
            },
            None,
        ),
        "apikey" => (
            Auth::ApiKey {
                name: text("key"),
                value: text("value"),
                location: if text("in") == "query" {
                    ApiKeyLocation::Query
                } else {
                    ApiKeyLocation::Header
                },
            },
            None,
        ),
        other => (
            Auth::None,
            Some(format!("{other} authentication is not supported")),
        ),
    }
}

/// One YAML request file: `http` for the ordinary case, `graphql` for Bruno's
/// GraphQL type, which defaults to POST and carries an envelope instead of a
/// body of its own.
fn one_request(document: &Value, block: &Value, fallback_name: &str) -> BulkImport {
    let mut result = BulkImport::default();
    let graphql = document.pointer("/info/type").and_then(Value::as_str) == Some("graphql");
    let name = document
        .pointer("/info/name")
        .and_then(Value::as_str)
        .unwrap_or(fallback_name);
    let Some(method) = block
        .get("method")
        .and_then(Value::as_str)
        .and_then(Method::parse)
        .or_else(|| graphql.then_some(Method::Post))
    else {
        result.skipped.push(Skip {
            at: name.to_owned(),
            reason: "no supported HTTP method".to_owned(),
        });
        return result;
    };
    let Some(raw_url) = block.get("url").and_then(Value::as_str) else {
        result.skipped.push(Skip {
            at: name.to_owned(),
            reason: "no URL".to_owned(),
        });
        return result;
    };

    let mut request = RequestDef::new(method, raw_url);
    request.name = name.to_owned();

    // Bruno repeats the query in both `url` and `params`. The params are the
    // editable copy (they carry the disabled rows), so they win; anything in the
    // URL that they do not name is appended so no part of the address is lost.
    let mut params = query_rows(block.get("params"));
    if let Ok(mut parsed) = url::Url::parse(raw_url) {
        let pairs = parsed
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();
        parsed.set_query(None);
        parsed.set_fragment(None);
        request.url = parsed.to_string();
        for (key, value) in pairs {
            if !params.iter().any(|row| row.key == key) {
                params.push(Kv::new(key, value));
            }
        }
    }
    request.params = params;
    request.headers = kv_rows(block.get("headers"));
    request.body = if graphql {
        graphql_body(block.get("body"))
    } else {
        body_of(block.get("body"))
    };

    if let Some(auth) = block.get("auth") {
        if auth
            .as_str()
            .is_some_and(|mode| mode.eq_ignore_ascii_case("inherit"))
        {
            request.auth = Auth::Inherit;
        } else if let Some(object) = auth.as_object() {
            let (auth, _) = auth_of(&Value::Object(object.clone()));
            request.auth = auth;
        }
    }

    if let Some(settings) = document.get("settings").and_then(Value::as_object) {
        request.timeout_ms = settings
            .get("timeout")
            .and_then(Value::as_u64)
            .filter(|timeout| *timeout > 0);
        request.follow_redirects = settings.get("followRedirects").and_then(Value::as_bool);
    }

    result.collections.push(Collection {
        items: vec![CollectionItem::Request(SavedRequest {
            id: new_id(),
            name: name.to_owned(),
            request,
        })],
        ..Collection::new(new_id(), name)
    });
    result
}

/// Query rows only. A `path` row is already part of the URL and would become a
/// second, wrong `?key=value` if it were copied into `params`.
fn query_rows(value: Option<&Value>) -> Vec<Kv> {
    let Some(rows) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let row = row.as_object()?;
            let kind = row.get("type").and_then(Value::as_str).unwrap_or("query");
            if !kind.eq_ignore_ascii_case("query") {
                return None;
            }
            let key = row.get("name").and_then(Value::as_str)?;
            let value = row.get("value").and_then(Value::as_str).unwrap_or("");
            let mut kv = Kv::new(key, value);
            kv.enabled = !row
                .get("disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(kv)
        })
        .collect()
}

fn kv_rows(value: Option<&Value>) -> Vec<Kv> {
    let Some(rows) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let row = row.as_object()?;
            let key = row.get("name").and_then(Value::as_str)?;
            let value = row.get("value").and_then(Value::as_str).unwrap_or("");
            let mut kv = Kv::new(key, value);
            kv.enabled = !row
                .get("disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(kv)
        })
        .collect()
}

fn body_of(value: Option<&Value>) -> Body {
    let Some(object) = value.and_then(Value::as_object) else {
        return Body::None;
    };
    let kind = object
        .get("type")
        .or_else(|| object.get("mode"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    match kind.as_str() {
        "json" => Body::Raw {
            mime: "application/json".to_owned(),
            text: text_of(object.get("json")),
        },
        "xml" => Body::Raw {
            mime: "application/xml".to_owned(),
            text: text_of(object.get("xml")),
        },
        "text" | "raw" => Body::Raw {
            mime: "text/plain".to_owned(),
            text: text_of(object.get("text").or_else(|| object.get("raw"))),
        },
        "graphql" => graphql_body(object.get("graphql")),
        _ => Body::None,
    }
}

/// A GraphQL query and its variables as the JSON envelope a GraphQL server
/// reads; the query alone would not be a body any server accepts.
fn graphql_body(body: Option<&Value>) -> Body {
    let Some(body) = body else {
        return Body::None;
    };
    let query = body.get("query").and_then(Value::as_str).unwrap_or("");
    let variables = body
        .get("variables")
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    Body::Raw {
        mime: "application/json".to_owned(),
        text: serde_json::json!({ "query": query, "variables": variables }).to_string(),
    }
}

fn text_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(value) => serde_json::to_string_pretty(value).unwrap_or_default(),
        None => String::new(),
    }
}

/// A bundled `opencollection: 1.0.0` document: `items` holds the whole
/// collection, `request` its defaults, `config.environments` the environments.
/// A marker with no `items` only names the collection it sits in.
fn parse_opencollection(document: &Value, fallback_name: &str) -> crate::Result<BulkImport> {
    check_version(document)?;
    let Some(items) = document.get("items").and_then(Value::as_array) else {
        return Err(crate::Error::Other(
            "bruno: this file only names the collection; pick the folder that holds the requests"
                .to_owned(),
        ));
    };

    let name = document
        .pointer("/info/name")
        .and_then(Value::as_str)
        .unwrap_or(fallback_name);
    let mut result = BulkImport::default();
    let mut collection = defaults_of(document, name);
    collection.items = walk_opencollection(items, &mut result);
    if let Some(environments) = document
        .pointer("/config/environments")
        .and_then(Value::as_array)
    {
        result.environments = environments
            .iter()
            .map(|row| environment_of(row, "Environment"))
            .collect();
    }
    result.collections.push(collection);
    Ok(result)
}

fn check_version(document: &Value) -> crate::Result<()> {
    let version = document
        .get("opencollection")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if version == "1.0.0" {
        return Ok(());
    }
    Err(crate::Error::Other(format!(
        "bruno: opencollection {version} is not supported, only 1.0.0"
    )))
}

/// The collection a marker describes: its name, and the `request` defaults
/// every request in it inherits.
fn defaults_of(document: &Value, name: &str) -> Collection {
    let mut collection = Collection::new(new_id(), name);
    if let Some(defaults) = document.get("request") {
        collection.variables = kv_value(defaults.get("variables"));
        collection.headers = kv_value(defaults.get("headers"));
        collection.auth = auth_of(defaults.get("auth").unwrap_or(&Value::Null)).0;
    }
    collection
}

/// `[{ name, value, … }]` rows as the YAML spellings write them.
fn kv_value(value: Option<&Value>) -> Vec<Kv> {
    value
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let key = row.get("name").and_then(Value::as_str)?;
                    let mut kv =
                        Kv::new(key, row.get("value").and_then(Value::as_str).unwrap_or(""));
                    kv.enabled = !row
                        .get("disabled")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    kv.secret = row.get("secret").and_then(Value::as_bool).unwrap_or(false);
                    Some(kv)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn environment_of(document: &Value, fallback_name: &str) -> Environment {
    let name = document
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(fallback_name);
    Environment {
        name: name.to_owned(),
        vars: kv_value(document.get("variables")),
    }
}

fn walk_opencollection(items: &[Value], result: &mut BulkImport) -> Vec<CollectionItem> {
    let mut out = Vec::new();
    for item in items {
        let info = item.get("info");
        let name = info
            .and_then(|info| info.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("Untitled");
        let kind = info
            .and_then(|info| info.get("type"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let nested = item.get("items").and_then(Value::as_array);
        if kind == "folder" || nested.is_some() {
            let mut folder = Folder {
                id: new_id(),
                name: name.to_owned(),
                items: Vec::new(),
            };
            if let Some(nested) = nested {
                folder.items = walk_opencollection(nested, result);
            }
            note_lost(
                name,
                &lost_folder_defaults(item.get("request")),
                &mut result.notes,
            );
            out.push(CollectionItem::Folder(folder));
            continue;
        }
        let Some(block) = item.get(kind).filter(|block| block.is_object()) else {
            result.skipped.push(Skip {
                at: name.to_owned(),
                reason: if kind.is_empty() {
                    "an item with no type".to_owned()
                } else {
                    format!("unsupported Bruno item `{kind}`")
                },
            });
            continue;
        };
        let bulk = one_request(item, block, name);
        for collection in bulk.collections {
            out.extend(collection.items);
        }
        result.notes.extend(bulk.notes);
        result.skipped.extend(bulk.skipped);
    }
    out
}

/// What a folder's own file carries that a [`Folder`] has no field for.
fn lost_folder_defaults(request: Option<&Value>) -> Vec<&'static str> {
    let mut lost = Vec::new();
    if let Some(request) = request {
        if request.get("headers").is_some_and(|value| !value.is_null()) {
            lost.push("headers");
        }
        if request
            .get("variables")
            .is_some_and(|value| !value.is_null())
        {
            lost.push("variables");
        }
        if request
            .get("auth")
            .and_then(Value::as_str)
            .is_some_and(|mode| !mode.is_empty() && mode != "none")
        {
            lost.push("auth");
        }
    }
    lost
}

fn note_lost(name: &str, lost: &[&str], notes: &mut Vec<Skip>) {
    if lost.is_empty() {
        return;
    }
    notes.push(Skip {
        at: name.to_owned(),
        reason: format!("the folder's {} were not imported", lost.join(" and ")),
    });
}

/// Read a Bruno collection directory. Each entry is a file's path relative to
/// the collection root (`/`-separated) and its text; the root's `bruno.json`
/// or `opencollection.yml` names the collection and decides which of the two
/// file shapes the rest of the tree is read as.
pub fn parse_collection(
    entries: &[(String, String)],
    fallback_name: &str,
) -> crate::Result<BulkImport> {
    let Some((marker, marker_text)) = entries.iter().find(|(path, _)| is_marker(path)) else {
        return Err(crate::Error::Other(format!(
            "bruno: {fallback_name} holds no bruno.json or opencollection.yml, so it is not a Bruno collection"
        )));
    };
    let bru = marker.eq_ignore_ascii_case("bruno.json");
    let document: Value = if bru {
        serde_json::from_str(marker_text)
            .map_err(|error| crate::Error::Other(format!("bruno: {error}")))?
    } else {
        yaml_to_json(marker_text, "bruno")?
    };
    if !bru {
        check_version(&document)?;
    }
    let name = if bru {
        document
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(fallback_name)
    } else {
        document
            .pointer("/info/name")
            .and_then(Value::as_str)
            .unwrap_or(fallback_name)
    };

    let mut result = BulkImport::default();
    let mut collection = defaults_of(&document, name);
    if let Some(environments) = document
        .pointer("/config/environments")
        .and_then(Value::as_array)
    {
        result.environments = environments
            .iter()
            .map(|row| environment_of(row, "Environment"))
            .collect();
    }

    let mut requests: Vec<(String, CollectionItem)> = Vec::new();
    let mut folders: HashMap<String, FolderMeta> = HashMap::new();
    for (path, text) in entries {
        let lower = path.to_ascii_lowercase();
        if is_marker(&lower) || !matches_mode(&lower, bru) {
            continue;
        }
        let file = file_name_of(path);
        let lower_file = file_name_of(&lower);
        let dir = parent_dir(path);
        if lower_file == "folder.bru" || lower_file == "folder.yml" || lower_file == "folder.yaml" {
            match folder_meta_of(path, text, &dir) {
                Ok(meta) => {
                    folders.insert(dir, meta);
                }
                Err(reason) => result.skipped.push(Skip {
                    at: path.clone(),
                    reason: reason.to_string(),
                }),
            }
            continue;
        }
        if lower_file == "collection.bru" {
            apply_collection_bru(&mut collection, text, name, &mut result.notes);
            continue;
        }
        match parse(text, &stem_of(file)) {
            Ok(bulk) => {
                for parsed in bulk.collections {
                    for item in parsed.items {
                        requests.push((dir.clone(), item));
                    }
                }
                result.environments.extend(bulk.environments);
                result.skipped.extend(bulk.skipped);
                result.notes.extend(bulk.notes);
            }
            Err(reason) => result.skipped.push(Skip {
                at: path.clone(),
                reason: reason.to_string(),
            }),
        }
    }

    collection.items = assemble("", requests, &folders, &mut result.notes);
    let empty = collection.items.is_empty()
        && collection.variables.is_empty()
        && matches!(collection.auth, Auth::None)
        && collection.headers.is_empty();
    if empty && result.environments.is_empty() {
        return Err(crate::Error::Other(format!(
            "bruno: {name} holds no requests"
        )));
    }
    if !empty {
        result.collections.push(collection);
    }
    Ok(result)
}

fn is_marker(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower == "bruno.json" || lower == "opencollection.yml" || lower == "opencollection.yaml"
}

/// Whether a path is one of the files the collection's marker says Bruno
/// wrote: `.bru` behind `bruno.json`, YAML behind `opencollection.yml`.
fn matches_mode(path: &str, bru: bool) -> bool {
    if bru {
        path.ends_with(".bru")
    } else {
        path.ends_with(".yml") || path.ends_with(".yaml")
    }
}

fn parent_dir(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(dir, _)| dir.to_owned())
        .unwrap_or_default()
}

fn file_name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn stem_of(file: &str) -> String {
    file.rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(file)
        .to_owned()
}

/// What a `folder.*` file says about the directory it sits in.
struct FolderMeta {
    name: String,
    notes: Vec<Skip>,
}

fn folder_meta_of(path: &str, text: &str, dir: &str) -> crate::Result<FolderMeta> {
    let fallback = dir.rsplit('/').next().unwrap_or(dir);
    if path.to_ascii_lowercase().ends_with(".bru") {
        let blocks = sections(text);
        let name = blocks
            .iter()
            .find(|section| section.name == "meta")
            .and_then(|meta| field(meta, "name"))
            .unwrap_or_else(|| fallback.to_owned());
        let mut lost = Vec::new();
        if blocks.iter().any(|section| section.name == "headers") {
            lost.push("headers");
        }
        if blocks
            .iter()
            .any(|section| section.name.starts_with("vars"))
        {
            lost.push("variables");
        }
        if blocks
            .iter()
            .any(|section| section.name == "auth" || section.name.starts_with("auth:"))
        {
            lost.push("auth");
        }
        let mut notes = Vec::new();
        note_lost(&name, &lost, &mut notes);
        return Ok(FolderMeta { name, notes });
    }
    let document = yaml_to_json(text, "bruno")?;
    let name = document
        .pointer("/info/name")
        .and_then(Value::as_str)
        .unwrap_or(fallback)
        .to_owned();
    let mut notes = Vec::new();
    note_lost(
        &name,
        &lost_folder_defaults(document.get("request")),
        &mut notes,
    );
    Ok(FolderMeta { name, notes })
}

/// `collection.bru` sets the defaults every request in the collection inherits.
fn apply_collection_bru(
    collection: &mut Collection,
    text: &str,
    name: &str,
    notes: &mut Vec<Skip>,
) {
    let blocks = sections(text);
    if let Some(vars) = blocks
        .iter()
        .find(|section| section.name == "vars")
        .or_else(|| {
            blocks
                .iter()
                .find(|section| section.name.starts_with("vars:"))
        })
    {
        collection.variables = kv_pairs(vars);
    }
    if let Some(headers) = blocks.iter().find(|section| section.name == "headers") {
        collection.headers = kv_pairs(headers);
    }
    let mode = blocks
        .iter()
        .find(|section| section.name == "auth")
        .and_then(|section| field(section, "mode"));
    let (auth, note) = auth_from(&blocks, mode);
    collection.auth = auth;
    if let Some(reason) = note {
        notes.push(Skip {
            at: name.to_owned(),
            reason,
        });
    }
}

/// The items directly under `dir`, each sub-directory named by its own
/// `folder.*` file when it has one.
fn assemble(
    dir: &str,
    requests: Vec<(String, CollectionItem)>,
    folders: &HashMap<String, FolderMeta>,
    notes: &mut Vec<Skip>,
) -> Vec<CollectionItem> {
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    let mut items = Vec::new();
    let mut children: Vec<String> = Vec::new();
    let mut deeper: Vec<(String, CollectionItem)> = Vec::new();
    for (path, item) in requests {
        if path == dir {
            items.push(item);
            continue;
        }
        let Some(rest) = path.strip_prefix(&prefix) else {
            continue;
        };
        let head = rest.split('/').next().unwrap_or("");
        if !head.is_empty() && !children.iter().any(|each| each == head) {
            children.push(head.to_owned());
        }
        deeper.push((path, item));
    }
    // A folder with a `folder.*` file but no requests still lands.
    for key in folders.keys() {
        if key == dir {
            continue;
        }
        let Some(rest) = key.strip_prefix(&prefix) else {
            continue;
        };
        let head = rest.split('/').next().unwrap_or("");
        if !head.is_empty() && !children.iter().any(|each| each == head) {
            children.push(head.to_owned());
        }
    }

    let mut out = items;
    for child in children {
        let child_dir = if dir.is_empty() {
            child.clone()
        } else {
            format!("{dir}/{child}")
        };
        let mut here = Vec::new();
        let mut rest = Vec::new();
        for entry in deeper {
            if entry.0 == child_dir || entry.0.starts_with(&format!("{child_dir}/")) {
                here.push(entry);
            } else {
                rest.push(entry);
            }
        }
        deeper = rest;
        let (name, lost) = match folders.get(&child_dir) {
            Some(meta) => (meta.name.clone(), meta.notes.clone()),
            None => (child, Vec::new()),
        };
        notes.extend(lost);
        let items = assemble(&child_dir, here, folders, notes);
        out.push(CollectionItem::Folder(Folder {
            id: new_id(),
            name,
            items,
        }));
    }
    out
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Method;

    /// A redacted take on the shape Bruno writes for one request.
    const REQUEST: &str = r#"
info:
  name: Get Subscription New SIT
  type: http
  seq: 16

http:
  method: GET
  url: http://api.test/ott/subscription?msisdn=628&partner=DISNEY
  headers:
    - name: accept
      value: application/json
  params:
    - name: msisdn
      value: "628"
      type: query
    - name: partner
      value: DISNEY
      type: query
    - name: skuGroup
      value: PREMIUM
      type: query
      disabled: true
  auth: inherit

settings:
  encodeUrl: true
  timeout: 0
  followRedirects: true
  maxRedirects: 5
"#;

    /// The older text shape: one `name {` block at column 0, rows inside.
    const BRU: &str = r#"meta {
  name: Get Users
  type: http
  seq: 1
}
get {
  url: {{host}}/users
  body: none
  auth: bearer
}
headers {
  Accept: application/json
  ~X-Disabled: no
}
params {
  page: 1
}
auth:bearer {
  token: {{token}}
}
"#;

    fn only_request(import: &BulkImport) -> &SavedRequest {
        let CollectionItem::Request(saved) = &import.collections[0].items[0] else {
            panic!("the collection holds the request");
        };
        saved
    }

    #[test]
    fn a_single_request_file_becomes_one_request() {
        let import = parse(REQUEST, "file.yml").unwrap();
        let collection = import.collections.first().expect("one collection");
        assert_eq!(collection.name, "Get Subscription New SIT");
        let saved = only_request(&import);
        assert_eq!(saved.request.method, Method::Get);
        assert_eq!(saved.request.url, "http://api.test/ott/subscription");
        assert_eq!(saved.request.follow_redirects, Some(true));
        assert_eq!(saved.request.timeout_ms, None, "zero means no timeout");
        assert_eq!(saved.request.headers[0].key, "accept");
    }

    /// The URL and `params` both list the query, so merging must not send every
    /// row twice; a disabled row stays present but off.
    #[test]
    fn the_query_is_merged_and_disabled_rows_stay_disabled() {
        let import = parse(REQUEST, "file.yml").unwrap();
        let saved = only_request(&import);
        assert_eq!(saved.request.params.len(), 3);
        let msisdn = saved
            .request
            .params
            .iter()
            .find(|row| row.key == "msisdn")
            .expect("msisdn");
        assert_eq!(msisdn.value, "628");
        let sku = saved
            .request
            .params
            .iter()
            .find(|row| row.key == "skuGroup")
            .expect("skuGroup");
        assert!(!sku.enabled);
    }

    #[test]
    fn inherited_auth_imports_as_an_inherit_state() {
        let import = parse(REQUEST, "file.yml").unwrap();
        let saved = only_request(&import);
        assert!(matches!(saved.request.auth, Auth::Inherit));
        assert!(import.notes.is_empty());
    }

    #[test]
    fn a_body_is_read_from_its_type() {
        let yaml = r#"
info: { name: Create }
http:
  method: POST
  url: https://api.test/items
  body:
    type: json
    json:
      name: widget
"#;
        let import = parse(yaml, "create.yml").unwrap();
        match &only_request(&import).request.body {
            Body::Raw { mime, text } => {
                assert_eq!(mime, "application/json");
                assert!(text.contains("\"widget\""), "{text}");
            }
            other => panic!("expected a raw body, got {other:?}"),
        }
    }

    #[test]
    fn a_bru_text_request_becomes_one_request() {
        let import = parse(BRU, "get.bru").unwrap();
        let collection = import.collections.first().expect("one collection");
        assert_eq!(collection.name, "Get Users");
        let request = &only_request(&import).request;
        assert_eq!(request.method, Method::Get);
        assert_eq!(request.url, "{{host}}/users");
        assert_eq!(request.headers[0].key, "Accept");
        assert!(
            !request.headers[1].enabled,
            "a `~` row stays in the file and arrives off"
        );
        assert_eq!(request.params, vec![Kv::new("page", "1")]);
        assert!(matches!(request.auth, Auth::Bearer { ref token } if token == "{{token}}"));
    }

    #[test]
    fn a_bru_body_lands_with_its_indent_removed() {
        let text = r#"meta {
  name: Create
}
post {
  url: https://api.test/items
  body: json
}
body:json {
  {
    "name": "widget"
  }
}
"#;
        let import = parse(text, "create.bru").unwrap();
        match &only_request(&import).request.body {
            Body::Raw { mime, text } => {
                assert_eq!(mime, "application/json");
                assert_eq!(text, "{\n  \"name\": \"widget\"\n}");
            }
            other => panic!("expected a raw body, got {other:?}"),
        }
    }

    /// A body kind this build cannot send lands the request without the body,
    /// and the report names the kind rather than the body vanishing quietly.
    #[test]
    fn an_unsupported_bru_body_kind_is_named() {
        let text = "meta {\n  name: Query\n}\npost {\n  url: https://x.test/q\n  body: sparql\n}\nbody:sparql {\n  { ?s ?p ?o }\n}\n";
        let import = parse(text, "query.bru").unwrap();
        assert!(
            matches!(only_request(&import).request.body, Body::None),
            "the body cannot be sent, so it does not land as one"
        );
        assert_eq!(import.notes.len(), 1);
        assert_eq!(import.notes[0].at, "Query");
        assert!(
            import.notes[0].reason.contains("sparql"),
            "{:?}",
            import.notes
        );
    }

    #[test]
    fn a_bru_environment_file_becomes_an_environment() {
        let text = "vars {\n  token: sample\n  ~off: no\n}\n";
        let import = parse(text, "Local.bru").unwrap();
        assert!(import.collections.is_empty());
        assert_eq!(import.environments.len(), 1);
        assert_eq!(import.environments[0].name, "Local");
        assert_eq!(import.environments[0].vars[0], Kv::new("token", "sample"));
        assert!(!import.environments[0].vars[1].enabled);
    }

    #[test]
    fn a_bru_folder_file_says_what_it_is() {
        let error = parse("meta {\n  name: Users\n}\n", "folder.bru").unwrap_err();
        assert!(error.to_string().contains("names a folder"), "{error}");
    }

    #[test]
    fn a_bru_collection_file_is_not_mistaken_for_a_request() {
        let text = "auth {\n  mode: bearer\n}\nauth:bearer {\n  token: {{token}}\n}\n";
        let error = parse(text, "collection.bru").unwrap_err();
        assert!(
            error.to_string().contains("collection configuration"),
            "{error}"
        );
    }

    #[test]
    fn a_bru_file_with_no_method_and_no_vars_is_named() {
        let error = parse("docs {\n  # nothing to send\n}\n", "notes.bru").unwrap_err();
        assert!(error.to_string().contains("no HTTP method"), "{error}");
    }

    /// The bundled single-file export: the whole tree under `items`, the
    /// collection's own defaults under `request`.
    #[test]
    fn a_bundled_opencollection_becomes_one_collection() {
        let text = r#"
opencollection: 1.0.0
info:
  name: Directory YAML
request:
  variables:
    - name: host
      value: https://example.com
  headers:
    - name: Accept
      value: application/json
items:
  - info: { name: Ping, type: http }
    http:
      method: GET
      url: "{{host}}/ping"
  - info: { name: Users, type: folder }
    items:
      - info: { name: Get Users, type: http }
        http:
          method: GET
          url: "{{host}}/users"
"#;
        let import = parse(text, "opencollection.yml").unwrap();
        assert_eq!(import.collections.len(), 1);
        let collection = &import.collections[0];
        assert_eq!(collection.name, "Directory YAML");
        assert_eq!(
            collection.variables,
            vec![Kv::new("host", "https://example.com")]
        );
        assert_eq!(collection.headers[0].key, "Accept");
        assert_eq!(collection.items.len(), 2);
        let CollectionItem::Folder(folder) = &collection.items[1] else {
            panic!("expected the folder");
        };
        assert_eq!(folder.name, "Users");
        assert_eq!(folder.items.len(), 1);
    }

    #[test]
    fn an_opencollection_marker_without_items_says_what_to_pick() {
        let text = "opencollection: \"1.0.0\"\ninfo:\n  name: ymlcollection\n";
        let error = parse(text, "opencollection.yml").unwrap_err();
        assert!(error.to_string().contains("pick the folder"), "{error}");
    }

    #[test]
    fn an_unsupported_opencollection_version_is_named() {
        let error = parse(
            "opencollection: 2.0.0\ninfo:\n  name: x\n",
            "opencollection.yml",
        )
        .unwrap_err();
        assert!(error.to_string().contains("2.0.0"), "{error}");
    }

    /// A `bruno.json` collection: the requests sit in sub-folders, so the
    /// directory comes back as one collection with the tree under it.
    fn collection_entries() -> Vec<(String, String)> {
        vec![
            (
                "bruno.json".to_owned(),
                r#"{"version":"1","name":"Legacy Bruno","type":"collection"}"#.to_owned(),
            ),
            (
                "collection.bru".to_owned(),
                "vars:pre-request {\n  host: https://example.com\n}\nauth {\n  mode: bearer\n}\nauth:bearer {\n  token: {{token}}\n}\n".to_owned(),
            ),
            ("Users/folder.bru".to_owned(), "meta {\n  name: Users\n}\n".to_owned()),
            (
                "Users/get.bru".to_owned(),
                "meta {\n  name: Get Users\n}\nget {\n  url: {{host}}/users\n  auth: inherit\n}\n".to_owned(),
            ),
            (
                "Users/admin/folder.bru".to_owned(),
                "meta {\n  name: Admin\n}\n".to_owned(),
            ),
            (
                "Users/admin/delete.bru".to_owned(),
                "meta {\n  name: Delete User\n}\ndelete {\n  url: {{host}}/users/:id\n}\n".to_owned(),
            ),
            (
                "environments/Local.bru".to_owned(),
                "vars {\n  token: sample\n}\n".to_owned(),
            ),
        ]
    }

    #[test]
    fn a_collection_directory_becomes_one_collection_with_its_folders() {
        let import = parse_collection(&collection_entries(), "Demo").unwrap();
        assert_eq!(import.collections.len(), 1);
        let collection = &import.collections[0];
        assert_eq!(collection.name, "Legacy Bruno");
        assert_eq!(
            collection.variables,
            vec![Kv::new("host", "https://example.com")]
        );
        assert!(
            matches!(collection.auth, Auth::Bearer { ref token } if token == "{{token}}"),
            "{:?}",
            collection.auth
        );

        let CollectionItem::Folder(users) = &collection.items[0] else {
            panic!("expected the Users folder");
        };
        assert_eq!(users.name, "Users");
        assert_eq!(users.items.len(), 2, "the request and the Admin folder");
        let CollectionItem::Request(saved) = &users.items[0] else {
            panic!("expected the request");
        };
        assert_eq!(saved.request.url, "{{host}}/users");
        assert!(matches!(saved.request.auth, Auth::Inherit));

        let CollectionItem::Folder(admin) = &users.items[1] else {
            panic!("expected the Admin folder");
        };
        assert_eq!(admin.name, "Admin");
        let CollectionItem::Request(delete) = &admin.items[0] else {
            panic!("expected the request");
        };
        assert_eq!(delete.request.method, Method::Delete);

        assert_eq!(import.environments.len(), 1);
        assert_eq!(import.environments[0].name, "Local");
    }

    #[test]
    fn an_opencollection_directory_is_read_as_one_collection() {
        let entries = vec![
            (
                "opencollection.yml".to_owned(),
                "opencollection: \"1.0.0\"\ninfo:\n  name: ymlcollection\n".to_owned(),
            ),
            (
                "folder_1/folder.yml".to_owned(),
                "info:\n  name: folder_1\n  type: folder\n".to_owned(),
            ),
            (
                "folder_1/request_1.yml".to_owned(),
                "info:\n  name: request_1\n  type: http\nhttp:\n  method: GET\n  url: https://api.example.com/one\n".to_owned(),
            ),
            (
                "request_2.yml".to_owned(),
                "info:\n  name: request_2\n  type: http\nhttp:\n  method: GET\n  url: https://api.example.com/two\n".to_owned(),
            ),
        ];
        let import = parse_collection(&entries, "yaml-docs").unwrap();
        let collection = &import.collections[0];
        assert_eq!(collection.name, "ymlcollection");
        assert_eq!(collection.items.len(), 2);
        let CollectionItem::Request(root) = &collection.items[0] else {
            panic!("expected the root request");
        };
        assert_eq!(root.request.url, "https://api.example.com/two");
        let CollectionItem::Folder(folder) = &collection.items[1] else {
            panic!("expected the folder");
        };
        assert_eq!(folder.name, "folder_1");
        assert_eq!(folder.items.len(), 1);
    }

    #[test]
    fn a_directory_without_a_marker_is_refused() {
        let entries = vec![(
            "Users/get.bru".to_owned(),
            "meta {\n  name: R\n}\nget {\n  url: https://x.test\n}\n".to_owned(),
        )];
        let error = parse_collection(&entries, "Demo").unwrap_err();
        assert!(
            error.to_string().contains("not a Bruno collection"),
            "{error}"
        );
    }

    #[test]
    fn a_collection_directory_that_holds_nothing_says_so() {
        let entries = vec![(
            "bruno.json".to_owned(),
            r#"{"version":"1","name":"Empty","type":"collection"}"#.to_owned(),
        )];
        let error = parse_collection(&entries, "Demo").unwrap_err();
        assert!(error.to_string().contains("holds no requests"), "{error}");
    }
}
