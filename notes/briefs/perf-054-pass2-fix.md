brokkr check fails on the source-policy audit:

crates/lib/src/geocode_index/builder/pass2/records.rs:159: `id as usize` in
`RecordJob::encode` (`id as usize`) decides an OSM ID's sign; negative IDs are
handled like any other, so drop the sign decision, or add an ID sign inventory
entry (crates/source-policy/src/rules/id_signs.rs) saying what happens to both
signs.

Fix it properly: if `id` is an OSM ID, negative IDs must work, so avoid the
cast; if it is actually an internal index, give it a type or name that says so
rather than adding an inventory entry. Everything else passed clippy. Still no
cargo, brokkr or commits. Report what you changed.
