# Truncation handling

How pbfhogg behaves when a PBF input ends before its declared
structure says it should.

Drafted 2026-04-26 to settle a stance that had been implicit and
inconsistent across `cat`, `inspect`, `sort`, and the read path
itself. Until this doc landed, behavior on truncated input was
"whatever happened to surface" - some shapes errored, some
succeeded silently, none were guaranteed.

## Stance

A truncation that splits any structural element of the wire format
in two is a hard error. The reader returns `Err`; the command
exits non-zero with the error on stderr. Every reader reports it the
same way, because every reader decodes frames through the one frame
walk (see "What gets pinned"): the error is located at the frame it
broke (the input, the blob's index and the frame's start offset) and
the message names the declared extent that runs past the end of the
input, for example "frame truncated: its BlobHeader declares a
31234-byte Blob at bytes [A, B), past the end of the input". Silent
recovery from partial input is **not** supported.

The single exception is a clean cut at a frame boundary: a file
that ends with the previous frame fully written and either zero
bytes or 1-3 leftover bytes of an incomplete next length prefix.
That shape is the natural signal of "end of input" and is
tolerated.

All of this is about an input that does not change while it is
read: the file's content as it stands. An input truncated or
rewritten in place during the read is outside it (an input pin
catches a replaced file, not a change behind the same one; see
`reference/pipeline.md`). Each source applies the frame policy to the
bytes and the extent it observes, and they observe differently, so a
concurrent change can give source-dependent outcomes, a clean end
included. The pread walker is the plain case: it validates a payload
skip against the size it captured at `open()`, so with the last
frame's header read and its payload truncated afterwards, the skip
reaches the captured end and the walk finishes through the clean-tail
branch without another read. A direct `FileReader` skips by reading
and discarding, so the cut in that example is refused there when the
skipped bytes are read after it, and passed when they were read before
it (by its read-ahead, or in a transfer it already holds); that is no
snapshot either.

## Header position and declared size

Every reader rejects an OSMHeader frame after the first frame, before
reading or skipping its payload. The frame walk (`read::frame::Frames`)
applies this policy once per frame for every source. Sequential,
parallel, pipelined, raw passthrough and header-only command paths
therefore inherit the same refusal. A caller that intentionally stops
early need not inspect later frames.

For `BlobReader::new_seekable`, the stream starts at the reader position
when constructed, including a nonzero position containing an embedded PBF.
An OSMHeader at that position counts as leading. Subsequent seeks do not
redefine the start: revisiting that header is allowed, but seeking to a
different OSMHeader is rejected. Byte offsets remain absolute within the
underlying reader; a nonzero construction position leaves the absolute
blob index unknown.

This matches libosmium's `pbf_input_format.hpp`: its initial header parse
expects OSMHeader, then its data loop expects OSMData. Ignoring a second
header would discard its feature requirements and metadata, interpreting
its data under the first header instead. The alternative would be to
accept and reconcile every header, including incompatible feature claims;
that policy is not implemented. Pass separately framed PBF files as
separate command inputs instead of concatenating their bytes.

Low-level blob APIs still permit reading a data frame alone, including by
seeking to it. An OSMHeader is accepted again after rewinding to the stream
start (offset zero for readers opened from a path).

A frame of unknown type, after the leading header, departs from libosmium,
which refuses it (`DEVIATIONS.md`, "a frame of unknown type is passed over,
not refused"). A reader that skips it (every element reader, and the header
walks) owes it what a header-rejected data frame owes in the positional
mode, on every transport: its framing, its declared extent and its
header-level checks, never its envelope. The positional mode checks the
extent against the captured size and issues no read for it (a header probe
or an aligned direct read can still touch its bytes); a stream passes it by
the source's skip where the reader has one (the seek and sentinel below on
a seekable file or source, the discarding read on an O_DIRECT stream, a read
and discard on a buffered descriptor that cannot seek: a pipe, a FIFO, a
non-seekable FUSE file), and otherwise drains it through a bounded copy;
none of them allocates for or parses its body. A frame the input ends inside
is the payload truncation, located at that frame. The stream routes still
read some or all of the skipped bytes (the sentinel, the discarding read, the
drain), and the device may read all of them anyway, by the kernel's
sequential readahead and by the stream adviser's byte-range advice
(`read::stream_ahead`), which parses nothing and so advises extension frames
too; on a stream an I/O error inside the frame can therefore fail the walk
where the positional mode, which issues no read for it, would pass it. This
is accepted, and routing does not count frames of unknown type as a selection
to avoid it. The public `BlobReader` iterator yields the frame instead, its
envelope parsed like any blob's. `digest` refuses it at its header, after the
header's own checks and before its body is demanded, so a frame of unknown
type in digest is that refusal even when its body is cut short or is no
`Blob` message. libosmium matches types by a prefix comparison, which
`DEVIATIONS.md` records with its consequence.

`WireBlobHeader::parse` checks `datasize` as a signed int32 before narrowing.
Out-of-range varints cannot alias a smaller frame length (for example,
2^32 + 100 becoming 100). Sign-extended negative int32 values retain their
value and reach the non-positive-size guard; the 32 MiB serialized-body
cap still applies before any body allocation or skip.

`datasize` is required and must be positive, for every blob type: an
absent field and an explicit zero are refused by the header parse, as
libosmium refuses both. A serialized `Blob` always carries a payload
field, so a zero-length body is never a real frame, and accepting one
would let a header walk, a raw walk or an unknown-type skip pass an
empty frame that a full decode refuses as an empty blob. The parse owns
every datasize guard, so a header that is both mispositioned and
missing its size reports the size.

