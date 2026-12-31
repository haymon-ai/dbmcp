//! [`Spare`]: the `privacy.model` the start loads beyond its sources' own models.

use std::path::Path;

use dbmcp_policy::{Process, RedactorInitError};
use dbmcp_types::privacy;
use tracing::warn;

pub(crate) enum Spare {
    None,
    /// A broken source may need it once fixed: a failure to load it only warns.
    BestEffort(privacy::Config),
    /// A catalog's sources need it: a failure to load it stops the start.
    Required(privacy::Config),
}

impl Spare {
    pub(crate) fn new(model: Option<&Path>, catalog: bool, broken: bool) -> Self {
        let Some(model) = model else {
            return Self::None;
        };
        let config = privacy::Config {
            model: Some(model.to_path_buf()),
            ..privacy::Config::default()
        };
        if catalog {
            Self::Required(config)
        } else if broken {
            Self::BestEffort(config)
        } else {
            Self::None
        }
    }

    pub(crate) fn load<'a>(
        &'a self,
        sources: impl Iterator<Item = &'a privacy::Config> + Clone,
    ) -> Result<Process, RedactorInitError> {
        match self {
            Self::None => Process::new(sources),
            Self::Required(spare) => Process::new(sources.chain([spare])),
            Self::BestEffort(spare) => Process::new(sources.clone().chain([spare])).or_else(|error| {
                let process = Process::new(sources)?;
                warn!("a broken source may need a restart once fixed: {error}");
                Ok(process)
            }),
        }
    }

    /// The spare whose files every check must find.
    pub(crate) fn checked(&self) -> Option<&privacy::Config> {
        match self {
            Self::Required(spare) => Some(spare),
            Self::None | Self::BestEffort(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::iter::empty;
    use std::path::Path;

    use dbmcp_testing::log::Capture;

    use super::Spare;

    fn spare(catalog: bool, broken: bool) -> Spare {
        Spare::new(Some(Path::new("/nonexistent/ner")), catalog, broken)
    }

    #[test]
    fn a_catalog_requires_the_spare_and_a_broken_source_only_tries_it() {
        assert!(matches!(Spare::new(None, true, true), Spare::None));
        assert!(matches!(spare(false, false), Spare::None));
        assert!(matches!(spare(false, true), Spare::BestEffort(_)));
        assert!(matches!(spare(true, false), Spare::Required(_)));
        assert!(matches!(spare(true, true), Spare::Required(_)));
    }

    #[test]
    fn only_a_required_spare_is_checked() {
        assert!(spare(false, true).checked().is_none());
        assert!(spare(true, false).checked().is_some());
    }

    #[test]
    fn a_best_effort_spare_that_fails_to_load_only_warns() {
        let log = Capture::default();
        let _logging = log.install();

        spare(false, true)
            .load(empty())
            .expect("the sources load without the spare");

        assert!(
            log.text().contains("a broken source may need a restart once fixed"),
            "{}",
            log.text()
        );
    }

    #[test]
    fn a_required_spare_that_fails_to_load_fails() {
        spare(true, false)
            .load(empty())
            .expect_err("a catalog's sources need the spare");
    }
}
