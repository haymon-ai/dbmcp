//! [`Metrics`]: the call observer and reload counter feeding `dbmcp-telemetry`.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock, RwLockWriteGuard};

use dbmcp_mcp::{CallObserver, CallRecord};
use dbmcp_sql::support::Check;
use dbmcp_telemetry::{ReloadError, Server, ToolCall};
use dbmcp_types::database::Backend;
use dbmcp_types::privacy::Gate;

type Sources = HashMap<String, (Backend, Arc<Check>)>;

/// A call to an unknown source id records nothing. Clones share their sources.
#[derive(Clone, Debug, Default)]
pub(crate) struct Metrics {
    sources: Arc<RwLock<Sources>>,
}

impl Metrics {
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
    pub(crate) fn reload(error: Option<ReloadError>) {
        dbmcp_telemetry::record_reload(error);
    }
}

/// `None` for a name outside [`Gate::ALL`]: the error data is unchecked.
fn gate(name: &str) -> Option<Gate> {
    Gate::ALL.iter().copied().find(|gate| gate.as_str() == name)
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
        if let Some(gate) = record.gate.and_then(gate) {
            dbmcp_telemetry::record_refusal(tool.into(), backend, gate);
        }
        if let Some(chars) = record.chars {
            dbmcp_telemetry::tool_output(tool.into(), backend, chars, record.truncated);
        }
        dbmcp_telemetry::tool_call(ToolCall {
            name: tool.into(),
            backend,
            server,
            error: record.outcome.error_type(),
            client: record.client,
            protocol: record.protocol,
            duration: record.duration,
        });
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
    use dbmcp_types::privacy::Gate;

    use super::{Metrics, gate, server};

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
        let metrics = Metrics::default();
        metrics.insert("sales".to_owned(), Backend::Mariadb, sales);
        metrics.insert("files".to_owned(), Backend::Sqlite, files);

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
        let metrics = Metrics::default();
        metrics.insert("default".to_owned(), Backend::Postgres, Arc::new(Check::new(None)));

        assert!(metrics.source("other").is_none());
    }

    #[test]
    fn only_a_published_gate_name_maps_to_its_gate() {
        for known in Gate::ALL {
            assert_eq!(gate(known.as_str()), Some(*known));
        }
        for unknown in ["spoof", "", "Wildcard"] {
            assert_eq!(gate(unknown), None, "{unknown:?}");
        }
    }
}
