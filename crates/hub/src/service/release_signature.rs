//! Checking the signature on an engine release's checksum list.
//!
//! The engine's release workflow lists every asset's SHA-256 in `SHA256SUMS` and signs that list
//! with `cosign sign-blob` without a key: `SHA256SUMS.sig` is made with a one-off key whose
//! certificate Sigstore's certificate authority (Fulcio) issues to the workflow that asked for it.
//! The release does not carry the certificate. Sigstore's public log (Rekor) does, so it is looked
//! up there by the hash of the list, and all of these must hold:
//!
//! - the log signed the entry, so it is in the log and was added at the time it says;
//! - Fulcio issued the certificate, and it was valid at that time;
//! - the certificate names Pulsar-Native's release workflow on `main`;
//! - the certificate's key made the signature over the list.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use p256::ecdsa::signature::Verifier as _;
use p256::pkcs8::DecodePublicKey as _;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use x509_cert::der::{oid::ObjectIdentifier, Decode as _, DecodePem as _, Encode as _};
use x509_cert::ext::pkix::{name::GeneralName, SubjectAltName};
use x509_cert::Certificate;

const REKOR: &str = "https://rekor.sigstore.dev/api/v1";

/// What a certificate must name, and who must have vouched for that name.
const WORKFLOW: &str =
    "https://github.com/Far-Beyond-Pulsar/Pulsar-Native/.github/workflows/release.yml@refs/heads/main";
const TOKEN_ISSUER: &[u8] = b"https://token.actions.githubusercontent.com";

// Both from Sigstore's published `trusted_root.json`.
/// Rekor's public key.
const REKOR_KEY: &str = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE2G2Y+2tabdTV5BcGiBIx0a9fAFwrkBbmLSGtks4L3qX6yYY0zufBnhC8Ur/iy55GhWP/9A/bY2LhC30M9+RYtw==";
/// Fulcio's intermediate certificate, valid until 2031.
const FULCIO_INTERMEDIATE: &str = "MIICGjCCAaGgAwIBAgIUALnViVfnU0brJasmRkHrn/UnfaQwCgYIKoZIzj0EAwMwKjEVMBMGA1UEChMMc2lnc3RvcmUuZGV2MREwDwYDVQQDEwhzaWdzdG9yZTAeFw0yMjA0MTMyMDA2MTVaFw0zMTEwMDUxMzU2NThaMDcxFTATBgNVBAoTDHNpZ3N0b3JlLmRldjEeMBwGA1UEAxMVc2lnc3RvcmUtaW50ZXJtZWRpYXRlMHYwEAYHKoZIzj0CAQYFK4EEACIDYgAE8RVS/ysH+NOvuDZyPIZtilgUF9NlarYpAd9HP1vBBH1U5CV77LSS7s0ZiH4nE7Hv7ptS6LvvR/STk798LVgMzLlJ4HeIfF3tHSaexLcYpSASr1kS0N/RgBJz/9jWCiXno3sweTAOBgNVHQ8BAf8EBAMCAQYwEwYDVR0lBAwwCgYIKwYBBQUHAwMwEgYDVR0TAQH/BAgwBgEB/wIBADAdBgNVHQ4EFgQU39Ppz1YkEZb5qNjpKFWixi4YZD8wHwYDVR0jBBgwFoAUWMAeX5FFpWapesyQoZMi0CrFxfowCgYIKoZIzj0EAwMDZwAwZAIwPCsQK4DYiZYDPIaDi5HFKnfxXx6ASSVmERfsynYBiX2X6SJRnZU84/9DZdnFvvxmAjBOt6QpBlc4J/0DxvkTCqpclvziL6BCCPnjdlIB3Pu3BxsPmygUY7Ii2zbdCdliiow=";

const SUBJECT_ALT_NAME: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.17");
const FULCIO_ISSUER: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.4.1.57264.1.1");

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    body: String,
    integrated_time: i64,
    #[serde(rename = "logID")]
    log_id: String,
    log_index: i64,
    verification: LogVerification,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LogVerification {
    signed_entry_timestamp: String,
}

/// The `hashedrekord` a log entry's body holds.
#[derive(Deserialize)]
struct Body {
    kind: String,
    spec: Spec,
}

#[derive(Deserialize)]
struct Spec {
    data: Data,
    signature: Signature,
}

#[derive(Deserialize)]
struct Data {
    hash: Hash,
}

