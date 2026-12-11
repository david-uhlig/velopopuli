//! Learned power-matching relations, one per power meter and trainer pair, kept in the store as `power_match`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use velopopuli_core::powermatch::Relation;

use crate::store::Store;

const KEY: &str = "power_match";

/// What was learned for one power meter and trainer pair.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedRelation {
    pub meter_id: String,
    pub trainer_id: String,
    /// Device names when it was saved, for the settings page.
    pub meter_name: String,
    pub trainer_name: String,
    pub relation: Relation,
    /// Observations (10 s blocks) learned from, over all rides.
    pub observations: u32,
    /// When it was last saved, `YYYY-MM-DD` local time.
    pub updated: String,
}

/// The store key for a pair.
pub fn pair_key(meter_id: &str, trainer_id: &str) -> String {
    format!("{meter_id}|{trainer_id}")
}

#[derive(Default)]
pub struct PowerMatchBook {
    entries: Mutex<BTreeMap<String, SavedRelation>>,
    /// Bumped by each reset, so a ride in progress drops what it learned for that pair.
    generation: AtomicU64,
}

impl PowerMatchBook {
    /// The relations saved in the store.
    pub fn load(store: &Store) -> Self {
        let entries = store.get::<BTreeMap<String, SavedRelation>>(KEY).unwrap_or_default();
        Self { entries: Mutex::new(entries), generation: AtomicU64::new(0) }
    }

    /// The relation saved for a pair key.
    pub fn get(&self, key: &str) -> Option<SavedRelation> {
        self.entries.lock().unwrap().get(key).cloned()
    }

    /// Every saved relation, newest first.
    pub fn list(&self) -> Vec<SavedRelation> {
        let mut list: Vec<SavedRelation> = self.entries.lock().unwrap().values().cloned().collect();
        list.sort_by(|a, b| b.updated.cmp(&a.updated));
        list
    }

    /// Saves a relation for its pair and writes the store.
    pub fn save(&self, store: &Store, saved: SavedRelation) {
        let key = pair_key(&saved.meter_id, &saved.trainer_id);
        let mut entries = self.entries.lock().unwrap();
        entries.insert(key, saved);
        // Written while the lock is held, so two saves can't write the file at once.
        let written = store.set(KEY, &*entries);
        drop(entries);
        if let Err(e) = written {
            crate::diag::event("match", format!("could not save power matching: {e}"));
        }
    }

    /// Forgets the relation for a pair key. Returns true if there was one.
    pub fn reset(&self, store: &Store, key: &str) -> bool {
        let mut entries = self.entries.lock().unwrap();
        if entries.remove(key).is_none() {
            return false;
        }
        let written = store.set(KEY, &*entries);
        self.generation.fetch_add(1, Ordering::SeqCst);
        drop(entries);
        if let Err(e) = written {
            crate::diag::event("match", format!("could not save power matching: {e}"));
        }
        crate::diag::event("match", format!("reset pair={key}"));
        true
    }

    /// Counts the resets, so a ride can tell that what it learned may have been forgotten.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(meter_id: &str, trainer_id: &str, updated: &str) -> SavedRelation {
        SavedRelation {
            meter_id: meter_id.into(),
            trainer_id: trainer_id.into(),
            meter_name: "Meter".into(),
            trainer_name: "Trainer".into(),
            relation: Relation { offset: 2.0, slope: 1.01 },
            observations: 12,
            updated: updated.into(),
        }
    }

    #[test]
    fn pairs_list_newest_first_and_a_reset_sticks_after_reload() {
        let dir = std::env::temp_dir().join(format!("vp-powermatch-{}", std::process::id()));
        let store = Store::new(dir.clone());
        let book = PowerMatchBook::load(&store);
        book.save(&store, saved("m1", "t1", "2026-12-01"));
        book.save(&store, saved("m2", "t1", "2026-12-05"));
        let order: Vec<String> = book.list().into_iter().map(|s| s.meter_id).collect();
        assert_eq!(order, ["m2", "m1"]);

        assert!(book.reset(&store, &pair_key("m2", "t1")));
        assert!(!book.reset(&store, &pair_key("m2", "t1")), "nothing left to reset");
        assert_eq!(book.generation(), 1);

        let fresh = PowerMatchBook::load(&store);
        assert_eq!(fresh.list().len(), 1);
        assert!(fresh.get(&pair_key("m2", "t1")).is_none());
        assert!(fresh.get(&pair_key("m1", "t1")).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
