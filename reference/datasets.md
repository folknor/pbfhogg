# Development datasets

The separate `pbfhogg-datasets` binary acquires development inputs and
registers them in the composed brokkr host config. It links devkit, never
pbfhogg. Run it under brokkr's machine lock, with the built CLI handed in:

```sh
brokkr run datasets download denmark
brokkr run datasets download europe/france --config brokkr.toml --host HOST
brokkr run datasets download denmark --osc-seq 5000
brokkr run datasets download denmark --as-snapshot 20261113
brokkr run datasets download denmark --no-indexed
```

Global `--config PATH` defaults to `brokkr.toml`; `--host HOST` defaults
to the kernel hostname. `datasets` is a `[program.datasets]` entry in
`brokkr.toml` that hands the CLI only to `download`, and only when
`download` is the first argument, so global options go after it.
The tool reads the raw CLI snapshot from `BROKKR_WITH_ARTIFACT`, never
brokkr's `BROKKR_WITH_EXE` launcher, because it starts the CLI in an
environment it builds itself. `--pbfhogg PATH` can explicitly supply the
CLI instead. The tool never invokes brokkr itself.
Downloading is acquisition, not a benchmark. For completed cat, repack or
degrade output use [snapshot promotion](dataset-promotion.md).

## Sources and registered state

Short region aliases and full Geofabrik paths select a dataset key and
source independently of the registry. Planet uses planet.openstreetmap.org.
The dataset's `origin` must equal the requested exact source:
`download.geofabrik.de/PATH` or `planet.openstreetmap.org`. Legacy
`Geofabrik` means the alias path for an alias key only; other keys refuse.
Missing or mismatched origins refuse.

Primary acquisition is a no-op for configured, valid entries. Every missing
target entry is registered, including recoverable unregistered raw files and
OSCs. Registered files must exist and pass their configured XXH3-128 pins;
pins and configured replication sequences are never rewritten.
An `osc` key is a canonical decimal sequence (digits only, no sign, no
leading zero except `0`); a table holding any other key, such as `011` beside
`11`, refuses as a whole in acquisition, promotion and verify OSC selection,
so two spellings never name one sequence. The retired `sha256` pin refuses
wherever an entry is parsed (acquisition, promotion, verify and library
input resolution); an entry pinned only by it is never treated as unpinned.
Unregistered indexed files are always regenerated from the selected raw
with the handed CLI's `pbfhogg cat`, never adopted.

`--no-indexed` produces and registers no indexed variant in a primary,
`--as-snapshot` or `--refresh` acquisition; it conflicts with `--snapshot`,
which produces no PBF. It is an invocation choice, not recorded state: an
already registered indexed entry is still verified and kept, and a later
download without the flag generates indexed from the registered raw. A
primary registering `pbf.indexed` but no `pbf.raw` refuses it. A refresh
with it archives the whole old generation, indexed included, and installs a
raw-only primary; a refresh that finds no newer upstream changes nothing.
Under `--no-indexed` the CLI is optional. A named or handed one must still
be an executable; without one, an `--osc-seq` that must learn the raw's
sequence from its header (no configured raw `seq`, not planet) refuses
before any transfer.

Transfers use curl with its config disabled, bounded stalls and retries.
Children start with a cleared environment; curl receives only the boundary's
proxy and CA settings. No in-process HTTP client or library cat is used.
The separate binary keeps child processes out of the shipped pbfhogg CLI,
which promises to start none. Using the handed CLI also ensures indexed
files match shipped CLI output without constructing a production library
Host. Curl is resolved from PATH to an absolute executable at the boundary;
`-q` is its first argument, and transfer bounds live in
`crates/datasets/src/tunables.rs`.

## OSC continuity and snapshots

A raw's base sequence is its configured `seq`, which always wins.
Otherwise header-only CLI inspection may learn it from the raw, but only
when the replication URL matches the selected source's OSC stream (a
trailing slash is accepted) and the sequence parses. Inspection uses
`--get header.replication.sequence` and `--get header.replication.url`;
plain `--json` would scan the entire file. Planet downloads day diffs while
its PBF header describes minutely replication, so planet never learns: it
requires an explicitly configured day sequence, and `--osc-seq` without one
refuses before any transfer.

