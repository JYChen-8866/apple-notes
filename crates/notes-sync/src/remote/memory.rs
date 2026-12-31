//! In-memory `Remote` for tests and the multi-device simulator.

use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::error::RemoteError;
use crate::remote::{FetchResult, PutOutcome, Remote, RemoteObject};

#[derive(Default)]
struct Inner {
    objects: BTreeMap<String, (Vec<u8>, String)>,
    next_etag: u64,
}

#[derive(Default)]
pub struct MemoryRemote {
    inner: Mutex<Inner>,
}

impl MemoryRemote {
    pub fn new() -> Self {
        Self::default()
    }

    fn bump_etag(inner: &mut Inner) -> String {
        inner.next_etag += 1;
        format!("\"m{}\"", inner.next_etag)
    }

    /// Test helper: number of stored objects.
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Test helper: peek at raw object bytes.
    pub fn peek(&self, key: &str) -> Option<Vec<u8>> {
        self.inner.lock().unwrap().objects.get(key).map(|(b, _)| b.clone())
    }

    /// Test helper: overwrite an object ignoring preconditions (simulates a concurrent writer).
    pub fn force_put(&self, key: &str, body: Vec<u8>) -> String {
        let mut g = self.inner.lock().unwrap();
        let etag = Self::bump_etag(&mut g);
        g.objects.insert(key.to_string(), (body, etag.clone()));
        etag
    }

    /// Test helper: remove an object (simulates bucket wipe / manifest reset).
    pub fn force_remove(&self, key: &str) {
        self.inner.lock().unwrap().objects.remove(key);
    }

    pub fn keys(&self) -> Vec<String> {
        self.inner.lock().unwrap().objects.keys().cloned().collect()
    }
}

impl Remote for MemoryRemote {
    fn get_if_changed(&self, key: &str, if_none_match: Option<&str>) -> Result<FetchResult, RemoteError> {
        let g = self.inner.lock().unwrap();
        match g.objects.get(key) {
            None => Ok(FetchResult::Missing),
            Some((body, etag)) => {
                if if_none_match == Some(etag.as_str()) {
                    Ok(FetchResult::NotModified)
                } else {
                    Ok(FetchResult::Modified(RemoteObject { body: body.clone(), etag: etag.clone() }))
                }
            }
        }
    }

    fn get(&self, key: &str) -> Result<Option<RemoteObject>, RemoteError> {
        let g = self.inner.lock().unwrap();
        Ok(g.objects
            .get(key)
            .map(|(body, etag)| RemoteObject { body: body.clone(), etag: etag.clone() }))
    }

    fn put_create(&self, key: &str, body: &[u8]) -> Result<PutOutcome, RemoteError> {
        let mut g = self.inner.lock().unwrap();
        if g.objects.contains_key(key) {
            return Ok(PutOutcome::PreconditionFailed);
        }
        let etag = Self::bump_etag(&mut g);
        g.objects.insert(key.to_string(), (body.to_vec(), etag.clone()));
        Ok(PutOutcome::Written { etag })
    }

    fn put_update(&self, key: &str, body: &[u8], etag: &str) -> Result<PutOutcome, RemoteError> {
        let mut g = self.inner.lock().unwrap();
        match g.objects.get(key) {
            Some((_, cur)) if cur == etag => {
                let new_etag = Self::bump_etag(&mut g);
                g.objects.insert(key.to_string(), (body.to_vec(), new_etag.clone()));
                Ok(PutOutcome::Written { etag: new_etag })
            }
            _ => Ok(PutOutcome::PreconditionFailed),
        }
    }

    fn list(&self, prefix: &str) -> Result<Vec<(String, u64)>, RemoteError> {
        let g = self.inner.lock().unwrap();
        Ok(g.objects
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .map(|(k, (b, _))| (k.clone(), b.len() as u64))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::FetchResult;

    #[test]
    fn conditional_semantics() {
        let r = MemoryRemote::new();
        let key = "k";
        assert_eq!(r.get_if_changed(key, None).unwrap(), FetchResult::Missing);
        let e1 = match r.put_create(key, b"a").unwrap() {
            PutOutcome::Written { etag } => etag,
            _ => panic!(),
        };
        assert_eq!(r.put_create(key, b"b").unwrap(), PutOutcome::PreconditionFailed);
        assert_eq!(
            r.get_if_changed(key, Some(&e1)).unwrap(),
            FetchResult::NotModified
        );
        assert_eq!(r.put_update(key, b"c", "\"old\"").unwrap(), PutOutcome::PreconditionFailed);
        let e2 = match r.put_update(key, b"c", &e1).unwrap() {
            PutOutcome::Written { etag } => etag,
            _ => panic!(),
        };
        assert_ne!(e1, e2);
        assert_eq!(r.get(key).unwrap().unwrap().body, b"c");
    }
}
