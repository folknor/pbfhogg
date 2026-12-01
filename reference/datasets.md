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

`--osc-seq N` fills every missing sequence from the selected raw's base
sequence plus one through N, including holes. A configured raw `seq` wins.
Otherwise header-only CLI inspection may learn it, but only when the
replication URL matches the selected source's OSC stream (a trailing slash
is accepted). Inspection uses `--get header.replication.sequence` and
`--get header.replication.url`; plain `--json` would scan the entire file.
A learned seq is
registered on raw and indexed entries lacking one. Planet downloads day
diffs while its PBF header describes minutely replication, so planet requires
an explicitly configured day sequence.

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
staging name. One rule protects every directory entry the tool changes -
staging names, final publication names, the journal and its staging
name, and the lock name, which creating the lock would fill: the change refuses when resolving any file registered on the
selected host (or the input being promoted) would look up that entry,
whether the registration names it directly, traverses it as a symlinked
directory, or reaches it through a symlink, dangling or not. Directories
compare by device and inode, so a bind-mounted alias is seen through; names
compare bytewise, so the guarantee holds on case-sensitive directories
only. An unused symlink at a name that merely points at a registered file
is not a use of the entry. Every table under a dataset that carries a
`file` key counts as a registration, whatever its kind (PBF, OSC, polygon,
PMTiles or any other), so `file` is reserved in dataset tables.
Registrations in other configs or hosts sharing the data directory are not
visible. Final names of different dataset keys can coincide (`foo-bar`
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
files.

Devkit edits the one project/include file owning the dataset table.
Dataset ownership split across files refuses. A new dataset goes into the
one file holding that host's datasets, otherwise the project config.
The writer preserves legacy `[HOST]` or explicit `[host.HOST]` spelling;
both spellings together refuse. It writes brokkr host-schema keys only.
Paths resolve through host `data` relative to the root project directory,
not an include's parent. Provenance chooses the file to edit, not path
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
