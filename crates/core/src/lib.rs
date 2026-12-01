//! Engine for restbook.
//!
//! This crate is UI-agnostic and owns no runtime. Everything that the desktop
//! shell needs flows through [`RequestDef`] -> [`prepare`] -> [`Transport`] ->
//! [`ResponseRecord`], with history persisted through [`Store`].

// Re-exported so the store crates can name `DateTime<Utc>` in the `Store`
// trait's retention method without each taking a direct `chrono` dependency.
pub use chrono;

pub mod chain;
pub mod digest;
pub mod error;
pub mod generator;
pub mod import;
pub mod kv_text;
pub mod model;
pub mod net;
pub mod oauth;
pub mod prepare;
pub mod query;
pub mod secrets;
pub mod store;
pub mod template;
pub mod testing;
pub mod transport;
pub mod vars;

pub use digest::{Challenge, DigestCredentials};
pub use error::{Error, Failure, FailureKind, Result};
pub use generator::Generators;
pub use model::{
    ApiKeyLocation, Auth, Body, Collection, CollectionItem, Environment, FileBody, Folder,
    FormPart, Kv, Method, RedirectHop, RequestDef, ResponseBody, ResponseRecord, SavedRequest,
};
pub use net::{ClientCert, NetworkConfig, Proxy};
pub use oauth::{
    parse_token_response, AuthorizationRequest, OAuthConfig, OAuthGrant, OAuthTransport, Pkce,
    TokenRequest, TokenResponse,
};
pub use prepare::{
    default_headers, prepare, Inherited, PartData, PreparedBody, PreparedPart, PreparedRequest,
};
pub use store::{
    Draft, HistoryCursor, HistoryEntry, HistoryFilter, HistoryHit, HistoryStats, Origin, Store,
};
pub use template::{chain_reference, reference_fields, resolve, VarContext};
pub use testing::FakeTransport;
pub use transport::{CancelToken, Progress, ProgressSnapshot, Transport};
pub use vars::{Preview, ResolvedVar, ScopedVars, VarPreview, VarScope};
