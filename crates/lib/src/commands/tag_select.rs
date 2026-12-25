//! What a list of tag expressions selects, shared by `tags_filter` and
//! `tags_count`: which blobs can hold a match, over their tag index
//! ([`blob_filter_from_expressions`]), and which tags match, over a block's
//! string table indices ([`TagPredicates`]).

use rustc_hash::FxHashMap;

use crate::error::{Error, Result};
use crate::tag_expr::{StringMatcher, TagExpression};
use crate::tunables::MAX_RETAINED_SCRATCH_CAPACITY;
use crate::{BlobFilter, ElementKind};

/// Compute a `BlobFilter` from the union of all expression type + tag key filters.
///
/// Returns `None` only if all types are needed AND no tag keys can be extracted
/// (no benefit from filtering at blob level).
///
/// # Key matchers that constrain nothing
///
/// The blob-level filter expresses "this blob's tag index contains one of
/// these exact keys, a key under one of these prefixes, or a key containing
/// one of these substrings". A non-empty [`StringMatcher::Substring`] key
/// (`*:name`) is the last of these: the stored key set is complete apart from
/// the empty key old writers dropped, and the empty key contains no non-empty
/// substring. An [`StringMatcher::Always`] key (`*`) or an empty substring
/// (`**`) matches the empty key too, which a stored key set cannot rule out
/// (see `BlobFilter::wants_tag_index`). An expression carrying one of those
/// therefore disables tag-level blob filtering
/// **entirely** - keys and prefixes contributed by the *other* expressions
/// included, since the filter's semantics are a union and skipping a blob on
/// the union would skip blobs the unconstrained expression could still match.
///
/// This is the layer above the matcher rewrite, and the place it could have
/// gone wrong: widening the matcher without widening what the blob filter
/// refuses to constrain would have turned newly-valid expressions into
/// silently-skipped blobs, which is exactly the class of bug the rewrite was
/// closing.
pub(super) fn blob_filter_from_expressions(expressions: &[TagExpression]) -> Option<BlobFilter> {
    let mut need_nodes = false;
    let mut need_ways = false;
    let mut need_relations = false;
    let mut keys: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut prefixes: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut substrings: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut key_unconstrained = false;

    for expr in expressions {
        need_nodes |= expr.type_filter.nodes;
        need_ways |= expr.type_filter.ways;
        need_relations |= expr.type_filter.relations;

        match &expr.matcher.key {
            StringMatcher::Equal(key) => {
                keys.insert(key.clone());
            }
            StringMatcher::List(alternatives) => {
                keys.extend(alternatives.iter().cloned());
            }
            StringMatcher::Prefix(prefix) => {
                prefixes.insert(prefix.clone());
            }
            StringMatcher::Substring(sub) if !sub.is_empty() => {
                substrings.insert(sub.clone());
            }
            StringMatcher::Substring(_) | StringMatcher::Always => {
                key_unconstrained = true;
            }
        }
    }

    if key_unconstrained {
        keys.clear();
        prefixes.clear();
        substrings.clear();
    }

    let all_types = need_nodes && need_ways && need_relations;
    let has_tag_filter = !keys.is_empty() || !prefixes.is_empty() || !substrings.is_empty();

    if all_types && !has_tag_filter {
        return None;
    }

    let mut filter = BlobFilter::new(need_nodes, need_ways, need_relations);
    if !keys.is_empty() {
        filter = filter.with_required_tag_keys(keys.into_iter().collect());
    }
    if !prefixes.is_empty() {
        filter = filter.with_required_tag_prefixes(prefixes.into_iter().collect());
    }
    if !substrings.is_empty() {
        filter = filter.with_required_tag_substrings(substrings.into_iter().collect());
    }
    Some(filter)
}

type Bits = u64;

