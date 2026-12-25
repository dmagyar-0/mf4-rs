//! Reading byte ranges of a URL.

use super::{ByteRangeReader, check_resource_size};
use crate::error::MdfError;

/// HTTP range-request reader using the synchronous [`ureq`] client.
///
/// Each [`ByteRangeReader::read_range`] call issues a single
/// `Range: bytes=A-B` GET request and expects an HTTP 206 response. The
/// underlying `ureq::Agent` is reused across calls so TCP keep-alive applies.
///
/// Wrap this in [`CachingRangeReader`](super::CachingRangeReader) when building an index, otherwise the
/// many small metadata reads will each become a separate round-trip.
#[cfg(feature = "http")]
pub struct HttpRangeReader {
    agent: ureq::Agent,
    url: String,
    request_count: u64,
    /// Size the resource must have (the size an index was built from). Every
    /// ranged response reports the resource's total size in `Content-Range`;
    /// a different total means the file behind the URL was replaced, and is
    /// refused instead of decoding bytes at offsets meant for another file.
    expected_size: Option<u64>,
}

#[cfg(feature = "http")]
impl std::fmt::Debug for HttpRangeReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpRangeReader")
            .field("url", &shown_url(&self.url))
            .field("requests", &self.request_count)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "http")]
impl HttpRangeReader {
    /// Read the file at `url` (`http://` or `https://`). Sends nothing yet.
    pub fn new(url: impl Into<String>) -> Result<Self, MdfError> {
        Ok(Self {
            agent: shared_http_agent()?,
            url: url.into(),
            request_count: 0,
            expected_size: None,
        })
    }

    /// Require every response to report a resource of `size` bytes (see
    /// [`MdfError::InvalidArgument`] for the mismatch error).
    pub fn expect_size(&mut self, size: u64) {
        self.expected_size = Some(size);
    }

    /// Fetch several byte ranges concurrently (up to
    /// [`MAX_PARALLEL_REQUESTS`] at a time) and return their bytes in order.
    ///
    /// Used by the batched read driver ([`MdfIndex`]'s URL reads): a round of
    /// a time-window search needs a few dozen small, independent ranges, and
    /// fetching them one after another would cost one round-trip each.
    pub(crate) fn read_ranges_parallel(&mut self, spans: &[(u64, u64)]) -> Result<Vec<Vec<u8>>, MdfError> {
        if spans.len() <= 1 {
            return spans.iter().map(|&(o, l)| self.read_range(o, l)).collect();
        }
        let (agent, url, expected) = (&self.agent, self.url.as_str(), self.expected_size);
        let mut out: Vec<Vec<u8>> = Vec::with_capacity(spans.len());
        for chunk in spans.chunks(MAX_PARALLEL_REQUESTS) {
            let results: Vec<Result<Vec<u8>, MdfError>> = std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|&(offset, length)| scope.spawn(move || http_get_range(agent, url, offset, length, expected)))
                    .collect();
                handles
                    .into_iter()
                    .map(|h| {
                        h.join()
                            .unwrap_or_else(|_| Err(MdfError::http("HTTP fetch thread panicked")))
                    })
                    .collect()
            });
            self.request_count += chunk.len() as u64;
            for r in results {
                out.push(r?);
            }
        }
        Ok(out)
    }

    /// Download the whole resource with one plain `GET`.
    pub(crate) fn fetch_all(&mut self) -> Result<Vec<u8>, MdfError> {
        use std::io::Read;
        self.request_count += 1;
        let (agent, url) = (&self.agent, self.url.as_str());
        with_retries(|| {
            let response = get(agent, url, None)?;
            let mut body = Vec::new();
            response
                .into_reader()
                .read_to_end(&mut body)
                .map_err(|e| HttpFailure::Transient(MdfError::IOError(e), None))?;
            Ok(body)
        })
    }

    /// Learn the resource's total size with a single-byte ranged GET.
    ///
    /// Uses `GET` with `Range: bytes=0-0` and parses the total length out of
    /// the `Content-Range: bytes 0-0/<total>` header, rather than issuing a
    /// `HEAD`. Presigned URLs (e.g. AWS S3) are signed for one specific HTTP
    /// method, so a `HEAD` against a GET-signed URL is rejected with 403; a
    /// ranged `GET` matches the method the data reads use.
    pub fn probe_size(&mut self) -> Result<u64, MdfError> {
        use std::io::Read;

        let (agent, url) = (&self.agent, self.url.as_str());
        let resp = with_retries(|| get(agent, url, Some("bytes=0-0")))?;
        self.request_count += 1;

        // Preferred: total size from the Content-Range header of a 206 response.
        let total = content_range_total(resp.header("Content-Range"));

        // Fallback: a server that ignores the Range header replies 200 with the
        // full body, in which case Content-Length is the total size. Drain the
        // body so the connection can be reused for keep-alive.
        let content_length = resp.header("Content-Length").and_then(|s| s.parse::<u64>().ok());
        let status = resp.status();
        let mut sink = Vec::new();
        let _ = resp.into_reader().take(1).read_to_end(&mut sink);

        if let Some(len) = total {
            // Limits on memory grow with the file size, so it must be possible.
            match len {
                0..=MAX_RESOURCE_SIZE => Ok(len),
                _ => Err(MdfError::http(format!(
                    "size probe: the server claims a size of {len} bytes"
                ))),
            }
        } else if status == 200 {
            content_length.ok_or_else(|| MdfError::http("size probe: server ignored Range and sent no Content-Length"))
        } else {
            Err(MdfError::http("size probe: 206 response missing Content-Range total"))
        }
    }

    /// Total number of HTTP requests issued by this reader.
    pub fn request_count(&self) -> u64 {
        self.request_count
    }
}

