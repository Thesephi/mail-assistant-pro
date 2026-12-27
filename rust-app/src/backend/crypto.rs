//! SPEC-004 §4.9 — machine-bound encryption of secrets at rest.
//!
//! Secrets in `data/config.json` (`appPassword`, `llmApiKey`) are encrypted
//! with AES-256-GCM under a key derived (HKDF-SHA256) from the machine's
//! stable identifier, so a leaked or copied config is useless off-machine.
//! Machine identifiers are unique and stable but **not secret** (§4.9.1):
//! this is leak/copy protection, on top of — not instead of — the 0600
//! file-permission boundary (§4.3).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use sha2::{Digest, Sha256};

/// Envelope scheme prefix carried by every stored secret (§4.9.4).
pub const ENVELOPE_PREFIX: &str = "v1.";

/// GCM nonce length in bytes; the auth tag (16 bytes) trails the ciphertext.
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;

/// HKDF domain-separation prefix; full info =
/// `mail-assistant-pro/v1/<field>/<mailbox-id>` (§4.9.3).
const HKDF_PREFIX: &str = "mail-assistant-pro/v1";

// ── Machine key source (§4.9.2) ─────────────────────────────────────

thread_local! {
    /// Test seam (§4.9.6): a per-thread fixed machine key. Cargo runs each
    /// `#[test]` on its own thread, so overrides never leak across tests.
    static KEY_OVERRIDE: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// Inject (or clear) a fixed machine key for this thread — unit tests and
/// the offscreen screenshot harness use this so fixtures are stable and no
/// test depends on the real machine identifier (SPEC-004 AC #17).
pub fn set_machine_key_override(key: Option<&str>) {
    KEY_OVERRIDE.with(|o| *o.borrow_mut() = key.map(|k| k.to_owned()));
}

/// The raw stable per-machine identifier (§4.9.2). Never logged, never
/// stored on disk — only its SHA-256 fingerprint is (§4.9.4).
pub fn machine_id() -> Option<String> {
    KEY_OVERRIDE
        .with(|o| o.borrow().clone())
        .or_else(platform_machine_id)
}

/// First 16 lowercase hex chars of SHA-256 of the raw machine ID — same
/// convention as [`crate::backend::config::mailbox_id`] (§4.9.4).
pub fn machine_fingerprint() -> Option<String> {
    machine_id().map(|id| fingerprint_of(&id))
}

/// Pure fingerprint helper (testable without a machine key).
pub fn fingerprint_of(machine_id: &str) -> String {
    let digest = Sha256::digest(machine_id.as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// darwin: `IOPlatformUUID` via IOKit — library bindings only, never an
/// `ioreg` subprocess (§4.4 no exec/spawn, §4.9.2).
#[cfg(target_os = "macos")]
fn platform_machine_id() -> Option<String> {
    use core_foundation::base::{CFRelease, TCFType, kCFAllocatorDefault};
    use core_foundation::string::{CFString, CFStringRef};
    use io_kit_sys::{
        IOObjectRelease, IORegistryEntryCreateCFProperty, IOServiceGetMatchingService,
        IOServiceMatching, kIOMasterPortDefault,
    };
    use std::ffi::CString;

    unsafe {
        let name = CString::new("IOPlatformExpertDevice").ok()?;
        let matching = IOServiceMatching(name.as_ptr());
        if matching.is_null() {
            return None;
        }
        let service = IOServiceGetMatchingService(kIOMasterPortDefault, matching);
        if service == 0 {
            return None;
        }
        let key = CFString::new("IOPlatformUUID");
        let prop = IORegistryEntryCreateCFProperty(
            service,
            key.as_concrete_TypeRef(),
            kCFAllocatorDefault,
            0,
        );
        IOObjectRelease(service);
        if prop.is_null() {
            return None;
        }
        // The property is a CFStringRef; wrap (consuming our +1 reference)
        // and release the underlying pointer.
        let uuid = CFString::wrap_under_get_rule(prop as CFStringRef);
        let value = uuid.to_string();
        CFRelease(prop);
        if value.is_empty() {
            return None;
        }
        Some(value)
    }
}

/// linux: `/etc/machine-id` (world-readable, 32 hex chars), falling back
/// to `/var/lib/dbus/machine-id` (§4.9.2).
#[cfg(target_os = "linux")]
fn platform_machine_id() -> Option<String> {
    for path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
        if let Ok(raw) = std::fs::read_to_string(path) {
            let id = raw.trim();
            if !id.is_empty() {
                return Some(id.to_owned());
            }
        }
    }
    None
}

/// windows: `MachineGuid` under
/// `HKLM\SOFTWARE\Microsoft\Cryptography` via the registry API — library
/// bindings only, never a `reg query` subprocess (§4.9.2).
#[cfg(target_os = "windows")]
fn platform_machine_id() -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let sub_key = wide("SOFTWARE\\Microsoft\\Cryptography");
    let value_name = wide("MachineGuid");
    let mut buf = [0u16; 128];
    let mut buf_len = (buf.len() * 2) as u32;
    let mut value_type = 0u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            sub_key.as_ptr(),
            value_name.as_ptr(),
            RRF_RT_REG_SZ,
            &mut value_type,
            buf.as_mut_ptr().cast(),
            &mut buf_len,
        )
    };
    if rc != 0 {
        return None;
    }
    let guid: String = buf.iter().take_while(|&&c| c != 0).collect();
    let guid = guid.trim().to_owned();
    if guid.is_empty() { None } else { Some(guid) }
}

