//! How answers go out: in which encoding a browser takes them
//! (`Accept-Encoding`), JSON compressed on its way, and files in large pieces.
//!
//! The desktop's own files are compressed by its build ([`crate::server`]) and
//! the files of app packages once per version ([`crate::apphost::copies`]).
//! Browsers offer brotli over HTTPS (and to this computer) only, so gzip is
//! what a page opened over plain HTTP in the local network gets.

use std::io::Write;

use axum::{
    body::{Body, Bytes, HttpBody},
    extract::Request,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::Next,
    response::Response,
};
use flate2::{write::GzEncoder, Compression};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio_util::io::ReaderStream;

/// A compressed form of a file or an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Encoding {
    Brotli,
    Gzip,
}

impl Encoding {
    /// Its name in `Accept-Encoding` and `Content-Encoding`.
    pub fn token(self) -> &'static str {
        match self {
            Self::Brotli => "br",
            Self::Gzip => "gzip",
        }
    }

    /// What a file kept in this form has at the end of its name.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Brotli => "br",
            Self::Gzip => "gz",
        }
    }

    /// Say that `headers` belong to a body in this form.
    pub fn mark(self, headers: &mut HeaderMap) {
        headers.insert(
            header::CONTENT_ENCODING,
            HeaderValue::from_static(self.token()),
        );
        vary(headers);
    }
}

/// Another browser may get this answer in another form: caches keep them apart.
pub fn vary(headers: &mut HeaderMap) {
    headers.append(header::VARY, HeaderValue::from_static("accept-encoding"));
}

/// The encodings a request takes, the smallest first.
pub fn accepted(headers: &HeaderMap) -> Vec<Encoding> {
    // `None`: not named. Named with `q=0` it is refused, also when `*` is not.
    let (mut brotli, mut gzip, mut others) = (None, None, false);
    for part in headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
    {
        let mut pieces = part.split(';').map(str::trim);
        let name = pieces.next().unwrap_or("");
        let taken = !pieces.any(|piece| {
            piece
                .split_once('=')
                .filter(|(key, _)| key.trim().eq_ignore_ascii_case("q"))
                .is_some_and(|(_, q)| q.trim().parse::<f32>().is_ok_and(|q| q <= 0.0))
        });
        if name.eq_ignore_ascii_case("br") {
            brotli = Some(taken);
        } else if name.eq_ignore_ascii_case("gzip") || name.eq_ignore_ascii_case("x-gzip") {
            gzip = Some(taken);
        } else if name == "*" {
            others = taken;
        }
    }
    let mut list = Vec::with_capacity(2);
    if brotli.unwrap_or(others) {
        list.push(Encoding::Brotli);
    }
    if gzip.unwrap_or(others) {
        list.push(Encoding::Gzip);
    }
    list
}

/// The most that is read from a file at once.
const PIECE: u64 = 256 * 1024;

/// A body of the next `length` bytes of `reader`. Every piece is a trip to
/// the thread that reads files and back, which costs more than reading: in
/// pieces of 4 KB a large file took ten times the processor's time.
pub fn body_of(reader: impl AsyncRead + Send + 'static, length: u64) -> Body {
    let piece = length.clamp(1, PIECE) as usize;
    Body::from_stream(ReaderStream::with_capacity(reader.take(length), piece))
}

/// Answers below this gain nothing.
const WORTH_IT: u64 = 1024;
/// Larger ones are not held in memory to be compressed.
const MOST: u64 = 16 * 1024 * 1024;

/// JSON answers compressed for the browsers that take it: a folder with
/// thousands of files is a megabyte of JSON and a tenth of it compressed.
///
/// Only whole answers of a known size: events, logs and what an app sends bit
/// by bit go out as they come. The answers with sign-in secrets
/// (`/api/auth/…`) stay as they are: the size of a compressed answer tells
/// something about what is in it.
pub async fn compress_json(request: Request, next: Next) -> Response {
    let wanted = accepted(request.headers()).contains(&Encoding::Gzip)
        && !request.uri().path().starts_with("/api/auth/");
    let response = next.run(request).await;
    if !wanted || !is_plain_json(&response) {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, MOST as usize).await {
        Ok(bytes) => bytes,
        // The program behind the answer went away in the middle of it.
        Err(error) => {
            tracing::debug!(%error, "an answer ended before its end");
            let mut failed = Response::new(Body::empty());
            *failed.status_mut() = StatusCode::BAD_GATEWAY;
            return failed;
        }
    };
    let Some(small) = gzip(&bytes) else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    Encoding::Gzip.mark(&mut parts.headers);
    parts
        .headers
        .insert(header::CONTENT_LENGTH, HeaderValue::from(small.len()));
    Response::from_parts(parts, Body::from(small))
}

