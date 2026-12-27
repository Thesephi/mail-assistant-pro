//! Fetch loop shared by GUI and daemon (SPEC-006 §6.6, SPEC-002 §2.2):
//! one IMAP cycle per enabled mailbox per its own interval, bounded
//! concurrency across due mailboxes (one mailbox's failure never aborts the
//! others), in-place config reload, per-mailbox dedup indexes
//! `data/fetch-index-<id>.json`, classification, and routing to the
//! conversation tracker.

use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;

use serde::{Deserialize, Serialize};

// Daemon lifecycle (SPEC-015) lives in `super::daemon`; re-exported here so
// existing `fetcher::*` call sites (CLI, GUI, integration tests) keep
// resolving unchanged.
pub use crate::backend::daemon::*;

use super::classify::{self, ImportanceCategory, classify_email_with_bulk};
use super::config::{self, ImapMailboxConfig};
use super::imap::{self, ImapClient};
type GmailClient = ImapClient<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>;
use super::mime;
use super::summarize::heuristic_summarize;
use super::tracker::{self, FetchedEmail};

/// Result of one fetch cycle (SPEC-006 §6.4 `fetch run`).
#[derive(Debug, Clone, Serialize, Default)]
pub struct FetchResult {
    pub fetched: u32,
    pub new_conversations: u32,
    pub errors: Vec<String>,
    /// SPEC-011 §11.3: conversation files created or appended during this
    /// cycle (file name, created flag — OR'd across repeated touches). Not
    /// part of any wire payload; assembled by the CLI `fetch-smart` command.
    #[serde(skip)]
    pub touched: Vec<(String, bool)>,
    /// Explicit per-mailbox cycle outcome for daemon backoff
    /// (SPEC-014 §14.3). Not part of any wire payload.
    #[serde(skip)]
    pub mailbox_succeeded: bool,
}

/// `data/fetch-index-<mailbox-id>.json` — per-mailbox dedup state across
/// restarts (SPEC-002 §2.3, SPEC-006 §6.2).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(crate) struct FetchIndex {
    #[serde(default)]
    seen_message_ids: Vec<String>,
    #[serde(default)]
    seen_uids: Vec<u32>,
    #[serde(default)]
    uidvalidity: Option<u32>,
    #[serde(default)]
    // Read by the daemon backoff (`super::daemon`).
    pub(crate) last_fetch: Option<String>,
    /// SPEC-011 §11.4: timestamp of the last cycle that actually retrieved
    /// the mailbox (no mailbox-level failure). The smart-fetch baseline;
    /// `last_fetch` keeps stamping on every cycle for daemon backoff.
    #[serde(default)]
    last_success_fetch: Option<String>,
    #[serde(default)]
    last_result: Option<serde_json::Value>,
    #[serde(default)]
    error: Option<String>,
    /// Routing map (SPEC-002 §2.5): message-id (angle brackets stripped) →
    /// conversation file name. Lets replies whose subject changed still
    /// join the right conversation via In-Reply-To/References. Entries
    /// predating this feature are simply absent — those conversations keep
    /// the subject-derived naming (no migration, per SPEC-003 §3.2).
    #[serde(default)]
    conversation_of: BTreeMap<String, String>,
}

fn index_path(data_dir: &Path, mailbox_id: &str) -> std::path::PathBuf {
    data_dir.join(format!("fetch-index-{mailbox_id}.json"))
}

#[derive(Debug)]
enum IndexLoadStatus {
    Loaded(FetchIndex),
    Missing,
    Quarantined(std::path::PathBuf),
    Error(String),
}

fn load_index_status(data_dir: &Path, mailbox_id: &str) -> IndexLoadStatus {
    // SPEC-004 §4.4: ids interpolate into file paths — refuse malformed ones
    // before touching the filesystem.
    if !config::is_valid_mailbox_id(mailbox_id) {
        return IndexLoadStatus::Error(
            "mailbox id is not a valid 16-hex-char identifier; fetch index unavailable".to_owned(),
        );
    }
    let path = index_path(data_dir, mailbox_id);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return IndexLoadStatus::Missing,
        Err(e) => return IndexLoadStatus::Error(format!("fetch index read failed: {e}")),
    };
    match serde_json::from_str(&raw) {
        Ok(index) => IndexLoadStatus::Loaded(index),
        Err(e) => match super::quarantine_file(
            &path,
            &format!("fetch-index-{mailbox_id}.corrupt"),
            "json",
            5,
        ) {
            Ok(quarantined) => IndexLoadStatus::Quarantined(quarantined),
            Err(qe) => IndexLoadStatus::Error(format!(
                "fetch index is invalid ({e}); quarantine also failed: {qe}"
            )),
        },
    }
}

