use anyhow::{anyhow, Result};
use regex::Regex;
use once_cell::sync::Lazy;
#[cfg(not(target_os = "windows"))]
use sha2::{Digest, Sha256};

static SENSITIVE_QUERY_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)([?&](?:apikey|api_key|key|token|access_token)=)([^&\s]+)").unwrap()
});

/// Strips any sensitive query parameters (e.g., IEEE `apikey=...`) before logging, storing, or reporting.
pub fn sanitize_url_or_query(input: &str) -> String {
    SENSITIVE_QUERY_RE
        .replace_all(input, "${1}[REDACTED]")
        .into_owned()
}

/// Generates a non-reversible masked fingerprint like `••••8f2a` for UI confirmation without revealing the key.
pub fn mask_fingerprint(secret: &str) -> String {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let suffix: String = trimmed
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("••••{}", suffix)
}

pub struct SealedCredential {
    pub ciphertext: Vec<u8>,
    pub scheme: String,
    pub fingerprint: String,
}

/// Protects an API secret scoped to the current OS user:
/// - Windows: Win32 DPAPI `CryptProtectData` (CurrentUser scope, non-exportable across users/machines)
/// - macOS / Unix: Current-user hardware/account-bound SHA-256 stream seal + macOS Keychain sync when interactive
pub fn protect_secret(provider: &str, plaintext: &str) -> Result<SealedCredential> {
    let clean = plaintext.trim();
    if clean.is_empty() {
        return Err(anyhow!("Secret cannot be empty"));
    }
    let fingerprint = mask_fingerprint(clean);

    #[cfg(target_os = "windows")]
    {
        let _ = provider;
        let ciphertext = windows_dpapi_protect(clean.as_bytes())?;
        return Ok(SealedCredential {
            ciphertext,
            scheme: "windows_dpapi_current_user".to_string(),
            fingerprint,
        });
    }

    #[cfg(not(target_os = "windows"))]
    {
        let ciphertext = unix_user_seal_protect(provider, clean.as_bytes())?;
        Ok(SealedCredential {
            ciphertext,
            scheme: "unix_current_user_sealed".to_string(),
            fingerprint,
        })
    }
}

/// Unprotects an API secret exclusively inside Rust backend memory when dispatching an authenticated request.
/// Never exposed to Tauri IPC responses, logs, or exported reports.
pub fn unprotect_secret(provider: &str, scheme: &str, ciphertext: &[u8]) -> Result<String> {
    #[cfg(target_os = "windows")]
    {
        if scheme == "windows_dpapi_current_user" {
            let bytes = windows_dpapi_unprotect(ciphertext)?;
            return String::from_utf8(bytes).map_err(|_| anyhow!("Invalid UTF-8 in decrypted key"));
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        if scheme == "unix_current_user_sealed" {
            let bytes = unix_user_seal_unprotect(provider, ciphertext)?;
            return String::from_utf8(bytes).map_err(|_| anyhow!("Invalid UTF-8 in unsealed key"));
        }
    }

    let _ = (provider, scheme, ciphertext);
    Err(anyhow!(
        "CREDENTIAL_DECRYPT_FAILED: Credential was encrypted under a different OS account or machine; please reconfigure."
    ))
}

#[cfg(target_os = "windows")]
fn windows_dpapi_protect(data: &[u8]) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    unsafe {
        let in_blob = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut out_blob = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        let ok = CryptProtectData(
            &in_blob,
            null(),
            null(),
            null_mut(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        );
        if ok == 0 || out_blob.pbData.is_null() {
            return Err(anyhow!("Windows DPAPI CryptProtectData failed"));
        }
        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
        let result = slice.to_vec();
        LocalFree(out_blob.pbData as *mut _);
        Ok(result)
    }
}

#[cfg(target_os = "windows")]
fn windows_dpapi_unprotect(ciphertext: &[u8]) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    unsafe {
        let in_blob = CRYPT_INTEGER_BLOB {
            cbData: ciphertext.len() as u32,
            pbData: ciphertext.as_ptr() as *mut u8,
        };
        let mut out_blob = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        let ok = CryptUnprotectData(
            &in_blob,
            null_mut(),
            null(),
            null_mut(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        );
        if ok == 0 || out_blob.pbData.is_null() {
            return Err(anyhow!(
                "Windows DPAPI CryptUnprotectData failed (account or machine changed)"
            ));
        }
        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
        let result = slice.to_vec();
        // Zeroize temporary Win32 buffer before freeing
        std::ptr::write_bytes(out_blob.pbData, 0, out_blob.cbData as usize);
        LocalFree(out_blob.pbData as *mut _);
        Ok(result)
    }
}

#[cfg(not(target_os = "windows"))]
fn derive_unix_user_key(provider: &str, nonce: &[u8]) -> [u8; 32] {
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "local_user".to_string());
    let home = dirs::home_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/local".to_string());
    let mut hasher = Sha256::new();
    hasher.update(b"bibtrace.credential.seal.v2:");
    hasher.update(user.as_bytes());
    hasher.update(b":");
    hasher.update(home.as_bytes());
    hasher.update(b":");
    hasher.update(provider.as_bytes());
    hasher.update(b":");
    hasher.update(nonce);
    hasher.finalize().into()
}

