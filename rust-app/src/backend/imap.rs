//! Minimal in-house IMAP client over TLS (SPEC-006 §6.6).
//!
//! Rationale: Rust IMAP crates are immature around Gmail's `X-GM-EXT-1`
//! extensions (XGM LABELS / XGM THREADID) which classification relies on.
//! A line-oriented client for `LOGIN`/`SELECT`/`SEARCH`/`FETCH`/`LOGOUT`
//! is small and auditable.
//!
//! The protocol layer (`parse_response`) is pure and unit-tested against
//! recorded transcripts; the network layer (`ImapClient`) is thin.

use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

/// Deadline and size limits for one IMAP connection (SPEC-014 §14.1–§14.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImapLimits {
    pub connect_timeout: Duration,
    pub handshake_timeout: Duration,
    pub greeting_timeout: Duration,
    pub command_timeout: Duration,
    pub max_line_bytes: usize,
    pub max_literal_bytes: usize,
    pub max_aggregate_bytes: usize,
}

impl Default for ImapLimits {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(15),
            handshake_timeout: Duration::from_secs(15),
            greeting_timeout: Duration::from_secs(15),
            command_timeout: Duration::from_secs(60),
            max_line_bytes: 1024 * 1024,
            max_literal_bytes: 32 * 1024 * 1024,
            max_aggregate_bytes: 64 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FetchResult {
    pub uid: u32,
    pub header: Vec<u8>,
    pub text: Vec<u8>,
    /// Raw (undecoded) FETCH value, e.g. `XGM LABELS (\Important "CATEGORY_PERSONAL")`.
    pub labels_raw: Option<String>,
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImapResponse {
    pub command: String,
    pub status: String,
    /// Text of the tagged completion line (e.g. Gmail's reason after
    /// `A5 BAD ...`). Empty when the server sent none.
    pub text: String,
    /// Un-tagged lines in order, as sent by the server.
    pub untagged: Vec<String>,
    /// Raw bytes of the consumed response block (up to but excluding the
    /// tagged completion line), exactly as the server sent them. Literal
    /// payloads can contain arbitrary bytes (and `{N}` markers of their
    /// own), so `extract_fetches` consumes them byte-exactly from this
    /// instead of from the CRLF-trimmed `untagged` lines.
    pub block: Vec<u8>,
}

/// Parse the mailbox name from one untagged ``LIST`` response line.
///
/// This is intentionally narrow: it recognizes the final quoted astring or,
/// when unquoted, the final whitespace-delimited token. It is used only by
/// diagnostics to decide whether ``INBOX`` itself is listed.
pub fn parse_list_mailbox_name(line: &str) -> Option<String> {
    let rest = line
        .trim()
        .strip_prefix("* LIST ")
        .or_else(|| line.trim().strip_prefix("*LIST "))?;
    let trimmed = rest.trim_end();
    if let Some(without_closing) = trimmed.strip_suffix('"')
        && let Some(open) = without_closing.rfind('"')
    {
        return Some(without_closing[open + 1..].to_owned());
    }
    rest.split_whitespace().next_back().map(str::to_owned)
}

/// Whether a ``LIST`` response contains the IMAP ``INBOX`` name itself
/// (case-insensitive), not merely a mailbox whose name contains it.
pub fn list_response_has_inbox(response: &ImapResponse) -> bool {
    response.untagged.iter().any(|line| {
        parse_list_mailbox_name(line).is_some_and(|name| name.eq_ignore_ascii_case("INBOX"))
    })
}

/// Reject values that could break IMAP quoted-string framing or inject a
/// second command (SPEC-004 §4.4). Control characters, including CR/LF, are
/// never valid in the email addresses and app passwords used here.
pub fn validate_command_value(value: &str) -> Result<(), String> {
    if value.chars().any(|c| c.is_control()) {
        return Err("IMAP value contains control characters".to_owned());
    }
    Ok(())
}

/// Encode one IMAP `LOGIN` argument as a quoted string (RFC 3501 §4.3).
/// Backslashes and double quotes are backslash-escaped; control characters
/// are not expected in usernames or app passwords.
pub fn quote_arg(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        if c == '\\' || c == '"' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// Parse one IMAP response block: the server reply up to and including the
/// tagged completion line `TAG OK|NO|BAD <text>` (tag matches `expected_tag`).
///
/// `input` must contain the full block. Returns the response plus any
/// trailing input that arrived after the completion line.
///
/// Only `\n`-terminated lines are consumed. An unterminated trailing line
/// is treated as a partial read and makes the whole block "did not
/// complete", so the caller reads more data before parsing again. Parsing a
/// partial line used to (a) misread an incomplete tagged line as a finished
/// response (e.g. a bare `IMAP BAD:` with no reason text) and (b) advance
/// the cursor past the end of the string when the block ended exactly at
/// the completion line, panicking on the trailing-slice.
pub fn parse_response(input: &str, expected_tag: &str) -> Result<(ImapResponse, String), String> {
    let (response, consumed) = parse_response_bytes(input.as_bytes(), expected_tag)?;
    Ok((
        response,
        String::from_utf8_lossy(&input.as_bytes()[consumed..]).into_owned(),
    ))
}

/// Byte-oriented response parser. `ImapResponse.block` preserves the raw
/// response octets so literal framing and payload extraction remain exact
/// even when a server sends invalid UTF-8.
pub fn parse_response_bytes(
    input: &[u8],
    expected_tag: &str,
) -> Result<(ImapResponse, usize), String> {
    let prefix = format!("{expected_tag} ");
    let mut lines: Vec<String> = Vec::new();
    let mut i = 0usize;
    let mut completion: Option<(String, String)> = None;
    let mut completion_start = 0usize;
    while i < input.len() {
        let Some(rel) = input[i..].iter().position(|&b| b == b'\n') else {
            break;
        };
        let line_end = i + rel;
        let mut line_bytes = &input[i..line_end];
        while matches!(line_bytes.last(), Some(b'\r') | Some(b'\n')) {
            line_bytes = &line_bytes[..line_bytes.len() - 1];
        }
        i = line_end + 1;
        let line = String::from_utf8_lossy(line_bytes).into_owned();
        if line.starts_with(&prefix) {
            completion_start = i - rel - 1;
            let rest = &line[prefix.len()..];
            let (status, text) = match rest.split_once(' ') {
                Some((s, t)) => (s.to_owned(), t.to_owned()),
                None => (rest.to_owned(), String::new()),
            };
            completion = Some((status, text));
            break;
        }
        lines.push(line);
    }
    let (status, text) = completion
        .ok_or_else(|| "IMAP response did not complete (no complete tagged line yet)".to_owned())?;
    let command = lines
        .first()
        .map(|l| l.split_whitespace().next().unwrap_or("").to_lowercase())
        .unwrap_or_default();
    Ok((
        ImapResponse {
            command,
            status,
            text,
            untagged: lines,
            block: input[..completion_start].to_vec(),
        },
        i,
    ))
}

/// Extract `[UIDVALIDITY <n>]` from a SELECT response (RFC 3501 §7.2.2 /
/// Gmail `* OK [UIDVALIDITY ...]`). Needed for the UID dedup guard in the
/// fetch index: without it, messages lacking a Message-Id can never be
/// deduplicated and are re-processed every cycle.
pub fn extract_uidvalidity(response: &ImapResponse) -> Option<u32> {
    for line in &response.untagged {
        let upper = line.to_uppercase();
        if let Some(pos) = upper.find("[UIDVALIDITY ") {
            let rest = &line[pos + "[UIDVALIDITY ".len()..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse() {
                return Some(n);
            }
        }
    }
    None
}

/// Index of the `\n` terminating the line that starts at `pos`, if any.
fn find_lf(block: &[u8], pos: usize) -> Option<usize> {
    block[pos..]
        .iter()
        .position(|b| *b == b'\n')
        .map(|o| pos + o)
}

/// True if `segment` contains the ASCII token `FETCH`, case-insensitively.
fn contains_fetch(segment: &[u8]) -> bool {
    String::from_utf8_lossy(segment)
        .to_uppercase()
        .contains("FETCH")
}

/// Attribute one FETCH literal payload to the right field using the
/// section keyword that preceded its `{N}` marker (last whitespace token
/// of the metadata segment). Unknown sections (e.g. `BODY[]`, MIME
/// parts) are dropped, mirroring the previous behaviour.
fn attribute_literal(result: &mut FetchResult, segment: &[u8], payload: &[u8]) {
    let keyword = String::from_utf8_lossy(segment)
        .to_uppercase()
        .split_whitespace()
        .last()
        .unwrap_or("")
        .to_owned();
    if keyword.contains("HEADER") {
        result.header = payload.to_vec();
    } else if keyword.contains("TEXT") {
        result.text = payload.to_vec();
    }
}

/// Parse one FETCH item starting at a line boundary, consuming `{N}`
/// literal payloads **byte-exactly** from the raw response block.
///
/// The real wire format (Gmail included) puts the first `{N}` marker at
/// the end of the metadata line and the literal payload after the line's
/// CRLF; after the payload ends, the next section keyword and its `{M}`
/// marker continue inline (typically on the following line), and the
/// item closes with `)` on a line of its own. The old line-based
/// extractor only saw markers on the metadata line and miscounted
/// CRLF-trimmed lines, so a two-section FETCH returned a mangled header
/// and an empty text — every message then parsed as "no headers" and
/// collapsed into one Untitled conversation.
///
/// Returns the result plus the byte position to resume scanning from.
fn parse_fetch_item(
    block: &[u8],
    start: usize,
    max_literal_bytes: usize,
) -> (FetchResult, usize, Option<String>) {
    let mut result = FetchResult::default();
    // Non-literal metadata segments, joined for UID / XGM parsing.
    let mut meta: Vec<String> = Vec::new();
    let mut pos = start;
    loop {
        let Some(nl) = find_lf(block, pos) else {
            meta.push(String::from_utf8_lossy(&block[pos..]).into_owned());
            return (finalize_fetch(result, &meta), block.len(), None);
        };
        let brace = block[pos..nl].iter().position(|b| *b == b'{');
        // `)` only closes the item when it *starts* the segment: a `)`
        // inside an `XGM LABELS (...)` list must not end the scan.
        let closes = block[pos..nl]
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .filter(|o| block[pos + o] == b')');
        match (brace, closes) {
            (Some(bo), Some(co)) if co < bo => {
                // Item closes on this line: `) ...`
                meta.push(String::from_utf8_lossy(&block[pos..pos + co]).into_owned());
                let after = find_lf(block, pos + co)
                    .map(|o| o + 1)
                    .unwrap_or(block.len());
                return (finalize_fetch(result, &meta), after, None);
            }
            (Some(bo), _) => {
                // `{N}` marker: the literal payload starts after this
                // line's CRLF (IMAP literal semantics).
                let abs = pos + bo;
                let close = block[abs..]
                    .iter()
                    .position(|b| *b == b'}')
                    .map(|o| abs + o);
                let size: usize = match close {
                    Some(c) => String::from_utf8_lossy(&block[abs + 1..c])
                        .parse()
                        .unwrap_or(0),
                    None => 0,
                };
                if size > max_literal_bytes {
                    return (
                        result,
                        pos,
                        Some(format!(
                            "IMAP literal exceeds limit of {max_literal_bytes} bytes"
                        )),
                    );
                }
                meta.push(String::from_utf8_lossy(&block[pos..abs]).into_owned());
                let literal_start = nl + 1;
                let literal_end = (literal_start + size).min(block.len());
                attribute_literal(
                    &mut result,
                    &block[pos..abs],
                    &block[literal_start..literal_end],
                );
                // Resume metadata scanning right after the payload; the
                // next keyword/marker continues inline.
                pos = literal_end;
            }
            (None, Some(co)) => {
                meta.push(String::from_utf8_lossy(&block[pos..pos + co]).into_owned());
                let after = find_lf(block, pos + co)
                    .map(|o| o + 1)
                    .unwrap_or(block.len());
                return (finalize_fetch(result, &meta), after, None);
            }
            (None, None) => {
                // No literal and no close on this line: keep scanning
                // (e.g. metadata split across lines), but never run into
                // the next FETCH item or past the block.
                meta.push(String::from_utf8_lossy(&block[pos..nl]).into_owned());
                let next = nl + 1;
                if next >= block.len() {
                    return (finalize_fetch(result, &meta), block.len(), None);
                }
                let next_nl = find_lf(block, next).unwrap_or(block.len());
                if contains_fetch(&block[next..next_nl]) {
                    return (finalize_fetch(result, &meta), next, None);
                }
                pos = next;
            }
        }
    }
}

/// Extract per-message `FetchResult`s from a parsed FETCH response by
/// walking the raw response `block` byte-exactly (see `parse_fetch_item`).
pub fn extract_fetches(response: &ImapResponse) -> Vec<FetchResult> {
    extract_fetches_with_limits(response, usize::MAX).unwrap_or_default()
}

pub fn extract_fetches_with_limits(
    response: &ImapResponse,
    max_literal_bytes: usize,
) -> Result<Vec<FetchResult>, String> {
    let block = &response.block[..];
    let mut results: Vec<FetchResult> = Vec::new();
    let mut pos = 0usize;
    while pos < block.len() {
        let line_start = pos;
        let Some(nl) = find_lf(block, pos) else { break };
        // Line head: content up to the first `{` or end of line. A
        // literal payload line can itself contain `FETCH`, but payloads
        // are only ever consumed inside `parse_fetch_item`, never
        // scanned here.
        let head_end = block[line_start..nl]
            .iter()
            .position(|b| *b == b'{')
            .map_or(nl, |o| line_start + o);
        if !contains_fetch(&block[line_start..head_end]) {
            pos = nl + 1;
            continue;
        }
        let (result, next, err) = parse_fetch_item(block, line_start, max_literal_bytes);
        if let Some(err) = err {
            return Err(err);
        }
        results.push(result);
        pos = next;
    }
    Ok(results)
}

/// Finalize one FETCH result: parse the UID and the (optional) XGM
/// attributes from the accumulated non-literal metadata segments.
fn finalize_fetch(mut result: FetchResult, meta_segments: &[String]) -> FetchResult {
    let meta = meta_segments.join(" ");
    result.uid = parse_uid(&meta);
    // XGM LABELS: the parenthesised list following `XGM LABELS`. The
    // list's own closing paren is the first `)` after it opens (the
    // outer FETCH list's `)` comes later).
    if let Some(pos) = meta.to_uppercase().find("XGM LABELS") {
        let rest = &meta[pos + "XGM LABELS".len()..];
        if let Some(open_rel) = rest.find('(') {
            let open = pos + "XGM LABELS".len() + open_rel;
            if let Some(close_rel) = rest[open_rel..].find(')') {
                let close = pos + "XGM LABELS".len() + open_rel + close_rel;
                result.labels_raw = Some(meta[open..=close].to_owned());
            }
        }
    }
    // XGM THREADID: the token after `XGM THREADID`, quoted or bare.
    if let Some(pos) = meta.to_uppercase().find("XGM THREADID") {
        let rest = &meta[pos + "XGM THREADID".len()..];
        if let Some(token) = rest.split_whitespace().next() {
            result.thread_id = Some(
                token
                    .trim_matches(|c| c == '"' || c == '<' || c == '>')
                    .to_owned(),
            );
        }
    }
    result
}

/// Find the numeric UID: prefer a `UID` inside the `(...)` section list
/// (Gmail puts it there), else any `UID <n>` occurrence.
fn parse_uid(meta: &str) -> u32 {
    let in_parens = meta
        .find('(')
        .and_then(|o| meta[o..].find(')'))
        .map(|c| meta[..=c].to_owned())
        .unwrap_or_else(|| meta.to_owned());
    for hay in [in_parens.as_str(), meta] {
        let hay_upper = hay.to_uppercase();
        if let Some(pos) = hay_upper.find("UID ") {
            let rest = &hay[pos + 4..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse() {
                return n;
            }
        }
    }
    0
}

/// Decode an XGM LABELS value like `(\Important "CATEGORY_PERSONAL")` into
/// a list of label strings (quoted values keep their content, unquoted
/// keep their token).
pub fn parse_labels(raw: &str) -> Vec<String> {
    let inner = raw
        .rsplit('(')
        .next()
        .unwrap_or("")
        .trim_start()
        .trim_end_matches(')');
    let mut out = Vec::new();
    let bytes = inner.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' => i += 1,
            b'"' => {
                let end = inner[i + 1..]
                    .find('"')
                    .map(|p| i + 1 + p)
                    .unwrap_or(inner.len());
                out.push(inner[i + 1..end].to_owned());
                i = end + 1;
            }
            _ => {
                let end = inner[i..]
                    .find([' ', '\t', ')'])
                    .map(|p| i + p)
                    .unwrap_or(inner.len());
                out.push(inner[i..end].to_owned());
                i = end;
            }
        }
    }
    out
}

pub struct ImapClient<S> {
    stream: S,
    tag: u32,
    buffer: Vec<u8>,
    limits: ImapLimits,
    /// Byte offset of already-scanned response data.
    scan_pos: usize,
    /// Bytes still expected in the current IMAP literal payload.
    literal_remaining: usize,
    /// Start of the current untagged line for progressive line limiting.
    line_start: usize,
}

impl<S: AsyncRead + AsyncWrite + Unpin> ImapClient<S> {
    pub fn new(stream: S) -> ImapClient<S> {
        Self::with_limits(stream, ImapLimits::default())
    }

    pub fn with_limits(stream: S, limits: ImapLimits) -> ImapClient<S> {
        Self {
            stream,
            tag: 0,
            buffer: Vec::new(),
            limits,
            scan_pos: 0,
            literal_remaining: 0,
            line_start: 0,
        }
    }

    pub fn limits(&self) -> ImapLimits {
        self.limits
    }

    fn reset_stream_scan(&mut self) {
        self.scan_pos = 0;
        self.literal_remaining = 0;
        self.line_start = 0;
    }

    /// Progressive limit enforcement while response bytes arrive
    /// (SPEC-014 §14.2). It operates on raw wire octets, bounds untagged
    /// lines, and recognizes `{N}` literal declarations before their
    /// payloads are read. The CRLF after a literal marker is not counted as
    /// part of the declared payload.
    fn scan_response_limits(&mut self, end: usize) -> Result<(), String> {
        let mut pos = self.scan_pos.min(end);
        while pos < end {
            if self.literal_remaining > 0 {
                let take = self.literal_remaining.min(end - pos);
                self.literal_remaining -= take;
                pos += take;
                self.line_start = pos;
                continue;
            }
            let b = self.buffer[pos];
            if b == b'\n' {
                pos += 1;
                self.line_start = pos;
                continue;
            }
            if pos - self.line_start > self.limits.max_line_bytes {
                return Err(format!(
                    "IMAP response line exceeds limit of {} bytes",
                    self.limits.max_line_bytes
                ));
            }
            if b == b'{' {
                // A literal marker is short; wait for more bytes if the
                // closing brace has not arrived yet. The line-length check
                // above still applies to the pre-marker portion.
                let Some(close) = self.buffer[pos..end].iter().position(|&c| c == b'}') else {
                    break;
                };
                let digits = &self.buffer[pos + 1..pos + close];
                let size = match std::str::from_utf8(digits).map(|s| s.parse::<usize>()) {
                    Ok(Ok(size)) => size,
                    _ => {
                        pos += 1;
                        continue;
                    }
                };
                if size > self.limits.max_literal_bytes {
                    return Err(format!(
                        "IMAP literal exceeds limit of {} bytes",
                        self.limits.max_literal_bytes
                    ));
                }
                // The payload starts after the marker line's CRLF.
                let Some(nl) = self.buffer[pos..end].iter().position(|&c| c == b'\n') else {
                    break;
                };
                self.literal_remaining = size;
                pos += nl + 1;
                self.line_start = pos;
                continue;
            }
            pos += 1;
        }
        self.scan_pos = pos;
        Ok(())
    }

    /// Connect and read the server greeting (`* OK ...`).
    ///
    /// Returns a client whose stream is the client-side `TlsStream`.
    pub async fn connect(
        host: &str,
        port: u16,
    ) -> Result<ImapClient<tokio_rustls::client::TlsStream<TcpStream>>, String> {
        Self::connect_with_limits(host, port, ImapLimits::default()).await
    }

    /// Connect with explicit deadlines/size limits (SPEC-014 §14.1–§14.2).
    pub async fn connect_with_limits(
        host: &str,
        port: u16,
        limits: ImapLimits,
    ) -> Result<ImapClient<tokio_rustls::client::TlsStream<TcpStream>>, String> {
        let tcp = timeout(limits.connect_timeout, TcpStream::connect((host, port)))
            .await
            .map_err(|_| format!("connect {host}:{port} timed out"))?
            .map_err(|e| format!("connect {host}:{port} failed: {e}"))?;
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let server_name =
            ServerName::try_from(host.to_owned()).map_err(|e| format!("bad server name: {e}"))?;
        let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
        let stream = timeout(
            limits.handshake_timeout,
            connector.connect(server_name, tcp),
        )
        .await
        .map_err(|_| "TLS handshake timed out".to_owned())?
        .map_err(|e| format!("TLS handshake failed: {e}"))?;
        let mut client = ImapClient::with_limits(stream, limits);
        // Greeting: `* OK [...] ...` — read until the first OK line.
        timeout(limits.greeting_timeout, async {
            loop {
                let line = client.read_line().await?;
                if line.starts_with("* OK") || line.starts_with("* PREAUTH") {
                    return Ok::<(), String>(());
                }
                if line.starts_with("* BYE") {
                    return Err(format!("server closed connection: {line}"));
                }
            }
        })
        .await
        .map_err(|_| "IMAP greeting timed out".to_owned())??;
        Ok(client)
    }

    /// Read from the stream until we have a full tagged response for `tag`.
    async fn read_response(&mut self, tag: &str) -> Result<ImapResponse, String> {
        loop {
            if let Ok((response, consumed)) = parse_response_bytes(&self.buffer, tag) {
                self.buffer.drain(..consumed);
                self.scan_pos = self.scan_pos.saturating_sub(consumed);
                self.line_start = self.line_start.saturating_sub(consumed);
                if response.status != "OK" {
                    // Prefer the tagged line's own reason text (Gmail puts
                    // the explanation there, e.g. `A5 BAD Error with item
                    // ...`); fall back to the last un-tagged line.
                    let msg = if !response.text.is_empty() {
                        response.text.clone()
                    } else {
                        response.untagged.last().cloned().unwrap_or_default()
                    };
                    return Err(format!("IMAP {}: {msg}", response.status));
                }
                return Ok(response);
            }
            let mut buf = [0u8; 8192];
            let n = self
                .stream
                .read(&mut buf)
                .await
                .map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("IMAP connection closed by server".to_owned());
            }
            if self.buffer.len() + n > self.limits.max_aggregate_bytes {
                return Err(format!(
                    "IMAP response exceeds aggregate limit of {} bytes",
                    self.limits.max_aggregate_bytes
                ));
            }
            // Only the bytes actually read: appending the whole 8192-byte
            // stack buffer would add NUL padding after every short read and
            // corrupt multi-segment responses.
            self.buffer.extend_from_slice(&buf[..n]);
            let end = self.buffer.len();
            self.scan_response_limits(end)?;
        }
    }

    async fn read_line(&mut self) -> Result<String, String> {
        loop {
            if let Some(pos) = self.buffer.iter().position(|&b| b == b'\n') {
                let mut line_bytes = &self.buffer[..pos];
                while matches!(line_bytes.last(), Some(b'\r') | Some(b'\n')) {
                    line_bytes = &line_bytes[..line_bytes.len() - 1];
                }
                let line = String::from_utf8_lossy(line_bytes).into_owned();
                self.buffer.drain(..=pos);
                return Ok(line);
            }
            let mut buf = [0u8; 8192];
            let n = self
                .stream
                .read(&mut buf)
                .await
                .map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("IMAP connection closed by server".to_owned());
            }
            if self.buffer.len() + n > self.limits.max_line_bytes {
                return Err(format!(
                    "IMAP line exceeds limit of {} bytes",
                    self.limits.max_line_bytes
                ));
            }
            // Same short-read rule as `read_response`: only the bytes
            // actually read, never the NUL-padded tail of the stack buffer.
            self.buffer.extend_from_slice(&buf[..n]);
        }
    }

    async fn command(&mut self, cmd: &str) -> Result<ImapResponse, String> {
        self.tag += 1;
        let tag = format!("A{}", self.tag);
        // Drop any bytes left in the buffer from the previous response so a
        // partial read (the 8192-byte read buffer is NUL-padded on short
        // fills) cannot leak into this response's parse (SPEC-006 §6.6).
        self.buffer.clear();
        self.reset_stream_scan();
        let mut to_send = format!("{tag} {cmd}");
        // Literals for long values are not needed here; arguments are
        // quoted by callers where required (e.g. LOGIN credentials).
        to_send.push_str("\r\n");
        timeout(
            self.limits.command_timeout,
            self.stream.write_all(to_send.as_bytes()),
        )
        .await
        .map_err(|_| "IMAP command write timed out".to_owned())?
        .map_err(|e| e.to_string())?;
        timeout(self.limits.command_timeout, self.read_response(&tag))
            .await
            .map_err(|_| "IMAP command response timed out".to_owned())?
    }

    pub async fn login(&mut self, user: &str, pass: &str) -> Result<ImapResponse, String> {
        validate_command_value(user)?;
        validate_command_value(pass)?;
        // RFC 3501 §4.3: credentials are sent as quoted strings so values
        // containing spaces (e.g. Gmail app passwords pasted in their
        // displayed `abcd efgh ijkl mnop` form) remain a single argument.
        // An unquoted password with spaces would arrive as multiple tokens
        // and the server would reject the command with a syntax error.
        let cmd = format!("LOGIN {} {}", quote_arg(user), quote_arg(pass));
        self.command(&cmd).await
    }

    pub async fn select(&mut self, mailbox: &str) -> Result<ImapResponse, String> {
        validate_command_value(mailbox)?;
        self.command(&format!("SELECT {mailbox}")).await
    }

    /// `LIST <reference> <mailbox>` — used by diagnostics when `SELECT INBOX`
    /// fails and the provider may expose the inbox under a non-default name
    /// (SPEC-009 §9.2).
    pub async fn list(&mut self, reference: &str, mailbox: &str) -> Result<ImapResponse, String> {
        validate_command_value(reference)?;
        validate_command_value(mailbox)?;
        self.command(&format!(
            "LIST {} {}",
            quote_arg(reference),
            quote_arg(mailbox)
        ))
        .await
    }

    /// `UID SEARCH` returns `* SEARCH <uid> <uid> ...` untagged lines.
    ///
    /// Gmail's untagged result line carries a leading `* ` (e.g.
    /// `* SEARCH 1 2 3`); `parse_response` preserves that prefix, so strip it
    /// before looking for the `SEARCH` token. The command uses UID space so
    /// concurrent expunges cannot renumber messages mid-cycle (SPEC-002 §2.3).
    pub async fn search(&mut self, criteria: &str) -> Result<Vec<u32>, String> {
        validate_command_value(criteria)?;
        let response = self.command(&format!("UID SEARCH {criteria}")).await?;
        let mut uids = Vec::new();
        for line in &response.untagged {
            // Drop the untagged `* ` prefix the protocol parser keeps.
            let body = line
                .strip_prefix('*')
                .map(str::trim_start)
                .unwrap_or(line.as_str());
            if let Some(rest) = body.strip_prefix("SEARCH") {
                for token in rest.split_whitespace() {
                    if let Ok(n) = token.parse::<u32>() {
                        uids.push(n);
                    }
                }
            }
        }
        Ok(uids)
    }

    /// `UID FETCH <uid> (UID BODY.PEEK[HEADER] BODY.PEEK[TEXT])`.
    ///
    /// Gmail no longer accepts the legacy `XGM LABELS` / `XGM THREADID`
    /// attributes (nor the `ENABLE X-GM-EXT-1` preface — it replies
    /// `BAD ENABLE not allowed now` after SELECT), so the extension
    /// attributes are omitted. `labels_raw` / `thread_id` stay `None`;
    /// classification falls back to heuristics (AGENTS.md multi-provider
    /// rule: keep heuristic rules as a fallback for missing signals).
    pub async fn fetch_one(&mut self, uid: u32) -> Result<Vec<FetchResult>, String> {
        let cmd = format!("UID FETCH {uid} (UID BODY.PEEK[HEADER] BODY.PEEK[TEXT])");
        let response = self.command(&cmd).await?;
        extract_fetches_with_limits(&response, self.limits.max_literal_bytes)
    }

    pub async fn logout(&mut self) -> Result<(), String> {
        let _ = self.command("LOGOUT").await;
        Ok(())
    }
}

/// Build the SINCE search criterion for a retro-hours window.
///
/// IMAP `SINCE` is **date-only** (RFC 3501), so this is only a coarse
/// upper bound for sub-day windows — the caller applies the exact cutoff
/// from `retro_cutoff` on the parsed `Date` header (SPEC-002 §2.2).
pub fn since_criteria(retro_hours: f64) -> String {
    let secs = (retro_hours * 3600.0).round() as i64;
    let since = chrono::Utc::now() - chrono::Duration::try_seconds(secs).unwrap_or_default();
    format!("SINCE {}", since.format("%d-%b-%Y"))
}

/// Exact retro-window cutoff timestamp (SPEC-002 §2.2): messages with a
/// parseable `Date` strictly older than this are outside the window.
pub fn retro_cutoff(retro_hours: f64) -> chrono::DateTime<chrono::Utc> {
    let secs = (retro_hours * 3600.0).round() as i64;
    chrono::Utc::now() - chrono::Duration::try_seconds(secs).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{
        ImapClient, ImapLimits, ImapResponse, extract_fetches_with_limits, quote_arg,
        validate_command_value,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Regression: a response split across two reads (untagged line, then
    /// the tagged completion in a later segment — how Lark delivers SEARCH)
    /// must complete. Before the `&buf[..n]` fix, each short read appended
    /// the whole 8192-byte stack buffer, so NUL padding landed between the
    /// two lines and the tagged `A3 ` prefix was never matched, hanging
    /// `read_response` until the server dropped the connection.
    #[tokio::test]
    async fn command_response_deadline_is_enforced() {
        let (client_stream, _server_stream) = tokio::io::duplex(64);
        let mut limits = ImapLimits::default();
        limits.command_timeout = std::time::Duration::from_millis(50);
        let mut client = ImapClient::with_limits(client_stream, limits);
        let err = client
            .login("user@example.com", "password")
            .await
            .unwrap_err();
        assert!(err.contains("timed out"), "{err}");
    }

    #[tokio::test]
    async fn response_line_limit_is_enforced() {
        let (client_stream, mut server_stream) = tokio::io::duplex(4096);
        let writer = tokio::spawn(async move {
            let mut line = b"* SEARCH ".to_vec();
            line.extend(std::iter::repeat(b'A').take(64));
            line.extend_from_slice(b"\r\nA1 OK SEARCH completed\r\n");
            server_stream.write_all(&line).await.unwrap();
        });
        let mut limits = ImapLimits::default();
        limits.max_line_bytes = 16;
        let mut client = ImapClient::with_limits(client_stream, limits);
        let err = client.read_response("A1").await.unwrap_err();
        assert!(err.contains("line exceeds limit"), "{err}");
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn response_aggregate_limit_is_enforced() {
        let (client_stream, mut server_stream) = tokio::io::duplex(4096);
        let writer = tokio::spawn(async move {
            server_stream.write_all(&[b'x'; 256]).await.unwrap();
        });
        let mut limits = ImapLimits::default();
        limits.max_aggregate_bytes = 64;
        let mut client = ImapClient::with_limits(client_stream, limits);
        let err = client.read_response("A1").await.unwrap_err();
        assert!(err.contains("aggregate limit"), "{err}");
        writer.await.unwrap();
    }

    #[test]
    fn literal_limit_is_enforced() {
        let response = ImapResponse {
            command: "*".into(),
            status: "OK".into(),
            text: String::new(),
            untagged: Vec::new(),
            block: b"* 1 FETCH (UID 1 BODY[] {100}\r\nshort\r\n)\r\n".to_vec(),
        };
        let err = extract_fetches_with_limits(&response, 10).unwrap_err();
        assert!(err.contains("literal exceeds limit"), "{err}");
        assert!(extract_fetches_with_limits(&response, 200).is_ok());
    }

    #[tokio::test]
    async fn oversized_untagged_line_is_rejected_before_completion() {
        let (client_stream, mut server_stream) = tokio::io::duplex(4096);
        let writer = tokio::spawn(async move {
            let mut line = b"* SEARCH ".to_vec();
            line.extend(std::iter::repeat(b'A').take(64));
            line.extend_from_slice(b"\r\n");
            server_stream.write_all(&line).await.unwrap();
            // Give the client a chance to reject before the tagged completion.
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            let _ = server_stream.write_all(b"A1 OK SEARCH completed\r\n").await;
        });
        let mut limits = ImapLimits::default();
        limits.max_line_bytes = 16;
        let mut client = ImapClient::with_limits(client_stream, limits);
        let err = client.read_response("A1").await.unwrap_err();
        assert!(err.contains("line exceeds limit"), "{err}");
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn invalid_utf8_cannot_inflate_past_aggregate_limit() {
        let (client_stream, mut server_stream) = tokio::io::duplex(4096);
        let writer = tokio::spawn(async move {
            server_stream.write_all(&[0xff; 128]).await.unwrap();
        });
        let mut limits = ImapLimits::default();
        // Raw wire bytes are counted directly; 128 invalid octets exceed 100.
        limits.max_aggregate_bytes = 100;
        let mut client = ImapClient::with_limits(client_stream, limits);
        let err = client.read_response("A1").await.unwrap_err();
        assert!(err.contains("aggregate limit"), "{err}");
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn oversized_literal_declaration_is_rejected_before_payload() {
        let (client_stream, mut server_stream) = tokio::io::duplex(4096);
        let writer = tokio::spawn(async move {
            server_stream
                .write_all(b"* 1 FETCH (UID 1 BODY[] {100}\r\n")
                .await
                .unwrap();
            // The payload is never sent; rejection must happen at the marker.
        });
        let mut limits = ImapLimits::default();
        limits.max_literal_bytes = 10;
        let mut client = ImapClient::with_limits(client_stream, limits);
        let err = client.read_response("A1").await.unwrap_err();
        assert!(err.contains("literal exceeds limit"), "{err}");
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn oversized_pre_literal_line_is_rejected() {
        let (client_stream, mut server_stream) = tokio::io::duplex(4096);
        let writer = tokio::spawn(async move {
            let mut line = b"* SEARCH ".to_vec();
            line.extend(std::iter::repeat(b'A').take(64));
            line.extend_from_slice(b" BODY[] {10}\r\nA1 OK SEARCH completed\r\n");
            server_stream.write_all(&line).await.unwrap();
        });
        let mut limits = ImapLimits::default();
        limits.max_line_bytes = 16;
        let mut client = ImapClient::with_limits(client_stream, limits);
        let err = client.read_response("A1").await.unwrap_err();
        assert!(err.contains("line exceeds limit"), "{err}");
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn invalid_utf8_literal_payload_is_skipped_by_wire_octets() {
        let (client_stream, mut server_stream) = tokio::io::duplex(4096);
        let writer = tokio::spawn(async move {
            server_stream
                .write_all(
                    b"* 1 FETCH (UID 1 BODY[] {4}\r\n\xff\xff\xff\xff\r\nA1 OK FETCH completed\r\n",
                )
                .await
                .unwrap();
        });
        let mut limits = ImapLimits::default();
        limits.max_line_bytes = 64;
        limits.max_literal_bytes = 10;
        let mut client = ImapClient::with_limits(client_stream, limits);
        let response = client.read_response("A1").await.expect("valid raw literal");
        assert_eq!(response.status, "OK");
        assert_eq!(response.block.len(), 35);
        assert!(response.block.windows(4).any(|w| w == [0xff; 4]));
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn read_response_completes_on_split_reads() {
        use super::ImapClient;
        use tokio::io::{AsyncWriteExt, duplex};
        let (client_stream, mut server_stream) = duplex(65536);
        let writer = tokio::spawn(async move {
            // First segment: the untagged SEARCH result only.
            server_stream
                .write_all(b"* SEARCH 41 42\r\n")
                .await
                .unwrap();
            server_stream.flush().await.unwrap();
            // Give the client time to consume segment 1 in its own read()
            // before segment 2 arrives, forcing the split-read path.
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            // Second segment: the tagged completion line.
            server_stream
                .write_all(b"A3 OK SEARCH completed\r\n")
                .await
                .unwrap();
            server_stream.flush().await.unwrap();
        });
        let mut client = ImapClient::new(client_stream);
        // Bound the wait: with the bug this hangs, and a hang must surface
        // as a test failure rather than freezing the suite.
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.read_response("A3"),
        )
        .await;
        writer.await.unwrap();
        let resp = outcome
            .expect("read_response must not hang on a split response")
            .expect("SEARCH response should parse as OK");
        assert_eq!(resp.status, "OK");
        assert!(
            resp.untagged.iter().any(|l| l.contains("SEARCH 41 42")),
            "untagged SEARCH line should be preserved, got {:?}",
            resp.untagged
        );
    }

    #[tokio::test]
    async fn select_rejects_control_characters_before_writing() {
        let (client_stream, mut server_stream) = tokio::io::duplex(64);
        let mut client = ImapClient::new(client_stream);
        let err = client.select("INBOX\n").await.unwrap_err();
        assert!(err.contains("control characters"), "{err}");
        let mut probe = [0u8; 1];
        let read = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            server_stream.read(&mut probe),
        )
        .await;
        assert!(read.is_err(), "no server write expected, got {read:?}");
    }

    #[tokio::test]
    async fn list_rejects_control_characters_before_writing() {
        let (client_stream, mut server_stream) = tokio::io::duplex(64);
        let mut client = ImapClient::new(client_stream);
        let err = client.list("", "*\n").await.unwrap_err();
        assert!(err.contains("control characters"), "{err}");
        let mut probe = [0u8; 1];
        let read = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            server_stream.read(&mut probe),
        )
        .await;
        assert!(read.is_err(), "no server write expected, got {read:?}");
    }

    #[tokio::test]
    async fn search_rejects_control_characters_before_writing() {
        let (client_stream, mut server_stream) = tokio::io::duplex(64);
        let mut client = ImapClient::new(client_stream);
        let err = client.search("ALL\n").await.unwrap_err();
        assert!(err.contains("control characters"), "{err}");
        let mut probe = [0u8; 1];
        let read = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            server_stream.read(&mut probe),
        )
        .await;
        assert!(read.is_err(), "no server write expected, got {read:?}");
    }

    #[test]
    fn list_mailbox_name_parser_is_narrow_and_case_insensitive() {
        assert_eq!(
            super::parse_list_mailbox_name(r#"* LIST (\HasNoChildren) "/" INBOX"#),
            Some("INBOX".to_owned())
        );
        assert_eq!(
            super::parse_list_mailbox_name(r#"* LIST (\HasNoChildren) "/" "inbox""#),
            Some("inbox".to_owned())
        );
        assert_eq!(
            super::parse_list_mailbox_name(r#"* LIST (\HasNoChildren) "/" "Archive-INBOX""#),
            Some("Archive-INBOX".to_owned())
        );
        assert!(!super::list_response_has_inbox(&ImapResponse {
            command: "*".into(),
            status: "OK".into(),
            text: String::new(),
            untagged: vec![r#"* LIST (\HasNoChildren) "/" "Archive-INBOX""#.into()],
            block: Vec::new(),
        }));
        assert!(super::list_response_has_inbox(&ImapResponse {
            command: "*".into(),
            status: "OK".into(),
            text: String::new(),
            untagged: vec![r#"* LIST (\HasNoChildren) "/" "inbox""#.into()],
            block: Vec::new(),
        }));
    }

    #[test]
    fn command_values_reject_control_characters() {
        assert!(validate_command_value("user@gmail.com").is_ok());
        assert!(validate_command_value("abcd efgh").is_ok());
        assert!(validate_command_value("user\nname@gmail.com").is_err());
        assert!(validate_command_value("pass\rword").is_err());
        assert!(validate_command_value("tab\tvalue").is_err());
        assert!(validate_command_value("nul\0value").is_err());
    }

    #[tokio::test]
    async fn login_rejects_control_characters_before_writing() {
        let (client_stream, mut server_stream) = tokio::io::duplex(64);
        let mut client = ImapClient::new(client_stream);
        let err = client
            .login("user\nname@gmail.com", "password")
            .await
            .unwrap_err();
        assert!(err.contains("control characters"), "{err}");

        // The rejected command must not reach the server: a read on the
        // server side must time out rather than receive bytes.
        let mut probe = [0u8; 1];
        let read = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            server_stream.read(&mut probe),
        )
        .await;
        assert!(read.is_err(), "no server write expected, got {read:?}");
    }

    #[test]
    fn quote_arg_wraps_and_escapes() {
        // Plain value: just wrapped in quotes.
        assert_eq!(quote_arg("abcdefghijklmnop"), "\"abcdefghijklmnop\"");
        // Gmail display form with spaces survives as one quoted argument.
        assert_eq!(quote_arg("abcd efgh ijkl mnop"), "\"abcd efgh ijkl mnop\"");
        // Backslash and double-quote are escaped per RFC 3501 §4.3.
        assert_eq!(quote_arg("a\"b\\c"), "\"a\\\"b\\\\c\"");
        // Empty value is still a valid empty quoted string.
        assert_eq!(quote_arg(""), "\"\"");
    }
}
