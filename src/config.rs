//! Stateless in-memory release and index specifications.
//!
//! `eucli-release` holds no persistent configuration file or target registry:
//! callers supply the release repository, optional index repository and index
//! layout rules explicitly on every invocation.

use serde::{Deserialize, Serialize};

use crate::common::normalize_relative_path;
use crate::error::{EucliReleaseError, Result};

/// Index update strategy passed explicitly per invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IndexMode {
    /// Update one item inside an array of a single JSON file (`index_file`),
    /// optionally maintaining a nested version-history array (`history_field`).
    AggregateArray,
    /// Append version records into a nested `versions_field` array on an item
    /// inside an array of a single JSON file (`index_file`), keyed by `id_field`
    /// plus optional `scope_fields` (e.g. `kind=tool`).
    AggregateHistory,
    /// Write/delete one JSON file per item (`index_file_template`).
    PerItemFile,
    /// GitHub Release only; no index repository update.
    #[default]
    None,
}

/// Complete, stateless specification for a single publish/unpublish/inspect call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetConfig {
    pub release_owner: String,
    pub release_repo: String,
    pub tag_template: String,
    pub index_owner: Option<String>,
    pub index_repo: Option<String>,
    pub index_branch: String,
    pub index_mode: IndexMode,
    pub index_file: Option<String>,
    pub array_field: String,
    pub id_field: String,
    pub scope_fields: Vec<(String, String)>,
    pub versions_field: String,
    pub history_field: Option<String>,
    pub version_field: Option<String>,
    pub sort_by: Option<String>,
    pub timestamp_field: Option<String>,
    pub require_existing_index: bool,
    pub index_file_template: Option<String>,
}

impl Default for TargetConfig {
    fn default() -> Self {
        Self {
            release_owner: String::new(),
            release_repo: String::new(),
            tag_template: "v{id}-{version}".to_string(),
            index_owner: None,
            index_repo: None,
            index_branch: "main".to_string(),
            index_mode: IndexMode::None,
            index_file: None,
            array_field: "items".to_string(),
            id_field: "id".to_string(),
            scope_fields: Vec::new(),
            versions_field: "versions".to_string(),
            history_field: None,
            version_field: Some("version".to_string()),
            sort_by: None,
            timestamp_field: None,
            require_existing_index: false,
            index_file_template: None,
        }
    }
}

impl TargetConfig {
    /// Owner of the index repository (falls back to the release owner).
    pub fn effective_index_owner(&self) -> &str {
        self.index_owner.as_deref().unwrap_or(&self.release_owner)
    }

    /// Repository of the index (falls back to the release repository).
    pub fn effective_index_repo(&self) -> &str {
        self.index_repo.as_deref().unwrap_or(&self.release_repo)
    }

    /// Validates a specification used by `publish`.
    pub fn validate_for_publish(&self) -> Result<()> {
        for (field, value) in [
            ("release_owner", self.release_owner.as_str()),
            ("release_repo", self.release_repo.as_str()),
            ("tag_template", self.tag_template.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(validation_error(format!(
                    "field `{field}` must not be empty"
                )));
            }
        }
        if self.index_mode != IndexMode::None {
            self.validate_index_fields()?;
        }
        Ok(())
    }

    /// Validates a specification used by `unpublish` or `index show`.
    pub fn validate_for_index(&self) -> Result<()> {
        if self.index_mode == IndexMode::None {
            return Err(validation_error(
                "index operation requires --index-mode (aggregate-array, aggregate-history, or per-item-file)",
            ));
        }
        self.validate_index_fields()
    }

    fn validate_index_fields(&self) -> Result<()> {
        if self.effective_index_owner().trim().is_empty()
            || self.effective_index_repo().trim().is_empty()
        {
            return Err(validation_error(
                "index repository must be specified via --index-repo <owner/repo>",
            ));
        }
        if self.index_branch.trim().is_empty() {
            return Err(validation_error("field `index_branch` must not be empty"));
        }
        for (key, value) in &self.scope_fields {
            if key.trim().is_empty() || value.trim().is_empty() {
                return Err(validation_error(
                    "scope fields must be non-empty `key=value` pairs",
                ));
            }
        }
        if let Some(field) = self.history_field.as_deref() {
            if field.trim().is_empty() {
                return Err(validation_error("field `history_field` must not be empty"));
            }
        }
        match self.index_mode {
            IndexMode::AggregateArray => self.validate_aggregate_fields(),
            IndexMode::AggregateHistory => {
                self.validate_aggregate_fields()?;
                if self.versions_field.trim().is_empty() {
                    return Err(validation_error("field `versions_field` must not be empty"));
                }
                Ok(())
            }
            IndexMode::PerItemFile => self.validate_per_item_fields(),
            IndexMode::None => Ok(()),
        }
    }

