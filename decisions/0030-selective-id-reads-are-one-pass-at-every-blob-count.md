# ADR-0030: Selective ID reads are one pass at every blob count

Date: 2026-12-07
Status: Accepted. Supersedes 0006.

## Decision

`getparents`, like `getid`'s single-pass query, reads its input in one
pipelined pass at every blob count, indexed or not: each data blob is decided
by its header, and a frame of unknown type is never parsed. On a regular file
the reader can read positionally (its size is known and its reads end there;
`reference/pipeline.md`, "Blob Filtering"), and there no read is issued for a
rejected payload or an unknown frame's body, though a header probe or direct
alignment can cover some of their bytes. A read the positional entry declines
streams: there the filtered pipelined read reads a rejected blob's payload and
checks its envelope, and passes an unknown frame by the stream's skip;
`getparents` pins a regular file, so it streams only where that entry declines
the file. No command estimates a
file's blob count to choose a read.

The one read holds where it measures slower than another shape on some file
or cache state: the answer is a better shared read for every command, not a
second read path behind a dispatch, since no fixed property of a file picks
the faster read in every cache state. The measurements behind this, and the
losses accepted with it, are in `reference/performance/getparents.md`.

## Alternatives considered

- Keep both arms and move the threshold: rejected. The threshold sends cold
  Germany to the slower read, and a second read path, an estimate and a policy
  constant would buy a small gain on the one file where the walker won cold.
- The header walker as the only read: rejected. It is slower on a file of
  many blobs (cold Europe), and on files of small frames it reads ahead in
  windows that cover payloads it rejects.
- Dispatch on another file property, such as mean frame size: rejected.
  Germany cold and warm disagree on the winner, so no property of the file
  chooses right in both cache states.
