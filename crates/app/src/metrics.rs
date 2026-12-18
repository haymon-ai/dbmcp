//! [`Metrics`]: the call observer feeding `dbmcp-telemetry`.

use std::collections::HashMap;
use std::sync::Arc;

use dbmcp_mcp::{CallObserver, CallRecord};
use dbmcp_sql::support::Check;
use dbmcp_telemetry::Server;
use dbmcp_types::source::Backend;

/// Records every tool call and client handshake in `dbmcp-telemetry`.
///
/// Maps each call's source id to that source's backend and version check;
/// a call to an id it does not hold records nothing.
#[derive(Debug, Default)]
pub(crate) struct Metrics {
    sources: HashMap<String, (Backend, Arc<Check>)>,
}

impl Metrics {
    /// Builds the observer over each source's id, backend and version check.
    pub(crate) fn new(sources: impl IntoIterator<Item = (String, Backend, Arc<Check>)>) -> Self {
        Self {
            sources: sources
                .into_iter()
                .map(|(id, backend, check)| (id, (backend, check)))
                .collect(),
        }
    }

    /// Returns source `id`'s backend and, once its check classified one, its server.
    fn source(&self, id: &str) -> Option<(Backend, Option<Server<'_>>)> {
        let (backend, check) = self.sources.get(id)?;
        let server = check.observed().map(|observed| Server {
            line: observed.line.as_deref(),
            tier: observed.tier,
        });
        Some((*backend, server))
    }
}

impl CallObserver for Metrics {
    fn on_call(&self, record: &CallRecord<'_>) {
        let Some((backend, server)) = self.source(record.source) else {
            return;
        };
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
    use dbmcp_types::source::Backend;

    use super::Metrics;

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
            ("sales".to_owned(), Backend::Mariadb, sales),
            ("files".to_owned(), Backend::Sqlite, files),
        ]);

        let (backend, server) = metrics.source("sales").expect("sales is known");
        assert_eq!(backend, Backend::Mariadb);
        assert!(server.is_none(), "an unsettled check has no server");

        let (backend, server) = metrics.source("files").expect("files is known");
        assert_eq!(backend, Backend::Sqlite);
        let server = server.expect("files is classified");
        assert_eq!((server.line, server.tier), (Some("3.54"), "supported"));
    }

    #[test]
    fn an_unknown_source_id_maps_to_nothing() {
        let metrics = Metrics::new([("default".to_owned(), Backend::Postgres, Arc::new(Check::new(None)))]);

        assert!(metrics.source("other").is_none());
        assert!(Metrics::default().source("default").is_none());
    }
}