/// Whether an answer is one [`compress_json`] may change.
fn is_plain_json(response: &Response) -> bool {
    let headers = response.headers();
    let json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            let kind = value.split(';').next().unwrap_or("").trim();
            kind.eq_ignore_ascii_case("application/json")
        });
    let left_alone = [
        header::CONTENT_ENCODING,
        header::CONTENT_RANGE,
        header::CONTENT_DISPOSITION,
        header::ETAG,
    ];
    json && response.status() != StatusCode::NO_CONTENT
        && !left_alone.iter().any(|name| headers.contains_key(name))
        && response
            .body()
            .size_hint()
            .exact()
            .is_some_and(|size| (WORTH_IT..=MOST).contains(&size))
}

/// `bytes` compressed, unless that does not make them smaller.
pub fn gzip(bytes: &[u8]) -> Option<Bytes> {
    let mut encoder = GzEncoder::new(Vec::with_capacity(bytes.len() / 4), Compression::new(5));
    encoder.write_all(bytes).ok()?;
    let small = encoder.finish().ok()?;
    (small.len() < bytes.len()).then(|| Bytes::from(small))
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use axum::{http::Request, middleware::from_fn, routing::get, Router};
    use tower::ServiceExt;

    use super::*;

    fn taking(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for one in value.split('|').filter(|one| !one.is_empty()) {
            headers.append(header::ACCEPT_ENCODING, one.parse().unwrap());
        }
        headers
    }

    #[test]
    fn a_browser_gets_the_smallest_form_it_takes() {
        use Encoding::{Brotli, Gzip};
        for (value, expected) in [
            ("gzip, deflate, br, zstd", vec![Brotli, Gzip]),
            ("gzip, deflate", vec![Gzip]),
            ("deflate|br;q=0.5", vec![Brotli]),
            ("BR, GZip ;q=1.0", vec![Brotli, Gzip]),
            ("", vec![]),
            ("identity", vec![]),
            ("*", vec![Brotli, Gzip]),
            ("br;q=0, *", vec![Gzip]),
            ("gzip;q=0.0, br", vec![Brotli]),
            ("*;q=0", vec![]),
            ("brotli, gzipped", vec![]),
        ] {
            assert_eq!(accepted(&taking(value)), expected, "{value:?}");
        }
    }

    fn app() -> Router {
        let list = || async { axum::Json(vec!["the same name again and again"; 400]) };
        Router::new()
            .route("/api/files", get(list))
            .route("/api/auth/me", get(list))
            .route("/api/small", get(|| async { axum::Json("few") }))
            .route(
                "/api/stream",
                get(|| async {
                    let parts = futures::stream::iter(
                        (0..200).map(|_| Ok::<_, std::io::Error>("[\"part of it\"]")),
                    );
                    let kind = [(header::CONTENT_TYPE, "application/json")];
                    (kind, Body::from_stream(parts))
                }),
            )
            .route(
                "/api/file",
                get(|| async {
                    let kind = [
                        (header::CONTENT_TYPE, "application/json"),
                        (header::CONTENT_DISPOSITION, "attachment"),
                    ];
                    (kind, "x".repeat(5000))
                }),
            )
            .route("/api/text", get(|| async { "x".repeat(5000) }))
            .layer(from_fn(compress_json))
    }

    async fn ask(path: &str, taken: &str) -> (HeaderMap, Vec<u8>) {
        let request = Request::get(path)
            .header(header::ACCEPT_ENCODING, taken)
            .body(Body::empty())
            .unwrap();
        let response = app().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX);
        (headers, body.await.unwrap().to_vec())
    }

    #[tokio::test]
    async fn json_goes_out_compressed_to_those_who_take_it() {
        let (plain, whole) = ask("/api/files", "identity").await;
        assert!(!plain.contains_key(header::CONTENT_ENCODING));
        let (headers, body) = ask("/api/files", "gzip, br").await;
        assert_eq!(headers[header::CONTENT_ENCODING], "gzip");
        assert_eq!(headers[header::VARY], "accept-encoding");
        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(headers[header::CONTENT_LENGTH], body.len().to_string());
        assert!(body.len() * 10 < whole.len(), "{}", body.len());
        let mut back = Vec::new();
        flate2::read::GzDecoder::new(&body[..])
            .read_to_end(&mut back)
            .unwrap();
        assert_eq!(back, whole);
    }

    #[tokio::test]
    async fn everything_else_goes_out_as_it_is() {
        for path in [
            "/api/auth/me",
            "/api/small",
            "/api/stream",
            "/api/file",
            "/api/text",
        ] {
            let (headers, body) = ask(path, "gzip, br").await;
            assert!(!headers.contains_key(header::CONTENT_ENCODING), "{path}");
            assert!(!body.is_empty());
        }
    }
}