/// Unsupported platform: no machine key available. Encryption then fails
/// loudly on save, and stored envelopes surface as decrypt failures
/// (§4.9.5 re-entry) rather than being silently skipped.
#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn platform_machine_id() -> Option<String> {
    None
}

// ── Key derivation (§4.9.3) ─────────────────────────────────────────

/// HKDF-SHA256 over the machine ID with a per-secret-field info string:
/// each secret (`appPassword`/`llmApiKey`) of each mailbox gets a distinct
/// key, so identical plaintexts never produce identical ciphertexts.
fn derive_key(machine_id: &str, field: &str, mailbox_id: &str) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(None, machine_id.as_bytes());
    let info = format!("{HKDF_PREFIX}/{field}/{mailbox_id}");
    let mut okm = [0u8; 32];
    // 32-byte output from SHA-256-based HKDF never hits InvalidLength.
    hk.expand(info.as_bytes(), &mut okm)
        .expect("HKDF-SHA256 expand to 32 bytes");
    okm
}

// ── Envelope format (§4.9.4) ────────────────────────────────────────

/// Whether `value` carries the envelope scheme prefix.
pub fn is_envelope(value: &str) -> bool {
    value.starts_with(ENVELOPE_PREFIX)
}

/// Encrypt a secret into its on-disk envelope:
/// `v1.<base64url( nonce[12] || ciphertext+tag )>` (§4.9.4).
pub fn encrypt(plaintext: &str, field: &str, mailbox_id: &str) -> Result<String, String> {
    let id = machine_id().ok_or_else(|| "machine identifier unavailable".to_owned())?;
    encrypt_with(&id, plaintext, field, mailbox_id)
}

/// Pure encryption helper with an explicit machine key (unit-test seam).
pub fn encrypt_with(
    machine_id: &str,
    plaintext: &str,
    field: &str,
    mailbox_id: &str,
) -> Result<String, String> {
    use aes_gcm::Aes256Gcm;
    use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng};

    let key = derive_key(machine_id, field, mailbox_id);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| e.to_string())?;
    let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
    let ciphertext = cipher
        .encrypt(&nonce, plaintext.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut blob = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    blob.extend_from_slice(nonce.as_slice());
    blob.extend_from_slice(&ciphertext);
    Ok(format!("{ENVELOPE_PREFIX}{}", URL_SAFE_NO_PAD.encode(blob)))
}

/// Why a stored envelope could not be decrypted. The caller distinguishes
/// "different machine" from "corrupted" by comparing the stored
/// `machineFingerprint` with the current machine's (§4.9.5) — GCM alone
/// cannot tell those apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecryptError {
    /// Not a well-formed `v1.` envelope (bad prefix, bad base64, too short).
    BadFormat,
    /// Well-formed envelope, but decryption failed: wrong machine key,
    /// corrupted bytes, or tampering.
    Undecryptable,
}

/// Decrypt a stored envelope with the current machine key.
pub fn decrypt(envelope: &str, field: &str, mailbox_id: &str) -> Result<String, DecryptError> {
    let id = machine_id().ok_or(DecryptError::Undecryptable)?;
    decrypt_with(&id, envelope, field, mailbox_id)
}