pub(crate) fn load_index(data_dir: &Path, mailbox_id: &str) -> FetchIndex {
    // Read-only peek: scheduler/baseline paths must not quarantine silently.
    // Explicit recovery happens in load_index_status callers that can surface
    // the dedup-reset error. An invalid id never reaches the filesystem
    // (SPEC-001 §1.4 shape, SPEC-004 §4.4 boundary).
    if !config::is_valid_mailbox_id(mailbox_id) {
        return FetchIndex::default();
    }
    fs::read_to_string(index_path(data_dir, mailbox_id))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn index_lock_path(data_dir: &Path, mailbox_id: &str) -> std::path::PathBuf {
    data_dir.join(format!("fetch-index-{mailbox_id}.lock"))
}

fn save_index_unlocked(
    data_dir: &Path,
    mailbox_id: &str,
    index: &FetchIndex,
) -> Result<(), String> {
    let json = serde_json::to_string_pretty(index)
        .map_err(|e| format!("failed to serialize fetch index: {e}"))?;
    super::write_atomic(&index_path(data_dir, mailbox_id), &json, 0o600)
        .map_err(|e| format!("failed to write fetch index: {e}"))
}

/// Run one fetch cycle across every usable mailbox (SPEC-002 §2.2):
/// sequential iteration; a failing mailbox is logged and skipped without
/// affecting the others. Gated mailboxes (SPEC-009 §9.1), disabled
/// mailboxes, and mailboxes with incomplete credentials are skipped.
/// A graceful noop (empty result) when no mailbox is configured.
pub async fn run_cycle(data_dir: &Path) -> FetchResult {
    // Fresh install (no config.json): zero mailboxes, nothing to do —
    // `fetch run` succeeds with an empty result (SPEC-006 §6.4).
    let config = match config::load_status(data_dir) {
        config::LoadStatus::Loaded(config) => config,
        config::LoadStatus::Missing => return FetchResult::default(),
        config::LoadStatus::Quarantined(path) => {
            let mut result = FetchResult::default();
            result.errors.push(format!(
                "config was corrupt and quarantined at {}",
                path.display()
            ));
            return result;
        }
        config::LoadStatus::Error(e) => {
            let mut result = FetchResult::default();
            result.errors.push(e);
            return result;
        }
    };
    let indices = config.usable_indices();
    run_cycle_indices(data_dir, &config, &indices).await
}

/// Run one fetch cycle for a **single** configured mailbox (SPEC-001 §1.3,
/// v0.24). The Config view's "Fetch now" button uses this so fetching one
/// mailbox never touches the others: no other mailbox is connected to, and
/// no other fetch index is recorded. Validation mirrors the per-mailbox
/// checks of [`run_cycle_indices`], but an unfetchable mailbox yields an
/// explicit error instead of a silent skip — the user explicitly clicked on
/// *this* mailbox, so a no-op would be indistinguishable from success.
pub async fn run_cycle_one(data_dir: &Path, index: usize) -> FetchResult {
    let config = match config::load_status(data_dir) {
        config::LoadStatus::Loaded(config) => config,
        config::LoadStatus::Missing => {
            let mut result = FetchResult::default();
            result.errors.push("no mailbox configuration".to_owned());
            return result;
        }
        config::LoadStatus::Quarantined(path) => {
            let mut result = FetchResult::default();
            result.errors.push(format!(
                "config was corrupt and quarantined at {}",
                path.display()
            ));
            return result;
        }
        config::LoadStatus::Error(e) => {
            let mut result = FetchResult::default();
            result.errors.push(e);
            return result;
        }
    };
    // SPEC-001 §1.3 (v0.24): the Config view can close while a fetch was
    // being prepared (e.g. the mailbox was removed in another window);
    // a stale index is an error, never a silent empty result.
    let Some(mb) = config.mailboxes.get(index) else {
        let mut result = FetchResult::default();
        result.errors.push("mailbox no longer exists".to_owned());
        return result;
    };
    if !mb.enabled {
        let mut result = FetchResult::default();
        result.errors.push("mailbox is disabled".to_owned());
        return result;
    }
    if mb.email.is_empty() || mb.provider.is_empty() {
        let mut result = FetchResult::default();
        result.errors.push("mailbox is not configured".to_owned());
        return result;
    }
    if mb.app_password.is_empty() {
        let mut result = FetchResult::default();
        match mb.secret_error {
            // SPEC-004 §4.9.5: a credential that failed to decrypt gets a
            // dedicated error — never an IMAP attempt.
            Some(err) => result.errors.push(err.reason().to_owned()),
            None => result.errors.push("app password is missing".to_owned()),
        }
        return result;
    }
    if !mb.provider_supported() {
        let mut result = FetchResult::default();
        result
            .errors
            .push(format!("unsupported provider '{}'", mb.provider));
        return result;
    }
    run_cycle_with(data_dir, mb).await
}

/// Run one fetch cycle across only the mailboxes whose schedule is due
/// (SPEC-002 §2.2). The daemon uses this so a due mailbox does not cause
/// every other mailbox to be fetched. The CLI on-demand `fetch run` keeps
/// using [`run_cycle`], which considers every usable mailbox; the GUI
/// Config view's "Fetch now" uses [`run_cycle_one`] for the single mailbox
/// being edited (SPEC-001 §1.3, v0.24).
pub async fn run_cycle_due(data_dir: &Path) -> FetchResult {
    let config = match config::load_status(data_dir) {
        config::LoadStatus::Loaded(config) => config,
        config::LoadStatus::Missing => return FetchResult::default(),
        config::LoadStatus::Quarantined(path) => {
            let mut result = FetchResult::default();
            result.errors.push(format!(
                "config was corrupt and quarantined at {}",
                path.display()
            ));
            return result;
        }
        config::LoadStatus::Error(e) => {
            let mut result = FetchResult::default();
            result.errors.push(e);
            return result;
        }
    };
    let indices = mailbox_due_indices_from(&config, data_dir);
    if indices.is_empty() {
        return FetchResult::default();
    }
    run_cycle_indices(data_dir, &config, &indices).await
}

async fn run_cycle_indices(
    data_dir: &Path,
    config: &config::AppConfig,
    indices: &[usize],
) -> FetchResult {
    let mut result = FetchResult::default();
    let mut outcomes: Vec<Option<FetchResult>> = (0..indices.len()).map(|_| None).collect();
    let mut final_errors = vec![false; indices.len()];
    let mut cycles = Vec::new();
    for (pos, &idx) in indices.iter().enumerate() {
        let mb = &config.mailboxes[idx];
        // SPEC-012 §12.4: an unconfigured mailbox (empty email **or** empty
        // provider placeholder) is silently skipped — never an
        // `unsupported provider ''` error.
        if !mb.enabled || mb.email.is_empty() || mb.provider.is_empty() {
            continue;
        }
        if mb.app_password.is_empty() {
            // SPEC-004 §4.9.5: a credential that failed to decrypt gets a
            // dedicated re-entry error — never an IMAP attempt, never a
            // silent skip. A never-configured password (first use) keeps
            // the historical silent skip.
            if let Some(err) = mb.secret_error {
                let mut validation = FetchResult::default();
                validation
                    .errors
                    .push(format!("{}: {}", mb.email, err.reason()));
                outcomes[pos] = Some(validation);
                final_errors[pos] = true;
            }
            continue;
        }
        if !mb.provider_supported() {
            let mut validation = FetchResult::default();
            validation.errors.push(format!(
                "{}: unsupported provider '{}'",
                mb.email, mb.provider
            ));
            outcomes[pos] = Some(validation);
            final_errors[pos] = true;
            continue;
        }
        // Each task owns the small config snapshot and data-dir path it needs.
        // This keeps the per-mailbox cycle independent without sharing mutable
        // scheduler state across tasks.
        let mb = mb.clone();
        let data_dir = data_dir.to_path_buf();
        cycles.push((
            pos,
            Box::pin(async move { run_cycle_with(&data_dir, &mb).await }),
        ));
    }

    for (pos, mut single) in run_bounded_cycles(cycles, MAX_CONCURRENT_MAILBOX_CYCLES).await {
        if pos >= final_errors.len() {
            result.errors.extend(single.errors);
            continue;
        }
        if final_errors[pos] {
            continue;
        }
        let mailbox_email = &config.mailboxes[indices[pos]].email;
        single.errors = single
            .errors
            .into_iter()
            .map(|e| format!("{mailbox_email}: {e}"))
            .collect();
        outcomes[pos] = Some(single);
    }
    for single in outcomes.into_iter().flatten() {
        result.fetched += single.fetched;
        result.new_conversations += single.new_conversations;
        result.errors.extend(single.errors);
    }
    result
}

struct IndexedCycle<F> {
    idx: usize,
    future: F,
}

impl<F> std::future::Future for IndexedCycle<F>
where
    F: std::future::Future<Output = FetchResult> + Unpin,
{
    type Output = (usize, FetchResult);

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let idx = self.idx;
        let future = &mut self.as_mut().future;
        match std::panic::catch_unwind(AssertUnwindSafe(|| {
            std::future::Future::poll(std::pin::Pin::new(future), cx)
        })) {
            Ok(std::task::Poll::Ready(result)) => std::task::Poll::Ready((idx, result)),
            Ok(std::task::Poll::Pending) => std::task::Poll::Pending,
            Err(_) => {
                let mut result = FetchResult::default();
                result.errors.push("mailbox fetch task failed".to_owned());
                std::task::Poll::Ready((idx, result))
            }
        }
    }
}

/// Run already-built mailbox cycles with a bounded number of concurrent
/// tasks. The result keeps input order even when cycles complete in another
/// order. A task failure is reported without cancelling sibling cycles.
pub(crate) async fn run_bounded_cycles<Fut>(
    cycles: Vec<(usize, Fut)>,
    limit: usize,
) -> Vec<(usize, FetchResult)>
where
    Fut: std::future::Future<Output = FetchResult> + Send + Unpin + 'static,
{
    let semaphore = Arc::new(Semaphore::new(limit.max(1)));
    let mut tasks = JoinSet::new();
    for (idx, cycle) in cycles {
        let semaphore = Arc::clone(&semaphore);
        tasks.spawn(async move {
            let Ok(_permit) = semaphore.acquire().await else {
                let mut result = FetchResult::default();
                result
                    .errors
                    .push("mailbox fetch concurrency limit unavailable".to_owned());
                return (idx, result);
            };
            IndexedCycle { idx, future: cycle }.await
        });
    }

    let mut completed = Vec::new();
    while let Some(joined) = tasks.join_next().await {
        match joined {
            Ok(item) => completed.push(item),
            Err(_) => {
                let mut result = FetchResult::default();
                result.errors.push("mailbox fetch task failed".to_owned());
                completed.push((usize::MAX, result));
            }
        }
    }
    completed.sort_by_key(|(idx, _)| *idx);
    completed
}

pub async fn run_cycle_with(data_dir: &Path, mb: &ImapMailboxConfig) -> FetchResult {
    run_cycle_with_retro(data_dir, mb, mb.fetch_retro_hours).await
}

