//! no_std Fx-hashed collections over hashbrown.
pub use rustc_hash::FxHasher;
pub use hashbrown::{HashMap, HashSet};
pub type FxHashMap<K, V> = hashbrown::HashMap<K, V, rustc_hash::FxBuildHasher>;
pub type FxHashSet<V> = hashbrown::HashSet<V, rustc_hash::FxBuildHasher>;
pub mod entry {
    pub type VacantEntry<'a, K, V> = hashbrown::hash_map::VacantEntry<'a, K, V, rustc_hash::FxBuildHasher>;
    pub type OccupiedEntry<'a, K, V> = hashbrown::hash_map::OccupiedEntry<'a, K, V, rustc_hash::FxBuildHasher>;
    pub use hashbrown::hash_map::Entry;
}