## The five shapes

PBF wire format:

```text
Stream = Frame*
Frame  = [u32 BE length L] [L bytes BlobHeader] [datasize bytes Blob]
```

| # | Shape                                  | Behavior      |
|---|----------------------------------------|---------------|
| 1 | EOF at frame boundary (0-3 leftover)   | Tolerated     |
| 2 | Length prefix points past EOF          | Hard error    |
| 3 | EOF inside BlobHeader bytes            | Hard error    |
| 4 | EOF inside Blob payload                | Hard error    |
| 5 | Decompression of payload fails         | Hard error    |

Shape 1 covers both "file ends exactly at frame boundary" (the
common case for a complete file) and "file ends with a partial
length prefix that didn't get fully written" (a writer that
crashed at the end of the previous frame). The 1-3 byte tail is
not enough to start a new frame, so the reader treats it as EOF.

Shapes 2-5 cover every case where the reader was committed to
producing more data and didn't get it. Returning `Ok` with
fewer-than-declared elements would silently ship corrupt output to
downstream consumers.

## Why hard error on shapes 2-5

The failure mode this stance prevents is **silent data loss**.

A user runs `pbfhogg cat input.pbf -o output.pbf`, the input was
truncated (failed download, partial copy, disk full mid-write),
and the command exits 0 with a smaller output file. The user
believes they have the data; they have a fraction of it. Every
downstream stage of a pipeline carries the loss forward. Backup
verification scripts pass on truncated archives because `pbfhogg
cat /dev/null < archive.pbf` succeeds.

Hard erroring at the read path stops the cascade at its source.
The error message names what was missing, the user knows the
input is bad, and the pipeline halts before propagating partial
data.

## What gets pinned

Every command that reads PBF input adheres to the same contract -
there is no per-command relaxation. The contract sites are:

- `read::frame::Frames` (`crates/lib/src/read/frame.rs`) - the one frame
  walk. It owns the length prefix, the shape-1 EOF policy, both size
  guards (zero-length and `MAX_BLOB_HEADER_SIZE`), the header parse
  with its declared-datasize guards, the header-position rule, shapes 2-4
  and the provenance stamped on every frame error. Every frame
  reader holds one over its own byte source: `BlobReader`
  (streaming, for its iterator and for `next_header_skip_blob`),
  `HeaderWalker` (pread), the raw-frame walks of the passthrough and
  full-scan commands (`Frames::next_raw` over a `FileReader`), the
  leasing walk of direct `check --index` (`Frames::next_leased` over
  `read::direct_extents::DirectExtents`, judged through the same
  payload completion as `next_raw`), and the input-front probes (`has_indexdata`, `InputFront`), which read
  headers and skip payloads over a `FileReader`. A probe stops early,
  at the first data frame, but only after skipping that frame's payload
  too: the frame it answers from is a complete one, so a first data
  frame cut short is the shape-4 refusal, not an indexdata answer. `cat --dedupe`'s
  pass 1 walks with `HeaderWalker`, as `sort`'s does.

