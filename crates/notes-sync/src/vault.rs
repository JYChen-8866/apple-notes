//! Vault bootstrap, passphrase change and the conditional-write probe (spec §4.1, §5.3).

use crate::crypto::{create_vault, recovery_code, rewrap_vault, unwrap_vault_key, vek_from_recovery, verify_vault_key, VaultHeader, VaultKey};
use crate::error::SyncError;
use crate::remote::{FetchResult, PutOutcome, Remote};

pub const VAULT_KEY: &str = "vault.json";

fn get_header(remote: &dyn Remote) -> Result<Option<(VaultHeader, String)>, SyncError> {
    match remote.get(VAULT_KEY)? {
        None => Ok(None),
        Some(o) => {
            let hdr: VaultHeader = serde_json::from_slice(&o.body)
                .map_err(|e| SyncError::Vault(format!("vault.json parse: {e}")))?;
            Ok(Some((hdr, o.etag)))
        }
    }
}

/// Read or create the remote `vault.json` and unlock the VEK with `pass`.
pub fn open_or_create_vault(
    remote: &dyn Remote,
    pass: &str,
) -> Result<(VaultHeader, VaultKey, String), SyncError> {
    match get_header(remote)? {
        Some((hdr, etag)) => {
            let vk = unwrap_vault_key(pass, &hdr)?;
            Ok((hdr, vk, etag))
        }
        None => {
            let (hdr, vk) = create_vault(pass)?;
            let body = serde_json::to_vec_pretty(&hdr)?;
            match remote.put_create(VAULT_KEY, &body)? {
                PutOutcome::Written { etag } => Ok((hdr, vk, etag)),
                PutOutcome::PreconditionFailed => {
                    // Another device created it concurrently: re-read and unlock with our pass.
                    let (hdr, etag) = get_header(remote)?
                        .ok_or_else(|| SyncError::Vault("vault.json vanished".into()))?;
                    let vk = unwrap_vault_key(pass, &hdr)?;
                    Ok((hdr, vk, etag))
                }
            }
        }
    }
}

/// Unlock using a recovery code (no passphrase needed).
pub fn unlock_with_recovery(
    remote: &dyn Remote,
    code: &str,
) -> Result<(VaultHeader, VaultKey, String), SyncError> {
    let vk = vek_from_recovery(code)?;
    let (hdr, etag) = get_header(remote)?
        .ok_or_else(|| SyncError::Vault("vault.json not found".into()))?;
    if !verify_vault_key(&hdr, &vk) {
        return Err(SyncError::RecoveryCodeError);
    }
    Ok((hdr, vk, etag))
}

/// Re-wrap the VEK with a new passphrase, CAS-updating vault.json (max 3 retries on 412).
pub fn change_passphrase(remote: &dyn Remote, old: &str, new: &str) -> Result<(), SyncError> {
    for _ in 0..3 {
        let (hdr, etag) = get_header(remote)?
            .ok_or_else(|| SyncError::Vault("vault.json not found".into()))?;
        let new_hdr = rewrap_vault(old, new, &hdr)?;
        let body = serde_json::to_vec_pretty(&new_hdr)?;
        match remote.put_update(VAULT_KEY, &body, &etag)? {
            PutOutcome::Written { .. } => return Ok(()),
            PutOutcome::PreconditionFailed => continue,
        }
    }
    Err(SyncError::Vault("vault.json changed concurrently".into()))
}

pub fn recovery_code_for(vk: &VaultKey) -> String {
    recovery_code(vk)
}

/* ── conditional-write probe (spec §5.3) ── */

