//! What names one OSM object: its kind and its ID.

use std::fmt;
use std::str::FromStr;

use crate::{ElementKind, Error};

/// The kind and ID of an element, which together name one OSM object.
///
/// The IDs of nodes, ways and relations are separate: node 7 and way 7 are
/// two objects. Every `i64` is an ID, and its sign counts: -7 and 7 are two
/// objects too.
///
/// The text form is the first letter of the kind and the number. The full
/// name of the kind and a slash parse as well:
///
/// ```rust
/// use pbfhogg::{ElementId, ElementKind};
///
/// let id: ElementId = "w123".parse()?;
/// assert_eq!(id, "way/123".parse()?);
/// assert_eq!(id, ElementId { kind: ElementKind::Way, id: 123 });
/// assert_eq!(id.to_string(), "w123");
/// # Ok::<(), pbfhogg::Error>(())
/// ```
///
/// Any other text, a bare number included, is an
/// [`InvalidArgument`](crate::ErrorKind::InvalidArgument).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ElementId {
    /// Whether it is a node, a way or a relation.
    pub kind: ElementKind,
    /// The number of the object among those of its kind.
    pub id: i64,
}

impl fmt::Display for ElementId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.kind.type_char(), self.id)
    }
}

impl FromStr for ElementId {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        const PREFIXES: [(&str, ElementKind); 6] = [
            ("node/", ElementKind::Node),
            ("way/", ElementKind::Way),
            ("relation/", ElementKind::Relation),
            ("n", ElementKind::Node),
            ("w", ElementKind::Way),
            ("r", ElementKind::Relation),
        ];
        let (kind, number) = PREFIXES
            .into_iter()
            .find_map(|(prefix, kind)| Some((kind, text.strip_prefix(prefix)?)))
            .ok_or_else(|| {
                Error::invalid_argument(format!(
                    "invalid element spec '{text}': expected n<id>, w<id>, r<id>, \
                     node/<id>, way/<id>, or relation/<id>"
                ))
            })?;
        let id = number.parse().map_err(|_| {
            Error::invalid_argument(format!(
                "invalid ID in '{text}': '{number}' is not an integer"
            ))
        })?;
        Ok(Self { kind, id })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn short_and_named_forms_parse_and_print_short() {
        for (text, kind, id, short) in [
            ("n123", ElementKind::Node, 123, "n123"),
            ("node/123", ElementKind::Node, 123, "n123"),
            ("w456", ElementKind::Way, 456, "w456"),
            ("way/456", ElementKind::Way, 456, "w456"),
            ("r789", ElementKind::Relation, 789, "r789"),
            ("relation/-7", ElementKind::Relation, -7, "r-7"),
            (
                "n-9223372036854775808",
                ElementKind::Node,
                i64::MIN,
                "n-9223372036854775808",
            ),
        ] {
            let parsed: ElementId = text.parse().unwrap();
            assert_eq!(parsed, ElementId { kind, id });
            assert_eq!(parsed.to_string(), short);
        }
    }

    #[test]
    fn other_text_is_refused() {
        for (text, why) in [
            ("", "expected n<id>"),
            ("7", "expected n<id>"),
            ("x7", "expected n<id>"),
            ("n", "is not an integer"),
            ("n/7", "is not an integer"),
            ("w9223372036854775808", "is not an integer"),
        ] {
            crate::test_support::assert_err_kind!(
                text.parse::<ElementId>(),
                crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains(why),
            );
        }
    }
}