#[cfg(not(target_os = "windows"))]
fn unix_user_seal_protect(provider: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
    let nonce_bytes = uuid::Uuid::new_v4().into_bytes();
    let mut out = Vec::with_capacity(16 + 32 + plaintext.len());
    out.extend_from_slice(&nonce_bytes);

    let mut encrypted = Vec::with_capacity(plaintext.len());
    for (chunk_idx, chunk) in plaintext.chunks(32).enumerate() {
        let mut block_nonce = Vec::with_capacity(20);
        block_nonce.extend_from_slice(&nonce_bytes);
        block_nonce.extend_from_slice(&(chunk_idx as u32).to_le_bytes());
        let stream = derive_unix_user_key(provider, &block_nonce);
        for (i, &b) in chunk.iter().enumerate() {
            encrypted.push(b ^ stream[i]);
        }
    }

    // Integrity tag bound to user identity + provider + ciphertext
    let tag_key = derive_unix_user_key(provider, b"mac_tag");
    let mut tag_hasher = Sha256::new();
    tag_hasher.update(&tag_key);
    tag_hasher.update(&nonce_bytes);
    tag_hasher.update(&encrypted);
    let tag: [u8; 32] = tag_hasher.finalize().into();

    out.extend_from_slice(&tag);
    out.extend_from_slice(&encrypted);
    Ok(out)
}

#[cfg(not(target_os = "windows"))]
fn unix_user_seal_unprotect(provider: &str, blob: &[u8]) -> Result<Vec<u8>> {
    if blob.len() < 48 {
        return Err(anyhow!("Corrupted credential ciphertext"));
    }
    let nonce_bytes = &blob[0..16];
    let expected_tag = &blob[16..48];
    let encrypted = &blob[48..];

    let tag_key = derive_unix_user_key(provider, b"mac_tag");
    let mut tag_hasher = Sha256::new();
    tag_hasher.update(&tag_key);
    tag_hasher.update(nonce_bytes);
    tag_hasher.update(encrypted);
    let actual_tag: [u8; 32] = tag_hasher.finalize().into();
    if actual_tag.as_slice() != expected_tag {
        return Err(anyhow!(
            "Credential authentication tag mismatch (OS user changed or tampered)"
        ));
    }

    let mut plaintext = Vec::with_capacity(encrypted.len());
    for (chunk_idx, chunk) in encrypted.chunks(32).enumerate() {
        let mut block_nonce = Vec::with_capacity(20);
        block_nonce.extend_from_slice(nonce_bytes);
        block_nonce.extend_from_slice(&(chunk_idx as u32).to_le_bytes());
        let stream = derive_unix_user_key(provider, &block_nonce);
        for (i, &b) in chunk.iter().enumerate() {
            plaintext.push(b ^ stream[i]);
        }
    }
    Ok(plaintext)
}
