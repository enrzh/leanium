use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Whether work of somebody has failed or taken too long, which stays so. Clones share it.
#[derive(Clone, Debug, Default)]
pub struct Trouble(Arc<AtomicBool>);

impl Trouble {
    /// Notes it.
    pub fn note(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    /// Whether it was noted.
    pub fn is_noted(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
    /// Whether both are clones of one.
    pub fn is_same(&self, other: &Trouble) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    /// Whether nobody else has a clone.
    pub fn is_alone(&self) -> bool {
        Arc::strong_count(&self.0) == 1
    }
}