/// A machine word of expression identities. Larger expression sets use
/// successive words; a key and value can only meet at the same bit.
#[derive(Default)]
struct Word {
    kinds: [Bits; 3],
    key_only: Bits,
    always_keys: Bits,
    always_values: Bits,
    negated_values: Bits,
    keys: Vec<MatcherBits>,
    values: Vec<MatcherBits>,
}

struct MatcherBits {
    matcher: usize,
    bits: Bits,
}

struct Matcher<'a> {
    pattern: &'a StringMatcher,
    shared: bool,
}

/// Compiled once for the run, shared by the workers.
pub(super) struct TagPredicates<'a> {
    words: Vec<Word>,
    matchers: Vec<Matcher<'a>>,
}

impl<'a> TagPredicates<'a> {
    pub(super) fn new(expressions: &'a [TagExpression]) -> Self {
        let mut words = Vec::new();
        let mut ids = FxHashMap::default();
        let mut matchers = Vec::<Matcher<'a>>::new();
        let mut intern = |pattern: &'a StringMatcher| {
            let next = matchers.len();
            let id = *ids.entry(matcher_identity(pattern)).or_insert(next);
            if id == next {
                matchers.push(Matcher {
                    pattern,
                    shared: false,
                });
            } else {
                matchers[id].shared = true;
            }
            id
        };
        for chunk in expressions.chunks(Bits::BITS as usize) {
            let mut word = Word::default();
            for (index, expr) in chunk.iter().enumerate() {
                let bit = 1 << index;
                for kind in [ElementKind::Node, ElementKind::Way, ElementKind::Relation] {
                    if expr.type_filter.admits(kind) {
                        word.kinds[kind.ordinal() as usize] |= bit;
                    }
                }
                if matches!(expr.matcher.key, StringMatcher::Always) {
                    word.always_keys |= bit;
                } else {
                    add_matcher(&mut word.keys, intern(&expr.matcher.key), bit);
                }
                if let Some(value) = &expr.matcher.value {
                    if matches!(value, StringMatcher::Always) {
                        word.always_values |= bit;
                    } else {
                        add_matcher(&mut word.values, intern(value), bit);
                    }
                    if expr.matcher.invert {
                        word.negated_values |= bit;
                    }
                } else {
                    word.key_only |= bit;
                }
            }
            words.push(word);
        }
        Self { words, matchers }
    }

    /// With no expression, tags-count counts every key occurrence.
    pub(super) fn all_keys() -> Self {
        Self {
            words: vec![Word {
                kinds: [1; 3],
                key_only: 1,
                always_keys: 1,
                ..Word::default()
            }],
            matchers: Vec::new(),
        }
    }

    pub(super) fn admits(&self, kind: ElementKind) -> bool {
        self.words
            .iter()
            .any(|word| word.kinds[kind.ordinal() as usize] != 0)
    }
}

fn matcher_identity(matcher: &StringMatcher) -> (std::mem::Discriminant<StringMatcher>, &[String]) {
    let strings = match matcher {
        StringMatcher::Always => &[],
        StringMatcher::Equal(s) | StringMatcher::Prefix(s) | StringMatcher::Substring(s) => {
            std::slice::from_ref(s)
        }
        StringMatcher::List(strings) => strings.as_slice(),
    };
    (std::mem::discriminant(matcher), strings)
}

fn add_matcher(groups: &mut Vec<MatcherBits>, matcher: usize, bit: Bits) {
    if let Some(group) = groups.iter_mut().find(|g| g.matcher == matcher) {
        group.bits |= bit;
    } else {
        groups.push(MatcherBits { matcher, bits: bit });
    }
}

#[derive(Default)]
struct Tested {
    known: Bits,
    matched: Bits,
}

#[derive(Default)]
struct WordCache {
    keys: FxHashMap<u32, Tested>,
    values: FxHashMap<u32, Tested>,
}

#[derive(Default)]
pub(super) struct MaskScratch {
    words: Vec<WordCache>,
    // Only matchers with multiple uses need this second level. A single-use
    // matcher is fully covered by its word's SID masks.
    shared: FxHashMap<(usize, u32), bool>,
}