A sequence belongs to a capture, and the raw is the evidence for it. Every
raw this run produces (primary, refresh or new snapshot, with or without
`--osc-seq`) is registered with its base sequence, and so is an indexed
file generated in the same run, from that raw or from a registered raw
with a configured `seq`. A registered raw without `seq` is read only when
`--osc-seq` needs its base, which is then registered on it; without
`--osc-seq`, rerunning a primary leaves registered entries untouched. A
registered indexed entry never takes a sequence from its raw, because its
bytes were not read. Every entry this leaves without `seq` is named in a
NOTE that gives the reason.

`--osc-seq N` fills every missing sequence from the selected raw's base
sequence plus one through N, including holes. Without a base it refuses
before generating indexed output.

`--as-snapshot KEY` requires an existing dataset and a new key matching
`[A-Za-z0-9_-]+`, excluding reserved `base`. It acquires independent
raw/indexed files without changing the primary. A valid Gregorian
`YYYYMMDD` key supplies the date; other keys use today in UTC.
Snapshot continuity comes from that snapshot alone.

To extend an existing snapshot:

```sh
brokkr run datasets download denmark --snapshot 20261113 --osc-seq 5000
```

`--snapshot` requires `--osc-seq` and conflicts with `--as-snapshot`
and `--refresh`. It transfers no PBF and changes no dates. For a new
planet snapshot, acquire it without OSCs, configure its raw day seq, then
extend it this way.

Missing OSC entries may share registered diffs of the same sequence from
this dataset's primary or other snapshots, including custom filenames.
Every donor must exist, pass its pin, and agree in byte digest with every
other registered copy. Conflicting bytes refuse. Sharing never crosses
datasets, rewrites donor registrations or changes donor pins. All extension
registrations and learned seq values commit atomically.

## Refresh

```sh
brokkr run datasets download denmark --refresh
brokkr run datasets download denmark --refresh --force
```

Refresh archives the entire old primary PBF/OSC generation under its date
and installs a new primary in one registry transaction. The archive date
comes from valid `download_date`, otherwise raw mtime in UTC. Existing
archive keys and same-day replacement refuse. All retained files and pins
are validated before rotation.

Only the final HEAD response's Last-Modified establishes upstream newness.
Missing, invalid or non-newer dates require `--force`; HEAD errors still
fail even with force. Force requires refresh; refresh conflicts with
`--as-snapshot`. Its PBF final names take the publication-name rule
(below) before any transfer. With `--osc-seq`, continuity comes from the new raw only, never the
archived sequence. Old seq values and OSCs archive together.

## Locks, publication and registry ownership

The tool locks the registry as soon as it has loaded the config, before
it decides anything, and holds that lock until it exits: devkit's
`Registry` takes a nonblocking exclusive flock on a sibling
`.NAME.registry.lock` beside every file of the composed config (the
project's own file and each include, so projects sharing an include
contend on it), then loads the config again and refuses unless the
project root and every file's canonical path and bytes are what it
decided from. A second invocation on the same config therefore refuses
at once, and one whose loaded view another run's publication made stale
refuses to lock rather than act on it. Every config file is opened without
waiting and must be a regular file. Each directory holding a config file
must be writable for its lock. Registry lock files are never renamed,
unlinked or written; each is opened without following a symlink and
without waiting, must be a regular file with one link, and is refused when
creating it would fill or break a registration of the config (the
inventory and rule are the publication veto's, below), a config file (by
its canonical path or the path it was reached by), or the input being
promoted. The registry write's own staging name takes the same check, and
replacing the edited config file refuses when a registration or the input
being promoted resolves through it, or a registered input tree contains it;
the preflight below checks both names. A hand edit takes no lock; it is caught by the same
revalidation, repeated when a registry transaction opens and again after
the edited file is staged and synced, just before its rename, so only an
edit landing between that last check and the rename can be lost. A
registry lock commits one edit; a commit refused before its rename leaves
it able to try again. Before any new file is staged, the tool checks
everything the final registry edit would refuse whatever its entries:
ownership, visibility, a registry staging name whose creation would
fill a protected path, and a config file a registration or input uses. The writer reads and edits registry tables spelled
as standard tables, dotted keys or inline tables: a learned `seq` goes into
the existing entry, and a new entry or level is created inline under an
inline parent and as a standard table otherwise (under a dotted parent it
may render with a bracketed header). Rotating a standard primary into an
inline `snapshot` namespace expands that namespace to a standard table,
keeping its entries and comments. The dataset table is checked by the
ownership probe, and the generations a command reads by its typed dataset
read, before anything is staged; a non-table value on an edited path
neither of those reads refuses only at the edit, leaving the published file
unregistered and recoverable. The user
config's path is reserved too, though it is never locked or written.