/// Pure decryption helper with an explicit machine key (unit-test seam).
pub fn decrypt_with(
    machine_id: &str,
    envelope: &str,
    field: &str,
    mailbox_id: &str,
) -> Result<String, DecryptError> {
    use aes_gcm::Aes256Gcm;
    use aes_gcm::aead::generic_array::{GenericArray, typenum::U12};
    use aes_gcm::aead::{Aead, KeyInit};

    let b64 = envelope
        .strip_prefix(ENVELOPE_PREFIX)
        .ok_or(DecryptError::BadFormat)?;
    let blob = URL_SAFE_NO_PAD
        .decode(b64)
        .map_err(|_| DecryptError::BadFormat)?;
    if blob.len() < NONCE_LEN + TAG_LEN {
        return Err(DecryptError::BadFormat);
    }
    let (nonce_bytes, ciphertext) = blob.split_at(NONCE_LEN);
    let key = derive_key(machine_id, field, mailbox_id);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| DecryptError::Undecryptable)?;
    let nonce: &GenericArray<u8, U12> = GenericArray::from_slice(nonce_bytes);
    let plaintext = cipher
        .decrypt(nonce, ciphertext)
        .map_err(|_| DecryptError::Undecryptable)?;
    String::from_utf8(plaintext).map_err(|_| DecryptError::Undecryptable)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_KEY: &str = "unit-test-machine-key";

    #[test]
    fn envelope_roundtrips_under_fixed_key() {
        // AC #17: fixed injected key, never the real machine identifier.
        let env = encrypt_with(
            TEST_KEY,
            "abcdefghijklmnop",
            "appPassword",
            "0123456789abcdef",
        )
        .expect("encrypt");
        assert!(is_envelope(&env));
        assert_eq!(
            decrypt_with(TEST_KEY, &env, "appPassword", "0123456789abcdef").expect("decrypt"),
            "abcdefghijklmnop"
        );
    }

    #[test]
    fn wrong_machine_key_fails_to_decrypt() {
        let env =
            encrypt_with(TEST_KEY, "secret-value", "appPassword", "0123456789abcdef").unwrap();
        assert_eq!(
            decrypt_with("other-machine-key", &env, "appPassword", "0123456789abcdef"),
            Err(DecryptError::Undecryptable)
        );
    }

    #[test]
    fn tampered_ciphertext_is_rejected() {
        let env =
            encrypt_with(TEST_KEY, "secret-value", "appPassword", "0123456789abcdef").unwrap();
        // Flip one character in the *middle* of the base64 payload: it
        // always decodes (canonical), so the failure must come from the
        // GCM auth tag, not the format check. (The final character would
        // be non-deterministic: replacing it can produce non-canonical
        // trailing bits, which the decoder rejects as BadFormat.)
        let pos = ENVELOPE_PREFIX.len() + 10;
        let c = env.as_bytes()[pos];
        let repl = if c == b'A' { 'B' } else { 'A' };
        let mutated = format!("{}{}{}", &env[..pos], repl, &env[pos + 1..]);
        assert_eq!(
            decrypt_with(TEST_KEY, &mutated, "appPassword", "0123456789abcdef"),
            Err(DecryptError::Undecryptable)
        );
    }

    #[test]
    fn malformed_envelopes_are_bad_format() {
        for bad in [
            "",
            "plaintext-password",
            "v1.",
            "v1.!!!not-base64!!!",
            "v1.a2VjcmV0", // decodes, but shorter than nonce+tag
        ] {
            assert_eq!(
                decrypt_with(TEST_KEY, bad, "appPassword", "0123456789abcdef"),
                Err(DecryptError::BadFormat),
                "expected BadFormat for {bad:?}"
            );
        }
    }

    #[test]
    fn field_and_mailbox_derive_distinct_keys() {
        let env = encrypt_with(TEST_KEY, "same-value", "appPassword", "0123456789abcdef").unwrap();
        // Same plaintext, different field or mailbox → different key →
        // decryption must fail (§4.9.3 domain separation).
        assert_eq!(
            decrypt_with(TEST_KEY, &env, "llmApiKey", "0123456789abcdef"),
            Err(DecryptError::Undecryptable)
        );
        assert_eq!(
            decrypt_with(TEST_KEY, &env, "appPassword", "fedcba9876543210"),
            Err(DecryptError::Undecryptable)
        );
    }

    #[test]
    fn nonce_is_random_per_encryption() {
        let a = encrypt_with(TEST_KEY, "same-value", "appPassword", "0123456789abcdef").unwrap();
        let b = encrypt_with(TEST_KEY, "same-value", "appPassword", "0123456789abcdef").unwrap();
        assert_ne!(
            a, b,
            "identical plaintexts must not produce identical envelopes"
        );
    }

    #[test]
    fn fingerprint_is_stable_16_hex_chars() {
        let fp = fingerprint_of(TEST_KEY);
        assert_eq!(fp.len(), 16);
        assert!(fp.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(fp, fingerprint_of(TEST_KEY));
        assert_ne!(fp, fingerprint_of("another-machine"));
    }

    #[test]
    fn thread_override_seams_into_machine_id() {
        // AC #17 seam: the override wins over the platform source, and
        // clearing it restores normal resolution (may be None in tests
        // without a platform ID, hence only the override path is asserted).
        set_machine_key_override(Some(TEST_KEY));
        assert_eq!(machine_id().as_deref(), Some(TEST_KEY));
        set_machine_key_override(None);
        assert_ne!(machine_id().as_deref(), Some(TEST_KEY));
    }
}
