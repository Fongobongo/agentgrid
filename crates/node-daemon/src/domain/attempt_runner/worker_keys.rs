//! Node-local leases for explicitly shared NVIDIA role credentials.
//! Only variable names are retained. The secret stays in the sealed-env path.
use agentgrid_common::AdapterEnvEntry;
use std::collections::BTreeSet;
use std::sync::Mutex;

static BUSY: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

pub(super) struct Lease(String);

impl Drop for Lease {
    fn drop(&mut self) {
        BUSY.lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

impl Lease {
    pub(super) fn name(&self) -> &str {
        &self.0
    }

    pub(super) fn acquire(
        roles: &str,
        preferred: &str,
        adapter: &str,
        entries: &[AdapterEnvEntry],
    ) -> Option<Self> {
        let mut keys: Vec<_> = roles
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
            .map(|s| format!("NVIDIA_API_KEY_{}", s.to_ascii_uppercase()))
            .collect();
        if !keys.iter().any(|k| k == preferred) {
            return None;
        }
        keys.sort_by_key(|key| key != preferred);
        let mut busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        for key in keys {
            let Some(entry) = entries
                .iter()
                .find(|e| e.key == key && (e.adapter == "*" || e.adapter == adapter))
            else {
                continue;
            };
            if entry.value.trim().is_empty()
                || busy.contains(&key)
                || entries
                    .iter()
                    .any(|e| busy.contains(&e.key) && e.value == entry.value)
            {
                continue;
            }
            busy.insert(key.clone());
            return Some(Self(key));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn four_distinct_leases_and_reuse_after_drop() {
        let roles = "programmer,designer,integrator,collector,duplicate";
        let entries: Vec<_> = roles
            .split(',')
            .map(|r| AdapterEnvEntry {
                adapter: "*".into(),
                key: format!("NVIDIA_API_KEY_{}", r.to_ascii_uppercase()),
                value: if r == "duplicate" { "programmer" } else { r }.to_string(),
            })
            .collect();
        let acquire = || Lease::acquire(roles, "NVIDIA_API_KEY_PROGRAMMER", "omp", &entries);
        let mut leases: Vec<_> = (0..4).map(|_| acquire().unwrap()).collect();
        assert_eq!(leases[0].name(), "NVIDIA_API_KEY_PROGRAMMER");
        assert!(acquire().is_none());
        assert!(Lease::acquire(roles, "NVIDIA_API_KEY_OTHER", "omp", &entries).is_none());
        let released = leases.remove(2).name().to_owned();
        assert_eq!(acquire().unwrap().name(), released);
    }
}
