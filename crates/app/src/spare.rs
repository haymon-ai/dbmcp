//! [`Spare`]: the `privacy.model` the start loads beyond its sources' own models.
//!
//! A catalog's sources need it, so it is required: a failure to load it stops
//! the start, and every check finds its files. A broken config source may need
//! it once fixed, so it is best-effort: a failure to load it only warns.

use std::path::{Path, PathBuf};

use dbmcp_policy::{Process, RedactorInitError};
use dbmcp_types::privacy;
use tracing::warn;

/// The spare model of a start, and how much the start depends on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Spare {
    None,
    BestEffort(PathBuf),
    Required(PathBuf),
}

impl Spare {
    /// `model` is the model every checked source entry gets.
    pub(crate) fn new(model: Option<&Path>, catalog: bool, broken: bool) -> Self {
        match model {
            Some(path) if catalog => Self::Required(path.to_path_buf()),
            Some(path) if broken => Self::BestEffort(path.to_path_buf()),
            _ => Self::None,
        }
    }

    /// Loads the models of `sources` and this spare; a best-effort spare that fails is left out.
    pub(crate) fn load<'a>(
        &self,
        sources: impl IntoIterator<Item = &'a privacy::Config> + Clone,
    ) -> Result<Process, RedactorInitError> {
        let Some(spare) = self.config() else {
            return Process::new(sources);
        };
        let mut all: Vec<&privacy::Config> = sources.clone().into_iter().collect();
        all.push(&spare);
        Process::new(all).or_else(|error| {
            if matches!(self, Self::Required(_)) {
                return Err(error);
            }
            let process = Process::new(sources)?;
            warn!("a broken source may need a restart once fixed: {error}");
            Ok(process)
        })
    }

    /// The spare whose files every check must find; only a required one.
    pub(crate) fn checked(&self) -> Option<privacy::Config> {
        match self {
            Self::Required(_) => self.config(),
            Self::None | Self::BestEffort(_) => None,
        }
    }

    fn config(&self) -> Option<privacy::Config> {
        match self {
            Self::None => None,
            Self::BestEffort(path) | Self::Required(path) => Some(privacy::Config {
                model: Some(path.clone()),
                ..privacy::Config::default()
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use dbmcp_testing::log::Capture;
    use dbmcp_types::privacy;

    use super::Spare;

    const MISSING: &str = "/nonexistent/ner";
    const NO_SOURCES: [&privacy::Config; 0] = [];

    #[test]
    fn a_catalog_requires_the_spare_and_a_broken_source_only_tries_it() {
        let model = Path::new(MISSING);
        let path = PathBuf::from(MISSING);
        let cases = [
            (None, false, false, Spare::None),
            (None, true, true, Spare::None),
            (Some(model), false, false, Spare::None),
            (Some(model), false, true, Spare::BestEffort(path.clone())),
            (Some(model), true, false, Spare::Required(path.clone())),
            (Some(model), true, true, Spare::Required(path)),
        ];
        for (model, catalog, broken, expected) in cases {
            assert_eq!(
                Spare::new(model, catalog, broken),
                expected,
                "model {model:?}, catalog {catalog}, broken {broken}"
            );
        }
    }

    #[test]
    fn a_best_effort_spare_that_fails_to_load_only_warns() {
        let log = Capture::default();
        let _logging = log.install();

        Spare::BestEffort(MISSING.into())
            .load(NO_SOURCES)
            .expect("the sources load without the spare");

        assert!(
            log.text().contains("a broken source may need a restart once fixed"),
            "{}",
            log.text()
        );
    }

    #[test]
    fn a_required_spare_that_fails_to_load_fails() {
        Spare::Required(MISSING.into())
            .load(NO_SOURCES)
            .expect_err("a catalog's sources need the spare");
    }

    #[test]
    fn only_a_required_spare_is_checked() {
        assert!(Spare::None.checked().is_none());
        assert!(Spare::BestEffort(MISSING.into()).checked().is_none());
        let checked = Spare::Required(MISSING.into())
            .checked()
            .expect("a required spare is checked");
        assert_eq!(checked.model, Some(PathBuf::from(MISSING)));
    }
}
