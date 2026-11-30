The change is committed (11b5052d) but brokkr check fails clippy:

error[clippy::too_many_lines] crates/verify/tests/worker.rs:245:1 this function has too many lines (120/100)

Fix it by splitting the function sensibly (no allow attribute unless the
repo already does that for tests in this file and it is justified). Run
`brokkr check` until it passes. Do not commit. Report the change.
