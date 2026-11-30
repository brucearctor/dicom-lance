use axum::http::Method;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Read = 1,
    Annotate = 2,
    Admin = 3,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Annotate => "annotate",
            Self::Admin => "admin",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "read" | "reader" | "viewer" => Ok(Self::Read),
            "annotate" | "annotator" | "curator" => Ok(Self::Annotate),
            "admin" | "administrator" => Ok(Self::Admin),
            other => Err(format!(
                "invalid role {other:?}: expected read, annotate, or admin"
            )),
        }
    }

    pub fn satisfies(self, required: Role) -> bool {
        self >= required
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthContext {
    pub role: Role,
    pub actor_fingerprint: Option<String>,
    pub auth_enabled: bool,
}

/// Compares bearer tokens in fixed time via SHA-256 digest folding.
pub fn constant_time_token_eq(expected: &str, candidate: &str) -> bool {
    let a = Sha256::digest(expected.as_bytes());
    let b = Sha256::digest(candidate.as_bytes());
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0 && expected.len() == candidate.len()
}

/// Computes a non-reversible audit identifier (`tok:<12-hex>`) from a bearer token.
pub fn token_fingerprint(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"dicom-lance-audit-actor:");
    hasher.update(token.as_bytes());
    let digest = hasher.finalize();
    format!(
        "tok:{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5]
    )
}

/// Evaluates `candidate` against all configured token tiers without short-circuiting.
/// Returns the highest matched `Role` (`Admin > Annotate > Read`) if any token matches.
pub fn authenticate_token(
    candidate: &str,
    legacy_admin: Option<&str>,
    read_tokens: &[String],
    annotate_tokens: &[String],
    admin_tokens: &[String],
) -> Option<Role> {
    let mut matched: Option<Role> = None;

    let mut check = |expected: &str, role: Role| {
        let trimmed = expected.trim();
        if !trimmed.is_empty() && constant_time_token_eq(trimmed, candidate) {
            matched = Some(match matched {
                Some(prev) if prev > role => prev,
                _ => role,
            });
        }
    };

    if let Some(tok) = legacy_admin {
        check(tok, Role::Admin);
    }
    for tok in admin_tokens {
        check(tok, Role::Admin);
    }
    for tok in annotate_tokens {
        check(tok, Role::Annotate);
    }
    for tok in read_tokens {
        check(tok, Role::Read);
    }

    matched
}

/// Determines the minimum required `Role` for an HTTP request path + method (default-deny).
pub fn required_role_for_request(method: &Method, path: &str) -> Role {
    if *method == Method::OPTIONS {
        return Role::Read;
    }

    if path == "/api/audit"
        || path.starts_with("/api/maintenance/")
        || path.starts_with("/api/ingest/")
        || path == "/api/cache/invalidate"
        || (path.starts_with("/api/jobs/") && path.ends_with("/cancel"))
        || *method == Method::DELETE
    {
        return Role::Admin;
    }

    if path == "/api/tags/bulk"
        || (path.starts_with("/api/studies/")
            && (path.ends_with("/tags")
                || path.ends_with("/measurements/sr")
                || path.ends_with("/route")))
        || (*method == Method::POST && path == "/dicomweb/studies")
    {
        return Role::Annotate;
    }

    if path == "/api/search"
        || path == "/api/search/by-image"
        || *method == Method::GET
        || *method == Method::HEAD
    {
        return Role::Read;
    }

    Role::Admin
}