#[cfg(feature = "http")]
impl ByteRangeReader for HttpRangeReader {
    type Error = MdfError;

    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, MdfError> {
        let bytes = http_get_range(&self.agent, &self.url, offset, length, self.expected_size);
        if length > 0 {
            self.request_count += 1;
        }
        bytes
    }
}

/// Maximum concurrent range requests issued by
/// [`HttpRangeReader::read_ranges_parallel`].
#[cfg(feature = "http")]
const MAX_PARALLEL_REQUESTS: usize = 8;

/// Largest size a server may claim for a file (1 EiB).
#[cfg(feature = "http")]
const MAX_RESOURCE_SIZE: u64 = 1 << 60;

/// Redirects followed for one request.
#[cfg(feature = "http")]
const MAX_REDIRECTS: usize = 4;

/// `url` for messages: without query, fragment and user info, which may hold
/// credentials (a presigned URL's signature is its query).
#[cfg(feature = "http")]
fn shown_url(url: &str) -> String {
    let url = url.split(['?', '#']).next().unwrap_or_default();
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            format!("{scheme}://{}{path}", host.rsplit('@').next().unwrap_or_default())
        }
        None => url.to_string(),
    }
}

/// `GET url`, for the bytes `range` if given. Redirects are followed here:
/// ureq panics at one that names no host (`file:///x`).
#[cfg(feature = "http")]
fn send(agent: &ureq::Agent, url: &str, range: Option<&str>) -> Result<ureq::Response, HttpFailure> {
    let mut target = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        let mut request = agent.get(&target);
        if let Some(range) = range {
            request = request.set("Range", range);
        }
        let response = match request.call() {
            Ok(response) => response,
            Err(ureq::Error::Status(416, response)) => return Ok(response),
            Err(e) => return Err(classify_call_error(e, &target)),
        };
        let location = match response.status() {
            301 | 302 | 303 | 307 | 308 => response.header("Location"),
            _ => None,
        };
        let Some(location) = location else {
            return Ok(response);
        };
        let next = url::Url::parse(&target).and_then(|base| base.join(location));
        target = match next {
            Ok(next) if matches!(next.scheme(), "http" | "https") && next.has_host() => next.to_string(),
            _ => {
                return Err(HttpFailure::Fatal(MdfError::http(format!(
                    "{} redirects to an unusable address: {}",
                    shown_url(&target),
                    shown_url(location)
                ))));
            }
        };
    }
    Err(HttpFailure::Fatal(MdfError::http(format!(
        "too many redirects from {}",
        shown_url(url)
    ))))
}

/// [`send`], with a range past the end of the file (`416`) as an error.
#[cfg(feature = "http")]
fn get(agent: &ureq::Agent, url: &str, range: Option<&str>) -> Result<ureq::Response, HttpFailure> {
    match send(agent, url, range)? {
        response if response.status() == 416 => Err(HttpFailure::Fatal(MdfError::http_status(416, &shown_url(url)))),
        response => Ok(response),
    }
}

