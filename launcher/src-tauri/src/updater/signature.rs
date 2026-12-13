//! Release authenticity: an Ed25519 signature over `SHA256SUMS.txt`.
//!
//! The checksum file and the archive it describes come from the same host, so
//! the SHA-256 check in [`super`] proves the download was not corrupted in
//! transit, not that the release was made by this project. A compromised
//! GitHub token or mirror would produce a checksum file and an archive that
//! agree with each other.
//!
//! The signature is made on a machine that holds the release key, and the
//! launcher carries only the public half. It therefore stays valid whatever
//! host the release is fetched from, and cannot be produced by that host.
//!
//! `RELEASE_PUBLIC_KEY` is empty until the release key is generated: an empty
//! key means "not configured yet", which keeps updates working before the key
//! exists. Once it is set, every update must be signed.

use anyhow::{Result, anyhow};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};

/// Base64 of the 32-byte Ed25519 public key that signs `SHA256SUMS.txt`.
///
/// Generate a key pair with `node scripts/sign-release.mjs --generate`, keep
/// the private seed somewhere the release host cannot read (a CI secret), and
/// paste the printed public key here.
pub const RELEASE_PUBLIC_KEY: &str = "";

/// Whether this build checks release signatures at all.
pub fn configured() -> bool {
    !RELEASE_PUBLIC_KEY.trim().is_empty()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The checksum file carries a valid signature from the release key.
    Verified,
    /// No release key is compiled in yet, so nothing could be checked.
    NotConfigured,
}

/// Checks `signature_b64` against the bytes of the checksum file.
///
/// The signature covers the file exactly as published: sign the bytes, not a
/// normalised copy, or the two sides will disagree over line endings.
pub fn verify(checksums: &[u8], signature_b64: &str) -> Result<Verdict> {
    verify_with(RELEASE_PUBLIC_KEY, checksums, signature_b64)
}

fn verify_with(key_b64: &str, checksums: &[u8], signature_b64: &str) -> Result<Verdict> {
    let key_b64 = key_b64.trim();
    if key_b64.is_empty() {
        return Ok(Verdict::NotConfigured);
    }

    let key_bytes: [u8; 32] = decode(key_b64, "release public key")?
        .try_into()
        .map_err(|_| anyhow!("The built-in release public key is not 32 bytes."))?;
    let key = VerifyingKey::from_bytes(&key_bytes)
        .map_err(|_| anyhow!("The built-in release public key is not a valid Ed25519 key."))?;

    // Signature files are plain text, so tolerate a trailing newline and the
    // CRLF a Windows release machine may add.
    let compact: String = signature_b64
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let signature_bytes: [u8; 64] = decode(&compact, "release signature")?
        .try_into()
        .map_err(|_| anyhow!("The release signature is not 64 bytes."))?;

    key.verify(checksums, &Signature::from_bytes(&signature_bytes))
        .map_err(|_| anyhow!("The release signature does not match SHA256SUMS.txt."))?;
    Ok(Verdict::Verified)
}

fn decode(text: &str, what: &str) -> Result<Vec<u8>> {
    STANDARD
        .decode(text)
        .map_err(|_| anyhow!("The {what} is not valid base64."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    // Fixed seeds keep the test vector stable without a random source.
    fn signing_key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    fn key_b64(seed: u8) -> String {
        STANDARD.encode(signing_key(seed).verifying_key().to_bytes())
    }

    fn signed(seed: u8, checksums: &[u8]) -> String {
        STANDARD.encode(signing_key(seed).sign(checksums).to_bytes())
    }

    const SUMS: &[u8] =
        b"0e5751c026e543b2e8ab2eb06099daa1d1e5df47778f7787faab45cdf12fe3a8  vodka-win64.zip\n";

    #[test]
    fn a_signature_from_the_release_key_is_accepted() {
        let verdict = verify_with(&key_b64(7), SUMS, &signed(7, SUMS)).unwrap();
        assert_eq!(verdict, Verdict::Verified);
    }

    #[test]
    fn a_changed_checksum_file_is_refused() {
        let signature = signed(7, SUMS);
        let tampered =
            b"0000000000000000000000000000000000000000000000000000000000000000  vodka-win64.zip\n";
        let error = verify_with(&key_b64(7), tampered, &signature).unwrap_err();
        assert!(
            error.to_string().contains("does not match SHA256SUMS.txt"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn a_signature_from_another_key_is_refused() {
        let error = verify_with(&key_b64(7), SUMS, &signed(9, SUMS)).unwrap_err();
        assert!(error.to_string().contains("does not match SHA256SUMS.txt"));
    }

    #[test]
    fn line_endings_are_part_of_what_is_signed() {
        let mut crlf = SUMS.to_vec();
        let len = crlf.len();
        crlf.insert(len - 1, b'\r');
        let error = verify_with(&key_b64(7), &crlf, &signed(7, SUMS)).unwrap_err();
        assert!(error.to_string().contains("does not match SHA256SUMS.txt"));
    }

    #[test]
    fn a_signature_file_may_end_with_a_newline() {
        let signature = format!("{}\r\n", signed(7, SUMS));
        assert_eq!(
            verify_with(&key_b64(7), SUMS, &signature).unwrap(),
            Verdict::Verified
        );
    }

    #[test]
    fn an_empty_public_key_means_not_configured() {
        assert_eq!(
            verify_with("", SUMS, "not even base64").unwrap(),
            Verdict::NotConfigured
        );
        assert_eq!(verify_with("  ", SUMS, "").unwrap(), Verdict::NotConfigured);
        assert!(!configured() || RELEASE_PUBLIC_KEY.trim().len() > 0);
    }

    #[test]
    fn malformed_keys_and_signatures_are_errors() {
        let long_key = STANDARD.encode([1u8; 31]);
        assert!(
            verify_with(&long_key, SUMS, &signed(7, SUMS))
                .unwrap_err()
                .to_string()
                .contains("32 bytes")
        );
        assert!(
            verify_with("not base64!", SUMS, &signed(7, SUMS))
                .unwrap_err()
                .to_string()
                .contains("base64")
        );
        let long_signature = STANDARD.encode([2u8; 63]);
        let error = verify_with(&key_b64(7), SUMS, &long_signature).unwrap_err();
        assert!(
            error.to_string().contains("64 bytes"),
            "unexpected error: {error}"
        );
    }

    // Both values were produced by `node scripts/sign-release.mjs` for the
    // seed of 32 × 7 and the checksum text above. `scripts/tests/sign-release`
    // asserts the same pair, so the signer and this verifier cannot drift.
    const VECTOR_KEY: &str = "6kpsY+KcUgq+9VB7Ey7F+ZVHdq6+vnuSQh7qaRRG0iw=";
    const VECTOR_SIGNATURE: &str =
        "xCV086KB13uO8l4mg5yIClRu3RIoVK7TGr9uJDl6a231ApruhtIp20n1AZ1UaIsBlE5eJgEbvJ6Cc9CMDO9MAA==";

    #[test]
    fn the_release_signer_and_this_verifier_agree() {
        assert_eq!(key_b64(7), VECTOR_KEY);
        assert_eq!(signed(7, SUMS), VECTOR_SIGNATURE);
        assert_eq!(
            verify_with(VECTOR_KEY, SUMS, VECTOR_SIGNATURE).unwrap(),
            Verdict::Verified
        );
    }
}
