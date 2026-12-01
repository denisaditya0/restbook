//! HTTP Digest access authentication (RFC 7616).
//!
//! The server answers the first request with `401` and a `WWW-Authenticate`
//! challenge; the credentials answer the *second* request, hashed with the
//! nonce the server chose. That round trip belongs to the transport, so the only
//! thing here is pure: parse the challenge, and compute the `Authorization`
//! value that answers it.
//!
//! `qop=auth` and `qop=auth-int` are both implemented. `-sess` variants fold the
//! client nonce into `HA1`, as the RFC requires.

use md5::Md5;
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::error::{Error, Result};

/// The algorithm a challenge names. MD5 is what an omitted `algorithm` means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algorithm {
    Md5,
    Md5Sess,
    Sha256,
    Sha256Sess,
}

impl Algorithm {
    fn parse(value: Option<&str>) -> Option<Self> {
        match value.unwrap_or("MD5").to_ascii_uppercase().as_str() {
            "MD5" => Some(Algorithm::Md5),
            "MD5-SESS" => Some(Algorithm::Md5Sess),
            "SHA-256" => Some(Algorithm::Sha256),
            "SHA-256-SESS" => Some(Algorithm::Sha256Sess),
            _ => None,
        }
    }

    /// The `algorithm` value the client echoes back.
    pub fn name(self) -> &'static str {
        match self {
            Algorithm::Md5 => "MD5",
            Algorithm::Md5Sess => "MD5-sess",
            Algorithm::Sha256 => "SHA-256",
            Algorithm::Sha256Sess => "SHA-256-sess",
        }
    }

    fn is_session(self) -> bool {
        matches!(self, Algorithm::Md5Sess | Algorithm::Sha256Sess)
    }

    /// The hash RFC 7616 names. MD5 is weak for *storing* a password, which is
    /// not what this is: the digest is the on-the-wire proof for one nonce, and
    /// the server keeps its own `HA1`. A scanner flags it anyway; the protocol
    /// leaves no choice.
    fn hash(self, input: &[u8]) -> String {
        match self {
            Algorithm::Md5 | Algorithm::Md5Sess => hex(&Md5::digest(input)),
            Algorithm::Sha256 | Algorithm::Sha256Sess => hex(&Sha256::digest(input)),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The `qop` the server is willing to accept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Qop {
    Auth,
    AuthInt,
}

impl Qop {
    fn as_str(self) -> &'static str {
        match self {
            Qop::Auth => "auth",
            Qop::AuthInt => "auth-int",
        }
    }
}

/// A parsed `WWW-Authenticate: Digest …` challenge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Challenge {
    pub realm: String,
    pub nonce: String,
    pub opaque: Option<String>,
    pub algorithm: Algorithm,
    /// Empty for the legacy form, which predates `qop` and sends no nonce count.
    pub qop: Vec<Qop>,
}

impl Challenge {
    /// A challenge this client can answer, or `None` for another scheme, a
    /// challenge without a nonce, or an algorithm outside RFC 7616's MD5 and
    /// SHA-256 families.
    pub fn parse(header: &str) -> Option<Self> {
        let (scheme, rest) = header.trim().split_once(' ')?;
        if !scheme.eq_ignore_ascii_case("digest") {
            return None;
        }

        let mut realm = None;
        let mut nonce = None;
        let mut opaque = None;
        let mut algorithm = None;
        let mut qop = Vec::new();

        for (key, value) in params(rest) {
            match key.as_str() {
                "realm" => realm = Some(value),
                "nonce" => nonce = Some(value),
                "opaque" => opaque = Some(value),
                "algorithm" => algorithm = Some(value),
                "qop" => {
                    qop = value
                        .split(',')
                        .filter_map(|each| match each.trim().to_ascii_lowercase().as_str() {
                            "auth" => Some(Qop::Auth),
                            "auth-int" => Some(Qop::AuthInt),
                            _ => None,
                        })
                        .collect()
                }
                _ => {}
            }
        }

        Some(Challenge {
            realm: realm?,
            nonce: nonce?,
            opaque,
            algorithm: Algorithm::parse(algorithm.as_deref())?,
            qop,
        })
    }

    /// The `Authorization` value for one request, with a fresh client nonce.
    ///
    /// `body` is the request body when the challenge asks for `auth-int`; the
    /// transport passes it because only it can materialize a streamed upload.
    pub fn respond(
        &self,
        credentials: &DigestCredentials,
        method: &str,
        uri: &str,
        body: Option<&[u8]>,
    ) -> Result<String> {
        let cnonce = Uuid::new_v4().simple().to_string();
        self.respond_with(credentials, method, uri, &cnonce, 1, body)
    }