Shape 4 is detected by whatever the source can do, and reported the
same way whatever it was: a stream counts the bytes its bounded read
delivered against the declared `datasize`; a seekable stream
(`BlobReader::new_seekable`) skips the payload with
`BlobReaderSource::skip_relative` (which keeps a `BufReader`'s buffer)
and reads one sentinel byte, because a seek past the end succeeds and
only a read can tell; the public seekable reader
(`BlobReader::seekable_from_path`, `SeekableBlobReader`) reads a regular
file in `FileReader`'s positional mode, below; a `FileReader` skips
through `FileReader::skip` (the same for buffered input; for O_DIRECT
a read of the skipped bytes that discards them, counted against the
skip as a stream's bounded read is);
`DirectExtents` counts the bytes a lease covers against the declared
`datasize`, as a stream does; and the pread walker compares the payload extent against the file
size it captured at `open()`.

On an input that does not change during the walk (see the Stance),
the sources agree on every frame-layer outcome and report it in the
same words at the same location. The full matrix, every truncation
shape and size guard through every source, is
`crates/lib/src/read/frame_conformance_tests.rs`, one expectation per case,
with the error text compared across sources; a change to it is a
behaviour change at every source. Two things are outside the frame
layer and so differ by reader:

- Envelope parsing. Only `BlobReader`'s iterator parses the Blob
  message, because a parsed `Blob` is what it returns; raw
  passthrough and header walks never look inside a payload. A
  payload that is not a Blob message is therefore refused by the
  iterator (located at its frame) and passed by the other readers;
  it surfaces at decode, or not at all on a passthrough that copies
  it verbatim.
- Rejected payloads. A header-first walk decides each data frame from
  its `BlobHeader` (a blob filter, a type filter, an ID range, a
  transform's selection) before its payload. What a frame rejected from
  its header owes depends on the transport, never on the command:
  - on a regular file, which header-first walks read in `FileReader`'s
    positional mode (`crates/lib/src/read/positional_source.rs`), and
    on the probing `HeaderWalker` walks that select by header, its
    framing, its declared extent and its header-level checks at the
    walk's own logical point, and nothing about its payload: the
    payload is skipped by its extent without a payload read of its own,
    its envelope never checked, so a malformed or unreadable payload
    there is not reported;
  - on a stream (a pipe, a generic `Read`), which must consume the
    payload to reach the next header, the filtered pipelined read still
    validates the rejected payload's `Blob` envelope, and any read of
    those bytes can fail; a raw-frame or opaque skip consumes them
    without validating.
  The bytes a positional walk does not read can still be touched
  incidentally: a header probe spanning a small payload, a header
  window (on an `O_DIRECT` `HeaderWalker` walk or the public seekable
  reader, over dense frames) spanning many, the seekable reader's forward
  `WILLNEED` advice past each such window,
  kernel readahead on the public seekable reader (sequential from its
  open, advised off only during a long run of skipped sparse payloads,
  where the other positional walks advise it off throughout), the page or
  folio granularity of the kernel's reads, `O_DIRECT`
  alignment, a speculative helper's bounded seed search, and the stream
  read of the leading header before a pipelined read switches to
  positional.
- Reads past what the walk needs. A positional walk's 4 KiB header probe
  reads bytes past the header it needs; a failed probe (or, on a walk
  that reads windows, an `O_DIRECT` `HeaderWalker` walk or the public
  seekable reader, a failed window) is retried for exactly the bytes
  needed, so a fault in bytes the walk passes over is not reported, and
  since an I/O error cannot say which bytes caused it, a transient fault
  in the needed bytes that the retry does not meet goes unreported too.
  Speculative helpers (`crates/lib/src/read/positional.rs`) may prefetch
  the payloads the walk will keep (advice on buffered input, owned reads
  on `O_DIRECT` input): the walk's own read decides every byte, error and
  location, but a helper's successful read can satisfy the walk's read of
  the same range, and a helper's failed one is dropped and the range read
  again, so a transient device fault can be met or missed differently
  than by a walk without helpers, as under any read-ahead. Buffered
  `HeaderWalker` walks run beside header helpers too
  (`reference/pipeline.md`): they prefetch no payload whole, but their
  probes and frame-start searches read inside payloads, and what they leave
  in the page cache can satisfy the walk's own probes, so the same holds
  for a fault met there. A `HeaderWalker` probe that comes back short
  inside the captured extent is never retried: it is how such a walk sees
  the file shrink.
- The positional mode's size. It captures the input's size when the
  walk enters the mode and checks every extent against it. A kept
  payload is read at its declared length whatever that size says, so a
  read error in the bytes that exist comes before the truncation; a
  read that returns bytes past the captured size, and a file found
  shorter than it when the walk reaches its clean end, are refused at
  the input's path (the file changed size; neither is a truncation of
  a frame). A rewrite in place is outside the contract, as everywhere
  (the Stance). The public seekable reader keeps that size from open
  across its seeks: `End` counts from it, a target past it reads as the
  end (after the shrink check, with no read there), and every successful
  seek forgets a clean end already reached, so a walk that seeks back to
  the captured end reads there again and is refused if the file grew or
  shrank since. Every positional walk trusts the size the file reports:
  the entry checks one byte at that size, which refuses a file whose reads
  run past it, but nothing proves the bytes before it readable, so a file
  that overstates its size passes a header walk whose skipped payloads
  lie in the part it cannot deliver. Such a file is read as a stream
  (`BlobReader::new`).
- Shape 5 is invisible to every frame reader; it surfaces when the
  payload is decompressed.

The other contract sites are:

- `zlib_decompress_into` / `zstd_decompress_into`
  (`crates/lib/src/read/decompress.rs`) for shape 5 - the actual
  decompressors, reached by every `decompress_*` entry point
- `BlobEnvelope::parse` (`crates/lib/src/read/blob_wire.rs`) - the one Blob
  envelope parser, under `WireBlob::parse`, `decompress_blob_raw` and
  `raw_blob_payload`. It recognises a field by number and wire type
  together (a known number with another supported wire type is skipped
  as unknown, an invalid wire type is refused), rejects a blob carrying
  more than one of the schema's six payload fields, and refuses a lone
  `lzma_data`, `OBSOLETE_bzip2_data` or `lz4_data` as unsupported. Both
  decoding routes cross-check a declared `Blob.raw_size` against the
  payload they produced. `raw_blob_payload` (diff's byte-equality
  comparison) runs only the parse: it compares kind, declared `raw_size`
  and payload bytes and validates nothing further, so a corrupt blob it
  finds equal to another is believed.
- `validate_block` (`crates/lib/src/read/block.rs`) for the
  block-layer contract below. Every `PrimitiveBlock` constructor -
  `from_vec`, `ParseScratch::block` (`crates/lib/src/read/parse_scratch.rs`)
  and the decode pools - funnels
  through `BlockBuffer::project` and so through this check, as do
  the projection scanners that build no block and the callers that
  validate a borrowed payload in place (`validate_in_place`, the
  check `BlockBuffer::project` runs). Note that no
  `PrimitiveBlock` constructor is a shape-5 site: they take
  already-decompressed bytes and cannot observe a decompression
  failure. The block scan does refuse, with `WireFormat`, a payload
  over 256 MiB (`MAX_BLOCK_BYTES` in `read/wire.rs`): past it the
  `u32` offset tables appended to the buffer could wrap. That is a
  representation limit, deliberately above the 32 MiB format cap so
  `cat --repair` rewrites that grow a block slightly stay accepted.

A truncation that reaches any of those entry points must surface
as `Err(ErrorKind::Io)` (or a more specific variant) before the
caller sees decoded output. The two stream skips (the `FrameSkip`
implementations for a `BlobReaderSource` and for `FileReader`) keep
the `BufReader` seek-relative optimization: they seek `n - 1` bytes and then read one
sentinel byte. That sentinel read is paid on every nonzero skip, not
only when the skip would pass EOF, because a seek past EOF succeeds
and only the read can tell. A zero-byte skip returns without
reading. `FileReader::skip` over an O_DIRECT file does not use a
sentinel: it reads every skipped byte and discards it, and a skip the
input ends before is `UnexpectedEof`. Its read-ahead reads those bytes
anyway; a seek past them would save nothing on a whole-file stream.
A buffered `FileReader` whose descriptor cannot seek (decided once at
open: not a regular file, or one whose descriptor refuses a position
query, as a FUSE file opened non-seekable does) reads the skipped bytes
through its buffer and discards them instead, with the same
`UnexpectedEof` for a short input.

Commands that consume `BlobReader` / `ElementReader` inherit the contract
automatically: an `Err` from
the read path propagates up through the command's `run()` and out
to the CLI's `main`, which exits non-zero with the error message
on stderr.

## Inside the blob: the block-layer contract

The stance above was originally implemented at the frame layer
only. Everything below the blob boundary did the opposite, because
`Iterator::next` cannot return an error: `WireMessageIter::next`
ended the element stream on a wire error, the per-kind group
iterators skipped any element whose `parse` failed, a malformed
`DenseNodes` message became an empty iterator, mismatched dense
array lengths truncated the node run, and a corrupt `Info`
sub-message became default metadata. A corrupt blob therefore
produced fewer elements and exit code 0 - the exact failure this
document exists to prevent, one layer in.

Since 2026-08-20 the block layer is strict too. Every
`PrimitiveBlock` constructor funnels through
`BlockBuffer::project`, which runs `validate_block` before a block
can be assembled. After the block's own top-level framing, per
group, in order:

1. the group's own top-level field framing,
2. every `Node` / `Way` / `Relation` sub-message parses,
3. every element's optional `Info` sub-message parses,
4. every packed array on those elements holds only complete,
   bounded varints (see "Which varints count as complete" below),
   and the parallel-array invariants the zipping
   iterators depend on hold: `keys` against `vals` on all three
   kinds, `lat` against `lon` against `refs` on ways, and
   `roles_sid` against `memids` against `types` on relations,
5. the `DenseNodes` sub-message parses, and its packed `id`,
   `lat` and `lon` arrays are well-formed and of equal length,
6. every tag key and value string index, plain and dense, lies in
   the block's string table (refused as
   `StringtableIndexOutOfBounds`). The infallible tag iterators
   therefore never meet an index that does not resolve, and cannot
   end a tag list early. Role and user indices are not resolved
   here; their accessors return a `Result`.

Step 4 matters as much as the rest: parsing an element only
records the bounds of its packed fields, so a `vals` array one
entry short, a `types` array that drops the last relation member,
or a `lon` array that turns a closed way into an open one all
parse cleanly and then truncate inside an infallible iterator that
zips them. Those are silent geometry and tag changes, not just
missing elements.

Any failure is `Err` from the constructor, so it propagates like
any other read error. The order matters: the framing walk is what
makes the element iterators used in steps 2-4 unable to terminate
early, so running them first would silently examine a prefix.

This is a structural pass, not a second decode - sub-message
parsing walks field headers and records slice bounds, and the
packed-array checks count varints with a byte scan rather than
decoding their values. The exceptions are the tag arrays: the
plain `keys` / `vals` scan accumulates each varint in the same
pass to bound it against the string table, and the dense
`keys_vals` walk described below decodes that array's varints to
find each node's tag-run terminator and to bound each index. On a matched interleaved A/B over Denmark
(`add-locations-to-ways`, commit `40cbae08`, host `bygg`) the cost
was at or below run-to-run noise: 2201 ms / 2100 ms / 2100 ms for
on / off / on.

The consequence for consumers is that the `Err` arms remaining in
the element iterators are now unreachable rather than silent: a
block that constructed successfully cannot contain an element that
fails to parse. There is deliberately **no lenient mode**. A
reader that wants partial data from a corrupt file gets a hard
error and the byte offset instead.

This holds for consumers that report on fields the failing check
does not touch. The full-decode modes of `inspect`'s scanning
report, `inspect --nodes` and `inspect tags` refuse a block with a
malformed way `refs` array (or tag arrays, `Info`, string table
UTF-8) even where nothing they report reads it: after a read
failure a report has not established complete aggregates, the
blocks read so far must not be presented as whole-file totals, and
a check that passed a corrupt file would vouch for it. The
acceptance set is the chosen boundary, not an artifact of
`PrimitiveBlock` construction. These commands read through
projections (`GroupProjection`) that build no block, and stay
inside the boundary by construction rather than by care: a
projection runs through `BlockBuffer::project` (or, on borrowed
bytes, `validate_in_place`, which is the check `project` runs), the
same `validate_block` call, in the same order, that block
construction runs with its empty projection, followed by the same
kind-claim refusal. `check --ids`, `check --refs`, `getid` and
`getparents` check less: the fields they use (DEVIATIONS.md, "ID and
reference commands"). Lookups and specialised scanners (`inspect --show`,
`crates/lib/src/scan/node.rs`) are not bound by this paragraph; their own docs
state what they check.

The two dense-node arrays that array-length equality could not
express are covered as well. `keys_vals` is a single flat array of
zero-terminated per-node tag runs, so it is walked once per block
and must yield exactly as many runs as the `id` array has entries;
this is the only check in the pass that is not a byte scan. Every
`denseinfo` column must be either empty or exactly as long as the
`id` array. Any subset of the six columns, including `visible`, is
allowed. Empty columns are treated as absent.

Two encodings stay legal and are not truncation: an absent
`keys_vals`, meaning no node in the group has tags; and a final
tag run that ends at the end of the array without its `0`
terminator, which some writers emit.

### Which varints count as complete

Every packed iterator decodes with `protohoggr`'s
`Cursor::read_varint` and turns its error into an end of
iteration, so a length check is only as good as the count it
compares. The count therefore accepts exactly the arrays repeated
`read_varint` consumes in full: no array may end mid-varint, and
the tenth byte of a varint must be `0` or `1` (anything more is
payload past bit 63 or an eleventh byte, which the decoder
refuses). Overlong encodings within ten bytes, and the ten-byte
sign-extended negatives of `int32` fields, stay legal because the
decoder accepts them. The count used to look only at terminal
bytes, so a ten-byte varint ending in `0x02` counted as one value
and decoded as none: a validated dense group then yielded one node
fewer than its id count, and the columnar decoder, which decodes
the three arrays independently, could pair an id with another
node's coordinates. A unit test checks the count against the
decoder itself.

The refusal costs nothing on normal input. The tenth-byte rule
needs a position within the varint, and tracking one per byte
made the count serial: about a sixth of single-threaded planet
decode. So the count works eight bytes at a time, counting
terminal bytes with a mask and a popcount and carrying only the
length of the continuation run between words. Without a run of
nine continuation bytes no varint reaches a tenth byte, so the
array is valid exactly when it does not end mid-varint. Only an
array that holds such a run, which no PBF writer emits, is
judged byte by byte. `performance/README.md` holds the measurements.
`packed_uint32_count`, the variant for tag string indices, scans
per byte, because its `u32` bound needs the position anyway.

This is a decodability guarantee, not a value-range one, and on
purpose. A 32-bit field whose varint does not fit its type is
decoded by narrowing, as protobuf specifies (a cast for `int32`
and `uint32`, truncation to 32 bits before the zigzag step for
`sint32`): `DenseInfo` `version`, `uid` and `user_sid`, relation
`roles_sid` and `types`, and the scalar `Info` fields all read
that way, so a version of `2^32` reads as 0. Only a malformed
writer produces such a value, and the read path is built for speed
on well-formed data: the width check that was tried and rejected
added a per-byte state machine to the per-node metadata arrays of
every dense block. What holds for a narrowed value: string indices
resolve through checked lookups (a negative one is an error), an
out-of-range member type is represented as `MemberType::Unknown`,
and the dense deltas accumulate with wrapping arithmetic.
apply-changes' raw copy of a rewritten blob's elements checks each
copied role and user index narrowed the same way, so a role of
`2^32 + n` that the reader resolves as string `n` is copied as it
is and judged as `n`. Renumber's raw relation rewriter dispatches on
the same truncated member type, so the paths agree.

The non-canonical form real files do carry is one this rule reads
correctly: protohoggr before 0.5.0 converted the zigzagged `i32`
with `as u64`, which sign-extends a zigzag value with bit 31 set (a
delta `v >= 2^30` or `v < -2^30`) to ten bytes, and `BlockBuilder`
writes the dense `uid` and `user_sid` deltas through it. Since
protohoggr 0.5.0 those deltas are written as canonical five-byte
varints, but files written earlier keep the ten-byte form, and
truncation reads both back exactly.

Two string-index bounds are the exception and stay: `keys` / `vals`
must fit `u32`, and dense `keys_vals` entries must fit a
nonnegative `int32`. Neither guards memory safety (tag lookups are
checked). The first keeps the element decoder in agreement with
the raw scanners that read the same indices and refuse oversized
ones (`blob_meta`'s tag scan, the geocode builder's Pass 1.5 way
classification);
the second keeps every index representable as the nonnegative
`i32` that the dense raw-tag iterator narrows it to. On top of the
width, each tag index must also lie in the string table (step 6
above): an index that fits its type but names no string would
otherwise end the infallible tag iterators' list early, a silent
wrong answer for every command that rebuilds or selects on tags.

## Which wire forms of a packed field count as present

The checks above are only worth as much as the parser's notion of
"this array is empty". Protobuf lets a packed repeated field be
written either length-delimited (one packed segment, what every
OSM writer emits) or varint (individually tagged, unpacked
values), and lets it appear more than once, with concatenation
semantics.

Until 2026-08-20 `crates/lib/src/read/wire.rs` matched only the
length-delimited form on every packed field of `Node`, `Way`,
`Relation`, `DenseNodes` and `DenseInfo`. An unpacked field fell
through to `skip_field` and left the slot empty, which meant an
unpacked `DenseNodes.keys_vals` decoded as "no node in this block
has tags" - and sailed straight through the emptiness early-return
in the validator above. A spec-legal encoding therefore produced
exactly the silent data loss this document exists to prevent.
libosmium accepts both forms for every one of these fields, so
such a file is not hypothetical corruption; it is a file the
reference implementation reads.

Current behavior, in `take_packed`:

- **Length-delimited**: accepted, zero-copy, unchanged.
- **Varint (unpacked)**: accepted. A single unpacked value is
  byte-identical to a one-element packed segment, so the field's
  own bytes are captured as that segment with no copy and every
  downstream iterator is unaffected.
- **Two or more occurrences that both carry data**: rejected, with
  an error naming the message and field. Empty occurrences are
  ignored in either position, since an empty segment contributes
  nothing to a concatenation.

The rejection is a deliberate strictness delta, of the same kind
as the multi-payload-blob rejection below. Spec-correct handling
is to concatenate every occurrence in order, which cannot be
expressed as the single borrowed slice the read path is built on -
and the measured cost of strict validation depends on that slice
staying borrowed. The alternative is what this parser used to do
and what libosmium still does: keep the last occurrence and drop
the rest, silently. Between rejecting a shape no known writer
produces and silently dropping element data, we reject. Multiple
unpacked values of the same field hit the same rule, which is why
unpacked support is exact for a one-element array and an error
beyond it, where libosmium keeps only the last value.

### The independent scanners

Several components walk these same messages without going through
`ElementReader`, and each carried its own matcher. As of 2026-08-20
they answer the same way `wire.rs` does, by two different routes.

**Routed through `wire.rs`** - the scanner no longer has a message
parser of its own, so the policy cannot drift again:

- `crates/lib/src/scan/way.rs` parses each Way via `WireWay::parse`. It had
  matched `WIRE_LEN` only on `refs`, `keys` and `vals`; an unpacked
  `refs` invoked no callback at all and the caller concluded the way
  referenced no nodes - a silently short node index. It decodes
  `refs` with the fallible `read_varint` and propagates its error,
  since no block construction validated the array first.
- `crates/lib/src/blob_meta/scan.rs` parses every element message (`Node`,
  `DenseNodes`, `Way`, `Relation`) via the `wire.rs` parsers. Its
  predecessor read an unpacked `id` array as empty, so the blob
  silently got no indexdata.
- `crates/lib/src/scan/node.rs` already routed through `WireDenseNodes::parse`
  and never had the defect; its own top-level matcher touches only
  submessages and scalar fields, neither of which can be packed.
  Because it never constructs a `PrimitiveBlock`, it makes the
  block layer's dense coordinate checks itself, during the decode
  it already performs: `id`, `lat` and `lon` are read in lockstep
  with the fallible `read_varint`, and the group is refused unless
  all three arrays end together. It used to zip three infallible
  packed iterators, which stopped at the shortest array or the
  first bad varint, so a malformed group scanned to fewer nodes and
  the altw node index silently missed them. It does not validate
  `keys_vals` or `denseinfo`, which it never reads.

**Handled locally, because routing is impossible:**

- `crates/lib/src/commands/renumber/wire_rewrite.rs` is a byte-level splicer.
  It needs a field's *byte range* inside the enclosing message so
  every other field can be copied verbatim; `wire.rs` yields the
  *value* as a borrowed slice and deliberately does not expose
  ranges. It therefore rejects the unpacked form of `DenseNodes.id`,
  `Way.refs`, `Relation.memids` and `Relation.types` with an error
  naming the field. Previously an unpacked `memids` left the memids
  range unset, so the relation took the "zero-member" branch and its
  member IDs were copied through **un-renumbered** into output that
  claims to be renumbered.
- `crates/lib/src/commands/way_locations/reframe.rs` accepts both forms for `Way.refs`
  and normalizes the unpacked spelling to the packed one on output;
  it re-emits that field itself, so it can. Matching `WIRE_LEN` only
  meant an unpacked `refs` fell to the verbatim copy arm, no
  coordinates were appended, and the way came out of
  `add-locations-to-ways` with no locations at all. It also strips
  both forms of the stale `lat` / `lon` / pins fields, so an unpacked
  stale coordinate can no longer survive next to the fresh one. It
  decodes `refs` with the fallible `read_varint` too: an array that
  ends mid-varint or holds a varint wider than 64 bits used to be
  copied through verbatim with locations for only its prefix. The
  normalization is byte-exact for every packed input, including an
  empty packed segment: `add-locations-to-ways` output is compared
  byte-wise against osmium in `brokkr run verify`, so re-emitting the
  packed form has to be a no-op.

Where a component rejects rather than accepts, the observable
contract still holds: a legal encoding is never silently
mis-handled.

### Repeated occurrences in the two rewriters

The unpacked form is only half the policy. Protobuf also permits a
packed repeated field to occur several times, with concatenation
semantics: two length-delimited segments of `Way.refs` are one ref
array. `take_packed` refuses that shape because the read path is
built on a single borrowed slice; the two rewriters have to refuse
it for a sharper reason, and both now do, per field, with an error
naming the message and field:

- `renumber`'s splice replaces one contiguous byte range and copies
  everything else verbatim, so keeping only the last occurrence left
  the earlier segment's IDs **un-renumbered** inside output that
  claims otherwise - for `DenseNodes.id`, `Way.refs` and
  `Relation.memids` alike. `Relation.types` is not spliced but drives
  the per-member node/way/relation dispatch, so keeping one segment
  either desynchronizes it from `memids` (caught by the count
  cross-check, with a misleading message) or types every member
  against the wrong ID space.
- `add-locations-to-ways` builds one ref list per way, so a second
  data-bearing occurrence would append coordinates for only part of
  the way. Because each unpacked value is its own occurrence, this is
  also where its unpacked support ends: exact for a one-element
  array, an error beyond it, matching `take_packed` exactly.

Empty occurrences are ignored in either position in both rewriters,
as in `take_packed` - a zero-length segment carries no elements and
cannot participate in a concatenation.

## Decompression bounds (shape 5)

Shape 5 is enforced during decompression, not after it:

- A deflate stream that ends before its final block is a typed
  error. `flate2` reports it as `Ok(Status::BufError)` rather than
  `Err`, so the inflate loop terminates on "no input consumed and
  no output produced" instead of spinning.
- A zstd payload that is empty, ends inside a frame, or carries
  trailing bytes that are not a frame is a typed error; zstd's
  one-shot decoder requires the whole payload to be consumed.
  Concatenated and skippable frames decode. A corruption inside a
  frame without a checksum can decode to wrong bytes; the
  `raw_size` comparison below catches one that changes the length.
- The `MAX_BLOB_MESSAGE_SIZE` cap is applied *during* inflation
  for both zlib and zstd. A blob whose declared `datasize` passes
  the 32 MiB pre-read guard can still inflate to orders of
  magnitude more, so a post-hoc length check fires only after the
  process has allocated the bomb. Inflation stops one byte past
  the cap and reports `MessageTooBig`; the true decompressed size
  is unknown by design.
- Both Blob parsers validate `raw_size` as a signed int32 before narrowing,
  once per envelope. Out-of-range varints cannot alias a small honest size
  and bypass the decompressed-length comparison. Sign-extended negative
  int32 values parse intact and fail that comparison.
- The `Blob.raw_size` capacity hint is clamped to the same cap
  before it reaches `Vec::reserve`. It is a producer-declared `int32`,
  so a corrupt blob could otherwise declare 2 GiB of
  pre-decompression allocation from five bytes on the wire.
- Once decompression has run, the same `Blob.raw_size` is
  cross-checked against the payload actually produced. A hint used
  only for sizing means a lying value is invisible; a value that
  disagrees with the result is corruption. An absent `raw_size`
  stays legal - our own writer omits it on uncompressed blobs, as
  libosmium does. We are stricter than libosmium in one direction:
  it sizes its output buffer to `raw_size` and calls `uncompress`,
  so an undersized value fails with `Z_BUF_ERROR` but an oversized
  one succeeds and silently yields a payload zero-padded to the
  declared length.
- A `Blob` carrying more than one of its payload fields (`raw`,
  `zlib_data`, `lzma_data`, `OBSOLETE_bzip2_data`, `lz4_data`,
  `zstd_data`, empty or not) is rejected. They are alternative
  encodings of one payload, not several payloads. Two Blob parsers
  previously disagreed about such a blob - `WireBlob::parse` was
  last-field-wins, `decompress_blob_raw` returned on the first
  `raw` it saw - so one adversarial blob decoded to two different
  blocks depending on which read path reached it. Rejecting
  removes the ambiguity rather than enshrining a winner.

  This is a deliberate compatibility cost, not a free win. Repeating
  a non-repeated protobuf field is legal wire encoding with
  last-one-wins semantics, so a file that read successfully before
  may now be rejected. No known writer produces the shape -
  libosmium's PBF output builder emits exactly one payload field per
  blob - but its reader tolerates it, with a third policy again
  (returns on the first `raw`, otherwise keeps the last compressed
  field). Three readers, three answers, is the argument for
  rejecting rather than for copying the reference implementation.
  The error message names the offending fields so a user can act on
  a file they did not write.

## Tests

The contract is pinned at several layers:

**Frame conformance** (`crates/lib/src/read/frame_conformance_tests.rs`): every
truncation shape, size guard and boundary case driven through every
frame source (`BlobReader`'s read and skip paths, the raw-frame walk,
the header-then-skip walk, the same three over `FileReader`'s
positional mode, `HeaderWalker` and the probing walk the positional
mode's helpers take, and, where the filesystem accepts `O_DIRECT`, the
read path, the raw-frame walk, the header-then-skip walk, their
positional-mode counterparts, `HeaderWalker`, the probing walk and the
leased walk over direct reads), each
case held to one outcome, error kind, file, blob index and byte offset
for all of them, and the error text compared across sources. Payloads
wider than one direct transfer end at an aligned and at an unaligned
offset past the point where the direct stream starts reading ahead.
Every matrix file is complete before it is opened; the direct stream's
own handoffs, short transfers and failed transfers are pinned by the
unit tests in `read::direct_extents`. The envelope difference has its
own test beside it. The probing walk's own policies (a failed probe
retried with the prefix alone, a short tail read rather than
recognised, a tail read past the captured size recorded) are pinned in
`read::header_walker`, and the positional mode's refusals of an input
whose size moved in `read::pipeline`.

