//! What `core::sync` has in newer versions of Rust, but not in the oldest one we support.

/// Holds a value that is out of reach for everybody who only has a shared reference.
///
/// Once Rust 1.101 is the oldest version we support, `core::sync::SyncView` can take the place of
/// this type. It has the same names.
pub struct SyncView<T>(T);

// SAFETY: `&SyncView<T>` gives no access to the `T`, so sharing it between threads never shares
// what is inside.
unsafe impl<T> Sync for SyncView<T> {}

impl<T> SyncView<T> {
    #[inline]
    pub fn new(value: T) -> Self {
        Self(value)
    }

    #[inline]
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> AsMut<T> for SyncView<T> {
    #[inline]
    fn as_mut(&mut self) -> &mut T {
        &mut self.0
    }
}
