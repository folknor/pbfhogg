Task: implement the first slice of PERF-064 / PERF-070 in pbfhogg's verifier
(crates/verify): stream osmium decodes instead of writing them to files and
reading them back, for the cold path. Read PERF-064, PERF-070 and PERF-065
in notes/performance.md (plans recorded there, including the hunters'
disagreements), reference/verify.md (especially "Decoding reuse",
"Decoding summaries", "Processes" and launch-group barrier settlement), and
reference/performance/verifier.md. Recorded: cold denmark degrade 82 s vs
31.5 s warm; on the warm run only the shared input decode remained;
compressed OPL replay needs at least five hits to repay its encoding.

Constraint called out in the backlog: launch groups settle at a barrier and
no member output is read before its whole group settles. A streamed decode
needs a design that keeps that ruling's guarantee (what it protects) or a
justified, documented change to it; read why it exists before choosing.
Keep every verdict, listing, strictness diagnostic, and "OPL pair kept on
error" behaviour (re-decode on the failure path is acceptable).

Pick the smallest slice that pays: for example a single cold decode whose
consumer is one order scan or one comparison, streamed through `osmium cat
-o -` into the existing merge/summary code. Measure cold (`--fresh-reference`)
and warm on denmark degrade and one other check that is decode-heavy.

You are the only agent running and may run brokkr yourself, strictly one
command at a time: tests, `brokkr check`, the verifier itself on denmark. Interleaved A / B pairs, as
many as needed. Keep a real gain without ugly code; else stash as
notes/stashed-perf-064-streamed-decode.patch and restore. Record in
verifier.md and verify.md, update the backlog entries per the header rules.
No CHANGELOG (internal). Durable docs never link to notes/. Do not commit.

Several days of work for a person is fine; stop and report a design
question the code and docs cannot settle rather than guess.

Report: design, files, how the barrier guarantee is kept, cells and run IDs,
verdict, anything surprising.

The verifier stages the companion launcher plan since `11b5052d`.
