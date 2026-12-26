//! `--clean`: which metadata attributes a re-encoding command drops, and what
//! a dropped one becomes. Shared by `cat` and `extract`.

use crate::block_builder::{DenseMetadata, PartialMetadata};

/// Which metadata of the elements it writes an operation cleans. The
/// default cleans none.
///
/// A cleaned value that is there becomes 0, or empty for the user name,
/// which readers commonly take for no value; one that is missing stays
/// missing. Nothing else changes: not the tags, nor whether an element is
/// marked as deleted, nor how many versions of it are written.
///
/// Needs the `subset` or the `transform` feature.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CleanAttrs {
    /// The version of the element.
    pub version: bool,
    /// The changeset the version came from.
    pub changeset: bool,
    /// The time of the version.
    pub timestamp: bool,
    /// The numeric ID of the user who made it.
    pub uid: bool,
    /// The name of that user.
    pub user: bool,
}

impl CleanAttrs {
    /// Whether anything is cleaned.
    pub fn any(&self) -> bool {
        self.version || self.changeset || self.timestamp || self.uid || self.user
    }
}

/// Apply per-attribute cleaning to a dense node's metadata. A cleaned field
/// becomes its zero value; the node's `DenseInfo` column set is kept, so
/// cleaning neither adds nor drops a column.
pub(crate) fn clean_metadata<'a>(
    meta: Option<DenseMetadata<'a>>,
    clean: &CleanAttrs,
) -> Option<DenseMetadata<'a>> {
    if !clean.any() {
        return meta;
    }
    meta.map(
        |DenseMetadata {
             meta: mut m,
             columns,
             mut explicit,
         }| {
            // A versioned slot claims every present column as decoded, zeros
            // included; dropping its version leaves a slot that would read a
            // kept 0, uid 0 or empty user as padding, so the kept columns are
            // marked explicit and the builder writes the node plain where one
            // holds such a value. A cleaned field is the 0 osmium's `--clean`
            // writes, which a versionless slot holds as padding, as it always
            // has: it is never explicit, so cleaning cannot fabricate a claim.
            // `visible` true is not kept as a claim when the version goes (a
            // versionless slot never claims it); false survives either way.
            if clean.version && m.version >= 1 {
                explicit = columns.kept_value_columns([
                    clean.timestamp,
                    clean.changeset,
                    clean.uid,
                    clean.user,
                ]);
            } else if clean.timestamp {
                explicit = explicit.without_timestamp();
            }
            if clean.version {
                m.version = 0;
            }
            if clean.changeset {
                m.changeset = 0;
            }
            if clean.timestamp {
                m.timestamp = 0;
            }
            if clean.uid {
                m.uid = 0;
            }
            if clean.user {
                m.user = "";
            }
            DenseMetadata {
                meta: m,
                columns,
                explicit,
            }
        },
    )
}