impl MaskScratch {
    pub(super) fn block<'s, 'p, 'b, F: Fn(u32) -> Option<&'b str>>(
        &'s mut self,
        predicates: &'p TagPredicates<'p>,
        string: F,
    ) -> BlockMasks<'s, 'p, F> {
        self.words
            .resize_with(predicates.words.len(), WordCache::default);
        for word in &mut self.words {
            word.keys.clear();
            word.values.clear();
        }
        self.shared.clear();
        BlockMasks {
            predicates,
            words: &mut self.words,
            shared: &mut self.shared,
            string,
        }
    }

    pub(super) fn release_outliers(&mut self) {
        for word in &mut self.words {
            release_outlier(&mut word.keys);
            release_outlier(&mut word.values);
        }
        release_outlier(&mut self.shared);
    }
}

fn release_outlier<K, V>(cache: &mut FxHashMap<K, V>) {
    if cache.capacity().saturating_mul(size_of::<(K, V)>()) > MAX_RETAINED_SCRATCH_CAPACITY {
        *cache = FxHashMap::default();
    }
}

pub(super) struct BlockMasks<'s, 'p, F> {
    predicates: &'p TagPredicates<'p>,
    words: &'s mut [WordCache],
    shared: &'s mut FxHashMap<(usize, u32), bool>,
    string: F,
}

#[derive(Default)]
pub(super) struct TagHits {
    pub(super) key: bool,
    pub(super) pair: bool,
}

