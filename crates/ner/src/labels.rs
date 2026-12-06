//! Model labels: the `id2label` list and BIO label parts.

use crate::Error;

/// Parses a Hugging Face `config.json` `id2label` object into an indexed list.
pub(crate) fn parse_id2label(raw: &str) -> Result<Vec<String>, Error> {
    #[derive(serde::Deserialize)]
    struct Config {
        id2label: std::collections::BTreeMap<usize, String>,
    }

    let cfg: Config = serde_json::from_str(raw).map_err(|e| Error::Load(format!("config.json parse: {e}")))?;
    let mut labels = Vec::with_capacity(cfg.id2label.len());
    for (expected, (idx, label)) in cfg.id2label.into_iter().enumerate() {
        if idx != expected {
            return Err(Error::Load(format!("id2label index {idx} out of range")));
        }
        labels.push(label);
    }
    Ok(labels)
}

/// Splits a BIO label into its core and a begin flag; `"O"` yields `None`.
#[must_use]
pub fn split_bio(label: &str) -> Option<(&str, bool)> {
    if let Some(core) = label.strip_prefix("B-") {
        Some((core, true))
    } else {
        label.strip_prefix("I-").map(|core| (core, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_bio_reads_prefix_and_core() {
        assert_eq!(split_bio("B-PER"), Some(("PER", true)));
        assert_eq!(split_bio("I-GPE"), Some(("GPE", false)));
        assert_eq!(split_bio("O"), None);
    }

    #[test]
    fn parse_id2label_builds_indexed_list() {
        let raw = r#"{"id2label": {"0": "O", "1": "B-PER", "2": "I-PER"}}"#;
        assert_eq!(
            parse_id2label(raw).expect("valid id2label"),
            vec!["O", "B-PER", "I-PER"]
        );
    }

    #[test]
    fn parse_id2label_rejects_missing_field() {
        assert!(parse_id2label("{}").is_err());
    }

    #[test]
    fn parse_id2label_rejects_out_of_range_index() {
        assert!(parse_id2label(r#"{"id2label": {"0": "O", "5": "B-PER"}}"#).is_err());
    }
}
