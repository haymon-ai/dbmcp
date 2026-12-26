//! [`Guard`]: an extension's call guard as the app serves it.

use std::fmt;
use std::sync::Arc;

use dbmcp_mcp::{Call, CallGuard, Check};

/// An extension's [`CallGuard`] with the extension's type name.
#[derive(Clone)]
pub(crate) struct Guard {
    pub(crate) extension: &'static str,
    pub(crate) guard: Arc<dyn CallGuard>,
}

impl fmt::Debug for Guard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Guard")
            .field("extension", &self.extension)
            .finish_non_exhaustive()
    }
}

impl CallGuard for Guard {
    fn check<'a>(&'a self, call: &'a Call<'a>) -> Check<'a> {
        self.guard.check(call)
    }
}