/// Per-mailbox cycle with an explicit retro window (SPEC-011 §11.2). The
/// plain path (`run_cycle_with`) passes the configured window; the smart
/// path (`run_cycle_smart`) passes a one-shot widened window. Everything
/// else — search, cutoff, dedup, classification, routing, recording — is
/// identical (SPEC-002 §2.2).
pub async fn run_cycle_with_retro(
    data_dir: &Path,
    mb: &ImapMailboxConfig,
    retro_hours: f64,
) -> FetchResult {
    // SPEC-004 §4.4 / SPEC-001 §1.4: a hand-edited config must never redirect
    // fetch-index reads/writes outside `data/`. Checked at the single entry
    // point every cycle path funnels through.
    if !config::is_valid_mailbox_id(&mb.id) {
        let mut result = FetchResult::default();
        result.errors.push(format!(
            "{}: mailbox id is not a valid 16-hex-char identifier; fetch skipped",
            mb.email
        ));
        return result;
    }
    let Some(spec) = super::provider::provider_spec(&mb.provider) else {
        let mut result = FetchResult::default();
        result
            .errors
            .push(format!("unsupported provider '{}'", mb.provider));
        return result;
    };
    timeout(MAILBOX_CYCLE_TIMEOUT, async {
        let client_result: Result<GmailClient, String> = ImapClient::<
            tokio_rustls::client::TlsStream<tokio::net::TcpStream>,
        >::connect(spec.host, spec.port)
        .await;
        let client: GmailClient = match client_result {
            Ok(c) => c,
            Err(_e) => {
                // SPEC-014 §14.5: remote error text is not propagated; the
                // category is stable and credential-free.
                let mut result = FetchResult::default();
                result.errors.push("IMAP connection failed".to_owned());
                if let Err(e) = record_cycle(
                    data_dir,
                    &mb.id,
                    &result_json(&result),
                    Some(&result.errors.join("; ")),
                    false,
                ) {
                    result
                        .errors
                        .push(format!("fetch index record failed: {e}"));
                }
                return result;
            }
        };
        run_cycle_with_client(client, data_dir, mb, retro_hours).await
    })
    .await
    .unwrap_or_else(|_| {
        let mut result = FetchResult::default();
        result
            .errors
            .push("mailbox fetch cycle timed out".to_owned());
        result
    })
}

/// Per-mailbox cycle over an already-connected IMAP session. The client is
/// generic so tests can inject a duplex stream and verify protocol-error
/// redaction without a TLS/network seam (SPEC-014 §14.5).
pub async fn run_cycle_with_client<S>(
    client: ImapClient<S>,
    data_dir: &Path,
    mb: &ImapMailboxConfig,
    retro_hours: f64,
) -> FetchResult
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    run_cycle_with_client_deadline(client, data_dir, mb, retro_hours, MAILBOX_CYCLE_TIMEOUT).await
}

/// Per-mailbox client cycle with an injectable deadline for tests
/// (SPEC-014 §14.1).
pub async fn run_cycle_with_client_deadline<S>(
    client: ImapClient<S>,
    data_dir: &Path,
    mb: &ImapMailboxConfig,
    retro_hours: f64,
    deadline: Duration,
) -> FetchResult
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    timeout(
        deadline,
        run_cycle_with_client_inner(client, data_dir, mb, retro_hours),
    )
    .await
    .unwrap_or_else(|_| {
        let mut result = FetchResult::default();
        result
            .errors
            .push("mailbox fetch cycle timed out".to_owned());
        result
    })
}

async fn run_cycle_with_client_inner<S>(
    mut client: ImapClient<S>,
    data_dir: &Path,
    mb: &ImapMailboxConfig,
    retro_hours: f64,
) -> FetchResult
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut result = FetchResult::default();
    // SPEC-004 §4.4: defense in depth — the generic client seam can be driven
    // directly (tests); refuse malformed ids before any index path use.
    if !config::is_valid_mailbox_id(&mb.id) {
        result
            .errors
            .push("mailbox id is not a valid 16-hex-char identifier; fetch skipped".to_owned());
        return result;
    }
    // Poll the lock instead of blocking the async task: a contended owner
    // must not prevent the surrounding whole-cycle deadline from firing
    // (SPEC-014 §14.1/§14.4).
    let _index_lock = loop {
        match super::lock::FileLock::try_acquire(&index_lock_path(data_dir, &mb.id)) {
            Ok(lock) => break lock,
            Err(_e) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    };
    if let Err(_e) = client.login(&mb.email, &mb.app_password).await {
        result.errors.push("IMAP authentication failed".to_owned());
        if let Err(e) = record_cycle_unlocked(
            data_dir,
            &mb.id,
            &result_json(&result),
            Some(&result.errors.join("; ")),
            false,
        ) {
            result
                .errors
                .push(format!("fetch index record failed: {e}"));
        }
        return result;
    }
    let select_response = match client.select("INBOX").await {
        Ok(r) => r,
        Err(_e) => {
            result
                .errors
                .push("IMAP mailbox selection failed".to_owned());
            if let Err(e) = record_cycle_unlocked(
                data_dir,
                &mb.id,
                &result_json(&result),
                Some(&result.errors.join("; ")),
                false,
            ) {
                result
                    .errors
                    .push(format!("fetch index record failed: {e}"));
            }
            return result;
        }
    };

    let mut index = match load_index_status(data_dir, &mb.id) {
        IndexLoadStatus::Loaded(index) => index,
        IndexLoadStatus::Missing => FetchIndex::default(),
        IndexLoadStatus::Quarantined(path) => {
            result.errors.push(format!(
                "fetch index was corrupt, dedup state was reset, and the file was quarantined at {}",
                path.display()
            ));
            FetchIndex::default()
        }
        IndexLoadStatus::Error(e) => {
            result.errors.push(e);
            FetchIndex::default()
        }
    };
    // UIDVALIDITY guard (RFC 3501): record the server's value so UID-based
    // dedup is enabled for messages without a Message-Id. A changed value
    // means the UID space was reset — stale UIDs are meaningless.
    if let Some(v) = imap::extract_uidvalidity(&select_response) {
        if index.uidvalidity != Some(v) {
            index.seen_uids.clear();
        }
        index.uidvalidity = Some(v);
    }
    // SPEC-002 §2.2: SINCE is day-granular, so it only bounds the result
    // set; the exact sub-hour window is applied per message below.
    let cutoff = imap::retro_cutoff(retro_hours);
    let since = imap::since_criteria(retro_hours);
    let uids = match client.search(&since).await {
        Ok(s) => s,
        Err(_e) => {
            result.errors.push("IMAP search failed".to_owned());
            if let Err(e) = record_cycle_unlocked(
                data_dir,
                &mb.id,
                &result_json(&result),
                Some(&result.errors.join("; ")),
                false,
            ) {
                result
                    .errors
                    .push(format!("fetch index record failed: {e}"));
            }
            return result;
        }
    };

    let want_labels = super::classify::provider_supports(&mb.provider, "labels");
    let _want_thread = super::classify::provider_supports(&mb.provider, "thread");
    let summarizer = ConversationSummarizer::from_mailbox(mb);

    for uid in uids {
        let fetches = match client.fetch_one(uid).await {
            Ok(f) => f,
            Err(_e) => {
                // Do not echo raw server text; the stable UID is enough for
                // local diagnosis and contains no credentials.
                result
                    .errors
                    .push(format!("IMAP fetch failed for UID {uid}"));
                continue;
            }
        };
        for fetch in fetches {
            let Some(parsed) = parse_message(&fetch) else {
                continue;
            };
            // Exact retro cutoff (SPEC-002 §2.2): a message older than the
            // window is skipped. An absent/unparseable Date is kept — no
            // date is not proof of age.
            if let Some(ts) = parse_message_date(parsed.date())
                && ts < cutoff
            {
                continue;
            }
            // Dedup: message-id, then UID (with UIDVALIDITY guard).
            if !parsed.message_id().is_empty()
                && index
                    .seen_message_ids
                    .iter()
                    .any(|m| m == parsed.message_id())
            {
                continue;
            }
            if parsed.message_id().is_empty()
                && index.uidvalidity.is_some()
                && index.seen_uids.contains(&fetch.uid)
            {
                continue;
            }

            let labels = if want_labels {
                fetch
                    .labels_raw
                    .as_deref()
                    .map(imap::parse_labels)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };

            // SPEC-002 §2.4 layer 1: bulk-mail headers are explicit sender
            // declarations and win over labels and keyword heuristics.
            let bulk = classify::BulkSignals {
                list_unsubscribe: parsed.inner.list_unsubscribe,
                list_id: parsed.inner.list_id,
                precedence_bulk: parsed.inner.precedence_bulk,
                precedence_list: parsed.inner.precedence_list,
            };
            let category = classify_email_with_bulk(
                Some(&labels),
                &mb.provider,
                parsed.subject(),
                parsed.sender_addr(),
                &bulk,
            );
            if matches!(
                category,
                ImportanceCategory::Advertisement | ImportanceCategory::Social
            ) {
                remember(&mut index, parsed.message_id(), fetch.uid);
                result.fetched += 1;
                continue;
            }

            let email = FetchedEmail {
                from_name: parsed.sender_name().to_owned(),
                from_addr: parsed.sender_addr().to_owned(),
                to: parsed.to().to_vec(),
                cc: parsed.cc().to_vec(),
                bcc: parsed.bcc().to_vec(),
                date: parsed.date().to_owned(),
                subject: parsed.subject().to_owned(),
                body: parsed.body().to_owned(),
            };
            // SPEC-002 §2.5: route by In-Reply-To/References first (exact
            // signal), subject-derived naming is the fallback.
            let hint = routing_candidates(parsed.in_reply_to(), parsed.references())
                .iter()
                .find_map(|id| index.conversation_of.get(id))
                .cloned();
            // Unroutable guard (SPEC-003 §3.4): see `is_unroutable`.
            if is_unroutable(parsed.subject(), hint.as_deref()) {
                remember(&mut index, parsed.message_id(), fetch.uid);
                result.fetched += 1;
                continue;
            }
            // The LLM wait is async, so the whole-cycle timeout and daemon
            // cancellation can interrupt it without orphaning a blocking task.
            let processed = tracker::add_email_to_conversation_async(
                data_dir,
                &email,
                &mb.id,
                &mb.email,
                &|conv| summarizer.summarize(conv),
                hint.as_deref(),
            )
            .await;
            match processed {
                Ok((file_name, created)) => {
                    if created {
                        result.new_conversations += 1;
                    }
                    // SPEC-011 §11.3: remember every file this cycle touched.
                    record_touched(&mut result.touched, &file_name, created);
                    // Teach the routing map: this message and every id in its
                    // threading headers now resolve to this conversation.
                    let own_id = parsed.message_id();
                    if !own_id.is_empty() {
                        index
                            .conversation_of
                            .insert(own_id.to_owned(), file_name.clone());
                    }
                    for id in routing_candidates(parsed.in_reply_to(), parsed.references()) {
                        index.conversation_of.insert(id, file_name.clone());
                    }
                    // Only a persisted message may suppress future retries.
                    remember(&mut index, parsed.message_id(), fetch.uid);
                }
                Err(e) => result.errors.push(e),
            }
            result.fetched += 1;
        }
    }

    let _ = client.logout().await;
    let last_result = serde_json::json!({
        "fetched": result.fetched,
        "newConversations": result.new_conversations,
        "errors": result.errors,
    });
    // Update and persist the already-mutated index once. Reloading from disk
    // here could restore stale dedup state if the previous write failed.
    index.last_result = Some(last_result);
    index.last_fetch = Some(now_iso());
    index.last_success_fetch = Some(now_iso());
    index.error = result.errors.first().map(|e| e.to_owned());
    match save_index_unlocked(data_dir, &mb.id, &index) {
        Ok(()) => result.mailbox_succeeded = true,
        Err(e) => result.errors.push(format!("fetch index save failed: {e}")),
    }
    result
}

