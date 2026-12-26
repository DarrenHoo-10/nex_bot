use super::ApiError;
use axum::{
    body::{Body, Bytes},
    extract::{FromRequest, FromRequestParts, Path, Query, Request},
    http::{header, request::Parts},
};
use core_domain::CoreError;
use futures_util::{Stream, StreamExt};
use http_body_util::BodyExt;
use serde::de::DeserializeOwned;
use std::error::Error;

#[derive(Clone, Copy)]
pub(super) struct BodyLimit(pub(super) usize);

/// Missing request context indicates a registration error. Keep type names
/// in server logs only, independent of the route's business error renderer.
pub struct Required<T>(pub T);

impl<S: Send + Sync, T: Clone + Send + Sync + 'static> FromRequestParts<S> for Required<T> {
    type Rejection = axum::response::Response;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<T>()
            .cloned()
            .map(Self)
            .ok_or_else(|| {
                eprintln!(
                    "ERROR: missing request context {} on {:?}",
                    std::any::type_name::<T>(),
                    parts.extensions.get::<core_wire::public::RouteId>()
                );
                super::errors::api(CoreError::MissingService)
            })
    }
}

pub struct LegacyPath<T>(pub T);
pub struct LegacyQuery<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned + Send> FromRequestParts<S> for LegacyPath<T> {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        Path::from_request_parts(parts, state)
            .await
            .map(|Path(value)| Self(value))
            .map_err(|_| ApiError(CoreError::Invalid))
    }
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for LegacyQuery<T> {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        Query::from_request_parts(parts, state)
            .await
            .map(|Query(value)| Self(value))
            .map_err(|_| ApiError(CoreError::Invalid))
    }
}

/// Lazy so a webhook can reject unknown monitors before *any* size check.
/// No buffering or content-length rejection until the caller asks to read.
pub struct BoundedBody {
    body: Body,
    limit: usize,
    length: Option<axum::http::HeaderValue>,
}
impl<S: Send + Sync> FromRequest<S> for BoundedBody {
    type Rejection = ApiError;
    async fn from_request(request: Request, _: &S) -> Result<Self, ApiError> {
        let (mut parts, body) = request.into_parts();
        let BodyLimit(limit) = parts
            .extensions
            .remove::<BodyLimit>()
            .ok_or(CoreError::Internal)?;
        Ok(Self {
            body,
            limit,
            length: parts.headers.remove(header::CONTENT_LENGTH),
        })
    }
}

impl BoundedBody {
    fn checked(self) -> Result<Body, ApiError> {
        if let Some(size) = self.length {
            let bytes = size
                .to_str()
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or(CoreError::MalformedBody)?;
            if bytes > self.limit as u64 {
                return Err(ApiError(CoreError::TooLarge));
            }
        }
        Ok(self.body)
    }

    pub async fn read(self) -> Result<Bytes, ApiError> {
        self.checked()?
            .collect()
            .await
            .map(|frames| frames.to_bytes())
            .map_err(body_error)
    }

    /// Preflight declared size before opening a sink. The route layer limits
    /// actual frames even without Content-Length. Discard partial writes on error.
    pub fn into_stream(
        self,
    ) -> Result<impl Stream<Item = Result<Bytes, ApiError>> + Send + 'static, ApiError> {
        Ok(self
            .checked()?
            .into_data_stream()
            .map(|chunk| chunk.map_err(body_error)))
    }
}

fn body_error(error: axum::Error) -> ApiError {
    if error
        .source()
        .is_some_and(|e| e.is::<http_body_util::LengthLimitError>())
    {
        ApiError(CoreError::TooLarge)
    } else {
        ApiError(CoreError::Internal)
    }
}

/// Keep exactly the bytes used for request digests and signature verification.
/// Ordinary JSON is object-only. Only the optional Vault reader accepts blanks.
pub struct LegacyJson<T, const OPTIONAL: bool = false> {
    pub value: T,
    pub raw: Bytes,
}

pub type VaultJson<T> = LegacyJson<T, true>;

impl<S: Send + Sync, T: DeserializeOwned, const OPTIONAL: bool> FromRequest<S>
    for LegacyJson<T, OPTIONAL>
{
    type Rejection = ApiError;
    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        let raw = BoundedBody::from_request(request, state)
            .await?
            .read()
            .await?;
        // Node decodes Buffer as UTF-8 with replacement before JSON.parse.
        let text = String::from_utf8_lossy(&raw);
        let input = if OPTIONAL {
            let trimmed = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
            if trimmed.is_empty() { "{}" } else { trimmed }
        } else {
            text.as_ref()
        };
        if !input.trim_start().starts_with('{') {
            return Err(ApiError(CoreError::MalformedBody));
        }
        let value = serde_json::from_str(input).map_err(|error| {
            // A type mismatch can precede a syntax error later in the same
            // object. Only valid JSON may receive a domain validation code.
            if error.is_data() && serde_json::from_str::<serde::de::IgnoredAny>(input).is_ok() {
                CoreError::Invalid
            } else {
                CoreError::MalformedBody
            }
        })?;
        Ok(Self { value, raw })
    }
}