    fn validate_aggregate_fields(&self) -> Result<()> {
        let index_file = self.index_file.as_deref().ok_or_else(|| {
            validation_error("`--index-file` is required for aggregate index modes")
        })?;
        normalize_relative_path(index_file, "index_file")?;
        for (field, value) in [
            ("array_field", self.array_field.as_str()),
            ("id_field", self.id_field.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(validation_error(format!(
                    "field `{field}` must not be empty"
                )));
            }
        }
        Ok(())
    }

    fn validate_per_item_fields(&self) -> Result<()> {
        let template = self.index_file_template.as_deref().ok_or_else(|| {
            validation_error("`--index-file-template` is required for per-item-file mode")
        })?;
        if template.trim().is_empty() {
            return Err(validation_error(
                "field `index_file_template` must not be empty",
            ));
        }
        if !template.contains("{id}") {
            return Err(validation_error(
                "field `index_file_template` must contain `{id}`",
            ));
        }
        Ok(())
    }
}

fn validation_error(message: impl Into<String>) -> EucliReleaseError {
    EucliReleaseError::Validation(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_mode_serializes_kebab_case_and_defaults_to_none() {
        assert_eq!(
            serde_json::to_string(&IndexMode::AggregateArray).unwrap(),
            "\"aggregate-array\""
        );
        assert_eq!(
            serde_json::to_string(&IndexMode::AggregateHistory).unwrap(),
            "\"aggregate-history\""
        );
        assert_eq!(
            serde_json::to_string(&IndexMode::PerItemFile).unwrap(),
            "\"per-item-file\""
        );
        assert_eq!(serde_json::to_string(&IndexMode::None).unwrap(), "\"none\"");
        assert_eq!(IndexMode::default(), IndexMode::None);
    }

    #[test]
    fn validates_publish_and_index_specs() {
        let release_only = TargetConfig {
            release_owner: "acme".into(),
            release_repo: "app".into(),
            ..TargetConfig::default()
        };
        assert!(release_only.validate_for_publish().is_ok());
        assert!(release_only.validate_for_index().is_err());

        let aggregate = TargetConfig {
            release_owner: "acme".into(),
            release_repo: "app".into(),
            index_owner: Some("acme".into()),
            index_repo: Some("index".into()),
            index_mode: IndexMode::AggregateArray,
            index_file: Some("catalog.json".into()),
            array_field: "apps".into(),
            history_field: Some("versions".into()),
            ..TargetConfig::default()
        };
        assert!(aggregate.validate_for_publish().is_ok());
        assert!(aggregate.validate_for_index().is_ok());

        let history = TargetConfig {
            release_owner: "acme".into(),
            release_repo: "tools".into(),
            index_owner: Some("acme".into()),
            index_repo: Some("series-index".into()),
            index_mode: IndexMode::AggregateHistory,
            index_file: Some("release-catalog/index.json".into()),
            array_field: "artifacts".into(),
            scope_fields: vec![("kind".into(), "tool".into())],
            versions_field: "versions".into(),
            ..TargetConfig::default()
        };
        assert!(history.validate_for_publish().is_ok());
        assert!(history.validate_for_index().is_ok());
    }

    #[test]
    fn rejects_missing_required_index_fields() {
        let missing_file = TargetConfig {
            release_owner: "acme".into(),
            release_repo: "app".into(),
            index_owner: Some("acme".into()),
            index_repo: Some("index".into()),
            index_mode: IndexMode::AggregateHistory,
            index_file: None,
            ..TargetConfig::default()
        };
        assert!(missing_file
            .validate_for_publish()
            .unwrap_err()
            .to_string()
            .contains("--index-file"));

        let missing_template = TargetConfig {
            release_owner: "acme".into(),
            release_repo: "app".into(),
            index_owner: Some("acme".into()),
            index_repo: Some("index".into()),
            index_mode: IndexMode::PerItemFile,
            index_file_template: Some("manifests/latest.json".into()),
            ..TargetConfig::default()
        };
        assert!(missing_template
            .validate_for_publish()
            .unwrap_err()
            .to_string()
            .contains("{id}"));
    }
}
