//! Small bounded LRU for disposable render resources. Never stores user data.
use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;

pub(crate) struct Cache<K, V, const CAP: usize> {
    entries: HashMap<K, (V, u64)>,
    clock: u64,
}

impl<K, V, const CAP: usize> Default for Cache<K, V, CAP> {
    fn default() -> Self {
        Self { entries: HashMap::new(), clock: 0 }
    }
}

impl<K: Eq + Hash + Clone, V, const CAP: usize> Cache<K, V, CAP> {
    pub(crate) fn get<Q>(&mut self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.clock = self.clock.saturating_add(1);
        let stamp = self.clock;
        self.entries.get_mut(key).map(|(value, used)| {
            *used = stamp;
            &*value
        })
    }

    pub(crate) fn insert(&mut self, key: K, value: V) {
        if CAP == 0 { return; }
        // Replace an existing key without evicting an unrelated resource.
        if self.entries.len() >= CAP && !self.entries.contains_key(&key) {
            let oldest = self.entries.iter().min_by_key(|(_, (_, used))| *used)
                .map(|(key, _)| (*key).clone());
            if let Some(oldest) = oldest {
                self.entries.remove(&oldest);
            }
        }
        self.clock = self.clock.saturating_add(1);
        self.entries.insert(key, (value, self.clock));
    }

    pub(crate) fn clear(&mut self) {
        self.entries = HashMap::new();
        self.clock = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_least_recently_used_and_supports_borrowed_keys() {
        let mut cache = Cache::<String, i32, 2>::default();
        cache.insert("a".into(), 1);
        cache.insert("b".into(), 2);
        assert_eq!(cache.get("a"), Some(&1));
        cache.insert("c".into(), 3);
        assert_eq!(cache.get("b"), None);
        assert_eq!(cache.get("a"), Some(&1));
        assert_eq!(cache.get("c"), Some(&3));
    }

    #[test]
    fn updating_does_not_evict_and_clear_releases_entries() {
        let mut cache = Cache::<u32, Option<u32>, 2>::default();
        cache.insert(1, None);
        cache.insert(2, Some(2));
        cache.insert(1, Some(10));
        assert_eq!(cache.get(&2), Some(&Some(2)));
        assert_eq!(cache.get(&1), Some(&Some(10)));
        cache.clear();
        assert_eq!(cache.get(&1), None);
        assert_eq!(cache.get(&2), None);
    }

    #[test]
    fn zero_capacity_never_inserts() {
        let mut cache = Cache::<u32, u32, 0>::default();
        cache.insert(1, 2);
        assert_eq!(cache.get(&1), None);
    }
}