#[derive(Debug, Clone)]
pub struct ProbeStep {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct ProbeReport {
    pub ok: bool,
    pub supports_conditional_put: bool,
    pub steps: Vec<ProbeStep>,
}

pub fn probe(remote: &dyn Remote) -> ProbeReport {
    let mut steps = Vec::new();
    let key = format!("v1/probe-{}", uuid::Uuid::now_v7());

    // 1. put_create -> Written
    let e1 = match remote.put_create(&key, b"a") {
        Ok(PutOutcome::Written { etag }) => {
            steps.push(ProbeStep { name: "put_create", ok: true, detail: etag.clone() });
            Some(etag)
        }
        other => {
            steps.push(ProbeStep { name: "put_create", ok: false, detail: format!("{other:?}") });
            None
        }
    };
    // 2. put_create again -> PreconditionFailed
    let second_blocks = match remote.put_create(&key, b"b") {
        Ok(PutOutcome::PreconditionFailed) => true,
        other => {
            steps.push(ProbeStep { name: "put_create_exists", ok: false, detail: format!("{other:?}") });
            false
        }
    };
    if e1.is_some() && second_blocks {
        steps.push(ProbeStep { name: "put_create_exists", ok: true, detail: "412/409 as expected".into() });
    }
    // 3. get + put_update with current etag -> Written (new etag)
    let mut e2: Option<String> = None;
    match remote.get(&key) {
        Ok(Some(o)) => match remote.put_update(&key, b"c", &o.etag) {
            Ok(PutOutcome::Written { etag }) => {
                steps.push(ProbeStep { name: "put_update", ok: true, detail: etag.clone() });
                e2 = Some(etag);
            }
            other => steps.push(ProbeStep { name: "put_update", ok: false, detail: format!("{other:?}") }),
        },
        other => steps.push(ProbeStep { name: "get_after_create", ok: false, detail: format!("{other:?}") }),
    }
    // 4. put_update with stale etag -> PreconditionFailed
    let mut stale_blocked = false;
    if let Some(first_etag) = &e1 {
        match remote.put_update(&key, b"d", first_etag) {
            Ok(PutOutcome::PreconditionFailed) => {
                stale_blocked = true;
                steps.push(ProbeStep { name: "put_update_stale", ok: true, detail: "412 as expected".into() });
            }
            other => steps.push(ProbeStep { name: "put_update_stale", ok: false, detail: format!("{other:?}") }),
        }
    }
    // 5. verify content is still "c" (some providers claim 412 but overwrite)
    let intact = matches!(remote.get(&key), Ok(Some(o)) if o.body == b"c");
    steps.push(ProbeStep { name: "content_intact", ok: intact, detail: if intact { "still c".into() } else { "content changed by rejected update".into() } });
    // 6. 304 on matching etag; modified on no condition
    let mut cond_ok = false;
    if let Some(etag) = &e2 {
        let not_modified = matches!(remote.get_if_changed(&key, Some(etag)), Ok(FetchResult::NotModified));
        let modified = matches!(remote.get_if_changed(&key, None), Ok(FetchResult::Modified(_)));
        cond_ok = not_modified && modified;
        steps.push(ProbeStep { name: "conditional_get", ok: cond_ok, detail: format!("304={not_modified} 200={modified}") });
    }

    let supports_conditional_put = second_blocks && stale_blocked && intact;
    let ok = steps.iter().all(|s| s.ok) && supports_conditional_put && cond_ok;
    ProbeReport { ok, supports_conditional_put, steps }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::memory::MemoryRemote;

    #[test]
    fn vault_create_unlock_rewrap_and_recovery() {
        let remote = MemoryRemote::new();
        let (_hdr, vk, _etag) = open_or_create_vault(&remote, "pass1").unwrap();
        // Second device with the same passphrase.
        let (_, vk2, _) = open_or_create_vault(&remote, "pass1").unwrap();
        assert_eq!(vk.raw(), vk2.raw());
        // Wrong passphrase.
        assert!(matches!(open_or_create_vault(&remote, "nope"), Err(SyncError::WrongPassphrase)));
        // Recovery code unlock.
        let code = recovery_code_for(&vk);
        let (_, vk3, _) = unlock_with_recovery(&remote, &code).unwrap();
        assert_eq!(vk.raw(), vk3.raw());
        // Change passphrase: old fails, new works, VEK unchanged.
        change_passphrase(&remote, "pass1", "pass2").unwrap();
        assert!(open_or_create_vault(&remote, "pass1").is_err());
        let (_, vk4, _) = open_or_create_vault(&remote, "pass2").unwrap();
        assert_eq!(vk.raw(), vk4.raw());
        // Recovery code still valid after rewrap (VEK unchanged).
        assert!(unlock_with_recovery(&remote, &code).is_ok());
    }

    #[test]
    fn probe_passes_on_memory_remote() {
        let remote = MemoryRemote::new();
        let report = probe(&remote);
        assert!(report.ok, "probe failed: {:?}", report.steps);
        assert!(report.supports_conditional_put);
        assert!(remote.keys().iter().any(|k| k.starts_with("v1/probe-")));
    }
}
