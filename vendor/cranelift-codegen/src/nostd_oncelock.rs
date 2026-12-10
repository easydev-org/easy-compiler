//! no_std single-threaded OnceLock.
pub struct OnceLock<T> { cell: core::cell::UnsafeCell<Option<T>> }
unsafe impl<T> Sync for OnceLock<T> {}
impl<T> OnceLock<T> {
    pub const fn new() -> Self { Self { cell: core::cell::UnsafeCell::new(None) } }
    pub fn get_or_init<F: FnOnce() -> T>(&self, f: F) -> &T {
        unsafe { let p = self.cell.get(); if (*p).is_none() { *p = Some(f()); } (*p).as_ref().unwrap() }
    }
}