impl<'b, F: Fn(u32) -> Option<&'b str>> BlockMasks<'_, '_, F> {
    pub(super) fn matches(
        &mut self,
        kind: ElementKind,
        tags: impl IntoIterator<Item = (u32, u32)>,
    ) -> Result<bool> {
        for (key, value) in tags {
            if self.matches_tag(kind, key, value)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn matches_tag(&mut self, kind: ElementKind, key: u32, value: u32) -> Result<bool> {
        let hits = self.select(kind, key, value, false)?;
        Ok(hits.key || hits.pair)
    }

    pub(super) fn rows(&mut self, kind: ElementKind, key: u32, value: u32) -> Result<TagHits> {
        self.select(kind, key, value, true)
    }

    fn select(
        &mut self,
        kind: ElementKind,
        key: u32,
        value: u32,
        count_rows: bool,
    ) -> Result<TagHits> {
        let mut hits = TagHits::default();
        let mut lookup = Lookup {
            matchers: &self.predicates.matchers,
            shared: self.shared,
            string: &self.string,
        };
        for (word, cache) in self.predicates.words.iter().zip(&mut *self.words) {
            let mut active = word.kinds[kind.ordinal() as usize];
            if hits.key {
                active &= !word.key_only;
            }
            if hits.pair {
                active &= word.key_only;
            }
            let keys = match_sid(
                &mut lookup,
                &mut cache.keys,
                &word.keys,
                key,
                active,
                word.always_keys,
            )?;
            hits.key |= keys & word.key_only != 0;
            if hits.key && !count_rows {
                break;
            }
            let candidates = keys & !word.key_only;
            if !hits.pair && candidates != 0 {
                let values = match_sid(
                    &mut lookup,
                    &mut cache.values,
                    &word.values,
                    value,
                    candidates,
                    word.always_values,
                )?;
                hits.pair = candidates & (values ^ word.negated_values) != 0;
            }
            if hits.pair && (!count_rows || hits.key) {
                break;
            }
        }
        Ok(hits)
    }
}

struct Lookup<'a, 'p, F> {
    matchers: &'a [Matcher<'p>],
    shared: &'a mut FxHashMap<(usize, u32), bool>,
    string: &'a F,
}

/// Unconditional bits need no lookup. For other bits, evaluate only the
/// groups whose result is still needed. In particular a value is tested only
/// against expressions whose key matched and whose kind applies.
fn match_sid<'b>(
    lookup: &mut Lookup<'_, '_, impl Fn(u32) -> Option<&'b str>>,
    cache: &mut FxHashMap<u32, Tested>,
    groups: &[MatcherBits],
    sid: u32,
    requested: Bits,
    always: Bits,
) -> Result<Bits> {
    let needed = requested & !always;
    if needed == 0 {
        return Ok(requested);
    }
    let tested = cache.entry(sid).or_default();
    let missing = needed & !tested.known;
    if missing != 0 {
        let mut text = None;
        for group in groups.iter().filter(|group| group.bits & missing != 0) {
            let matcher = &lookup.matchers[group.matcher];
            let shared_key = (group.matcher, sid);
            let cached = if matcher.shared {
                lookup.shared.get(&shared_key).copied()
            } else {
                None
            };
            let matched = if let Some(result) = cached {
                result
            } else {
                let s = match text {
                    Some(s) => s,
                    None => {
                        let s = (lookup.string)(sid).ok_or_else(|| {
                            Error::internal(
                                "tag predicate: a validated SID lies past its string table",
                            )
                        })?;
                        text = Some(s);
                        s
                    }
                };
                let result = matcher.pattern.matches(s);
                if matcher.shared {
                    lookup.shared.insert(shared_key, result);
                }
                result
            };
            tested.known |= group.bits;
            if matched {
                tested.matched |= group.bits;
            }
        }
    }
    Ok(requested & (tested.matched | always))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::tag_expr::{parse_expression, parse_expressions, tag_matches};

    fn filter_for(expressions: &[&str]) -> Option<BlobFilter> {
        let strs: Vec<String> = expressions.iter().map(|s| (*s).to_string()).collect();
        blob_filter_from_expressions(&parse_expressions(&strs).expect("parse"))
    }

    fn sorted_keys(keys: Option<&[Box<[u8]>]>) -> Vec<String> {
        let mut out: Vec<String> = keys
            .map(|ks| {
                ks.iter()
                    .map(|k| String::from_utf8_lossy(k).into_owned())
                    .collect()
            })
            .unwrap_or_default();
        out.sort();
        out
    }

    /// The blob-level tag filter is a key-set membership test, so it can carry
    /// exact keys and key prefixes and nothing else. A key matcher the set
    /// cannot express has to disable tag-level blob skipping outright -
    /// including the keys contributed by the *other* expressions, since the
    /// filter is a union and skipping on the union would skip blobs the
    /// unconstrained expression could still match.
    #[test]
    fn blob_filter_drops_tag_keys_when_a_key_matcher_cannot_be_expressed() {
        // Constrainable forms, one per matcher shape.
        let f = filter_for(&["highway=primary"]).expect("filter");
        assert_eq!(sorted_keys(f.required_tag_keys.as_deref()), vec!["highway"]);

        let f = filter_for(&["amenity,shop"]).expect("filter");
        assert_eq!(
            sorted_keys(f.required_tag_keys.as_deref()),
            vec!["amenity", "shop"],
            "every alternative of a key list is a key the blob may carry"
        );

        let f = filter_for(&["addr:*"]).expect("filter");
        assert!(f.required_tag_keys.is_none());
        assert_eq!(
            sorted_keys(f.required_tag_prefixes.as_deref()),
            vec!["addr:"]
        );

        // A non-empty substring key joins the union beside the exact key: a
        // blob passes on either, so `highway` stays a criterion only
        // together with `:name`.
        let f = filter_for(&["highway=primary", "*:name"]).expect("filter");
        assert_eq!(sorted_keys(f.required_tag_keys.as_deref()), vec!["highway"]);
        assert_eq!(
            sorted_keys(f.required_tag_substrings.as_deref()),
            vec![":name"]
        );

        // An empty substring (`**`) matches the empty key, which stored
        // tagdata cannot rule out, so the whole tag filter goes - `highway`
        // included - since the filter is a union.
        let f = filter_for(&["highway=primary", "**"]);
        assert!(
            f.is_none(),
            "no type narrowing and no expressible tag key leaves nothing to filter on"
        );

        // Same, but with a type narrowing worth keeping: the blob filter
        // survives for its type bits while the tag keys are dropped.
        let f = filter_for(&["n/highway=primary", "n/**"]).expect("filter");
        assert!(f.want_nodes);
        assert!(!f.want_ways);
        assert!(
            !f.has_tag_filter(),
            "an empty substring key must not leave `highway` behind as a blob-skip criterion"
        );

        // And a bare `*` key is the same story.
        let f = filter_for(&["n/amenity", "n/*"]).expect("filter");
        assert!(!f.has_tag_filter());
    }

    #[test]
    fn sparse_masks_share_matchers_across_words_and_skip_unneeded_values() {
        let mut expressions = vec![parse_expression("n/k=v").unwrap(); Bits::BITS as usize];
        expressions.push(parse_expression("w/k=v").unwrap());
        expressions.push(parse_expression("w/j!=v").unwrap());
        expressions.push(parse_expression("r/k").unwrap());
        let predicates = TagPredicates::new(&expressions);
        let strings = ["", "k", "j", "v", "v", "unused"];
        let reads = [const { Cell::new(0_u32) }; 6];
        let mut scratch = MaskScratch::default();
        let mut masks = scratch.block(&predicates, |sid| {
            let read = &reads[sid as usize];
            read.set(read.get() + 1);
            strings.get(sid as usize).copied()
        });

        // The relation's key-only expression reads the key and leaves the value alone.
        assert!(masks.matches_tag(ElementKind::Relation, 1, 5).unwrap());
        assert_eq!(reads[1].get(), 1);
        assert_eq!(reads[5].get(), 0);
        // The key rejects the pair before the value SID is inspected.
        assert!(!masks.matches_tag(ElementKind::Node, 2, 5).unwrap());
        assert_eq!(reads[5].get(), 0);
        // The node word reuses the relation's `k` result. The way word also
        // needs the distinct `j` matcher on that same key SID, once.
        for (kind, key_reads) in [(ElementKind::Node, 1), (ElementKind::Way, 2)] {
            for value in [3, 4, 3] {
                let expected = expressions.iter().any(|expr| {
                    expr.type_filter.admits(kind)
                        && tag_matches(&expr.matcher, strings[1], strings[value as usize])
                });
                assert_eq!(masks.matches_tag(kind, 1, value).unwrap(), expected);
            }
            assert_eq!(reads[1].get(), key_reads, "{kind:?}");
        }
        // Both words share the `v` matcher, including its use under negation.
        assert_eq!(reads[3].get(), 1);
        assert_eq!(reads[4].get(), 1);
        assert!(!masks.matches_tag(ElementKind::Way, 2, 3).unwrap());
        assert!(masks.matches_tag(ElementKind::Way, 2, 0).unwrap());
        assert_eq!(reads[3].get(), 1);
        assert_eq!(reads[5].get(), 0);
    }

    #[test]
    fn a_cached_value_sid_can_gain_bits_for_another_key() {
        let expressions = [
            parse_expression("amenity=school").unwrap(),
            parse_expression("shop=bakery").unwrap(),
        ];
        let predicates = TagPredicates::new(&expressions);
        let strings = ["", "amenity", "shop", "school", "bakery"];
        let mut scratch = MaskScratch::default();
        let mut masks = scratch.block(&predicates, |sid| strings.get(sid as usize).copied());

        assert!(!masks.matches_tag(ElementKind::Node, 1, 4).unwrap());
        assert!(masks.matches_tag(ElementKind::Node, 2, 4).unwrap());
        assert!(masks.matches_tag(ElementKind::Node, 1, 3).unwrap());
        assert!(!masks.matches_tag(ElementKind::Node, 2, 3).unwrap());
    }
}