The permanent `DATA/.KEY.download.lock` uses a nonblocking exclusive flock
held through registry commit. It is never unlinked, renamed or explicitly
unlocked. Each acquisition child inherits the lock as stdin, so an orphaned
writer prevents retry until it exits. This assumes curl and pbfhogg keep
stdin open until exit. The lock is opened without following a symlink and
without blocking, and only a regular file with one link is a lock: a
symlink, FIFO, device or hard link at the name refuses and is left in place
(an orphan of an older tool may still hold the inode it reached). Every
invocation sharing a dataset's staging entries must see the same lock inode
for its key; a mount layered over the lock name alone breaks that and is
not detected.

The lock file's content is never written. What download published under a
key is recorded per file in `DATA/.KEY.download.journal`, one line per
publication: name, kind (`raw`, `osc` or `indexed`), source origin and
XXH3-128 digest. A file at a final name is adopted (raw, OSC) or replaced
(indexed) only when it is a regular file and a record matches its name,
kind, the request's origin and its current bytes; anything else at the
name refuses and is left in place. So a crash between publication and
registration never lets another source sharing the dataset key, another
kind of output, or another dataset whose final name coincides claim the
file. Retry reuses any completed publication recorded for that name and
origin; it makes no claim about which upstream generation the bytes came
from. A publication's record is added, keeping the name's earlier records,
before its rename, and the name's superseded records are retired after the
rename and directory fsync, so a crash in between leaves both the old and
the new bytes recognisable. The journal is replaced atomically on each
write; a lost, unparseable or pre-journal record matches nothing, which
refuses recovery rather than misattributing it. Registered shared diffs
are referenced, never written, and need no record.