#[derive(Deserialize)]
struct Hash {
    algorithm: String,
    value: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Signature {
    content: String,
    public_key: PublicKey,
}

#[derive(Deserialize)]
struct PublicKey {
    /// A PEM certificate, in base64.
    content: String,
}

fn decode(text: &str, what: &str) -> Result<Vec<u8>, String> {
    STANDARD
        .decode(text.trim())
        .map_err(|_| format!("{what} is not valid base64"))
}

/// Check `entry` as the record of `signature` (the text of `SHA256SUMS.sig`) over `sums`.
pub fn verify_entry(sums: &[u8], signature: &str, entry: &LogEntry) -> Result<(), String> {
    let signature = decode(signature, "the signature")?;
    let body: Body = serde_json::from_slice(&decode(&entry.body, "the log entry")?)
        .map_err(|e| format!("unreadable log entry: {e}"))?;
    if body.kind != "hashedrekord"
        || body.spec.data.hash.algorithm != "sha256"
        || body.spec.data.hash.value != hex::encode(Sha256::digest(sums))
        || decode(&body.spec.signature.content, "the logged signature")? != signature
    {
        return Err("the log entry is for something else".to_string());
    }

    verify_log_timestamp(entry)?;

    let pem = decode(&body.spec.signature.public_key.content, "the certificate")?;
    let certificate =
        Certificate::from_pem(&pem).map_err(|e| format!("unreadable certificate: {e}"))?;
    let key = verify_certificate(&certificate, entry.integrated_time)?;

    let signature = p256::ecdsa::Signature::from_der(&signature)
        .map_err(|_| "the signature is malformed".to_string())?;
    key.verify(sums, &signature)
        .map_err(|_| "the signature does not match the checksum list".to_string())
}

/// The log's signature over the entry, which is what says it is in the log.
fn verify_log_timestamp(entry: &LogEntry) -> Result<(), String> {
    let key = p256::ecdsa::VerifyingKey::from_public_key_der(&decode(REKOR_KEY, "the log key")?)
        .map_err(|e| e.to_string())?;
    // Canonical JSON: these keys in this order, no spaces. Every string here is base64 or hex.
    let signed = format!(
        r#"{{"body":"{}","integratedTime":{},"logID":"{}","logIndex":{}}}"#,
        entry.body, entry.integrated_time, entry.log_id, entry.log_index
    );
    let signature = decode(
        &entry.verification.signed_entry_timestamp,
        "the log's signature",
    )?;
    let signature = p256::ecdsa::Signature::from_der(&signature)
        .map_err(|_| "the log's signature is malformed".to_string())?;
    key.verify(signed.as_bytes(), &signature)
        .map_err(|_| "the log did not sign this entry".to_string())
}

/// Fulcio issued `certificate` to the release workflow and it was valid at `at`. Returns the key
/// it certifies.
fn verify_certificate(
    certificate: &Certificate,
    at: i64,
) -> Result<p256::ecdsa::VerifyingKey, String> {
    let issuer = Certificate::from_der(&decode(FULCIO_INTERMEDIATE, "the issuer")?)
        .map_err(|e| e.to_string())?;
    let issuer_key = issuer
        .tbs_certificate
        .subject_public_key_info
        .to_der()
        .map_err(|e| e.to_string())?;
    let issuer_key =
        p384::ecdsa::VerifyingKey::from_public_key_der(&issuer_key).map_err(|e| e.to_string())?;
    let signed = certificate
        .tbs_certificate
        .to_der()
        .map_err(|e| e.to_string())?;
    let by_issuer = certificate
        .signature
        .as_bytes()
        .and_then(|bytes| p384::ecdsa::Signature::from_der(bytes).ok())
        .ok_or("the certificate's signature is malformed")?;
    p384::ecdsa::signature::Verifier::verify(&issuer_key, &signed, &by_issuer)
        .map_err(|_| "the certificate was not issued by Sigstore".to_string())?;

    let validity = &certificate.tbs_certificate.validity;
    let from = validity.not_before.to_unix_duration().as_secs() as i64;
    let until = validity.not_after.to_unix_duration().as_secs() as i64;
    if at < from || at > until {
        return Err("the certificate was not valid when the release was signed".to_string());
    }

    let extensions = certificate
        .tbs_certificate
        .extensions
        .as_deref()
        .unwrap_or_default();
    let extension = |id: ObjectIdentifier| {
        extensions
            .iter()
            .find(|e| e.extn_id == id)
            .map(|e| e.extn_value.as_bytes())
    };
    if extension(FULCIO_ISSUER) != Some(TOKEN_ISSUER) {
        return Err("the release was not signed from GitHub Actions".to_string());
    }
    let names = extension(SUBJECT_ALT_NAME)
        .and_then(|bytes| SubjectAltName::from_der(bytes).ok())
        .ok_or("the certificate names no signer")?;
    let by_workflow = names.0.iter().any(|name| {
        matches!(name, GeneralName::UniformResourceIdentifier(uri)
            if uri.as_str().eq_ignore_ascii_case(WORKFLOW))
    });
    if !by_workflow {
        return Err("the release was not signed by the engine's release workflow".to_string());
    }

    let key = certificate
        .tbs_certificate
        .subject_public_key_info
        .to_der()
        .map_err(|e| e.to_string())?;
    p256::ecdsa::VerifyingKey::from_public_key_der(&key)
        .map_err(|e| format!("unsupported signing key: {e}"))
}

/// Look `sums` up in the public log and check `signature` against what is there.
pub fn verify(
    client: &reqwest::blocking::Client,
    sums: &[u8],
    signature: &str,
) -> Result<(), String> {
    let offline = |e: reqwest::Error| {
        format!("Could not check the release's signature with rekor.sigstore.dev: {e}")
    };
    let hash = format!("sha256:{}", hex::encode(Sha256::digest(sums)));
    let ids: Vec<String> = client
        .post(format!("{REKOR}/index/retrieve"))
        .json(&serde_json::json!({ "hash": hash }))
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json())
        .map_err(offline)?;

