//! [`Metrics`]: the call observer and reload counter feeding `dbmcp-telemetry`.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock, RwLockWriteGuard};

use dbmcp_mcp::{CallObserver, CallRecord};
use dbmcp_sql::support::Check;
use dbmcp_telemetry::Server;
use dbmcp_types::database::Backend;

type Sources = HashMap<String, (Backend, Arc<Check>)>;

/// A call to an unknown source id records nothing. Clones share their sources.
#[derive(Clone, Debug)]
pub(crate) struct Metrics {
    sources: Arc<RwLock<Sources>>,
}

impl Metrics {
    pub(crate) fn new(sources: impl IntoIterator<Item = (String, (Backend, Arc<Check>))>) -> Self {
        Self {
            sources: Arc::new(RwLock::new(sources.into_iter().collect())),
        }
    }

    pub(crate) fn insert(&self, id: String, backend: Backend, check: Arc<Check>) {
        self.write().insert(id, (backend, check));
    }

    pub(crate) fn remove(&self, id: &str) {
        self.write().remove(id);
    }

    /// Every lock holder swaps whole entries, so a poisoned map is still consistent.
    fn write(&self) -> RwLockWriteGuard<'_, Sources> {
        self.sources.write().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn source(&self, id: &str) -> Option<(Backend, Arc<Check>)> {
        let sources = self.sources.read().unwrap_or_else(PoisonError::into_inner);
        let (backend, check) = sources.get(id)?;
        Some((*backend, Arc::clone(check)))
    }

    /// Counts one concluded hot reload: `error` is its refusal kind, `None` once it applied.
    pub(crate) fn reload(error: Option<&'static str>) {
        debug_assert!(
            error.is_none_or(|error| dbmcp_telemetry::RELOAD_ERRORS.contains(&error)),
            "refusal kind {error:?} is missing from RELOAD_ERRORS: a new kind is a telemetry schema change"
        );
        dbmcp_telemetry::record_reload(error);
    }
}

fn server(check: &Check) -> Option<Server<'_>> {
    check.observed().map(|observed| Server {
        line: observed.line.as_deref(),
        tier: observed.tier,
    })
}

impl CallObserver for Metrics {
    fn on_call(&self, record: &CallRecord<'_>) {
        let Some((backend, check)) = self.source(record.source) else {
            return;
        };
        let server = server(&check);
        let tool = record.tool;
        if let Some(gate) = record.gate {
            dbmcp_telemetry::record_refusal(tool.into(), backend, gate);
        }
        if let Some(chars) = record.chars {
            dbmcp_telemetry::tool_output(tool.into(), backend, chars, record.truncated);
        }
        dbmcp_telemetry::tool_call(
            tool.into(),
            backend,
            server,
            record.outcome.error_type(),
            record.client,
            record.protocol,
            record.duration,
        );
    }

    fn on_initialized(&self) {
        dbmcp_telemetry::connected();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use dbmcp_sql::support::{Check, Line, Report};
    use dbmcp_types::database::Backend;

    use super::{Metrics, server};

    fn classified(check: &Check, backend: Backend, major: u32, minor: u32) {
        let report = Report::Classified {
            line: Line::new(major, minor),
            variant: None,
            pre_release: false,
        };
        check.report(backend, report);
    }

    #[test]
    fn each_source_id_maps_to_its_backend_and_server() {
        let sales = Arc::new(Check::new(None));
        let files = Arc::new(Check::new(None));
        classified(&files, Backend::Sqlite, 3, 54);
        let metrics = Metrics::new([
            ("sales".to_owned(), (Backend::Mariadb, sales)),
            ("files".to_owned(), (Backend::Sqlite, files)),
        ]);

        let (backend, check) = metrics.source("sales").expect("sales is known");
        assert_eq!(backend, Backend::Mariadb);
        assert!(server(&check).is_none(), "an unsettled check has no server");

        let (backend, check) = metrics.source("files").expect("files is known");
        assert_eq!(backend, Backend::Sqlite);
        let server = server(&check).expect("files is classified");
        assert_eq!((server.line, server.tier), (Some("3.54"), "supported"));
    }

    #[test]
    fn an_unknown_source_id_maps_to_nothing() {
        let metrics = Metrics::new([("default".to_owned(), (Backend::Postgres, Arc::new(Check::new(None))))]);

        assert!(metrics.source("other").is_none());
    }
}