/// The process-wide HTTP agent shared by every [`HttpRangeReader`].
///
/// Building a TLS connector loads the system trust store, and each agent has
/// its own connection pool, so a fresh agent per read meant a fresh TCP + TLS
/// handshake for every `read()` / `values()` call. One shared agent keeps
/// connections alive across calls (and across indexes reading the same host).
#[cfg(feature = "http")]
fn shared_http_agent() -> Result<ureq::Agent, MdfError> {
    // Keyed by process id: a forked child (multiprocessing, DataLoader
    // workers) must not reuse the parent's pooled keep-alive sockets, or
    // several processes would interleave requests on one TCP stream.
    static AGENT: std::sync::Mutex<Option<(u32, ureq::Agent)>> = std::sync::Mutex::new(None);
    let pid = std::process::id();
    let mut slot = AGENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((owner, agent)) = slot.as_ref()
        && *owner == pid
    {
        return Ok(agent.clone());
    }
    // ureq's native-tls feature is not auto-wired (unlike rustls): the
    // connector must be constructed and attached explicitly, otherwise
    // HTTPS requests fail with "no TLS backend is configured".
    let connector = native_tls::TlsConnector::new().map_err(|e| MdfError::Http {
        message: format!("failed to init TLS backend: {e}"),
        status: None,
        source: Some(Box::new(e)),
    })?;
    let agent = ureq::AgentBuilder::new()
        .tls_connector(std::sync::Arc::new(connector))
        .max_idle_connections_per_host(MAX_PARALLEL_REQUESTS)
        // Without a read timeout a stalled connection would block a read
        // (and the Python caller) forever; a timed-out attempt is retried.
        .redirects(0) // see `send`
        .timeout_connect(HTTP_CONNECT_TIMEOUT)
        .timeout_read(HTTP_READ_TIMEOUT)
        .timeout_write(HTTP_READ_TIMEOUT)
        .build();
    *slot = Some((pid, agent.clone()));
    Ok(agent)
}

