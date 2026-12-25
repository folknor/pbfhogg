//! Output header fields the caller sets.

use crate::block_builder::HeaderBuilder;
use crate::error::{Error, Result};
use crate::timestamp::parse_rfc3339_utc;

/// What becomes of one field of the output's header.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FieldOverride<T> {
    /// Write what the operation works out for the field.
    #[default]
    Unchanged,
    /// Write this value instead.
    Set(T),
    /// Leave the field out.
    Clear,
}

/// Fields to set in the header of a PBF that an operation writes.
///
/// Each operation works out the header its output should have and documents
/// it. The default changes nothing of that.
#[derive(Clone, Debug, Default)]
pub struct HeaderOverrides {
    /// The writing program. `None` writes what the operation works out, in
    /// general pbfhogg's own name and version. An empty string writes an
    /// empty field.
    pub generator: Option<String>,
    /// The time of the replication state the file is at, in seconds since
    /// the Unix epoch.
    pub replication_timestamp: FieldOverride<i64>,
    /// The sequence number of that state in its feed.
    pub replication_sequence_number: FieldOverride<i64>,
    /// The URL of the feed.
    pub replication_base_url: FieldOverride<String>,
}

#[derive(Clone, Copy)]
enum HeaderOverrideKind {
    Timestamp,
    SequenceNumber,
    BaseUrl,
}

#[derive(Clone, Copy)]
struct HeaderOverrideKey {
    kind: HeaderOverrideKind,
    name: &'static str,
}

impl HeaderOverrideKey {
    const ALL: [Self; 3] = [
        Self {
            kind: HeaderOverrideKind::Timestamp,
            name: "osmosis_replication_timestamp",
        },
        Self {
            kind: HeaderOverrideKind::SequenceNumber,
            name: "osmosis_replication_sequence_number",
        },
        Self {
            kind: HeaderOverrideKind::BaseUrl,
            name: "osmosis_replication_base_url",
        },
    ];

    fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|key| key.name == value)
    }

    fn help_list() -> String {
        Self::ALL
            .into_iter()
            .map(|key| key.name)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// One parsed `--output-header KEY=VALUE` entry.
///
/// Parsing one entry on its own is what lets a front end refuse a malformed
/// value at its argument boundary, before any input is opened; the overrides
/// are then assembled from already-typed entries by
/// [`HeaderOverrides::from_entries`], which cannot fail.
///
/// `None` is an entry with an empty value (`KEY=`): the field is not written.
/// osmium means the same by an empty value (libosmium's PBF writer skips an
/// empty replication field).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(
    clippy::enum_variant_names,
    reason = "each variant is named after its key, and every key so far is a replication one"
)]
pub enum OutputHeaderEntry {
    ReplicationTimestamp(Option<i64>),
    ReplicationSequenceNumber(Option<i64>),
    ReplicationBaseUrl(Option<String>),
}

impl std::str::FromStr for OutputHeaderEntry {
    type Err = Error;

    fn from_str(entry: &str) -> Result<Self> {
        let (key, value) = entry.split_once('=').ok_or_else(|| {
            Error::invalid_argument(format!(
                "invalid output header entry: '{entry}' (expected key=value)"
            ))
        })?;
        let key = HeaderOverrideKey::parse(key).ok_or_else(|| {
            Error::invalid_argument(format!(
                "unknown output header key: '{key}' (supported: {})",
                HeaderOverrideKey::help_list()
            ))
        })?;
        if value.is_empty() {
            return Ok(match key.kind {
                HeaderOverrideKind::Timestamp => Self::ReplicationTimestamp(None),
                HeaderOverrideKind::SequenceNumber => Self::ReplicationSequenceNumber(None),
                HeaderOverrideKind::BaseUrl => Self::ReplicationBaseUrl(None),
            });
        }
        Ok(match key.kind {
            // Integer seconds or RFC 3339, the same two spellings
            // time-filter's cutoff takes.
            HeaderOverrideKind::Timestamp => {
                Self::ReplicationTimestamp(Some(match value.parse::<i64>() {
                    Ok(seconds) => seconds,
                    Err(_) => parse_rfc3339_utc(value).map_err(|_| {
                        Error::invalid_argument(format!(
                            "invalid {}: '{value}' (expected UNIX seconds or \
                             YYYY-MM-DDTHH:MM:SSZ, or nothing to omit the field)",
                            key.name
                        ))
                    })?,
                }))
            }
            HeaderOverrideKind::SequenceNumber => {
                Self::ReplicationSequenceNumber(Some(value.parse::<i64>().map_err(|_| {
                    Error::invalid_argument(format!(
                        "invalid {}: '{value}' (expected an integer, or nothing to \
                         omit the field)",
                        key.name
                    ))
                })?))
            }
            HeaderOverrideKind::BaseUrl => Self::ReplicationBaseUrl(Some(value.to_string())),
        })
    }
}