    /// The same, with the client nonce and count fixed, so a test can pin the
    /// RFC's own vectors.
    pub fn respond_with(
        &self,
        credentials: &DigestCredentials,
        method: &str,
        uri: &str,
        cnonce: &str,
        nc: u32,
        body: Option<&[u8]>,
    ) -> Result<String> {
        let (response, qop) = self.compute(credentials, method, uri, cnonce, nc, body)?;

        let mut header = format!(
            "Digest username=\"{}\", realm=\"{}\", nonce=\"{}\", uri=\"{}\"",
            quote(&credentials.username),
            quote(&self.realm),
            quote(&self.nonce),
            quote(uri),
        );
        if let Some(qop) = qop {
            header.push_str(&format!(
                ", qop={}, nc={nc:08x}, cnonce=\"{}\"",
                qop.as_str(),
                quote(cnonce)
            ));
        }
        header.push_str(&format!(", response=\"{response}\""));
        if let Some(opaque) = &self.opaque {
            header.push_str(&format!(", opaque=\"{}\"", quote(opaque)));
        }
        header.push_str(&format!(", algorithm={}", self.algorithm.name()));

        Ok(header)
    }

    /// Whether `authorization` is a valid answer to this challenge.
    ///
    /// The server side of the same computation: the response is re-derived from
    /// the client's nonce count and client nonce rather than trusted. Used by
    /// the sample server, so the round trip has something real to pass.
    pub fn verify(
        &self,
        authorization: &str,
        method: &str,
        credentials: &DigestCredentials,
        body: Option<&[u8]>,
    ) -> Result<bool> {
        let Some((scheme, rest)) = authorization.trim().split_once(' ') else {
            return Ok(false);
        };
        if !scheme.eq_ignore_ascii_case("digest") {
            return Ok(false);
        }

        let mut username = None;
        let mut uri = None;
        let mut response = None;
        let mut cnonce = None;
        let mut nc = None;
        for (key, value) in params(rest) {
            match key.as_str() {
                "username" => username = Some(value),
                "uri" => uri = Some(value),
                "response" => response = Some(value),
                "cnonce" => cnonce = Some(value),
                "nc" => nc = u32::from_str_radix(&value, 16).ok(),
                _ => {}
            }
        }

        let (Some(username), Some(uri), Some(response), Some(cnonce), Some(nc)) =
            (username, uri, response, cnonce, nc)
        else {
            return Ok(false);
        };
        if username != credentials.username {
            return Ok(false);
        }

        let (expected, _) = self.compute(credentials, method, &uri, &cnonce, nc, body)?;
        Ok(expected == response.to_ascii_lowercase())
    }

    /// The response value and the `qop` it was computed with.
    fn compute(
        &self,
        credentials: &DigestCredentials,
        method: &str,
        uri: &str,
        cnonce: &str,
        nc: u32,
        body: Option<&[u8]>,
    ) -> Result<(String, Option<Qop>)> {
        let qop = self.preferred_qop()?;

        let mut ha1 = self.algorithm.hash(
            format!(
                "{}:{}:{}",
                credentials.username, self.realm, credentials.password
            )
            .as_bytes(),
        );
        if self.algorithm.is_session() {
            ha1 = self
                .algorithm
                .hash(format!("{ha1}:{}:{cnonce}", self.nonce).as_bytes());
        }

        let ha2 = match qop {
            Some(Qop::AuthInt) => {
                let body = body.ok_or_else(|| {
                    Error::Digest(
                        "the challenge asks for `auth-int`, which needs the body up front"
                            .to_owned(),
                    )
                })?;
                self.algorithm
                    .hash(format!("{method}:{uri}:{}", self.algorithm.hash(body)).as_bytes())
            }
            _ => self.algorithm.hash(format!("{method}:{uri}").as_bytes()),
        };

        let response = match qop {
            Some(qop) => self.algorithm.hash(
                format!(
                    "{ha1}:{}:{nc:08x}:{cnonce}:{}:{ha2}",
                    self.nonce,
                    qop.as_str()
                )
                .as_bytes(),
            ),
            None => self
                .algorithm
                .hash(format!("{ha1}:{}:{ha2}", self.nonce).as_bytes()),
        };

        Ok((response, qop))
    }