/// [`clean_metadata`] for a plain element's partial metadata: a cleaned
/// field the element carries becomes its zero value, as for complete
/// metadata (osmium's `--clean` values); a field it does not carry stays
/// absent, so cleaning never fabricates a field.
pub(crate) fn clean_partial_metadata<'a>(
    meta: Option<PartialMetadata<'a>>,
    clean: &CleanAttrs,
) -> Option<PartialMetadata<'a>> {
    if !clean.any() {
        return meta;
    }
    meta.map(|mut m| {
        if clean.version {
            m.version = m.version.map(|_| 0);
        }
        if clean.changeset {
            m.changeset = m.changeset.map(|_| 0);
        }
        if clean.timestamp {
            m.timestamp = m.timestamp.map(|_| 0);
        }
        if clean.uid {
            m.uid = m.uid.map(|_| 0);
        }
        if clean.user {
            m.user = m.user.map(|_| "");
        }
        m
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{CleanAttrs, clean_metadata};
    use crate::block_builder::{BlockBuilder, Metadata};
    use crate::owned::dense_node_metadata;
    use crate::owned::tests::{info_fields, one_block, with_date_granularity};
    use crate::{Element, PrimitiveBlock};

    /// `--clean version` on a versioned slot whose claim rounds to 0 s leaves
    /// it versionless, so it takes the plain escape too; `--clean timestamp`
    /// writes the cleaned 0 as padding, as it always has.
    #[test]
    fn cleaning_decides_the_escape_from_the_cleaned_slot() {
        let mut src = BlockBuilder::new();
        src.add_node(
            1,
            0,
            0,
            [],
            Some(&Metadata {
                version: 3,
                timestamp: 500,
                changeset: 9,
                uid: 4,
                user: "u",
                visible: true,
            }),
        );
        let block = with_date_granularity(src.take().unwrap().unwrap().to_vec(), 1);
        let Some(Element::DenseNode(dn)) = block.elements().next() else {
            panic!("dense node");
        };
        let clean = |version, timestamp| CleanAttrs {
            version,
            changeset: false,
            timestamp,
            uid: false,
            user: false,
        };
        let write = |c: &CleanAttrs| {
            let meta = clean_metadata(dense_node_metadata(&dn).unwrap(), c);
            let mut bb = BlockBuilder::new();
            bb.add_node_dense(1, 0, 0, [], meta.as_ref());
            one_block(&mut bb)
        };
        let out = write(&clean(true, false));
        let Some(Element::Node(n)) = out.elements().next() else {
            panic!("the cleaned versionless node is written plain");
        };
        assert_eq!(
            info_fields(&n.info()),
            (None, Some(0), Some(9), Some(4), Some("u".to_owned()), None)
        );
        let out = write(&clean(false, true));
        let Some(Element::DenseNode(d)) = out.elements().next() else {
            panic!("a versioned node with a cleaned timestamp stays dense");
        };
        assert_eq!(
            d.info()
                .unwrap()
                .claimed_milli_timestamp()
                .unwrap()
                .unwrap(),
            0
        );
    }

    /// A versioned slot claims its present zeros (the epoch, changeset 0,
    /// uid 0, an empty user); `--clean version` leaves it versionless, where
    /// a dense slot would read them as padding, so a node holding one is
    /// written plain with every kept claim explicit. A cleaned field is the
    /// padding 0 osmium writes and is not claimed, so cleaning a timestamp
    /// never fabricates an epoch; a slot with no kept zero stays dense.
    #[test]
    fn clean_version_keeps_the_zero_claims_of_a_versioned_slot() {
        let mut src = BlockBuilder::new();
        for (id, timestamp, changeset, uid, user) in
            [(1, 0, 0, 0, ""), (2, 1_700_000_000, 9, 4, "u")]
        {
            src.add_node(
                id,
                0,
                0,
                [],
                Some(&Metadata {
                    version: 3,
                    timestamp,
                    changeset,
                    uid,
                    user,
                    visible: true,
                }),
            );
        }
        let block = one_block(&mut src);
        let mut elements = block.elements();
        let (Some(Element::DenseNode(zero)), Some(Element::DenseNode(set))) =
            (elements.next(), elements.next())
        else {
            panic!("dense nodes");
        };
        let clean = |version, timestamp, changeset, uid, user| CleanAttrs {
            version,
            changeset,
            timestamp,
            uid,
            user,
        };
        let write = |dn: &crate::DenseNode<'_>, c: &CleanAttrs| {
            let meta = clean_metadata(dense_node_metadata(dn).unwrap(), c);
            let mut bb = BlockBuilder::new();
            bb.add_node_dense(dn.id(), 0, 0, [], meta.as_ref());
            one_block(&mut bb)
        };
        let plain = |out: &PrimitiveBlock| {
            let Some(Element::Node(n)) = out.elements().next() else {
                panic!("written plain");
            };
            info_fields(&n.info())
        };
        assert_eq!(
            plain(&write(&zero, &clean(true, false, false, false, false))),
            (None, Some(0), Some(0), Some(0), Some(String::new()), None),
            "every kept zero stays claimed"
        );
        assert_eq!(
            plain(&write(&zero, &clean(true, false, false, true, false))),
            (None, Some(0), Some(0), None, Some(String::new()), None),
            "the cleaned uid is padding, the kept fields are claims"
        );
        assert_eq!(
            plain(&write(&zero, &clean(true, true, false, false, false))),
            (None, None, Some(0), Some(0), Some(String::new()), None),
            "a cleaned timestamp is not turned into an epoch claim"
        );
        let out = write(&zero, &clean(true, true, true, true, true));
        let Some(Element::DenseNode(d)) = out.elements().next() else {
            panic!("an all-cleaned node keeps nothing to claim and stays dense");
        };
        assert!(d.info().unwrap().claimed_milli_timestamp().is_none());
        let out = write(&set, &clean(true, false, false, false, false));
        let Some(Element::DenseNode(d)) = out.elements().next() else {
            panic!("a node with no kept zero stays dense");
        };
        assert_eq!(d.info().unwrap().claimed_version(), None);
        assert_eq!(
            d.info()
                .unwrap()
                .claimed_milli_timestamp()
                .map(|t| t.unwrap()),
            Some(1_700_000_000_000)
        );
    }
}