/// Time allowed to establish a connection.
#[cfg(feature = "http")]
const HTTP_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Longest wait for the next bytes of a response (a stall, not a slow
/// download: every socket read restarts it).
#[cfg(feature = "http")]
const HTTP_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Retries of a request that failed transiently (connection error, timeout,
/// `408` / `429` / `5xx`) before giving up.
#[cfg(feature = "http")]
const HTTP_MAX_RETRIES: u32 = 3;

/// Delay before the first retry; doubled for each further one.
#[cfg(feature = "http")]
const HTTP_RETRY_BASE_DELAY: std::time::Duration = std::time::Duration::from_millis(200);

/// Upper bound on a single retry delay, including a server's `Retry-After`.
#[cfg(feature = "http")]
const HTTP_MAX_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(10);

/// Outcome of one failed HTTP attempt.
#[cfg(feature = "http")]
enum HttpFailure {
    /// Worth retrying (connection error, timeout, throttling, server
    /// error), optionally after the delay the server asked for.
    Transient(MdfError, Option<std::time::Duration>),
    /// Retrying would not help (`404`, `403`, a wrong range, a replaced file).
    Fatal(MdfError),
}

/// Statuses that signal a temporary condition: request timeout, throttling
/// (S3 `503 SlowDown`, `429`) and server/gateway errors.
#[cfg(feature = "http")]
fn is_transient_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
}

/// A `Retry-After: <seconds>` header (the HTTP-date form is ignored).
#[cfg(feature = "http")]
fn retry_after(resp: &ureq::Response) -> Option<std::time::Duration> {
    resp.header("Retry-After")?
        .trim()
        .parse::<u64>()
        .ok()
        .map(std::time::Duration::from_secs)
}

/// Classify a failed `call()`: connection/IO errors and transient statuses
/// are retried; every other status and transport error is final.
#[cfg(feature = "http")]
fn classify_call_error(error: ureq::Error, url: &str) -> HttpFailure {
    let url = shown_url(url);
    match error {
        ureq::Error::Status(status, resp) if is_transient_status(status) => {
            let after = retry_after(&resp);
            HttpFailure::Transient(MdfError::http_status(status, &url), after)
        }
        ureq::Error::Status(status, _) => HttpFailure::Fatal(MdfError::http_status(status, &url)),
        ureq::Error::Transport(transport) => {
            let kind = transport.kind();
            // The text of `transport` itself holds the whole URL.
            let mut message = format!("HTTP request failed: {url}: {kind}");
            if let Some(detail) = transport.message() {
                message += &format!(": {detail}");
            }
            if let Some(cause) = std::error::Error::source(&transport) {
                message += &format!(": {cause}");
            }
            let hidden = Some(url.as_str()) != transport.url().map(|u| u.as_str());
            let error = MdfError::Http {
                message,
                status: None,
                source: (!hidden).then(|| Box::new(transport) as _),
            };
            // A dropped or refused connection is worth another try; a bad
            // URL, an unknown host or a proxy misconfiguration is not.
            match kind {
                ureq::ErrorKind::ConnectionFailed | ureq::ErrorKind::Io | ureq::ErrorKind::ProxyConnect => {
                    HttpFailure::Transient(error, None)
                }
                _ => HttpFailure::Fatal(error),
            }
        }
    }
}

/// Run `attempt` until it succeeds, fails for good, or has been retried
/// [`HTTP_MAX_RETRIES`] times, sleeping with exponential backoff (or the
/// server's `Retry-After`, capped) between attempts.
#[cfg(feature = "http")]
fn with_retries<T>(mut attempt: impl FnMut() -> Result<T, HttpFailure>) -> Result<T, MdfError> {
    let mut delay = HTTP_RETRY_BASE_DELAY;
    let mut retries = 0;
    loop {
        match attempt() {
            Ok(value) => return Ok(value),
            Err(HttpFailure::Fatal(e)) => return Err(e),
            Err(HttpFailure::Transient(e, after)) => {
                if retries == HTTP_MAX_RETRIES {
                    return Err(match e {
                        MdfError::Http {
                            message,
                            status,
                            source,
                        } => MdfError::Http {
                            message: format!("{message} (gave up after {} attempts)", HTTP_MAX_RETRIES + 1),
                            status,
                            source,
                        },
                        other => other,
                    });
                }
                std::thread::sleep(after.unwrap_or(delay).min(HTTP_MAX_RETRY_DELAY));
                delay *= 2;
                retries += 1;
            }
        }
    }
}

/// Total size from a `Content-Range: bytes A-B/<total>` (or `bytes */<total>`)
/// header, if it states one.
#[cfg(feature = "http")]
fn content_range_total(header: Option<&str>) -> Option<u64> {
    header?.rsplit_once('/')?.1.trim().parse().ok()
}

/// `(A, B)` from a `Content-Range: bytes A-B/<total>` header.
#[cfg(feature = "http")]
fn content_range_span(header: Option<&str>) -> Option<(u64, u64)> {
    let spec = header?.trim().strip_prefix("bytes")?.trim();
    let (a, b) = spec.split_once('/')?.0.split_once('-')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

/// One `Range: bytes=A-B` GET of `[offset, offset + length)`, retried on
/// transient failures (see [`with_retries`]).
#[cfg(feature = "http")]
fn http_get_range(
    agent: &ureq::Agent,
    url: &str,
    offset: u64,
    length: u64,
    expected_size: Option<u64>,
) -> Result<Vec<u8>, MdfError> {
    let mut bytes = Vec::new();
    // A server may send fewer bytes than asked for: ask for the rest.
    while (bytes.len() as u64) < length {
        let done = bytes.len() as u64;
        let part = with_retries(|| http_get_range_once(agent, url, offset + done, length - done, expected_size))?;
        if bytes.is_empty() {
            bytes = part;
        } else {
            bytes.extend_from_slice(&part);
        }
    }
    Ok(bytes)
}

/// A single attempt of [`http_get_range`]: at least the first of its bytes.
#[cfg(feature = "http")]
fn http_get_range_once(
    agent: &ureq::Agent,
    url: &str,
    offset: u64,
    length: u64,
    expected_size: Option<u64>,
) -> Result<Vec<u8>, HttpFailure> {
    use HttpFailure::Fatal;
    use std::io::Read;

    let range_header = format!("bytes={}-{}", offset, offset + length - 1);
    let resp = send(agent, url, Some(&range_header))?;
    let total = content_range_total(resp.header("Content-Range"));
    if let (Some(expected), Some(actual)) = (expected_size, total) {
        check_resource_size(&shown_url(url), expected, actual).map_err(Fatal)?;
    }
    // 416: the range starts past the end of the resource.
    if resp.status() == 416 {
        return Err(Fatal(MdfError::Http {
            message: format!(
                "HTTP range {offset}..{} is past the end of {}{}",
                offset + length,
                shown_url(url),
                total.map(|t| format!(" ({t} bytes)")).unwrap_or_default()
            ),
            status: Some(416),
            source: None,
        }));
    }
    let mut length = length;
    // A 206 must carry exactly the requested range: a proxy or a shared
    // connection that answers with other bytes of the right length would
    // otherwise be decoded silently.
    if resp.status() == 206
        && let Some((start, end)) = content_range_span(resp.header("Content-Range"))
    {
        let want_end = offset + length - 1;
        // (A shorter range that reaches the end of the file is caught by the
        // short-body check below.)
        if start != offset || end > want_end {
            return Err(Fatal(MdfError::http(format!(
                "HTTP server returned bytes {start}-{end} for requested range {offset}-{want_end}"
            ))));
        }
        if (start..want_end).contains(&end) && total.is_some_and(|total| end + 1 < total) {
            length = end - start + 1;
        }
    }

    // 206 Partial Content is the accepted path. A 200 means the server
    // ignored the Range header and sent the whole resource: that is only
    // usable when the requested range starts at offset 0 (the body can be
    // truncated to `length`); for any other offset the first `length`
    // bytes would silently come from the wrong position, so error out.
    let status = resp.status();
    match status {
        206 => {}
        200 => {
            if offset != 0 {
                return Err(Fatal(MdfError::http(format!(
                    "HTTP server ignored Range request (status 200) for offset {offset}; \
                     refusing to return bytes from the wrong position. \
                     `Mdf::from_url` downloads the whole file and needs no range requests"
                ))));
            }
        }
        other => {
            return Err(Fatal(MdfError::http(format!(
                "HTTP range request returned unexpected status {other}"
            ))));
        }
    }

    // Read at most `length` bytes (a 200 response carries the whole
    // resource and must be truncated), then insist we actually received
    // all of them: a short body must be an error, not silently fewer
    // records. Capacity is capped so a forged huge length cannot abort
    // on allocation.
    let mut buf = Vec::with_capacity(length.min(1 << 20) as usize);
    // A connection reset or read timeout mid-body is transient.
    resp.into_reader()
        .take(length)
        .read_to_end(&mut buf)
        .map_err(|e| HttpFailure::Transient(MdfError::IOError(e), None))?;
    if (buf.len() as u64) < length {
        // Report absolute positions so wrappers (e.g. CachingRangeReader)
        // can learn the resource's true end from `actual`.
        return Err(Fatal(MdfError::TooShortBuffer {
            actual: (offset + buf.len() as u64) as usize,
            expected: (offset + length) as usize,
            file: file!(),
            line: line!(),
        }));
    }
    Ok(buf)
}

#[cfg(all(test, feature = "http"))]
mod http_header_tests {
    use super::{content_range_span, content_range_total};

    #[test]
    fn parses_content_range() {
        assert_eq!(content_range_span(Some("bytes 10-19/100")), Some((10, 19)));
        assert_eq!(content_range_span(Some(" bytes 0-0/*")), Some((0, 0)));
        assert_eq!(content_range_span(Some("bytes */100")), None);
        assert_eq!(content_range_span(None), None);
        assert_eq!(content_range_total(Some("bytes 10-19/100")), Some(100));
        assert_eq!(content_range_total(Some("bytes */100")), Some(100));
        assert_eq!(content_range_total(Some("bytes 0-0/*")), None);
    }
}

#[cfg(all(test, feature = "http"))]
mod http_retry_tests {
    use super::{ByteRangeReader, HttpRangeReader, shown_url};
    use crate::io::CachingRangeReader;
    use std::collections::VecDeque;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    const OK: &str = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/10\r\nContent-Length: 4\r\n\
                      Connection: close\r\n\r\nabcd";
    const BUSY: &str = "HTTP/1.1 503 Slow Down\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const MISSING: &str = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

    /// Serve `script` (one response per connection) and count requests.
    fn serve(script: &[&str]) -> (String, Arc<AtomicU64>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file.mf4", listener.local_addr().unwrap());
        let script = Arc::new(Mutex::new(
            script.iter().map(|s| s.to_string()).collect::<VecDeque<_>>(),
        ));
        let count = Arc::new(AtomicU64::new(0));
        let served = count.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                    head.push(byte[0]);
                }
                served.fetch_add(1, Ordering::SeqCst);
                let response = script.lock().unwrap().pop_front().unwrap_or(MISSING.to_string());
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (url, count)
    }

    #[test]
    fn transient_failures_are_retried() {
        let (url, count) = serve(&[BUSY, BUSY, OK]);
        let bytes = HttpRangeReader::new(url).unwrap().read_range(0, 4).unwrap();
        assert_eq!(bytes, b"abcd");
        assert_eq!(count.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn retries_are_bounded() {
        let (url, count) = serve(&[BUSY, BUSY, BUSY, BUSY, BUSY, OK]);
        let error = HttpRangeReader::new(url)
            .unwrap()
            .read_range(0, 4)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("503") && error.contains("gave up after 4 attempts"),
            "{error}"
        );
        assert_eq!(count.load(Ordering::SeqCst), 4);
    }

    fn redirect(location: &str) -> String {
        format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    }

    #[test]
    fn redirects_are_followed_with_the_range() {
        let (target, _) = serve(&[OK]);
        let (url, count) = serve(&[&redirect("/other?x=1"), &redirect(&target)]);
        let bytes = HttpRangeReader::new(url).unwrap().read_range(0, 4).unwrap();
        assert_eq!(bytes, b"abcd");
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn unusable_redirects_are_errors() {
        for location in ["file:///etc/passwd", "data:abc", "http://", "/again"] {
            let (url, _) = serve(&[redirect(location).as_str(); 10]);
            let mut reader = HttpRangeReader::new(url).unwrap();
            assert!(reader.read_range(0, 4).is_err(), "{location}");
            assert!(reader.probe_size().is_err(), "{location}");
        }
    }

    #[test]
    fn a_shorter_answer_is_completed() {
        let rest = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4-5/10\r\nContent-Length: 2\r\n\
                    Connection: close\r\n\r\nef";
        let (url, _) = serve(&[OK, rest]);
        let bytes = HttpRangeReader::new(url).unwrap().read_range(0, 6).unwrap();
        assert_eq!(bytes, b"abcdef");
    }

    #[test]
    fn an_impossible_size_is_refused() {
        let huge = OK.replace("/10", "/18446744073709551614");
        let (url, _) = serve(&[&huge]);
        assert!(HttpRangeReader::new(url).unwrap().probe_size().is_err());
    }

    #[test]
    fn a_refused_read_is_not_tried_with_fewer_bytes() {
        let (url, count) = serve(&[MISSING, OK]);
        let mut cached = CachingRangeReader::new(HttpRangeReader::new(url).unwrap());
        assert!(cached.read_range(0, 4).is_err());
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn messages_hide_credentials() {
        assert_eq!(shown_url("https://u:p@h:1/a@b?s=SECRET#f"), "https://h:1/a@b");
        assert_eq!(shown_url("https://u:p@h?SECRET"), "https://h");
        let (url, _) = serve(&[MISSING]);
        for url in [format!("{url}?s=SECRET"), "http://u:SECRET@127.0.0.1:1/a?SECRET".into()] {
            let mut reader = HttpRangeReader::new(url).unwrap();
            assert!(!format!("{reader:?}").contains("SECRET"));
            let error = reader.probe_size().unwrap_err();
            assert!(!format!("{error:?} {error}").contains("SECRET"), "{error:?}");
            assert!(error.to_string().contains("127.0.0.1"), "{error}");
        }
    }

    #[test]
    fn permanent_failures_are_not_retried() {
        let (url, count) = serve(&[MISSING, OK]);
        let error = HttpRangeReader::new(url)
            .unwrap()
            .read_range(0, 4)
            .unwrap_err()
            .to_string();
        assert!(error.contains("404"), "{error}");
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}