// ---------------------------------------------------------------------------
// Smart fetch (SPEC-011): one-shot retro widening for on-demand fetches.
// ---------------------------------------------------------------------------

/// SPEC-011 §11.2: fixed margin (in hours) added on top of the smart-fetch
/// baseline — covers clock skew and mail still in flight.
pub const SMART_FETCH_MARGIN_HOURS: f64 = 0.5;

/// Whole per-mailbox fetch-cycle deadline (SPEC-014 §14.1).
pub const MAILBOX_CYCLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Maximum number of mailbox cycles that may run at the same time
/// (SPEC-002 §2.2, SPEC-014 §14.1). The daemon still evaluates every due
/// mailbox, but excess cycles wait for a permit instead of growing active
/// network work without bound.
pub const MAX_CONCURRENT_MAILBOX_CYCLES: usize = 4;

/// SPEC-011 §11.2: the effective retro window for one smart fetch of a
/// mailbox. The window is `max(configured, now − baseline + margin)`: it
/// only grows, never shrinks below the mailbox's configured
/// `fetchRetroHours`, and a never-fetched mailbox (no `lastSuccessFetch`
/// baseline) falls back to the configured value. Returns
/// `(effective_hours, widened)`; `widened` is true when the effective
/// window exceeded the configured one. Pure function — `now` is injected
/// for tests.
pub fn smart_retro_hours(
    configured: f64,
    baseline: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> (f64, bool) {
    let Some(baseline) = baseline
        .and_then(|b| chrono::DateTime::parse_from_rfc3339(b).ok())
        .map(|t| t.with_timezone(&chrono::Utc))
    else {
        return (configured, false);
    };
    let elapsed_hours = (now - baseline).num_seconds().max(0) as f64 / 3600.0;
    let required = elapsed_hours + SMART_FETCH_MARGIN_HOURS;
    if required > configured {
        (required, true)
    } else {
        (configured, false)
    }
}

/// SPEC-011 §11.3: merge a touched-conversation entry; the `created` flag
/// wins across repeated touches of the same file within one cycle.
fn record_touched(touched: &mut Vec<(String, bool)>, file: &str, created: bool) {
    match touched.iter_mut().find(|(f, _)| f == file) {
        Some((_, c)) => *c |= created,
        None => touched.push((file.to_owned(), created)),
    }
}

type SmartCycleFuture = Pin<Box<dyn Future<Output = FetchResult> + Send>>;

/// One classified smart-fetch mailbox: its observable outcome is complete
/// before the network task starts, while the cycle stays separable so all
/// ready mailboxes can be driven with the shared bounded scheduler.
struct SmartMailboxPreparation {
    outcome: SmartMailboxOutcome,
    errors: Vec<String>,
    cycle: Option<SmartCycleFuture>,
}

fn prepare_smart_mailbox(
    data_dir: &Path,
    mb: &ImapMailboxConfig,
) -> Option<SmartMailboxPreparation> {
    let outcome = |widened: bool, retro: f64| SmartMailboxOutcome {
        id: mb.id.clone(),
        email: mb.email.clone(),
        retro_hours_used: retro,
        widened,
    };
    // Disabled mailboxes are not considered. SPEC-012 §12.4 unconfigured
    // mailboxes are reported with their configured window and skipped.
    if !mb.enabled {
        return None;
    }
    if mb.email.is_empty() || mb.provider.is_empty() {
        return Some(SmartMailboxPreparation {
            outcome: outcome(false, mb.fetch_retro_hours),
            errors: Vec::new(),
            cycle: None,
        });
    }
    if mb.app_password.is_empty() {
        // SPEC-004 §4.9.5 (same rule as `run_cycle`).
        let errors = mb
            .secret_error
            .map(|err| vec![format!("{}: {}", mb.email, err.reason())])
            .unwrap_or_default();
        return Some(SmartMailboxPreparation {
            outcome: outcome(false, mb.fetch_retro_hours),
            errors,
            cycle: None,
        });
    }
    if !mb.provider_supported() {
        return Some(SmartMailboxPreparation {
            outcome: outcome(false, mb.fetch_retro_hours),
            errors: vec![format!(
                "{}: unsupported provider '{}'",
                mb.email, mb.provider
            )],
            cycle: None,
        });
    }
    // The widened window depends on the pre-cycle baseline, so it must be
    // computed before the cycle task starts.
    let baseline = load_index(data_dir, &mb.id).last_success_fetch;
    let (retro_hours, widened) = smart_retro_hours(
        mb.fetch_retro_hours,
        baseline.as_deref(),
        chrono::Utc::now(),
    );
    let data_dir = data_dir.to_path_buf();
    let mb = mb.clone();
    Some(SmartMailboxPreparation {
        outcome: outcome(widened, retro_hours),
        errors: Vec::new(),
        cycle: Some(Box::pin(async move {
            run_cycle_with_retro(&data_dir, &mb, retro_hours).await
        })),
    })
}

/// One mailbox's outcome in a smart fetch cycle (SPEC-011 §11.3).
#[derive(Debug, Clone, Serialize)]
pub struct SmartMailboxOutcome {
    pub id: String,
    pub email: String,
    /// Effective retro window used for this cycle, in hours.
    pub retro_hours_used: f64,
    /// True when the effective window exceeded the configured value.
    pub widened: bool,
}

/// Result of one smart fetch cycle (SPEC-011 §11.2/§11.3).
#[derive(Debug, Clone, Default)]
pub struct SmartFetchResult {
    pub fetched: u32,
    pub new_conversations: u32,
    pub errors: Vec<String>,
    /// Every usable+enabled mailbox the cycle considered, in config order.
    pub mailboxes: Vec<SmartMailboxOutcome>,
    /// Conversation files created or appended during the cycle.
    pub touched: Vec<(String, bool)>,
}

impl SmartFetchResult {
    /// SPEC-011 §11.5: the tray renders only the plain outcome through the
    /// existing `FetchFinished` event; the rich per-mailbox / touched
    /// detail is CLI-only.
    pub fn into_fetch_result(self) -> FetchResult {
        FetchResult {
            fetched: self.fetched,
            new_conversations: self.new_conversations,
            errors: self.errors,
            touched: self.touched,
            mailbox_succeeded: false,
        }
    }
}

/// SPEC-011 §11.3: merge one bounded mailbox summary while preserving the
/// caller's `{email}: {error}` prefix. The cycle owns aggregate counters; the
/// caller owns the mailbox outcome.
fn merge_smart_cycle_result(out: &mut SmartFetchResult, mailbox_email: &str, single: FetchResult) {
    out.fetched += single.fetched;
    out.new_conversations += single.new_conversations;
    for error in single.errors {
        out.errors.push(format!("{mailbox_email}: {error}"));
    }
    for (file, created) in single.touched {
        record_touched(&mut out.touched, &file, created);
    }
}

/// Run one smart fetch cycle (SPEC-011 §11.2): same mailbox selection and
/// per-mailbox failure isolation as `run_cycle` (SPEC-002 §2.2), but each
/// mailbox's retro window is widened **one-shot** — `data/config.json` is
/// never written — to cover everything since its last successful fetch
/// (`lastSuccessFetch`, §11.4) plus the 30-minute margin.
pub async fn run_cycle_smart(data_dir: &Path) -> SmartFetchResult {
    let mut out = SmartFetchResult::default();
    // Fresh install (no config.json): graceful empty result, like `run_cycle`.
    let config = match config::load_status(data_dir) {
        config::LoadStatus::Loaded(config) => config,
        config::LoadStatus::Missing => return out,
        config::LoadStatus::Quarantined(path) => {
            out.errors.push(format!(
                "config was corrupt and quarantined at {}",
                path.display()
            ));
            return out;
        }
        config::LoadStatus::Error(e) => {
            out.errors.push(e);
            return out;
        }
    };
    let usable = config.usable_indices();
    let mut preparations: Vec<Option<SmartMailboxPreparation>> =
        (0..usable.len()).map(|_| None).collect();
    let mut cycles = Vec::new();
    for (pos, idx) in usable.iter().copied().enumerate() {
        let mb = &config.mailboxes[idx];
        if let Some(prepared) = prepare_smart_mailbox(data_dir, mb) {
            preparations[pos] = Some(prepared);
        }
    }
    for (pos, prepared) in preparations.iter_mut().enumerate() {
        let Some(prepared) = prepared else {
            continue;
        };
        if let Some(cycle) = prepared.cycle.take() {
            cycles.push((pos, cycle));
        }
    }
    let mut results: Vec<Option<FetchResult>> = (0..preparations.len()).map(|_| None).collect();
    for (pos, single) in run_bounded_cycles(cycles, MAX_CONCURRENT_MAILBOX_CYCLES).await {
        if pos >= results.len() {
            out.errors.extend(single.errors);
            continue;
        }
        results[pos] = Some(single);
    }
    for (pos, prepared) in preparations.into_iter().enumerate() {
        let Some(prepared) = prepared else {
            continue;
        };
        out.mailboxes.push(prepared.outcome);
        out.errors.extend(prepared.errors);
        if let Some(single) = results[pos].take() {
            let mailbox_email = &config.mailboxes[usable[pos]].email;
            merge_smart_cycle_result(&mut out, mailbox_email, single);
        }
    }
    out
}

fn result_json(result: &FetchResult) -> serde_json::Value {
    serde_json::json!({
        "fetched": result.fetched,
        "newConversations": result.new_conversations,
        "errors": result.errors,
    })
}

/// Thread identifiers for routing lookup (SPEC-002 §2.5): the direct
/// parent (`In-Reply-To`, strongest) first, then the `References` chain
/// root-first; deduplicated, empty ids dropped.
/// Unroutable guard (SPEC-003 §3.4): the conversation file name is
/// derived from the subject unless a routing hint names the file. A
/// message with neither cannot be filed without dumping it into a shared
/// "Untitled" bucket — such messages are skipped instead of stitching
/// unrelated mail together.
pub fn is_unroutable(subject: &str, hint: Option<&str>) -> bool {
    subject.trim().is_empty() && hint.is_none()
}

pub fn routing_candidates(in_reply_to: Option<&str>, references: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let push = |id: &str, out: &mut Vec<String>| {
        let id = id.trim().trim_matches(|c| c == '<' || c == '>');
        if !id.is_empty() && !out.iter().any(|x| x == id) {
            out.push(id.to_owned());
        }
    };
    if let Some(parent) = in_reply_to {
        push(parent, &mut out);
    }
    for r in references {
        push(r, &mut out);
    }
    out
}

fn remember(index: &mut FetchIndex, message_id: &str, uid: u32) {
    if !message_id.is_empty() && !index.seen_message_ids.contains(&message_id.to_owned()) {
        index.seen_message_ids.push(message_id.to_owned());
    }
    if message_id.is_empty() && !index.seen_uids.contains(&uid) {
        index.seen_uids.push(uid);
    }
}

fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[derive(Clone)]
enum ConversationSummarizer {
    Heuristic,
    Llm(Arc<super::llm::LlmConfig>),
}

impl ConversationSummarizer {
    /// LLM summarizer if fully configured, else the heuristic one
    /// (SPEC-005 §5.6 — all-or-nothing config).
    fn from_mailbox(mb: &ImapMailboxConfig) -> Self {
        match super::llm::resolve_config(&mb.llm_base_url, &mb.llm_api_key, &mb.llm_model) {
            Some(llm_config) => Self::Llm(Arc::new(llm_config)),
            None => Self::Heuristic,
        }
    }

    fn summarize<'a>(
        &self,
        conversation: &'a super::summarize::ConversationForSummary,
    ) -> tracker::SummaryFuture<'a> {
        match self {
            Self::Heuristic => Box::pin(std::future::ready(heuristic_summarize(conversation))),
            Self::Llm(config) => {
                let config = Arc::clone(config);
                Box::pin(
                    async move { super::llm::llm_summarize_async(conversation, &config).await },
                )
            }
        }
    }
}