The staged sibling of `NAME` is `.partial.KEY.NAME`; dataset keys never
contain `.`, so two datasets, which hold different locks, never share a
staging name. The `pbfhogg cat` child that writes an indexed staged file
reserves a temporary entry of its own, under a name only the child picks;
the tool therefore runs it with `--staging-dir .child.KEY.work`, a directory
beside the data file that the tool vetoes and creates exclusively before the
child starts, and tries to remove (it must be empty) once the child has
exited, whether or not it succeeded; a failed removal stops the indexed
publication. Anything already at that name, such as a directory a killed run
left, refuses the generation and is never removed automatically, since a bind
mount of it could hide a registration from the veto. One rule protects every directory entry the tool itself
names - staging names, the child staging directory and so everything the
child creates inside it, final publication names, the journal and its
staging name, and the lock name, which creating the lock would fill: the
change refuses when resolving any registration of
any host of the config, any name the registry reserves (the config files,
their registry locks and their staging names), or the input being promoted
would look up that entry,
whether the registration names it directly, traverses it as a symlinked
directory, or reaches it through a symlink, dangling or not. Directories
compare by device and inode, so a bind-mounted alias is seen through; names
compare bytewise, so the guarantee holds on case-sensitive directories
only. An unused symlink at a name that merely points at a registered file
is not a use of the entry. Every table under a dataset that carries a
string `file` counts as a registration, whatever its kind (PBF, OSC,
polygon, PMTiles or any other), so `file` is reserved in dataset tables; it
resolves against its own host's `data`, never the selected host's. A
string `path` directly on a dataset is brokkr's plain input, resolved
against the project root, and counts too; since it may name a directory
tree, an entry inside the directory it resolves to also refuses (containment
is by directory identity along the entry's canonical ancestry, so an alias
of the tree root is seen through, but an alias entering the tree below its
root, such as a bind mount of an interior directory, is not). The reserved
top-level `program` table's candidates (see Host selection) are included
best effort: one that cannot be resolved counts as no match, where a real
host's resolution error refuses. Registrations in other configs sharing
the data directory are not visible. The data directory and its missing
ancestors are created only after the same inventory is checked over the
whole planned creation: it refuses when, once every planned directory
exists, resolving a reserved name, the input being promoted or a
registration would end at one of them, or a registered input tree would
contain one; a lookup that merely passes through a directory the run
creates is not refused, since it failed there before. Final names of different dataset keys can coincide (`foo-bar`
snapshot `baz` and `foo` snapshot `bar-baz`); only brokkr's machine lock
serialises such runs. Stale staged files are removed under the lock before
their writer starts. Leftovers from the older `.partial-NAME` spelling are
never removed by the tool. Retry preserves registered pins.

Publication writes a staged sibling, fsyncs it, hashes it, records it in
the journal, renames it to the final name and fsyncs the directory. An
adopted file is fsynced with its directory before registration, since the
run that published it may have died before its directory fsync. One atomic
registry write follows, using its own staged write, fsync, rename and
directory fsync. A final acquisition filename therefore denotes complete
bytes; failure before registration can leave recoverable unregistered
files. A registry write that fails before its rename leaves the config
file byte-identical. Once the rename lands the edit is in effect, so a
failed directory fsync after it is narrated as a warning that the edit's
durability is unconfirmed, not reported as a failure.

