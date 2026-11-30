brokkr check fails on the source-policy id_signs audit:

crates/lib/src/osc/xml_parse/apply.rs:288 and :278: `user_id as usize` in
`Edit::apply` (`meta.user_id as usize`, `st.meta.user_id as usize`) decides an
OSM ID's sign; negative IDs are handled like any other, so drop the sign
decision, or add an ID sign inventory entry
(crates/source-policy/src/rules/id_signs.rs) saying what happens to both signs.

Check how the serial path treats user_id there and match it exactly (a
negative or huge uid must behave identically in both paths). Prefer removing
the cast over an inventory entry. You may run
`brokkr test -p pbfhogg-source-policy id_signs --sweep all` to confirm the
fix; nothing else, no commits. Report what you changed.
