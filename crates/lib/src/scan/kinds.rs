//! Which kinds of element a block holds, read from the tags of its group
//! fields and nothing else.
//!
//! The rule is the crate's `ElementKindSet` one: a plain node, a dense message
//! with at least one ID, a way, a relation. Anything else (an empty group,
//! changeset groups, unknown fields, a mistyped tag) adds nothing.

use crate::ElementKind;
use crate::element_kind::ElementKindSet;
use crate::error::Result;
use crate::read::wire::{Cursor, WIRE_LEN, WireDenseNodes};

/// The kinds a decompressed `PrimitiveBlock` holds. The elements are framed,
/// not decoded, so one that no decoder would take passes: this holds a blob
/// to its kind claim for a pass that has no other use for it.
pub(crate) fn scan_kinds(decompressed: &[u8]) -> Result<ElementKindSet> {
    let mut kinds = ElementKindSet::default();
    let mut block = Cursor::new(decompressed);
    while let Some((field, wire_type)) = block.read_tag()? {
        if (field, wire_type) != (2, WIRE_LEN) {
            block.skip_field(wire_type)?;
            continue;
        }
        let mut group = Cursor::new(block.read_len_delimited()?);
        while let Some((field, wire_type)) = group.read_tag()? {
            skip_recording_kind(&mut group, field, wire_type, &mut kinds)?;
        }
    }
    Ok(kinds)
}

/// Skip one group field, recording the kind it holds. Reads the dense message
/// only to see whether it carries an ID.
pub(crate) fn skip_recording_kind(
    group: &mut Cursor<'_>,
    field: u32,
    wire_type: u32,
    kinds: &mut ElementKindSet,
) -> Result<()> {
    if wire_type != WIRE_LEN {
        group.skip_field(wire_type)?;
        return Ok(());
    }
    let kind = match field {
        1 => ElementKind::Node,
        2 => {
            if !WireDenseNodes::parse(group.read_len_delimited()?)?
                .id_data
                .is_empty()
            {
                kinds.add(ElementKind::Node);
            }
            return Ok(());
        }
        3 => ElementKind::Way,
        4 => ElementKind::Relation,
        _ => {
            group.skip_field(wire_type)?;
            return Ok(());
        }
    };
    kinds.add(kind);
    group.skip_field(wire_type)?;
    Ok(())
}
