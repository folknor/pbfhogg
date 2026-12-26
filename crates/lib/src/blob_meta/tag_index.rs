//! Per-blob tag key index: lightweight scanning and serialization.
//!
//! Stored in BlobHeader field 4 as a variable-length binary blob.
//! Used by the pipeline to skip decompression of blobs that provably
//! lack required tag keys (e.g. a blob with no `highway` key can be
//! skipped when filtering for `highway=primary`).
//!
//! The scanner that derives a key set from a block lives in `scan.rs`, shared
//! with the ID scanner so both agree on what a malformed block is.

/// Tag key index version.
pub(crate) const TAG_INDEX_VERSION: u8 = 0x01;

/// Largest key count the wire format can represent (`key_count` is u16 LE).
const TAG_INDEX_MAX_KEYS: usize = u16::MAX as usize;

/// Largest single key length the wire format can represent (`key_len` is u16 LE).
const TAG_INDEX_MAX_KEY_LEN: usize = u16::MAX as usize;

/// Encode a key set, given in strictly ascending byte order, into the tag
/// index wire format.
///
/// Format: version (u8) + key_count (u16 LE) + repeated [key_len (u16 LE) +
/// key bytes], keys strictly ascending and nothing after the last one. That
/// is the one encoding [`TagIndex::deserialize`] accepts: lookups
/// binary-search the key list, so a list in any other order would make a
/// present key look absent.
///
/// Returns `None` when the keys are not strictly ascending (a caller bug;
/// emitting nothing keeps the output correct, where emitting the list as
/// given would be unreadable at best), and when the key set cannot be
/// represented faithfully - more
/// than [`TAG_INDEX_MAX_KEYS`] keys, or any key longer than
/// [`TAG_INDEX_MAX_KEY_LEN`] bytes. Both bounds used to be silent `as u16`
/// truncations at the producer, which is the worst possible failure mode for
/// this structure: a wrapped `key_len` desynchronizes `deserialize` (garbage
/// keys from that point on), and a wrapped `key_count` yields a *shorter* key
/// set that still parses cleanly, so `tags_filter` skips blobs whose keys were
/// dropped and reports a cheerful "N blobs skipped by tag index" while
/// silently omitting matches. The tag index is a pure optimization - a blob
/// with no tagdata is decoded rather than skipped - so emitting nothing is
/// always correct where emitting a lie is not.
///
/// This is the single encoder. `BlockBuilder::encode_block` builds its tagdata
/// straight from string-table indices without materializing a [`TagIndex`],
/// and routes through here rather than carrying its own copy of the format.
pub(crate) fn encode_tag_index<'a, I>(keys: I) -> Option<Vec<u8>>
where
    I: ExactSizeIterator<Item = &'a [u8]>,
{
    let count = keys.len();
    if count > TAG_INDEX_MAX_KEYS {
        return None;
    }
    let mut buf = Vec::with_capacity(3 + count * 2);
    buf.push(TAG_INDEX_VERSION);
    #[allow(clippy::cast_possible_truncation)]
    buf.extend_from_slice(&(count as u16).to_le_bytes());
    let mut written = 0_usize;
    let mut prev: Option<&[u8]> = None;
    for key in keys {
        if key.len() > TAG_INDEX_MAX_KEY_LEN || prev.is_some_and(|p| p >= key) {
            return None;
        }
        prev = Some(key);
        #[allow(clippy::cast_possible_truncation)]
        buf.extend_from_slice(&(key.len() as u16).to_le_bytes());
        buf.extend_from_slice(key);
        written += 1;
    }
    // A mismatch here would write a count that does not describe the payload.
    // `ExactSizeIterator` promises this cannot happen; refuse to emit rather
    // than trust an unsound implementation.
    if written != count {
        return None;
    }
    Some(buf)
}

/// Per-blob tag key index: the set of unique tag keys present in a blob.
#[derive(Debug, Clone)]
pub(crate) struct TagIndex {
    /// Sorted unique tag key byte strings.
    keys: Vec<Box<[u8]>>,
}

