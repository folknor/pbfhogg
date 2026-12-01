//! The tool's only output: operator narration on stderr. A closed stderr is
//! not an error worth failing a download for.
use std::io::Write;

pub(crate) fn note(message: &str) {
    let _ignored = writeln!(std::io::stderr().lock(), "{message}");
}

/// Narrate a registry commit, each line after `indent`. An unconfirmed
/// publication is in effect, so it is a warning, not a failure.
pub(crate) fn committed(committed: &pbfhogg_devkit::Committed, indent: &str) {
    for line in &committed.changes {
        note(&format!("{indent}{line}"));
    }
    if let pbfhogg_devkit::Publication::Unconfirmed(reason) = &committed.outcome {
        note(&format!(
            "{indent}warning: the registry edit is in effect but its durability is \
             unconfirmed: {reason}"
        ));
    }
}

pub(crate) fn error(message: &str) {
    let _ignored = writeln!(std::io::stderr().lock(), "pbfhogg-datasets: {message}");
}
