# ADR-0012: Document library entry points and keep CLI plumbing hidden

Date: 2026-08-20 (revised 2026-12-27)
Status: Accepted

## Decision

Document each [feature group's](0031-group-library-features-by-consumer-job.md)
main entry points when the group ships, with options, results, errors and
examples. Signatures may change before 1.0. Keep the plumbing that
`pbfhogg-cli` needs in the library as `#[doc(hidden)] pub`. The attribute
hides it from generated documentation. Rust visibility is unchanged, so
any downstream crate can call it and a signature change can break callers.

A group's operations are functions in one public module named after its
feature: `changes` brings `pbfhogg::changes`. Its docs open with what the
group is for, a table of its operations and the errors they share. The
modules that implement the commands are private to the crate, and so is
`commands`, which holds them. The command line reaches a command as any other
caller does, through the group's module. Where the library has the parser
of an argument that one command takes, it is hidden there too: `snapshot_at`
takes seconds, and `parse_cutoff` beside it reads the argument of
`time-filter`. The documented operations of these groups have one shape:

- the inputs, the output, what else the call cannot do without (a scratch
  directory, tag expressions), `&XOptions`, `&Host`;
- whatever has a sensible default is in the options, which implement
  `Default`, and the default options are a valid request;
- the result is a typed value that fits the job.

Two checks that share a read, `check_ids_and_references`, take the options of
each. The geocode index is not such a group: its reader and its builder are
modules of `pbfhogg::geocode_index`, and `build_geocode_index` takes a
`BuildConfig` before the output.

An operation that writes nothing has no output, and its result is the answer.
What a person would type can still be an option: `count_tags` takes its tag
expressions there, since without any it counts every key, where the filters
take theirs as an argument and refuse an empty list.

An operation whose product is text for other programs or people (`diff`, `export`,
`locate_and_export_ways`) writes to the caller's writer, not to an `Output`. So it
can go to a socket, a compressor or memory, and the examples show how to publish a
file of it. What has been written cannot be taken back, so the operation withholds
what it knows to break the request, even if it can report the failure only later:
`locate_and_export_ways` counts the missing locations to the end, but unless they are
ignored, writes nothing from the first blob with one on. The docs say what a failed
run can have written, and whether the writer is flushed.

An answer that is an element is given as the reader's `Element`, not as a second
model of one. `find_element` returns a value that owns the decoded blob and
lends the element from it. So everything the reader's public view of an element
offers can be asked, a user name that cannot be resolved included, and the answer holds
nothing of the invocation, which can be sealed while the caller keeps it.

Where indexdata can answer a question instead of the elements, that is another
operation, not an option of the same one. `summarize` decodes every data blob
and counts. `summarize_blob_indexes` adds up what the blobs claim. So neither has
`distrust_blob_indexes` or `allow_unindexed`, the type of the result says what its
numbers are, and only the caller decides whether to pay for a decode. The second
returns `None` for a file with a data blob that has no indexdata to read, and its docs show how to
go on to the first. The command `inspect` does that by itself, in a hidden
function.

An operation that checks a file has its answer in the result too. That a file
does not pass is no error, so the result is `#[must_use]` and `passed` tells. A
check stops where it would have to go on from a claim it has found false, or
from a partially indexed file, which operations refuse. That is an
outcome of its own (`CheckOutcome`) beside a report and an error: it says no
about the file, and has no counts that could be taken for facts. What a report
could not or was not asked to find out is a `None`, never a 0. Two checks that
share a read are one operation with an outcome or an error for each, and fail
only where neither has an outcome, or at a defect in pbfhogg.

An option that several operations share is a field of each one's options,
under one name and with one meaning. There is no bundle of them. An operation
has the field when some valid request gives it its documented effect:

- `compression`: how the blobs the operation encodes are compressed. A blob it
  copies keeps its own.
- `backend: Option<OutputBackend>`: `None` leaves the writer to the operation,
  whose docs say which it takes; it decides where the route it ends up on opens
  its writer. A named backend is used by every route or the call fails.
- `direct_reads`: `O_DIRECT` for the reads of the input that have a direct
  path, whatever the backend. A build without it, or a system that refuses the
  open, fails the call. The docs say which reads it covers and which stay
  buffered, route by route, and that a small probe can be what is refused. An
  operation that reads no element data directly on any route, whole frames and
  copied ranges included, does not document the field. Keep existing
  internal `direct_io` parameters even where a buffered worker ignores
  them. They carry the caller's choice to the worker for when it gains
  direct reads.
- `allow_unindexed`: permission to take a slower route for input without
  indexdata that is otherwise refused. It promises nothing about the input: the
  operation says what it admits, partial indexdata included. Where it is not
  needed it is no error. `validate` refuses it beside another option that
  cannot do without indexdata, judged from the request and never from the route
  the run picks.
- `distrust_blob_indexes`: decode every blob instead of believing its
  indexdata and its list of tag keys. Not "metadata", which in the library is
  the version, time and user of an element. `allow_unindexed` does not cover
  the tag keys, which input without indexdata can have. An operation that
  trusts the header about the order of the elements inside a blob checks that
  as well, since it decodes them anyway; its docs say so. It is no
  permission for a partially indexed file: an operation that refuses one
  refuses it with this too. `find_element` never refuses one, since it passes
  over each blob on that blob's own indexdata. Of two operations that share a read, both
  distrust if one is told to.
- `max_violations: Option<usize>`: how many violations the report of a check
  describes. `None` is all. All are counted, whatever it says.
- `header`: the header fields to write instead of the derived ones.

A field can have another default in another operation, where the job calls for
it; the docs of the field say which. A type made for that field, as
`References` is, then has no `Default` of its own. This says nothing of types
with a wider use, such as `bool` or `Compression`.

Operations have plain verbs for names, not the command's spelling; the table
gives the command. A type that several groups share is in none of their modules:
it is at the crate root, or in the public module it belongs to, as `host::Host`,
`geo::Bbox` and `scratch::RunScratch` are.

Not every command becomes a documented operation. `degrade` is a hidden
re-export of `transform`, and the module's docs say that the command has no
documented function. It makes inputs that
are hard on pbfhogg: its disorder is defined by which route of our `sort` it
triggers, and its false indexdata tests our own readers. That is not a job a
consumer comes to `transform` for. The cost is that a library user has no
documented way to strip indexdata, the bounding box or way locations and
nothing else, or to remove a number of IDs picked by a seed.

Every public item has one public path, hidden ones included. The crate root has
what a reader of PBFs needs and what several jobs share: elements, blocks,
blobs, inputs, outputs, errors, how output is compressed. `write` has what only
somebody who writes a PBF needs. The other public modules are each one job, or a
subject of their own as `geo` is, or, as `host`, `process`, `scratch` and
`debug`, what a program says to the library about the process it runs in. How
the source is cut into files is not to be seen: the modules that hold it are
private. The source-policy rule `public_surface`
refuses a second path to an item, and the shapes that would hide one from it, such
as a public glob.

An operation is a public function that takes the host it runs under, as `&Host`,
wherever it is. No other public function mentions `Host` in its signature. That
makes them countable: the rule `cancel_sweeps` finds them all, and requires a
cancellation scenario for each. A public method that takes a `&Host` hands out a
value and is no operation. The rule finds the inherent ones of every type that
has a public path, except `Host` and what only a build for tests has, and
requires a test of each; `ElementIds::from_pbf`, which reads a whole file, has a
scenario instead. `Host` has no other name in the library, so that neither kind
passes unseen.

A public item is there for a program that uses the library. The spelling of a
flag, such as the name of the backend that `--direct-io` picks, is in the command
line. What the command line cannot do without and no program would ask for is
hidden. What a run says at its end is not hidden, since only the caller knows
when that is: `Invocation::emit_counters` and `Host::report_degradations`.

So with what the library says. An error or a note names no command, no flag and
no program to run. It says what is wrong and what would be needed, in the words of
the library, and the command line adds its advice by the kind of the error. A verb
that both have, such as to sort or to extract, is no command's name. The
source-policy rule `library_text` catches the spellings that can be nothing else,
and review the rest. The summaries that the command line has the library print are
exempt, and so is what a developer asks for to look inside a run.

A program that wants to know in advance whether a file is indexed calls
`probe_blob_indexes`, an operation at the root, for it goes with every group. It
tells "no data blob" from "no indexdata", and reports a record only if it can be read.
The header of a file and its size come from one open of an
`ElementReader`, with `header` and `file_metadata`. There is no operation for the
two together.

The writers that need `O_DIRECT` or io_uring are constructors of `PbfWriter`. The
types that carry the bytes have no public constructor: pbfhogg has no general
byte streams to offer.

## Alternatives considered

- **Several paths to an item, for the reader's types above all.** The short path is
  the one that examples use, and each further one is another promise, a second
  entry in every search, and one more place where a feature gate can be forgotten.
- **All of `write` at the root as well.** A program that only reads would find
  the writer's builders among the elements.
- **Leave the end-of-run calls to the operations.** They would come once for each
  operation, and the totals belong to the invocation.
- **Have `locate_and_export_ways` bind and publish an `Output`.** It kept
  fabricated coordinates from the caller only by keeping everything from them, and
  to stream the ways of an ordinary file somewhere else took a file of the whole
  output first.
- **`TypeFilter` for the kinds that `export` takes.** It can name relations, which
  export cannot write. A filter for them alone would give a valid, empty file.
- **One operation for the report of `inspect`, with `distrust_blob_indexes`.** Its
  result would be an enum of claimed and counted numbers, or a struct with a flag
  to say which they are. By default it would quote the claims, an unindexed file
  would silently cost a decode, and a caller who asks for counted numbers would
  still have to match on the claimed ones.
- **Show the command modules at the crate root.** Some twenty modules would
  stand beside the reader's with nothing to say which feature brings which.
- **A builder for each operation.** The library already passes options as
  plain structs, and every option would need a method and a field.
- **One struct of write options for every operation, with or without the read
  settings.** No set of them fits all: half the operations have nothing to
  allow unindexed input for, multi-extract has a writer of its own, and the
  same unnamed backend means another writer in another operation.
- **An `Auto` output backend.** The writer constructors and the question
  whether a backend copies ranges would need an answer for it. The `Option`
  says in the type whether the choice has been made.
- **A concrete default backend per operation.** add-locations-to-ways cannot
  name its default before it has picked a route.
- **Wait for the 1.0 API freeze.** A consumer enabling `subset` needs to
  find the extract API as soon as the feature ships.
- **Move commands into a separate published crate.** Feature groups
  already let consumers omit the command layer, and a crate boundary
  would force shared implementation details into a cross-crate API.
- **Document the whole CLI bridge.** Library users would have to sort
  through CLI plumbing to find the operations their feature provides.