impl TagIndex {
    /// Serialize to the tag index wire format.
    ///
    /// Returns `None` when the key set exceeds what the format can represent -
    /// see [`encode_tag_index`] for why emitting nothing beats emitting a
    /// truncated index.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn serialize(&self) -> Option<Vec<u8>> {
        encode_tag_index(self.keys.iter().map(std::convert::AsRef::as_ref))
    }

    /// Deserialize from tag index bytes (BlobHeader field 4).
    ///
    /// Accepts only the encoding [`encode_tag_index`] writes: keys strictly
    /// ascending, and the last key ending exactly at the end of `data`.
    /// Returns `None` for anything else - an unrecognized version, a
    /// truncated or over-long record list, a key not greater than the one
    /// before it - which every reader treats as no tagdata and decodes the
    /// blob. `has_any_key` and `has_any_prefix` binary-search the list, so an
    /// out-of-order list naming the right keys used to make a present key
    /// look absent and `tags-filter` skip a blob holding matches; a count
    /// short of the records present (an old unchecked `as u16` writer's
    /// wrap) parsed as a smaller set with the same effect.
    pub fn deserialize(data: &[u8]) -> Option<Self> {
        if data.len() < 3 {
            return None;
        }
        if data[0] != TAG_INDEX_VERSION {
            return None;
        }
        let key_count = u16::from_le_bytes(super::le_at(data, 1)?) as usize;
        // Every record holds at least its two-byte length, so this also
        // bounds the allocation below by the bytes actually present.
        if key_count > (data.len() - 3) / 2 {
            return None;
        }
        let mut pos = 3;
        let mut keys: Vec<Box<[u8]>> = Vec::with_capacity(key_count);
        for _ in 0..key_count {
            if pos + 2 > data.len() {
                return None;
            }
            let key_len = u16::from_le_bytes(super::le_at(data, pos)?) as usize;
            pos += 2;
            if pos + key_len > data.len() {
                return None;
            }
            let key = &data[pos..pos + key_len];
            if keys.last().is_some_and(|prev| &**prev >= key) {
                return None;
            }
            keys.push(key.into());
            pos += key_len;
        }
        if pos != data.len() {
            return None;
        }
        Some(TagIndex { keys })
    }

    /// Build from the tag keys a block carries, in any order and with
    /// repeats (distinct string table slots can name equal strings). The
    /// index holds each key once, ascending. The scanner in `scan.rs` is the
    /// only producer.
    pub(super) fn from_keys(mut keys: Vec<Box<[u8]>>) -> Self {
        keys.sort_unstable();
        keys.dedup();
        TagIndex { keys }
    }

    /// Returns `true` if the tag index has no keys (blob contains no tagged elements).
    pub fn keys_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The sorted, deduplicated key set.
    ///
    /// Exposed for `check --index`, which diffs a stored tag index against the
    /// one it scans out of the blob itself and therefore needs the key set as
    /// a set rather than as a membership predicate.
    pub(crate) fn keys(&self) -> &[Box<[u8]>] {
        &self.keys
    }

    /// Returns `true` if any of the given keys is present in this tag index.
    pub fn has_any_key(&self, required: &[Box<[u8]>]) -> bool {
        required
            .iter()
            .any(|rk| self.keys.binary_search(rk).is_ok())
    }

    /// Returns `true` if any key in this tag index starts with any of the given prefixes.
    pub fn has_any_prefix(&self, prefixes: &[Box<[u8]>]) -> bool {
        prefixes.iter().any(|prefix| {
            let idx = self.keys.partition_point(|k| k.as_ref() < prefix.as_ref());
            idx < self.keys.len() && self.keys[idx].starts_with(prefix)
        })
    }

    /// Returns `true` if any key in this tag index contains any of the given
    /// byte substrings. A linear scan of the key set; for UTF-8 keys and
    /// substrings this agrees with `str::contains`.
    pub fn has_any_substring(&self, substrings: &[Box<[u8]>]) -> bool {
        substrings.iter().any(|sub| {
            self.keys
                .iter()
                .any(|k| sub.is_empty() || k.windows(sub.len()).any(|w| w == sub.as_ref()))
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::blob_meta::{BlobFilter, scan_block_tags};

    #[test]
    fn tag_index_roundtrip_empty() {
        let ti = TagIndex { keys: Vec::new() };
        let bytes = ti.serialize().expect("empty key set is encodable");
        let recovered = TagIndex::deserialize(&bytes).expect("should deserialize");
        assert!(recovered.keys.is_empty());
    }

    #[test]
    fn tag_index_roundtrip_single_key() {
        let ti = TagIndex {
            keys: vec![b"highway"[..].into()],
        };
        let bytes = ti.serialize().expect("one short key is encodable");
        let recovered = TagIndex::deserialize(&bytes).expect("should deserialize");
        assert_eq!(recovered.keys.len(), 1);
        assert_eq!(&*recovered.keys[0], b"highway");
    }

    #[test]
    fn tag_index_roundtrip_many_keys() {
        let ti = TagIndex {
            keys: vec![
                b"addr:city"[..].into(),
                b"amenity"[..].into(),
                b"highway"[..].into(),
                b"name"[..].into(),
            ],
        };
        let bytes = ti.serialize().expect("four short keys are encodable");
        let recovered = TagIndex::deserialize(&bytes).expect("should deserialize");
        assert_eq!(recovered.keys.len(), 4);
        assert_eq!(&*recovered.keys[0], b"addr:city");
        assert_eq!(&*recovered.keys[1], b"amenity");
        assert_eq!(&*recovered.keys[2], b"highway");
        assert_eq!(&*recovered.keys[3], b"name");
    }

    #[test]
    fn tag_index_deserialize_rejects_bad_version() {
        let mut bytes = TagIndex { keys: Vec::new() }
            .serialize()
            .expect("empty key set is encodable");
        bytes[0] = 0xFF;
        assert!(TagIndex::deserialize(&bytes).is_none());
    }

    #[test]
    fn tag_index_deserialize_rejects_truncated() {
        assert!(TagIndex::deserialize(&[0x01]).is_none());
        assert!(TagIndex::deserialize(&[]).is_none());
    }

    /// Wire bytes for `keys` exactly as listed, count first, then `trailing`.
    fn raw_index(count: u16, keys: &[&[u8]], trailing: &[u8]) -> Vec<u8> {
        let mut out = vec![TAG_INDEX_VERSION];
        out.extend_from_slice(&count.to_le_bytes());
        for key in keys {
            out.extend_from_slice(&u16::try_from(key.len()).unwrap().to_le_bytes());
            out.extend_from_slice(key);
        }
        out.extend_from_slice(trailing);
        out
    }

    #[test]
    fn deserialize_accepts_only_the_canonical_encoding() {
        // The canonical list, and its edges: the bare three-byte empty index
        // and an explicit empty key, which sorts first.
        let canonical = raw_index(2, &[b"amenity", b"highway"], &[]);
        let ti = TagIndex::deserialize(&canonical).expect("canonical encoding");
        assert!(ti.has_any_key(&[b"highway"[..].into()]));
        assert!(TagIndex::deserialize(&raw_index(0, &[], &[])).is_some());
        let with_empty = raw_index(2, &[b"", b"name"], &[]);
        assert_eq!(
            TagIndex::deserialize(&with_empty)
                .expect("an empty key is a key")
                .keys()
                .len(),
            2
        );

        // The right set out of order: a binary search for `highway` over
        // [highway, amenity] probes `amenity`, goes right and misses.
        assert!(TagIndex::deserialize(&raw_index(2, &[b"highway", b"amenity"], &[])).is_none());
        // A repeated key: one set, two encodings.
        assert!(
            TagIndex::deserialize(&raw_index(3, &[b"amenity", b"amenity", b"highway"], &[]))
                .is_none()
        );
        // Bytes after the last record, and a count short of the records
        // present (an `as u16` count wrap): both used to parse as a smaller
        // set, skipping blobs holding the uncounted keys.
        assert!(TagIndex::deserialize(&raw_index(2, &[b"amenity", b"highway"], &[0])).is_none());
        assert!(TagIndex::deserialize(&raw_index(1, &[b"amenity", b"highway"], &[])).is_none());
        // A count the bytes cannot hold is refused before allocating for it.
        assert!(TagIndex::deserialize(&raw_index(u16::MAX, &[b"a"], &[])).is_none());
    }

    #[test]
    fn encode_refuses_keys_out_of_order_or_repeated() {
        let ascending: [&[u8]; 2] = [b"amenity", b"highway"];
        assert!(encode_tag_index(ascending.into_iter()).is_some());
        let descending: [&[u8]; 2] = [b"highway", b"amenity"];
        assert!(encode_tag_index(descending.into_iter()).is_none());
        let repeated: [&[u8]; 2] = [b"amenity", b"amenity"];
        assert!(encode_tag_index(repeated.into_iter()).is_none());
    }

    #[test]
    fn from_keys_orders_and_deduplicates() {
        let ti = TagIndex::from_keys(vec![
            b"name"[..].into(),
            b"amenity"[..].into(),
            b"name"[..].into(),
            b""[..].into(),
        ]);
        let keys: Vec<&[u8]> = ti.keys().iter().map(AsRef::as_ref).collect();
        assert_eq!(keys, [b"".as_slice(), b"amenity", b"name"]);
        let bytes = ti.serialize().expect("encodable");
        assert_eq!(TagIndex::deserialize(&bytes).unwrap().keys(), ti.keys());
    }

    // --- Encoder bounds -------------------------------------------------

    #[test]
    fn encode_refuses_a_key_longer_than_the_length_field() {
        // 65536 bytes wraps `key_len as u16` to 0, after which `deserialize`
        // reads the key's own bytes as the next key_len and yields garbage.
        let huge = vec![b'k'; TAG_INDEX_MAX_KEY_LEN + 1];
        assert!(
            encode_tag_index(std::iter::once(huge.as_slice())).is_none(),
            "a key the length field cannot express must produce no index"
        );

        // Passing counterpart at the exact boundary: one byte shorter is
        // representable and must still encode and round-trip, so this is not
        // satisfied by a refuse-everything regression.
        let at_limit = vec![b'k'; TAG_INDEX_MAX_KEY_LEN];
        let bytes = encode_tag_index(std::iter::once(at_limit.as_slice()))
            .expect("a key of exactly the maximum length is representable");
        let recovered = TagIndex::deserialize(&bytes).expect("should deserialize");
        assert_eq!(recovered.keys.len(), 1);
        assert_eq!(recovered.keys[0].len(), TAG_INDEX_MAX_KEY_LEN);
    }

    #[test]
    fn encode_refuses_more_keys_than_the_count_field() {
        // 65536 keys wraps `key_count as u16` to 0. That is the dangerous
        // half: the result still parses, as an index with no keys, so
        // `tags_filter` skips the blob entirely and drops every match in it.
        // Sorted by bytes, not by number: the encoder takes keys ascending.
        let mut keys: Vec<Vec<u8>> = (0..=TAG_INDEX_MAX_KEYS)
            .map(|i| i.to_string().into_bytes())
            .collect();
        keys.sort_unstable();
        assert!(
            encode_tag_index(keys.iter().map(std::vec::Vec::as_slice)).is_none(),
            "a key count the count field cannot express must produce no index"
        );

        let at_limit = &keys[..TAG_INDEX_MAX_KEYS];
        let bytes = encode_tag_index(at_limit.iter().map(std::vec::Vec::as_slice))
            .expect("exactly the maximum key count is representable");
        let recovered = TagIndex::deserialize(&bytes).expect("should deserialize");
        assert_eq!(recovered.keys.len(), TAG_INDEX_MAX_KEYS);
    }

    // --- Mixed-kind groups ----------------------------------------------

    #[test]
    fn a_group_mixing_element_kinds_yields_no_tag_index() {
        // PrimitiveBlock: StringTable ["", "highway", "boundary"], one group
        // holding a Way (field 3) with key 1 and a Relation (field 4) with
        // key 2. `scan_group_tag_keys` stops after the ways, so the index
        // would claim {"highway"} and `tags_filter -e boundary=...` would skip
        // the blob and lose the relation.
        let mut st = Vec::new();
        for s in [
            b"".as_slice(),
            b"highway".as_slice(),
            b"boundary".as_slice(),
        ] {
            st.push(0x0A);
            st.push(u8::try_from(s.len()).unwrap());
            st.extend_from_slice(s);
        }
        // Way message: field 1 (id) 1, field 2 (keys) packed [1].
        let way = [0x08u8, 0x01, 0x12, 0x01, 0x01];
        // Relation message: field 1 (id) 1, field 2 (keys) packed [2].
        let rel = [0x08u8, 0x01, 0x12, 0x01, 0x02];
        let mut group = Vec::new();
        group.push(0x1A); // field 3, LEN
        group.push(u8::try_from(way.len()).unwrap());
        group.extend_from_slice(&way);
        group.push(0x22); // field 4, LEN
        group.push(u8::try_from(rel.len()).unwrap());
        group.extend_from_slice(&rel);

        let mut block = Vec::new();
        block.push(0x0A); // PrimitiveBlock field 1, StringTable
        block.push(u8::try_from(st.len()).unwrap());
        block.extend_from_slice(&st);
        block.push(0x12); // PrimitiveBlock field 2, PrimitiveGroup
        block.push(u8::try_from(group.len()).unwrap());
        block.extend_from_slice(&group);

        assert!(
            scan_block_tags(&block).is_none(),
            "a group whose off-kind elements' keys the scanner cannot see must \
             produce no tag index; an incomplete index makes tags-filter skip \
             blobs that do contain matches"
        );

        // Passing counterpart: the same block with the relation removed is a
        // clean single-kind group and must still produce {"highway"}.
        let mut clean_group = Vec::new();
        clean_group.push(0x1A);
        clean_group.push(u8::try_from(way.len()).unwrap());
        clean_group.extend_from_slice(&way);
        let mut clean_block = Vec::new();
        clean_block.push(0x0A);
        clean_block.push(u8::try_from(st.len()).unwrap());
        clean_block.extend_from_slice(&st);
        clean_block.push(0x12);
        clean_block.push(u8::try_from(clean_group.len()).unwrap());
        clean_block.extend_from_slice(&clean_group);
        let ti = scan_block_tags(&clean_block).expect("a single-kind group still indexes");
        assert!(ti.has_any_key(&[b"highway"[..].into()]));
    }

    #[test]
    fn tag_index_has_any_key() {
        let ti = TagIndex {
            keys: vec![
                b"amenity"[..].into(),
                b"highway"[..].into(),
                b"name"[..].into(),
            ],
        };
        assert!(ti.has_any_key(&[b"highway"[..].into()]));
        assert!(ti.has_any_key(&[b"building"[..].into(), b"amenity"[..].into()]));
        assert!(!ti.has_any_key(&[b"building"[..].into()]));
        assert!(!ti.has_any_key(&[]));
    }

    #[test]
    fn tag_index_has_any_prefix() {
        let ti = TagIndex {
            keys: vec![
                b"addr:city"[..].into(),
                b"addr:street"[..].into(),
                b"highway"[..].into(),
            ],
        };
        assert!(ti.has_any_prefix(&[b"addr:"[..].into()]));
        assert!(ti.has_any_prefix(&[b"high"[..].into()]));
        assert!(!ti.has_any_prefix(&[b"building"[..].into()]));
        assert!(!ti.has_any_prefix(&[]));
    }

    #[test]
    fn wants_tag_index_substring_skips_only_blobs_whose_keys_lack_it() {
        let filter = BlobFilter::new(true, true, true)
            .with_required_tag_substrings(vec![":name".to_string()]);
        let with = TagIndex {
            keys: vec![b"highway"[..].into(), b"old:name"[..].into()],
        };
        let without = TagIndex {
            keys: vec![b"highway"[..].into(), b"name"[..].into()],
        };
        assert!(filter.wants_tag_index(&with));
        assert!(!filter.wants_tag_index(&without));
        // Union with an exact key: either passes the blob.
        let union = BlobFilter::new(true, true, true)
            .with_required_tag_keys(vec!["highway".to_string()])
            .with_required_tag_substrings(vec![":name".to_string()]);
        assert!(union.wants_tag_index(&without));
        let empty = TagIndex { keys: vec![] };
        assert!(!union.wants_tag_index(&empty));
    }

    #[test]
    fn wants_tag_index_no_filter_passes() {
        let filter = BlobFilter::new(true, true, true);
        let ti = TagIndex {
            keys: vec![b"highway"[..].into()],
        };
        assert!(
            filter.wants_tag_index(&ti),
            "no filter configured → always pass"
        );
    }

    #[test]
    fn wants_tag_index_key_match() {
        let filter =
            BlobFilter::new(true, true, true).with_required_tag_keys(vec!["highway".to_string()]);
        let ti = TagIndex {
            keys: vec![b"highway"[..].into(), b"name"[..].into()],
        };
        assert!(filter.wants_tag_index(&ti));
    }

    #[test]
    fn wants_tag_index_key_no_match() {
        let filter =
            BlobFilter::new(true, true, true).with_required_tag_keys(vec!["amenity".to_string()]);
        let ti = TagIndex {
            keys: vec![b"highway"[..].into(), b"name"[..].into()],
        };
        assert!(!filter.wants_tag_index(&ti));
    }

    #[test]
    fn wants_tag_index_prefix_match() {
        let filter =
            BlobFilter::new(true, true, true).with_required_tag_prefixes(vec!["addr:".to_string()]);
        let ti = TagIndex {
            keys: vec![b"addr:street"[..].into(), b"name"[..].into()],
        };
        assert!(filter.wants_tag_index(&ti));
    }

    #[test]
    fn wants_tag_index_both_configured_key_matches() {
        // Both keys and prefixes configured; key matches but prefix doesn't
        let filter = BlobFilter::new(true, true, true)
            .with_required_tag_keys(vec!["highway".to_string()])
            .with_required_tag_prefixes(vec!["addr:".to_string()]);
        let ti = TagIndex {
            keys: vec![b"highway"[..].into(), b"name"[..].into()],
        };
        assert!(
            filter.wants_tag_index(&ti),
            "key match should pass even if prefix doesn't"
        );
    }

    #[test]
    fn wants_tag_index_both_configured_prefix_matches() {
        // Both keys and prefixes configured; prefix matches but key doesn't
        let filter = BlobFilter::new(true, true, true)
            .with_required_tag_keys(vec!["amenity".to_string()])
            .with_required_tag_prefixes(vec!["addr:".to_string()]);
        let ti = TagIndex {
            keys: vec![b"addr:city"[..].into(), b"name"[..].into()],
        };
        assert!(
            filter.wants_tag_index(&ti),
            "prefix match should pass even if key doesn't"
        );
    }

    #[test]
    fn wants_tag_index_both_configured_neither_matches() {
        let filter = BlobFilter::new(true, true, true)
            .with_required_tag_keys(vec!["amenity".to_string()])
            .with_required_tag_prefixes(vec!["addr:".to_string()]);
        let ti = TagIndex {
            keys: vec![b"highway"[..].into(), b"name"[..].into()],
        };
        assert!(
            !filter.wants_tag_index(&ti),
            "neither key nor prefix matches → reject"
        );
    }

    /// Tagdata written by pbfhogg 0.5.0 and earlier omits an explicit empty
    /// key, so a key set lacking `""` (even an empty set) cannot reject a
    /// blob for a filter that asks for the empty key or an empty prefix.
    #[test]
    fn wants_tag_index_never_rejects_for_the_empty_key() {
        let legacy = TagIndex {
            keys: vec![b"name"[..].into()],
        };
        let empty = TagIndex { keys: Vec::new() };
        let key = BlobFilter::new(true, true, true)
            .with_required_tag_keys(vec![String::new(), "highway".to_string()]);
        assert!(key.wants_tag_index(&legacy));
        assert!(key.wants_tag_index(&empty));
        let prefix =
            BlobFilter::new(true, true, true).with_required_tag_prefixes(vec![String::new()]);
        assert!(prefix.wants_tag_index(&empty));
        let other =
            BlobFilter::new(true, true, true).with_required_tag_keys(vec!["highway".to_string()]);
        assert!(
            !other.wants_tag_index(&legacy),
            "a non-empty key still skips"
        );
    }
}