impl HeaderOverrides {
    /// Parse command line arguments into header overrides.
    ///
    /// `output_headers` entries have the format `key=value`.
    #[doc(hidden)]
    pub fn parse(generator: Option<String>, output_headers: &[String]) -> Result<Self> {
        let entries = output_headers
            .iter()
            .map(|entry| entry.parse::<OutputHeaderEntry>())
            .collect::<Result<Vec<_>>>()?;
        Ok(Self::from_entries(generator, entries))
    }

    /// Assemble overrides from already-parsed entries. A later entry for the
    /// same field replaces an earlier one, a clear included.
    #[doc(hidden)]
    #[must_use]
    pub fn from_entries(
        generator: Option<String>,
        entries: impl IntoIterator<Item = OutputHeaderEntry>,
    ) -> Self {
        fn field<T>(value: Option<T>) -> FieldOverride<T> {
            value.map_or(FieldOverride::Clear, FieldOverride::Set)
        }
        let mut ov = HeaderOverrides {
            generator,
            ..Default::default()
        };
        for entry in entries {
            match entry {
                OutputHeaderEntry::ReplicationTimestamp(ts) => ov.replication_timestamp = field(ts),
                OutputHeaderEntry::ReplicationSequenceNumber(seq) => {
                    ov.replication_sequence_number = field(seq);
                }
                OutputHeaderEntry::ReplicationBaseUrl(url) => {
                    ov.replication_base_url = field(url);
                }
            }
        }
        ov
    }

    /// Return the generated long help for the supported output-header keys.
    #[doc(hidden)]
    #[must_use]
    pub fn output_header_help() -> String {
        format!(
            "Set output header fields (repeatable, format: key=value). Supported keys: {}. \
             The timestamp takes UNIX seconds or YYYY-MM-DDTHH:MM:SSZ. Each key replaces \
             only its own field; an empty value (key=) omits the field.",
            HeaderOverrideKey::help_list()
        )
    }

    /// Apply overrides to a header builder. Called last by
    /// [`output_header::build`] so CLI flags always win.
    pub(crate) fn apply<'a>(&'a self, mut hb: HeaderBuilder<'a>) -> HeaderBuilder<'a> {
        if let Some(program) = &self.generator {
            hb = hb.writing_program(program);
        }
        hb = match self.replication_timestamp {
            FieldOverride::Unchanged => hb,
            FieldOverride::Set(ts) => hb.replication_timestamp(ts),
            FieldOverride::Clear => hb.without_replication_timestamp(),
        };
        hb = match self.replication_sequence_number {
            FieldOverride::Unchanged => hb,
            FieldOverride::Set(seq) => hb.replication_sequence_number(seq),
            FieldOverride::Clear => hb.without_replication_sequence_number(),
        };
        match &self.replication_base_url {
            FieldOverride::Unchanged => hb,
            FieldOverride::Set(url) => hb.replication_base_url(url),
            FieldOverride::Clear => hb.without_replication_base_url(),
        }
    }
}
