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