**Reader layer** (`crates/lib/tests/read_paths.rs`): unit tests on
`BlobReader::next` directly, independent of any command's policy
on partial input.

- `trailing_partial_length_prefix_returns_ok_none` - 0-3 leftover
  bytes after every complete blob is `Ok(None)`. Pins shape 1
  tolerance.
- `trailing_partial_length_prefix_4_bytes_is_committed_frame` -
  4 trailing bytes (a complete length prefix declaring header
  bytes that don't follow) is shape 2, must hard-error.
- `truncated_header_size`, `truncated_header_data` in
  `crates/lib/tests/corrupt_input.rs` - shapes 1 and 3 at the BlobReader
  level.
- `crates/lib/tests/proptests.rs::truncated_fixture_terminates_and_refuses_incomplete_frames` -
  a small file cut at every byte offset: the reader always terminates,
  tolerates a cut on a frame boundary or inside a length prefix, and
  refuses every other cut.

**Command layer** (`crates/cli/tests/cli_truncation_sweep.rs`) is a
representative matrix, not an exhaustive boundary sweep: six routes
(`cat`, `inspect`, `sort`, `getid`, `add-locations-to-ways`,
`renumber`) by five cases, each case its own named test running one
child under its own watchdog (`cat::truncated_payload` and so on).
The cases cut the final data frame, so every route first sees a
complete header and data: a valid-input control, a partial length
prefix (shape 1), a complete prefix with nothing after it (shape 2),
a header cut one byte short (shape 3) and a payload cut one byte
short (shape 4). The routes read the input differently, so between
them they reach several of the contract sites listed above; the
matrix does not map each route to a site, and a test checks every
route is still a command in the production clap tree. Exhaustive
boundary coverage belongs to the frame-conformance and reader-layer
tests above. For shapes 2-4 each case asserts non-zero exit; the
valid control must succeed. For shape 1 it
asserts no-panic + bounded stderr only - command-level outcome on
a partial-input file is per-command policy (sort may legitimately
reject a tail truncation that drops most data blobs even when the
reader's tolerance contract holds; the reader contract is pinned
by the reader-layer tests above).

Other commands' read-path tolerance is implicitly covered by the
shared frame walk - any command that reads frames goes through it
and inherits the contract.

**Block and decompression layer** (unit tests beside the code):

- `crates/lib/src/read/block.rs::strict_validation_tests` - hand-encoded
  blocks pinning each check, each paired with a well-formed
  counterpart so the test cannot pass against a constructor that
  rejects everything. The mid-varint fixtures additionally keep
  every array count equal, so only the truncation check can be
  what rejects them; an earlier fixture did not, and passed with
  the truncation check disabled because the length-equality check
  fired instead.
- `crates/lib/src/read/decompress.rs::tests::truncated_zlib_stream_errors_instead_of_hanging` -
  runs the decompression on the test thread under a hang bound, so
  the hang regression ends the test binary with a named report rather
  than hanging the suite until the runner's watchdog.
- `crates/lib/src/read/decompress.rs::tests::decompression_bomb_is_bounded_during_inflation`
  and `raw_size_capacity_hint_is_clamped_to_the_cap` - pin the
  during-inflation bound and the capacity-hint clamp separately.
- `crates/lib/src/read/frame.rs::tests` - the size guards and the shape-1
  EOF policy at their boundaries: a 0-3 byte tail is `Ok(None)`, a
  complete prefix never is, and a prefix of `0xFFFFFFFF` is
  refused by the size guard rather than by the allocator; and the
  walk protocol (a header, then its payload; a failure ends the
  walk until it is repositioned). The pread source decides how short
  a tail is from the captured file size, so it has its own test,
  `crates/lib/src/read/header_walker.rs::tests::the_walk_tolerates_a_short_tail_but_not_a_complete_prefix`.
- `crates/lib/tests/merge_pbf.rs::merge_rejects_a_corrupt_frame_prefix_without_allocating` -
  both guards end to end through `cat --dedupe`, whose pass 1 once
  had its own frame loop with neither guard and no test of either
  (it now walks with `HeaderWalker`, and so the shared frame walk).
  Each arm
  asserts its own guard's message, not a shared substring: with a
  bare "header" check the zero-length arm passed with the
  zero-length guard disabled, because an empty `BlobHeader` is then
  caught one layer down by the no-type-field rejection, whose
  message also says "header".
- `crates/lib/src/read/decompress.rs::tests::a_blob_with_two_payload_fields_is_rejected_by_both_parsers`
  and `a_lying_raw_size_is_rejected` - the Blob-envelope checks,
  driven through both parsers and in both field orders.
- `crates/lib/tests/corrupt_input.rs::zero_length_blob_header_is_rejected`
  and `trailing_zero_run_after_valid_blobs_is_rejected` - a
  `header_len` of 0 is a committed frame that must error, and a
  zero run appended to a real file must not read as extra empty
  blobs.
- `crates/lib/src/read/columnar.rs::tests::short_coordinate_columns_do_not_panic_any_pass` -
  the classification passes run before any assertion about
  `len()`, so a regression reproduces the index-out-of-bounds
  panic rather than tripping a cheaper structural assert first.

A regression at any of the contract sites surfaces as a
reader-layer test failure (the command-layer matrix is the
end-to-end backstop for its six routes specifically).

## Implementation status

Aligned. All contract sites listed above hard-error on shapes
2-4, and every frame source reports them identically.

Initial alignment landed in commit `436998b` (covering
`BlobReader::next`, its payload skip, and `HeaderWalker::next_header`);
the caller-side `FileReader::skip` that followed the front probe's
header-only read landed in commit `12699db` after a post-pass review
surfaced it as a silent shape-4 hole. That skip covered only the frames
the probe passed over: the probe still answered from the first data
frame's header without skipping its payload, so a cut first data
payload was answered rather than refused, until the probe was made to
skip the deciding frame before answering. The raw-frame read was already
aligned by its end-to-end `read_exact` pattern.

On 2026-10-26 the three frame decoders that remained (`BlobReader`'s
own, the streaming helper behind the raw-frame and front-probe reads,
and `HeaderWalker`'s) became one state machine over a byte source,
`read::frame::Frames`. Until then they shared the guards but each had
its own I/O, EOF spelling, truncation messages and provenance, and
they disagreed about what a user saw: `BlobReader` located a
truncation at the first missing byte on its read path and at the last
declared byte on its skip path, and its header-level refusals four
bytes past the frame; the raw-frame reads named no blob; the
front probe's caller-side skip named nothing at all; and only
`BlobReader` called its truncations "(shape N)". All of them now
locate at the frame and word a truncation by the declared extent.

The list was reworked on 2026-08-20 around `read::frame`. Before
that, the frame envelope was hand-rolled at five sites and this
table had to enumerate each of them; the guards then had to be
added five times, and the `cat --dedupe` copy - which this
document never listed - had received neither the zero-length
rejection nor the `MAX_BLOB_HEADER_SIZE` cap, so four bytes of
corrupt input drove an unbounded allocation there. The same pass
corrected a longstanding error in this list: it named the
`PrimitiveBlock` constructor as the shape-5 site, which it never
was. That constructor receives already-decompressed bytes; shape 5
lives in `decompress.rs`, which the list did not mention until
the decompressors were added on 2026-08-20.

`mutate_blob_payload`-based regression tests
(`crates/cli/tests/cli_defensive_input.rs`) exercise shape 5 (decompression
failure on a byte-valid frame whose inner protobuf is corrupt).