    let mut rejected = "it is not in Sigstore's log".to_string();
    // Anyone can log their own signature of the same file, so one bad entry decides nothing.
    for id in ids.iter().take(20) {
        let entries: std::collections::HashMap<String, serde_json::Value> = client
            .get(format!("{REKOR}/log/entries/{id}"))
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json())
            .map_err(offline)?;
        for value in entries.into_values() {
            let checked = serde_json::from_value::<LogEntry>(value)
                .map_err(|e| format!("unreadable log entry: {e}"))
                .and_then(|entry| verify_entry(sums, signature, &entry));
            match checked {
                Ok(()) => return Ok(()),
                Err(e) => rejected = e,
            }
        }
    }
    Err(format!("The release's signature is not valid: {rejected}"))
}

/// The hash `sums` (`sha256sum` output) lists for `file`.
pub fn listed_hash<'a>(sums: &'a str, file: &str) -> Option<&'a str> {
    sums.lines().find_map(|line| {
        let (hash, name) = line.split_once(' ')?;
        // `sha256sum` marks a file read as binary with `*`.
        let name = name.trim_start_matches([' ', '*']).trim_end();
        (name == file && hash.len() == 64).then_some(hash)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_found_in_the_checksum_list() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let sums = format!("{a}  pulsar_engine-linux-x86_64.tar.gz\n{b} *pulsar-relay.exe\n");
        assert_eq!(
            listed_hash(&sums, "pulsar_engine-linux-x86_64.tar.gz"),
            Some(a.as_str())
        );
        assert_eq!(listed_hash(&sums, "pulsar-relay.exe"), Some(b.as_str()));
        assert_eq!(listed_hash(&sums, "pulsar_engine-linux-x86_64"), None);
    }

    #[test]
    fn the_pinned_keys_parse() {
        let key = STANDARD.decode(REKOR_KEY).unwrap();
        assert!(p256::ecdsa::VerifyingKey::from_public_key_der(&key).is_ok());
        let issuer = STANDARD.decode(FULCIO_INTERMEDIATE).unwrap();
        assert!(Certificate::from_der(&issuer).is_ok());
    }

    // The signature of the real v0.3.3 release and its entry in Rekor.
    const SUMS: &[u8] = include_bytes!("testdata/SHA256SUMS");
    const SIGNATURE: &str = include_str!("testdata/SHA256SUMS.sig");

    fn entry() -> LogEntry {
        let entries: std::collections::HashMap<String, LogEntry> =
            serde_json::from_str(include_str!("testdata/entry.json")).unwrap();
        entries.into_values().next().unwrap()
    }

    #[test]
    fn a_real_release_signature_is_accepted() {
        verify_entry(SUMS, SIGNATURE, &entry()).unwrap();
    }

    #[test]
    fn a_changed_checksum_list_is_refused() {
        let mut changed = SUMS.to_vec();
        changed[0] ^= 1;
        assert!(verify_entry(&changed, SIGNATURE, &entry()).is_err());
    }

    #[test]
    fn an_entry_the_log_did_not_sign_is_refused() {
        let mut moved = entry();
        moved.integrated_time += 3600;
        assert_eq!(
            verify_entry(SUMS, SIGNATURE, &moved).unwrap_err(),
            "the log did not sign this entry"
        );
    }
}
