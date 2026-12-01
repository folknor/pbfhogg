# Host conformance fixtures

These TOML files give Brokkr and the sibling devkits the same config inputs
and expected results. Each `[[case]]` gives a `name` for diagnostics, an
explicit `hostname`, and complete `config` text. A file-based consumer can
write `config` to `brokkr.toml` in a fresh project directory and supply
`hostname` to its resolver. The cases isolate host selection and path
resolution from machine hostname discovery and user config.

## Host selection

`selection.toml` covers exact hostname matching, explicit and legacy
table names, and reserved top-level keys. Each `expected.selection` has
one of these values.

- `matched` supplies the selected table's key segments in `section` and
  its `data` string to identify the table. A dotted hostname is one segment.
- `no_sections` means the config has no hostname tables.
- `unmatched` means the config has hostname tables, listed in `configured`
  in sorted order, and the given hostname matches none of them.
- `duplicate` means the live config is invalid because it declares one
  hostname in both namespaces.

The two valid outcomes without a selected table use the same path defaults.

## Data paths

`data-paths.toml` gives the expected spelling of `data`, `scratch`, and
`output` in `paths`. Prefix a relative spelling with the project root.
Compare the full resulting spelling. Absolute paths are literal and these
cases require no files or directories outside the project root.

For a case with `filesystem`, create `directories` under the project root,
then create `link` there as a symlink with the literal `target`. Also verify
that filesystem lookup of each returned path reaches its `physical` path
under the project root. In the symlink case, folding `..` before looking up
`alias` would reach the decoy directories directly under the root. Eagerly
canonicalizing the returned path would change its spelling.

## Top-level keys

`top-level-keys.toml` lists every top-level key Brokkr claims, so a consumer
can compare its own copy against it instead of hand-copying Brokkr's
constants. Brokkr's own test fails when the file and its key sets differ.
Each `[[key]]` has one of these claims.

- `always`: never a hostname section, whatever its value.
- `value`: claimed only when its value is not a table. A table under the name
  is a hostname section. An array of tables is not a table.
- `host_shaped`: a table under the name that loads as a host config is a
  hostname section. Any other value is claimed.
- `user_only`: a non-table value belongs to the user-wide config, which
  takes it out before composition. A project layer that sets it is refused
  (see `composition.toml`). A table under the name is a hostname section.

`user_keys` lists the only top-level keys the user-wide config may carry.

## Composition

`composition.toml` covers `include`, the merge rules and the user layer.
For each `[[case]]`, write every entry of `files` under a fresh directory,
keyed by its relative path. The project config is `root`, `brokkr.toml`
when absent. When the case has `user`, write it to a file outside the
composition and read it as the user-wide config. Compose, then compare
with `expected`.

- `composed`: the composed table, as TOML text. Compare tables by value: key
  order does not matter, array order does. `include` is consumed and the
  user layer's `results_server` is taken out, so neither appears.
- `refused`: composition fails. `refusal` names why: `cycle`,
  `included_twice`, `project_in_include`, `missing`, `include_shape`,
  `results_server_in_project` or `user_key`. Message wording is Brokkr's own
  and not part of the fixture.
