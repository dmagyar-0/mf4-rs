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
            .field("url", &self.url)
            .field("requests", &self.request_count)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "http")]
impl HttpRangeReader {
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
                        h.join().unwrap_or_else(|_| {
                            Err(MdfError::BlockSerializationError(
                                "HTTP fetch thread panicked".to_string(),
                            ))
                        })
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
            let response = agent.get(url).call().map_err(classify_call_error)?;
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
        let resp = with_retries(|| {
            agent
                .get(url)
                .set("Range", "bytes=0-0")
                .call()
                .map_err(classify_call_error)
        })?;
        self.request_count += 1;

        // Preferred: total size from the Content-Range header of a 206 response.
        let total = resp
            .header("Content-Range")
            .and_then(|cr| cr.rsplit('/').next().map(|s| s.trim().to_string()))
            .filter(|s| s != "*")
            .and_then(|s| s.parse::<u64>().ok());

        // Fallback: a server that ignores the Range header replies 200 with the
        // full body, in which case Content-Length is the total size. Drain the
        // body so the connection can be reused for keep-alive.
        let content_length = resp.header("Content-Length").and_then(|s| s.parse::<u64>().ok());
        let status = resp.status();
        let mut sink = Vec::new();
        let _ = resp.into_reader().take(1).read_to_end(&mut sink);

        if let Some(len) = total {
            Ok(len)
        } else if status == 200 {
            content_length.ok_or_else(|| {
                MdfError::BlockSerializationError("size probe: server ignored Range and sent no Content-Length".into())
            })
        } else {
            Err(MdfError::BlockSerializationError(
                "size probe: 206 response missing Content-Range total".into(),
            ))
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
    let connector = native_tls::TlsConnector::new()
        .map_err(|e| MdfError::BlockSerializationError(format!("failed to init TLS backend: {e}")))?;
    let agent = ureq::AgentBuilder::new()
        .tls_connector(std::sync::Arc::new(connector))
        .max_idle_connections_per_host(MAX_PARALLEL_REQUESTS)
        // Without a read timeout a stalled connection would block a read
        // (and the Python caller) forever; a timed-out attempt is retried.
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
fn classify_call_error(error: ureq::Error) -> HttpFailure {
    match error {
        ureq::Error::Status(status, resp) if is_transient_status(status) => {
            let after = retry_after(&resp);
            HttpFailure::Transient(
                MdfError::BlockSerializationError(format!("HTTP request failed with status {status}")),
                after,
            )
        }
        ureq::Error::Status(status, _) => HttpFailure::Fatal(MdfError::BlockSerializationError(format!(
            "HTTP request failed with status {status}"
        ))),
        ureq::Error::Transport(transport) => {
            let error = MdfError::BlockSerializationError(format!("HTTP request failed: {transport}"));
            // A dropped or refused connection is worth another try; a bad
            // URL, an unknown host or a proxy misconfiguration is not.
            match transport.kind() {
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
                        MdfError::BlockSerializationError(msg) => MdfError::BlockSerializationError(format!(
                            "{msg} (gave up after {} attempts)",
                            HTTP_MAX_RETRIES + 1
                        )),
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
    if length == 0 {
        return Ok(Vec::new());
    }
    with_retries(|| http_get_range_once(agent, url, offset, length, expected_size))
}

/// A single attempt of [`http_get_range`].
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
    let resp = match agent.get(url).set("Range", &range_header).call() {
        Ok(resp) => resp,
        // 416: the range starts past the end of the resource. Its
        // `Content-Range: bytes */<size>` tells whether the file shrank.
        Err(ureq::Error::Status(416, resp)) => {
            let total = content_range_total(resp.header("Content-Range"));
            if let (Some(expected), Some(actual)) = (expected_size, total) {
                check_resource_size(url, expected, actual).map_err(Fatal)?;
            }
            return Err(Fatal(MdfError::BlockSerializationError(format!(
                "HTTP range {offset}..{} is past the end of {url}{}",
                offset + length,
                total.map(|t| format!(" ({t} bytes)")).unwrap_or_default()
            ))));
        }
        Err(e) => return Err(classify_call_error(e)),
    };
    if let (Some(expected), Some(actual)) = (expected_size, content_range_total(resp.header("Content-Range"))) {
        check_resource_size(url, expected, actual).map_err(Fatal)?;
    }
    // A 206 must carry exactly the requested range: a proxy or a shared
    // connection that answers with other bytes of the right length would
    // otherwise be decoded silently.
    if resp.status() == 206
        && let Some((start, end)) = content_range_span(resp.header("Content-Range"))
    {
        let want_end = offset + length - 1;
        // (A shorter range at end-of-file is caught by the short-body check below.)
        if start != offset || end > want_end {
            return Err(Fatal(MdfError::BlockSerializationError(format!(
                "HTTP server returned bytes {start}-{end} for requested range {offset}-{want_end}"
            ))));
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
                return Err(Fatal(MdfError::BlockSerializationError(format!(
                    "HTTP server ignored Range request (status 200) for offset {}; \
                     refusing to return bytes from the wrong position",
                    offset
                ))));
            }
        }
        other => {
            return Err(Fatal(MdfError::BlockSerializationError(format!(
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
    use super::{ByteRangeReader, HttpRangeReader};
    use std::collections::VecDeque;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    const OK: &str = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/10\r\nContent-Length: 4\r\n\
                      Connection: close\r\n\r\nabcd";
    const BUSY: &str = "HTTP/1.1 503 Slow Down\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const MISSING: &str = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

    /// Serve `script` (one response per connection) and count requests.
    fn serve(script: &[&'static str]) -> (String, Arc<AtomicU64>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file.mf4", listener.local_addr().unwrap());
        let script = Arc::new(Mutex::new(script.iter().copied().collect::<VecDeque<_>>()));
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
                let response = script.lock().unwrap().pop_front().unwrap_or(MISSING);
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