/// Reset dedup and smart-fetch baseline after a mailbox email change
/// (SPEC-012 §12.4). The mailbox id — and therefore the index filename — is
/// immutable, so old-address dedup/routing state must not suppress the new
/// address. `last_fetch` and diagnostics are preserved.
pub fn reset_dedup_for_email_change(data_dir: &Path, mailbox_id: &str) -> Result<(), String> {
    // SPEC-004 §4.4: validate before any path interpolation.
    if !config::is_valid_mailbox_id(mailbox_id) {
        return Err(
            "mailbox id is not a valid 16-hex-char identifier; fetch index unavailable".to_owned(),
        );
    }
    match super::lock::FileLock::try_acquire(&index_lock_path(data_dir, mailbox_id)) {
        Ok(lock) => {
            let result = reset_index_with_lock(data_dir, mailbox_id);
            drop(lock);
            result
        }
        // A running fetch cycle holds the index lock for up to the whole-cycle
        // deadline. Save paths (GUI submit, CLI `config set`, deep links) must
        // never block on it — the GUI would freeze for minutes. Complete the
        // reset on a detached worker instead: the mutation stays serialized
        // (SPEC-017 §17.1) and still happens on the save that confirms the new
        // identity (SPEC-012 §12.4), just deferred behind the running cycle.
        Err(_) => {
            let data_dir = data_dir.to_path_buf();
            let mailbox_id = mailbox_id.to_owned();
            std::thread::spawn(move || {
                if let Err(e) = reset_dedup_for_email_change_deferred(data_dir, mailbox_id) {
                    eprintln!("deferred fetch-index dedup reset failed: {e}");
                }
            });
            Ok(())
        }
    }
}