Devkit edits the one project/include file owning the dataset table, under
the host's spelling as the composed config selects it. A dataset declared
in more than one file refuses, even where a later file shadows an earlier
declaration (the rule is about declarations, since a rotation moves whole
`pbf`/`osc` trees). A new dataset goes into the one file declaring that
host's datasets, otherwise the project config. Before anything is
published the tool refuses when a later file would shadow the edit, and
the commit refuses unless the staged file, composed with the others,
carries exactly the edited dataset table; it also refuses a registered
`file` that resolves through a name the registry reserves.
The writer preserves legacy `[HOST]` or explicit `[host.HOST]` spelling;
both spellings together refuse. It writes brokkr host-schema keys only.
`file` paths resolve through host `data`, and `data` and a dataset-level
`path` relative to the root project directory, not an include's parent. Provenance chooses the file to edit, not path
resolution. See [library dataset resolution](library-protocol.md#dataset-resolution)
for composition and input digest checking.

## Another project's config

`--config` may name any project's composed brokkr config, not only
pbfhogg's; nidhogg acquires its PBFs this way, from a pbfhogg checkout:

```sh
brokkr run datasets download denmark --no-indexed --config /abs/path/to/other/brokkr.toml
```

The tool promises this behaviour for such a config:

- A relative `--config` resolves against the process working directory,
  which under `brokkr run` is where brokkr was invoked; give an absolute
  path. The project root is the canonicalized directory containing the
  path as given, so a symlinked config anchors at the link's directory.
  Includes resolve relative to each including file's canonical location.
- The brokkr user config layers beneath the project config as it does for
  pbfhogg, and may supply only personal convention keys, never hosts or
  datasets.
- The host is `--host` or the kernel hostname, and must exist in that
  composed config as `[HOST]` or `[host.HOST]` (reserved section names only
  as `[host.HOST]`); there is no default-host fallback, so a host that
  stores no datasets still needs its table. Both spellings together refuse.
  This is stricter than brokkr, which gives a host without a table its
  path defaults: a mistyped `--host` must never create a host table.
  Which top-level tables are hosts follows brokkr (see
  [host selection](#host-selection)).
- The host's `data` resolves against that project's root (an absolute
  `data` stays absolute). The dataset lock, staged files and new
  publications live in that directory; registered entries keep whatever
  path they name.
- Registration follows the ownership rule above within that project's
  files: an existing dataset is edited in the one file holding it, a new
  one goes to the one file holding the host's datasets table, otherwise
  that project's root config.
- The CLI used for indexed output and header lookups is the handed one
  (pbfhogg's own build under `brokkr run datasets download`) or `--pbfhogg`; `--config`
  never selects or builds another.

OSC names follow this tool's layout (`KEY-seqN.osc.gz`), recorded in the
registry; a project whose own loader expects another layout, as nidhogg's
does, acquires its diffs itself.

## Host selection

Devkit composes a config and selects a host by brokkr's rules, held to them
by brokkr's own host-selection, data-path and composition conformance
fixtures, vendored verbatim under `crates/devkit/fixtures/brokkr-host/` and
run by devkit's unit tests. Which top-level keys brokkr claims is not a hand
copy: devkit reads the vendored `top-level-keys.toml` itself, so refreshing
that folder from brokkr's is the whole update, and a refreshed copy that
would let the user-wide config supply a host or dataset table refuses to
load. A host is an explicit `[host.NAME]` table or a top-level table that is
not a key brokkr claims outright; a top-level key brokkr claims only as a
value (`strip_rustflags` and its kin, and `results_server`, whose non-table
value is the user-wide config's and refuses in a project file) is a host
when it holds a table. The
inventory is checked whole, as brokkr checks it: a host spelled both ways,
an empty host table, an empty or malformed `[host]` and an unclaimed
top-level scalar refuse, whichever host was asked for. Host field types are
not checked beyond the fields devkit reads; `brokkr run` has already loaded
pbfhogg's own config, but a `--config` target gets only this check.

A host without a table of its own (none declared, or none of that name)
gets brokkr's path defaults: `data` is `data` and `scratch` is
`data/scratch`, each under the project root, independent of each other and
joined without folding `..`. The dataset readers and the registry writer
still refuse such a host, as above.

Deliberate divergences from brokkr, each refusing rather than reading
ambiguously:

- `program` (the fixture's one `host_shaped` key) is always reserved.
  brokkr reads a top-level `program` table as a legacy host when it
  deserializes as a host config, otherwise as its named-program registry;
  deciding that needs brokkr's whole typed host schema. A host named
  `program` is selected as `[host.program]`, and asking for host `program`
  when no `[host.program]` exists but a top-level `program` table does
  refuses instead of defaulting. Because such a table may still be a host
  to brokkr, every check over the registrations (registry lock and staging
  names, the publication veto, directory creation) also sees every string
  `file` under its `datasets`, resolved under the project root joined with
  its `data` (default `data`; only absolute files when `data` is not a
  string), and every dataset-level string `path`, resolved against the
  project root, without judging whether it is a host; a candidate that
  cannot be resolved is skipped. A refreshed fixture that claims another
  key `host_shaped` refuses to load until devkit decides how to read it.
- The user-wide config's `results_server` must be a string, and devkit
  discards it; brokkr also validates it as a URL, which devkit does not
  repeat. Under `brokkr run`, brokkr has already validated the same file.
- An `osc` key must be a canonical decimal sequence (above). brokkr accepts
  any key; devkit identifies a diff by its number, so `011` beside `11`
  would name one sequence twice.
- A configured dataset `bbox` takes brokkr's bounds and ordering (longitudes
  within -180 to 180, latitudes within -90 to 90, minimum at most maximum,
  equal edges allowed) when it is selected; brokkr checks every dataset's
  box at load.

A registered `file` name is literal, as brokkr reads it: only the empty
name is refused, by readers and the writer alike.