    /// `auth` wins when the server offers both: it is what every client
    /// implements, and `auth-int` would hash the body for no gain.
    fn preferred_qop(&self) -> Result<Option<Qop>> {
        if self.qop.contains(&Qop::Auth) {
            return Ok(Some(Qop::Auth));
        }
        match self.qop.first() {
            Some(Qop::AuthInt) => Ok(Some(Qop::AuthInt)),
            Some(Qop::Auth) => Ok(Some(Qop::Auth)),
            None => Ok(None),
        }
    }
}

/// The username and password a Digest request answers with. Nothing else from
/// the request is needed, which is why the transport can hold this and the
/// model's `Auth` stays a plain value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestCredentials {
    pub username: String,
    pub password: String,
}

/// Quote-escape a value for the header, per RFC 7235's `quoted-string`.
fn quote(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// `key=value` pairs, where a value may be quoted (and contain commas) or bare.
fn params(input: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = input.trim().trim_start_matches(',').trim_start();

    while !rest.is_empty() {
        let Some(equals) = rest.find('=') else {
            break;
        };
        let key = rest[..equals].trim().to_ascii_lowercase();
        rest = rest[equals + 1..].trim_start();

        let value = if let Some(quoted) = rest.strip_prefix('"') {
            let mut value = String::new();
            let mut chars = quoted.char_indices();
            let mut end = None;
            while let Some((index, ch)) = chars.next() {
                match ch {
                    '\\' => {
                        if let Some((_, escaped)) = chars.next() {
                            value.push(escaped);
                        }
                    }
                    '"' => {
                        end = Some(index + 1);
                        break;
                    }
                    other => value.push(other),
                }
            }
            let Some(end) = end else {
                break;
            };
            rest = quoted[end..].trim_start();
            value
        } else {
            let comma = rest.find(',').unwrap_or(rest.len());
            let value = rest[..comma].trim().to_owned();
            rest = rest[comma..].trim_start();
            value
        };

        out.push((key, value));
        rest = rest.trim_start_matches(',').trim_start();
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials(username: &str, password: &str) -> DigestCredentials {
        DigestCredentials {
            username: username.to_owned(),
            password: password.to_owned(),
        }
    }

    /// RFC 7616 §3.9.1: the MD5 example, verbatim.
    #[test]
    fn the_rfc_md5_vector_answers_itself() {
        let challenge = Challenge::parse(
            "Digest realm=\"http-auth@example.org\", \
             qop=\"auth, auth-int\", \
             algorithm=MD5, \
             nonce=\"7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v\", \
             opaque=\"FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS\"",
        )
        .expect("a digest challenge");

        let header = challenge
            .respond_with(
                &credentials("Mufasa", "Circle of Life"),
                "GET",
                "/dir/index.html",
                "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ",
                1,
                None,
            )
            .unwrap();

        assert!(
            header.contains("response=\"8ca523f5e9506fed4657c9700eebdbec\""),
            "{header}"
        );
        assert!(header.contains("qop=auth,"), "{header}");
        assert!(header.contains("nc=00000001"), "{header}");
        assert!(header.contains("algorithm=MD5"), "{header}");
        assert!(
            header.contains("opaque=\"FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS\""),
            "{header}"
        );
    }

    /// RFC 7616 §3.9.1: the SHA-256 example.
    #[test]
    fn the_rfc_sha256_vector_answers_itself() {
        let challenge = Challenge::parse(
            "Digest realm=\"http-auth@example.org\", \
             qop=\"auth, auth-int\", \
             algorithm=SHA-256, \
             nonce=\"7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v\", \
             opaque=\"FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS\"",
        )
        .expect("a digest challenge");

        let header = challenge
            .respond_with(
                &credentials("Mufasa", "Circle of Life"),
                "GET",
                "/dir/index.html",
                "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ",
                1,
                None,
            )
            .unwrap();

        assert!(
            header.contains(
                "response=\"753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1\""
            ),
            "{header}"
        );
        assert!(header.contains("algorithm=SHA-256"), "{header}");
    }

    #[test]
    fn a_legacy_challenge_has_no_qop_and_no_nonce_count() {
        let challenge =
            Challenge::parse("Digest realm=\"r\", nonce=\"n\"").expect("a digest challenge");
        assert!(challenge.qop.is_empty());

        let header = challenge
            .respond_with(&credentials("u", "p"), "GET", "/x", "cnonce", 1, None)
            .unwrap();
        assert!(!header.contains("qop="), "{header}");
        assert!(!header.contains("nc="), "{header}");
        assert!(header.contains("algorithm=MD5"), "{header}");
    }

    #[test]
    fn a_session_algorithm_folds_the_nonce_into_ha1() {
        let plain = Challenge::parse("Digest realm=\"r\", nonce=\"n\", algorithm=MD5")
            .unwrap()
            .respond_with(&credentials("u", "p"), "GET", "/x", "abc", 1, None)
            .unwrap();
        let session = Challenge::parse("Digest realm=\"r\", nonce=\"n\", algorithm=MD5-sess")
            .unwrap()
            .respond_with(&credentials("u", "p"), "GET", "/x", "abc", 1, None)
            .unwrap();

        assert_ne!(plain, session);
        assert!(session.contains("algorithm=MD5-sess"), "{session}");
    }

    #[test]
    fn auth_int_hashes_the_body_and_needs_it() {
        let challenge = Challenge::parse("Digest realm=\"r\", nonce=\"n\", qop=auth-int").unwrap();

        let with_body = challenge
            .respond_with(
                &credentials("u", "p"),
                "POST",
                "/x",
                "abc",
                1,
                Some(b"hello"),
            )
            .unwrap();
        assert!(with_body.contains("qop=auth-int"), "{with_body}");

        let missing = challenge
            .respond_with(&credentials("u", "p"), "POST", "/x", "abc", 1, None)
            .unwrap_err();
        assert!(matches!(missing, Error::Digest(_)));
    }

    #[test]
    fn auth_wins_when_the_server_offers_both() {
        let challenge =
            Challenge::parse("Digest realm=\"r\", nonce=\"n\", qop=\"auth-int, auth\"").unwrap();
        let header = challenge
            .respond_with(&credentials("u", "p"), "GET", "/x", "abc", 1, None)
            .unwrap();
        assert!(header.contains("qop=auth,"), "{header}");
    }

    #[test]
    fn another_scheme_or_a_broken_challenge_is_not_ours() {
        assert!(Challenge::parse("Basic realm=\"r\"").is_none());
        assert!(Challenge::parse("Digest realm=\"r\"").is_none(), "no nonce");
        assert!(Challenge::parse("Digest nonce=\"n\"").is_none(), "no realm");
        assert!(
            Challenge::parse("Digest realm=\"r\", nonce=\"n\", algorithm=SHA-512-256").is_none(),
            "an algorithm we cannot compute"
        );
    }

    #[test]
    fn a_quoted_value_may_hold_a_comma_and_an_escape() {
        let challenge =
            Challenge::parse("Digest realm=\"a, b\", nonce=\"n\", opaque=\"say \\\"hi\\\"\"")
                .unwrap();

        assert_eq!(challenge.realm, "a, b");
        assert_eq!(challenge.opaque.as_deref(), Some("say \"hi\""));
    }

    #[test]
    fn a_client_header_verifies_and_a_wrong_password_does_not() {
        let challenge = Challenge::parse(
            "Digest realm=\"restbook\", qop=\"auth\", nonce=\"abc\", algorithm=MD5",
        )
        .unwrap();
        let good = credentials("u", "p");

        let header = challenge
            .respond_with(&good, "GET", "/x?a=1", "cnonce", 1, None)
            .unwrap();
        assert!(challenge.verify(&header, "GET", &good, None).unwrap());

        // A different password, method, or uri is a different response.
        assert!(!challenge
            .verify(&header, "GET", &credentials("u", "wrong"), None)
            .unwrap());
        assert!(!challenge.verify(&header, "POST", &good, None).unwrap());

        // Another scheme, or a header missing a field, is not an answer.
        assert!(!challenge.verify("Basic abc", "GET", &good, None).unwrap());
        assert!(!challenge
            .verify("Digest username=\"u\"", "GET", &good, None)
            .unwrap());
    }

    #[test]
    fn a_credential_is_quote_escaped_into_the_header() {
        let challenge = Challenge::parse("Digest realm=\"r\", nonce=\"n\"").unwrap();
        let header = challenge
            .respond_with(
                &credentials("we\\ird\"name", "p"),
                "GET",
                "/x",
                "abc",
                1,
                None,
            )
            .unwrap();

        assert!(
            header.contains("username=\"we\\\\ird\\\"name\""),
            "{header}"
        );
    }
}