/// Blocking variant used by the detached worker spawned from
/// [`reset_dedup_for_email_change`]: waits for the index lock, then resets.
fn reset_dedup_for_email_change_deferred(
    data_dir: std::path::PathBuf,
    mailbox_id: String,
) -> Result<(), String> {
    let _lock = super::lock::FileLock::acquire(&index_lock_path(&data_dir, &mailbox_id))
        .map_err(|e| e.to_string())?;
    reset_index_with_lock(&data_dir, &mailbox_id)
}

/// The reset itself, called with the index lock held.
fn reset_index_with_lock(data_dir: &Path, mailbox_id: &str) -> Result<(), String> {
    let mut index = load_index(data_dir, mailbox_id);
    index.seen_message_ids.clear();
    index.seen_uids.clear();
    index.conversation_of.clear();
    index.last_success_fetch = None;
    let json = serde_json::to_string_pretty(&index)
        .map_err(|e| format!("failed to serialize fetch index: {e}"))?;
    super::write_atomic(&index_path(data_dir, mailbox_id), &json, 0o600)
        .map_err(|e| format!("failed to reset fetch index: {e}"))
}

/// Per-mailbox fetch status for the Mailbox Management view (SPEC-001 §1.2).
pub struct MailboxStatus {
    pub last_fetch: Option<String>,
    /// SPEC-011 §11.4: the smart-fetch baseline — last successful cycle.
    pub last_success_fetch: Option<String>,
    pub error: Option<String>,
}

pub fn mailbox_status(data_dir: &Path, mailbox_id: &str) -> MailboxStatus {
    let index = load_index(data_dir, mailbox_id);
    MailboxStatus {
        last_fetch: index.last_fetch,
        last_success_fetch: index.last_success_fetch,
        error: index.error,
    }
}

/// Record a completed fetch cycle in the mailbox's index (fetched count,
/// timestamp, result, error). `succeeded` distinguishes the two baselines
/// (SPEC-011 §11.4): `last_fetch` stamps on **every** cycle (daemon
/// backoff depends on it), while `last_success_fetch` — the smart-fetch
/// baseline — advances **only** when the mailbox was actually retrieved
/// (no mailbox-level connect/login/select/search failure).
pub fn record_cycle(
    data_dir: &Path,
    mailbox_id: &str,
    last_result: &serde_json::Value,
    error: Option<&str>,
    succeeded: bool,
) -> Result<(), String> {
    // SPEC-004 §4.4: ids interpolate into file paths — refuse malformed ones
    // before any lock/write.
    if !config::is_valid_mailbox_id(mailbox_id) {
        return Err(
            "mailbox id is not a valid 16-hex-char identifier; fetch index unavailable".to_owned(),
        );
    }
    let _lock = super::lock::FileLock::try_acquire(&index_lock_path(data_dir, mailbox_id))
        .map_err(|e| format!("fetch index lock busy: {e}"))?;
    record_cycle_unlocked(data_dir, mailbox_id, last_result, error, succeeded)
}

fn record_cycle_unlocked(
    data_dir: &Path,
    mailbox_id: &str,
    last_result: &serde_json::Value,
    error: Option<&str>,
    succeeded: bool,
) -> Result<(), String> {
    let mut recovery_error = None;
    let mut index = match load_index_status(data_dir, mailbox_id) {
        IndexLoadStatus::Loaded(index) => index,
        IndexLoadStatus::Missing => FetchIndex::default(),
        IndexLoadStatus::Quarantined(path) => {
            recovery_error = Some(format!(
                "fetch index was corrupt, dedup state was reset, and the file was quarantined at {}",
                path.display()
            ));
            FetchIndex::default()
        }
        IndexLoadStatus::Error(e) => {
            recovery_error = Some(e);
            FetchIndex::default()
        }
    };
    index.last_result = Some(last_result.clone());
    index.last_fetch = Some(now_iso());
    if succeeded {
        index.last_success_fetch = Some(now_iso());
    }
    index.error = error.map(|e| e.to_owned());
    save_index_unlocked(data_dir, mailbox_id, &index)?;
    match recovery_error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// `status` payload (SPEC-006 §6.4, SPEC-009 §9.5).
pub fn status(data_dir: &Path) -> serde_json::Value {
    let config = config::load(data_dir);
    let daemon = if daemon_pid(data_dir).is_some() {
        "running".to_owned()
    } else {
        "stopped".to_owned()
    };

    // Per-mailbox state (SPEC-009 §9.5): gated flag, last fetch, last error.
    let mut mailboxes: Vec<serde_json::Value> = Vec::new();
    if let Some(cfg) = &config {
        for (i, mb) in cfg.mailboxes.iter().enumerate() {
            let index = load_index(data_dir, &mb.id);
            mailboxes.push(serde_json::json!({
                "id": mb.id,
                "email": mb.email,
                "provider": mb.provider,
                "enabled": mb.enabled,
                "gated": cfg.is_gated(i),
                "lastFetch": index.last_fetch,
                "lastError": index.error,
            }));
        }
    }

    // Back-compatible top-level fields: first mailbox that can actually
    // fetch. Disabled or incomplete mailboxes do not imply a next fetch.
    let (last_fetch, next_fetch, last_result, error) = match config.as_ref().and_then(|c| {
        c.usable_indices().into_iter().find(|&idx| {
            let mb = &c.mailboxes[idx];
            mb.enabled
                && !mb.email.is_empty()
                && !mb.provider.is_empty()
                && !mb.app_password.is_empty()
                && mb.provider_supported()
        })
    }) {
        Some(idx) => {
            let mb = &config.as_ref().unwrap().mailboxes[idx];
            let index = load_index(data_dir, &mb.id);
            let next_fetch = index
                .last_fetch
                .as_ref()
                .and_then(|last| {
                    chrono::DateTime::parse_from_rfc3339(last).ok().map(|last| {
                        (last + interval_duration(mb.fetch_interval_hours))
                            .format("%Y-%m-%dT%H:%M:%SZ")
                            .to_string()
                    })
                })
                .or_else(|| index.last_fetch.clone());
            (
                index.last_fetch.clone(),
                next_fetch,
                index.last_result.clone(),
                index.error.clone(),
            )
        }
        None => (None, None, None, None),
    };

    serde_json::json!({
        "daemon": daemon,
        "lastFetch": last_fetch,
        "lastResult": last_result,
        "nextFetch": next_fetch,
        "error": error,
        "mailboxes": mailboxes,
        // SPEC-008 §8.5 — build-profile stamp ("free" | "paid").
        "profile": crate::BUILD_TIER,
    })
}

/// Duration of a mailbox's fetch cadence, in **fractional** hours
/// (SPEC-002 §2.2): sub-hour intervals are honoured to the second, never
/// truncated to whole hours.
pub fn interval_duration(hours: f64) -> chrono::Duration {
    let secs = (hours * 3600.0).round() as i64;
    chrono::Duration::try_seconds(secs).unwrap_or_default()
}

/// Parse an RFC 5322 `Date` header into a UTC timestamp. Returns `None` for
/// an absent or unparseable date so the caller can keep the message
/// (SPEC-002 §2.2). A timezone-less date is ambiguous across sender time
/// zones, so it is treated like an unparseable date rather than guessed as
/// UTC; only offsets make the timestamp safe for the retro cutoff.
pub fn parse_message_date(raw: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    // Strip the trailing timezone offset/zone comment (e.g. "+0000",
    // "(UTC)", "+01:00") — mail_parser already normalises what it can.
    let core = raw.split_whitespace().next().unwrap_or(raw);
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(core) {
        return Some(t.with_timezone(&chrono::Utc));
    }
    // Every remaining fallback must carry an explicit UTC offset (`%z`).
    for fmt in ["%a, %d %b %Y %H:%M:%S %z", "%d %b %Y %H:%M:%S %z"] {
        if let Ok(t) = chrono::DateTime::parse_from_str(raw, fmt) {
            return Some(t.with_timezone(&chrono::Utc));
        }
    }
    None
}

/// Indices of usable mailboxes due for a fetch (SPEC-002 §2.2): never
/// fetched, or their interval has elapsed since `last_fetch`.
pub fn mailbox_due_indices(data_dir: &Path) -> Vec<usize> {
    let Some(config) = config::load(data_dir) else {
        return Vec::new();
    };
    mailbox_due_indices_from(&config, data_dir)
}

fn mailbox_due_indices_from(config: &config::AppConfig, data_dir: &Path) -> Vec<usize> {
    let now = chrono::Utc::now();
    let mut due = Vec::new();
    for idx in config.usable_indices() {
        let mb = &config.mailboxes[idx];
        if !mb.enabled
            || mb.email.is_empty()
            || mb.provider.is_empty()
            || mb.app_password.is_empty()
        {
            continue;
        }
        let index = load_index(data_dir, &mb.id);
        let is_due = match index.last_fetch.as_deref() {
            None => true,
            Some(last) => chrono::DateTime::parse_from_rfc3339(last)
                .map(|t| now >= t + interval_duration(mb.fetch_interval_hours))
                .unwrap_or(true),
        };
        if is_due {
            due.push(idx);
        }
    }
    due
}

// ---------------------------------------------------------------------------
// Message assembly: headers (mail-parser) + raw TEXT part.
// ---------------------------------------------------------------------------

fn parse_message(fetch: &imap::FetchResult) -> Option<mime::ParsedMessage> {
    let parsed = mime::parse_headers(&fetch.header);

    // SPEC-016 §16.1: reconstruct a complete RFC 822/MIME input from the
    // already-fetched header and TEXT bytes. No additional IMAP part request
    // is made. If reconstruction fails, retain the existing cleaned TEXT path;
    // a parsed message with no selectable body stores an empty body.
    let mut raw = Vec::with_capacity(fetch.header.len() + 4 + fetch.text.len());
    raw.extend_from_slice(&fetch.header);
    if !(raw.ends_with(b"\n\n") || raw.ends_with(b"\r\n\r\n")) {
        if !raw.ends_with(b"\n") {
            raw.extend_from_slice(b"\r\n");
        }
        raw.extend_from_slice(b"\r\n");
    }
    raw.extend_from_slice(&fetch.text);
    let message = mail_parser::MessageParser::new().parse(&raw);
    // A failed MIME reconstruction falls back to the cleaned raw TEXT path.
    // A successfully parsed message with no selectable text/html body — for
    // example an attachment-only message — stores an empty body instead of
    // exposing attachment payload bytes (SPEC-016 §16.1).
    let selected = match message.as_ref() {
        Some(message) => mime::select_body(Some(message)).unwrap_or_default(),
        None => String::from_utf8_lossy(&fetch.text).into_owned(),
    };
    let cleaned = tracker::deduplicate_body(&selected);
    let body = mime::strip_trailing_signature(&cleaned);
    Some(mime::ParsedMessage {
        inner: parsed,
        body,
    })
}

#[cfg(test)]
mod pipeline_tests {
    use super::*;

    #[test]
    fn parse_message_date_rejects_timezone_less_dates() {
        assert_eq!(parse_message_date("15 Nov 2026 10:30:00"), None);
        assert_eq!(parse_message_date("Sun, 15 Nov 2026 10:30:00"), None);
    }

    #[test]
    fn parse_message_date_converts_explicit_offsets() {
        let expected = chrono::DateTime::parse_from_rfc3339("2026-11-15T10:30:00+01:00")
            .expect("canonical RFC3339")
            .with_timezone(&chrono::Utc);
        assert_eq!(
            parse_message_date("2026-11-15T10:30:00+01:00"),
            Some(expected)
        );

        let expected = chrono::DateTime::parse_from_rfc3339("2026-11-15T10:30:00+05:30")
            .expect("canonical RFC3339")
            .with_timezone(&chrono::Utc);
        assert_eq!(
            parse_message_date("Sun, 15 Nov 2026 10:30:00 +0530"),
            Some(expected)
        );
    }

    #[test]
    fn parse_message_date_absent_or_garbage_returns_none() {
        assert_eq!(parse_message_date(""), None);
        assert_eq!(parse_message_date("   "), None);
        assert_eq!(parse_message_date("not a date at all"), None);
    }

    #[test]
    fn parse_message_date_offsets_can_select_dates_inside_or_outside_retro_cutoff() {
        let now = chrono::Utc::now();
        let cutoff = now - chrono::Duration::hours(3);
        let recent = now - chrono::Duration::minutes(30);
        let old = now - chrono::Duration::hours(30);
        let format = |timestamp: chrono::DateTime<chrono::Utc>| {
            timestamp.format("%a, %d %b %Y %H:%M:%S +0000").to_string()
        };

        // The caller treats Some(timestamp) as proof of age only when the
        // timestamp lies inside the retro window; None continues into dedup.
        assert!(parse_message_date(&format(recent)).unwrap() > cutoff);
        assert!(parse_message_date(&format(old)).unwrap() < cutoff);
    }

    #[test]
    fn smart_preparation_classifies_immediate_mailboxes_and_cycle_mailboxes() {
        let mut disabled = ImapMailboxConfig::new("gmail", "disabled@gmail.com", "unused");
        disabled.enabled = false;
        assert!(prepare_smart_mailbox(Path::new("unused"), &disabled).is_none());

        let unconfigured = ImapMailboxConfig::new("", "", "");
        let prepared = prepare_smart_mailbox(Path::new("unused"), &unconfigured)
            .expect("unconfigured mailbox is immediate");
        assert!(prepared.cycle.is_none());
        assert!(prepared.errors.is_empty());
        assert_eq!(
            prepared.outcome.retro_hours_used,
            unconfigured.fetch_retro_hours
        );
        assert!(!prepared.outcome.widened);

        let no_password = ImapMailboxConfig::new("gmail", "no-password@gmail.com", "");
        let prepared = prepare_smart_mailbox(Path::new("unused"), &no_password)
            .expect("missing password is immediate");
        assert!(prepared.cycle.is_none());
        assert!(prepared.errors.is_empty());
        assert_eq!(
            prepared.outcome.retro_hours_used,
            no_password.fetch_retro_hours
        );

        let mut corrupted_password = ImapMailboxConfig::new("gmail", "corrupted@gmail.com", "");
        corrupted_password.secret_error = Some(super::config::SecretError::Corrupted);
        let prepared = prepare_smart_mailbox(Path::new("unused"), &corrupted_password)
            .expect("corrupted password is immediate");
        assert!(prepared.cycle.is_none());
        assert_eq!(
            prepared.errors,
            vec![format!(
                "{}: {}",
                corrupted_password.email,
                corrupted_password.secret_error.as_ref().unwrap().reason()
            )]
        );

        let unsupported = ImapMailboxConfig::new("unknown", "unsupported@gmail.com", "unused");
        let prepared = prepare_smart_mailbox(Path::new("unused"), &unsupported)
            .expect("unknown provider is immediate");
        assert!(prepared.cycle.is_none());
        assert_eq!(
            prepared.errors,
            vec![format!(
                "{}: unsupported provider '{}'",
                unsupported.email, unsupported.provider
            )]
        );

        let cycle = ImapMailboxConfig::new("gmail", "cycle@gmail.com", "unused");
        let prepared = prepare_smart_mailbox(Path::new("unused"), &cycle)
            .expect("cycle mailbox is a cycle task");
        assert!(prepared.cycle.is_some());
        assert!(prepared.errors.is_empty());
        assert!(!prepared.outcome.widened);
    }

    #[test]
    fn smart_cycle_merge_preserves_outcome_order_and_prefixes_errors() {
        // The full run merge key is the config index, so each slot below is
        // ordered independently even if cycles complete elsewhere first.
        let first = ImapMailboxConfig::new("gmail", "first@gmail.com", "unused");
        let second = ImapMailboxConfig::new("gmail", "second@gmail.com", "unused");
        let mut out = SmartFetchResult::default();
        out.mailboxes = vec![
            SmartMailboxOutcome {
                id: first.id,
                email: first.email,
                retro_hours_used: 12.0,
                widened: false,
            },
            SmartMailboxOutcome {
                id: second.id,
                email: second.email,
                retro_hours_used: 36.5,
                widened: true,
            },
        ];

        merge_smart_cycle_result(
            &mut out,
            "second@gmail.com",
            FetchResult {
                fetched: 1,
                new_conversations: 2,
                errors: vec!["second failure".to_owned()],
                touched: vec![("second.md".to_owned(), true)],
                ..Default::default()
            },
        );
        merge_smart_cycle_result(
            &mut out,
            "first@gmail.com",
            FetchResult {
                fetched: 3,
                new_conversations: 4,
                errors: vec!["first failure".to_owned()],
                touched: vec![("shared.md".to_owned(), false)],
                ..Default::default()
            },
        );

        assert_eq!(out.mailboxes.len(), 2);
        assert_eq!(out.mailboxes[0].email, "first@gmail.com");
        assert_eq!(out.mailboxes[1].email, "second@gmail.com");
        assert_eq!(out.fetched, 4);
        assert_eq!(out.new_conversations, 6);
        assert_eq!(
            out.errors,
            vec![
                "second@gmail.com: second failure",
                "first@gmail.com: first failure"
            ]
        );
        record_touched(&mut out.touched, "shared.md", true);
        assert_eq!(
            out.touched,
            vec![
                ("second.md".to_owned(), true),
                ("shared.md".to_owned(), true)
            ]
        );
    }

    #[test]
    fn smart_retro_hours_uses_configured_floor() {
        let now = chrono::Utc::now();
        let configured = 7.5;
        assert_eq!(smart_retro_hours(configured, None, now), (7.5, false));
        assert_eq!(smart_retro_hours(configured, Some(""), now), (7.5, false));
    }

    #[test]
    fn smart_retro_hours_widens_from_baseline() {
        let now = chrono::Utc::now();
        let baseline = (now - chrono::Duration::hours(8)).to_rfc3339();
        assert_eq!(smart_retro_hours(7.5, Some(&baseline), now), (8.5, true));
    }

    #[test]
    fn parse_message_reconstructs_multipart_and_strips_signature() {
        let header = b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: MIME\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=outer\r\n\r\n";
        let text = b"--outer\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nReal body line.\r\n\r\n--\r\nAlice\r\nAcme\r\n--outer--\r\n";
        let fetch = imap::FetchResult {
            uid: 1,
            header: header.to_vec(),
            text: text.to_vec(),
            labels_raw: None,
            thread_id: None,
        };
        let parsed = parse_message(&fetch).expect("message");
        assert_eq!(parsed.body(), "Real body line.");
        assert!(!parsed.body().contains("Acme"));
    }

    #[test]
    fn parse_message_attachment_only_message_stores_empty_body() {
        let header = b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Attachment only\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=outer\r\n\r\n";
        let text = b"--outer\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=secret.bin\r\n\r\nQVRUQUNITUVOVA==\r\n--outer--\r\n";
        let fetch = imap::FetchResult {
            uid: 2,
            header: header.to_vec(),
            text: text.to_vec(),
            labels_raw: None,
            thread_id: None,
        };
        let parsed = parse_message(&fetch).expect("message");
        // A valid parsed message with no selectable text/html body stores no
        // body; attachment payload must not leak through the raw-TEXT path.
        assert!(parsed.body().is_empty(), "{:?}", parsed.body());
    }

    /// Regression (code review): this test used to chain the fake cycles
    /// through oneshot channels (cycle 0 waited on a send from cycle 2,
    /// which itself waited on cycle 1). Because `run_bounded_cycles` gates
    /// each task behind a semaphore permit, two permit-holding tasks waiting
    /// on a third task that was itself waiting for a permit could deadlock
    /// the whole suite (observed under default test threads; the production
    /// cycles are independent, so only the test was affected). The cycles
    /// are now independent, time-staggered futures — no task ever waits on
    /// another — while the assertions still prove bounded overlap,
    /// input-order results, and out-of-order completion.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bounded_mailbox_cycles_overlap_and_preserve_input_order() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let active = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let completed = Arc::new(Mutex::new(Vec::new()));

        // Staggered durations chosen so that, under EVERY permit-acquisition
        // order, cycle 0 (300ms) finishes last and cycles 1/2 (30ms/120ms)
        // finish before it — the completion-order invariant is deterministic
        // without any cross-task dependency.
        let stagger = |idx: usize,
                       delay: Duration|
         -> std::pin::Pin<
            Box<dyn std::future::Future<Output = FetchResult> + Send>,
        > {
            let active = Arc::clone(&active);
            let maximum = Arc::clone(&maximum);
            let completed = Arc::clone(&completed);
            Box::pin(async move {
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                maximum.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(delay).await;
                active.fetch_sub(1, Ordering::SeqCst);
                completed.lock().unwrap().push(idx);
                FetchResult {
                    fetched: idx as u32 + 1,
                    ..FetchResult::default()
                }
            })
        };

        let cycles: Vec<(
            usize,
            std::pin::Pin<Box<dyn std::future::Future<Output = FetchResult> + Send>>,
        )> = vec![
            (0, stagger(0, Duration::from_millis(300))),
            (1, stagger(1, Duration::from_millis(30))),
            (2, stagger(2, Duration::from_millis(120))),
        ];

        let results = run_bounded_cycles(cycles, 2).await;

        // Results stay in input order even though completion does not.
        assert_eq!(
            results.iter().map(|(idx, _)| *idx).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert_eq!(
            results
                .iter()
                .map(|(_, result)| result.fetched)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert!(
            maximum.load(Ordering::SeqCst) >= 2,
            "mailbox cycles should overlap up to the configured limit"
        );
        assert!(maximum.load(Ordering::SeqCst) <= 2);
        // The longest cycle finishes last under every scheduling order, and
        // completion order still differs from input order.
        let done = completed.lock().unwrap().clone();
        assert_eq!(done.len(), 3);
        assert_eq!(done[2], 0, "longest cycle must finish last: {done:?}");
        assert_ne!(
            done,
            vec![0, 1, 2],
            "completion must differ from input order"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bounded_cycle_panic_keeps_mailbox_identity_and_sibling_result() {
        let cycles: Vec<(
            usize,
            std::pin::Pin<Box<dyn std::future::Future<Output = FetchResult> + Send>>,
        )> = vec![
            (
                7,
                Box::pin(async move {
                    panic!("simulated mailbox task panic");
                    #[allow(unreachable_code)]
                    FetchResult::default()
                }),
            ),
            (
                3,
                Box::pin(async move {
                    FetchResult {
                        fetched: 9,
                        ..FetchResult::default()
                    }
                }),
            ),
        ];
        let results = run_bounded_cycles(cycles, 2).await;
        assert_eq!(
            results.iter().map(|(idx, _)| *idx).collect::<Vec<_>>(),
            vec![3, 7]
        );
        assert_eq!(results[0].1.fetched, 9);
        assert!(results[0].1.errors.is_empty());
        assert_eq!(results[1].1.fetched, 0);
        assert_eq!(results[1].1.errors, vec!["mailbox fetch task failed"]);
    }
}
