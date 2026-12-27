//! The `pbfhogg` program. The binary (`crates/cli/src/main.rs`) is only [`run`]; the
//! program is a library target so this package's tests can reach the command
//! tree production parses, [`cli_command`], without parsing `--help` text.
//! It is not an API: nothing outside this package should depend on it.

// Every file the CLI writes is a `pbfhogg::Output`: checked, staged and
// published by the library. clippy.toml lists the path-writing methods this
// refuses.
#![deny(clippy::disallowed_methods)]
// The `Subcommand` derive on `Command` generates one `from_arg_matches` that
// builds every variant's fields inline, so its unoptimised frame is large. It
// runs once per process at startup, never recursively. The derive's output
// carries no attributes of the item, so an item-level expect cannot reach it
// (verified: it goes unfulfilled), and the crate is the narrowest scope that
// does. Splitting the command tree only rearranges the derive's output.
#![expect(
    clippy::large_unopt_stack_frames,
    reason = "clap derive output runs once at startup; its frame is only large unoptimised"
)]

mod command_paths;
mod exit_code;
mod geocode_query;
mod host;
#[cfg(test)]
mod invocation_finalization_tests;
mod io_reach;
mod output;
mod signals;

use command_paths::{CommandPaths, LeftoverScanner, parent_of, reject_aliases};
use exit_code::{
    Hinted, error_report, is_cancelled, is_panic, is_platform_unsupported, output_hint,
};

use std::io::Write;
use std::path::PathBuf;
use std::process;

use clap::{Args, Parser, Subcommand, ValueEnum};
use pbfhogg::geocode_index::builder::BuildConfig as GeocodeBuildConfig;
use pbfhogg::geojson::{ExportFormat, ExportKinds, ExportOptions, LocateAndExportWaysOptions};
use pbfhogg::inspect::{CountTagsOptions, TagCountOrder};
use pbfhogg::subset::{
    ElementIds, ExtractManyOptions, ExtractOptions, FilterByTagsOptions, References,
    RemoveByIdOptions, SelectByIdOptions, SelectParentsOptions, SnapshotAtOptions,
};
use pbfhogg::transform::{
    AddLocationsToWaysOptions, ConcatenateOptions, DegradeFlags, DegradeOptions, DropSpec,
    LocationIndex, MergeOptions, ReindexOptions, RenumberOptions, RepackOptions, SortOptions,
};
use pbfhogg::{CleanAttrs, ElementKind};
use pbfhogg::{Compression, ElementId, HeaderOverrides, OutputBackend, TagExpression, TypeFilter};

/// The failure exit statuses `pbfhogg` guarantees to callers. `0` and `1`
/// are a completed command's answer and travel as [`Outcome`], never through
/// the error channel.
///
/// The split follows the `diff`/`grep` convention: a command that ran to
/// completion and answered "no" is not the same event as a command that
/// could not run at all. Scripts can therefore branch on the answer
/// (`1`) without swallowing failures (`2`), which the previous
/// everything-is-`1` scheme made impossible.
///
/// `3` splits one cause out of `2`: the host cannot provide a requested I/O
/// feature (`--direct-io`, `--io-uring`) at setup. Retrying without the
/// flag is the fix, which no other failure promises.
///
/// `64` (`EX_USAGE`) is the command line refused before the command
/// executed: by clap, or by the CLI's own option validation rendered through
/// clap ([`UsageError`]). It is kept apart from `2` so a caller can tell a
/// mistyped or malformed command line from a command that ran and refused
/// or failed: a caller expecting a refusal checks for `2` and must not be
/// satisfied by a typo in its argv. What the command itself refuses - a
/// library `InvalidArgument` included, such as the geocode S2 level bounds -
/// is `2`: by then the CLI has handed the request over.
///
/// `101` is a panic: one on the main thread, which the runtime reports, or
/// one a worker raised that the library caught and returned. It is kept
/// apart from `2` so a caller expecting a refusal is never satisfied by a
/// defect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitStatus {
    /// `2` - the command failed. Every error path but the three below lands
    /// here.
    Failed,
    /// `3` - the command failed because a requested platform I/O feature
    /// is unavailable at setup (`ErrorKind::PlatformUnsupported`). The
    /// error, naming the feature, goes to stderr as for `2`.
    PlatformUnsupported,
    /// `64` - the command line was refused, printed by clap on stderr
    /// (see [`clap_exit`]).
    Usage,
    /// `101` - the command failed because a thread it ran panicked and the
    /// panic was caught and returned (`pbfhogg::ErrorKind::Panicked`
    /// anywhere in the error's chain): a defect, never a refusal. The same
    /// status an uncaught panic on the main thread gets from the runtime.
    Panicked,
}

impl ExitStatus {
    const fn code(self) -> u8 {
        match self {
            Self::Failed => 2,
            Self::PlatformUnsupported => 3,
            Self::Usage => 64,
            Self::Panicked => 101,
        }
    }
}

/// A command's completed answer, carried separately from errors so a
/// negative answer cannot be mistaken for a failed invocation: no wrapper
/// that re-boxes or maps an error can turn it into exit `2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// `0` - the command ran to completion and its answer is positive (or
    /// the command has no yes/no answer).
    Positive,
    /// `1` - the command ran to completion and its answer is negative:
    /// `diff` found differences, `check` found violations,
    /// `inspect --indexed` found no index, `inspect --show` found no
    /// element. Not an error; nothing is printed to stderr for it.
    Negative,
}

impl Outcome {
    const fn code(self) -> u8 {
        match self {
            Self::Positive => 0,
            Self::Negative => 1,
        }
    }
}

fn accept_outcome(
    overall: &mut Outcome,
    result: Result<Outcome, Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    if result? == Outcome::Negative {
        *overall = Outcome::Negative;
    }
    Ok(())
}

/// Print a clap error (a usage error, or `--help` / `--version`) to the
/// stream clap would use and return its exit status: `0` for what clap
/// prints on stdout (help and version asked for), [`ExitStatus::Usage`] for
/// everything it prints on stderr. The split is clap's own stream choice,
/// not the error kind: help printed because a subcommand or argument is
/// missing (`DisplayHelpOnMissingArgumentOrSubcommand`) goes to stderr and
/// is a refusal like any other. clap's own status for those is `2`, which
/// `pbfhogg` keeps for runtime failures.
///
/// Help and version are output like any stdout report: printed into a
/// stdout whose reader went away they still exit `0`, but any other write
/// failure (`--help >/dev/full`) is an I/O error and exits `2`, and so does a
/// stderr diagnostic written earlier that failed (see [`completed`]). A
/// usage refusal is `64` whether or not its text could be written.
fn clap_exit(err: &clap::Error) -> process::ExitCode {
    if err.use_stderr() {
        // Stderr writes stop at the first failure, clap's included. The
        // check and the print share the stderr lock clap's print takes
        // anyway, so a failure the signal notice is recording cannot slip
        // between them.
        output::hold_stderr(&mut || {
            if !output::stderr_stopped() {
                drop(err.print());
            }
        });
        return process::ExitCode::from(ExitStatus::Usage.code());
    }
    let printed = err.print();
    // clap writes through std's stdout, which may still hold the tail of
    // the text in its buffer.
    match printed.and_then(|()| output::flush_std_stdout()) {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => {
            process::ExitCode::from(ExitStatus::Failed.code())
        }
        _ => completed(Outcome::Positive.code()),
    }
}

/// The exit status of a run that completed with `code` (`0` or `1`): `2`
/// instead when a stderr write failed other than by its reader going away,
/// since a diagnostic the run wrote was lost to an I/O error. A failure
/// status never passes through here; it stands as it is.
fn completed(code: u8) -> process::ExitCode {
    if output::stderr_failed() {
        process::ExitCode::from(ExitStatus::Failed.code())
    } else {
        process::ExitCode::from(code)
    }
}

#[derive(Parser)]
#[command(name = "pbfhogg", about = "OpenStreetMap PBF toolkit", version)]
struct Cli {
    /// The exit code is the answer: print only warnings and errors, no
    /// notes, progress or summary. Never changes what is written to -o or
    /// a report on stdout, except diff's text and check's report, which
    /// it drops. Accepted before or after the subcommand
    #[arg(short = 'q', long, global = true)]
    quiet: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct OutputArg {
    /// Output file
    #[arg(short, long)]
    output: PathBuf,
    #[command(flatten)]
    overwrite: OverwriteArg,
    /// Directory to stage the output in instead of beside it. It must exist,
    /// be on the same mount as the output's directory, and not be or contain
    /// that directory.
    /// A run killed outright leaves its staging entry there and nowhere
    /// else, so a caller that gives each run a private directory can remove
    /// it once the run has stopped
    #[arg(long = "staging-dir", value_name = "DIR")]
    staging_dir: Option<PathBuf>,
}

impl OutputArg {
    /// The output, checked against the output rules and staged, before any
    /// work is done. Cleanup trouble after a successful publication goes to
    /// the host's diagnostics.
    fn open(
        &self,
        host: &pbfhogg::host::Host,
    ) -> Result<pbfhogg::Output, Box<dyn std::error::Error>> {
        Ok(pbfhogg::Output::with_staging(
            &self.output,
            self.overwrite.intent(),
            pbfhogg::Staging::dir(self.staging_dir.as_deref()),
            &host.diagnostics,
        )?)
    }
}

/// Where a command that needs scratch space puts it.
#[derive(Args)]
struct TmpDirArg {
    /// Directory for this run's scratch files, which can be large (add-locations-to-ways
    /// needs up to hundreds of GB with `--index-type external`). Refused on a command line
    /// that writes no scratch. The directory must exist and be writable; it is checked
    /// before any work starts. Each run makes one hidden `.pbfhogg-run-*` directory in it and removes it
    /// at the end. Default: the output's directory, or the current directory when there is
    /// no output file. Output staging is placed by --staging-dir, not by this flag.
    #[arg(long = "tmp-dir", value_name = "DIR")]
    tmp_dir: Option<PathBuf>,
}

/// What `-O`/`--overwrite` asks of an output.
const fn overwrite_policy(replace: bool) -> pbfhogg::Overwrite {
    if replace {
        pbfhogg::Overwrite::Replace
    } else {
        pbfhogg::Overwrite::Refuse
    }
}

#[derive(Args)]
struct OverwriteArg {
    /// Replace an output that already exists. Without it an existing output
    /// is refused before any work is done. A symlink is refused either way.
    #[arg(short = 'O', long)]
    overwrite: bool,
}

impl OverwriteArg {
    const fn intent(&self) -> pbfhogg::Overwrite {
        overwrite_policy(self.overwrite)
    }
}

/// `-O` and `--staging-dir` for a command whose output is optional (stdout
/// otherwise): without `-o` there is no output to replace or stage, so
/// either alone is refused.
#[derive(Args)]
struct OverwriteOutputArg {
    /// Replace an output that already exists. Without it an existing output
    /// is refused before any work is done. A symlink is refused either way.
    /// Requires -o: stdout is never replaced.
    #[arg(short = 'O', long, requires = "output")]
    overwrite: bool,
    /// Directory to stage the output in instead of beside it. It must exist,
    /// be on the same mount as the output's directory, and not be or contain
    /// that directory.
    /// A run killed outright leaves its staging entry there and nowhere
    /// else, so a caller that gives each run a private directory can remove
    /// it once the run has stopped. Requires -o
    #[arg(long = "staging-dir", value_name = "DIR", requires = "output")]
    staging_dir: Option<PathBuf>,
}

impl OverwriteOutputArg {
    const fn intent(&self) -> pbfhogg::Overwrite {
        overwrite_policy(self.overwrite)
    }

    /// The optional output, checked and staged before any work is done.
    fn open(
        &self,
        output: Option<&std::path::Path>,
        host: &pbfhogg::host::Host,
    ) -> Result<Option<pbfhogg::Output>, Box<dyn std::error::Error>> {
        Ok(output
            .map(|path| {
                pbfhogg::Output::with_staging(
                    path,
                    self.intent(),
                    pbfhogg::Staging::dir(self.staging_dir.as_deref()),
                    &host.diagnostics,
                )
            })
            .transpose()?)
    }
}

/// A command-line refusal found after clap parsed the arguments: a rule
/// clap cannot express (one that depends on a flag's value, or on the input
/// kind sniffed from the file), rendered by clap so it reads like clap's own
/// errors and exits like them, with [`ExitStatus::Usage`]. Raised before
/// any output is reserved or opened and before any scratch exists, whether
/// in `validate_command` or while a dispatch arm resolves its options (the
/// latter inside the CLI command interval).
#[derive(Debug)]
struct UsageError(clap::Error);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0.render())
    }
}

impl std::error::Error for UsageError {}

/// A [`UsageError`] for the subcommand at `path` (`["inspect", "tags"]`).
fn usage(path: &[&str], message: impl std::fmt::Display) -> Box<dyn std::error::Error> {
    // Built first, so the subcommand's usage line carries its full name
    // (`pbfhogg inspect tags`).
    let mut cmd = cli_command();
    cmd.build();
    for name in path {
        let Some(sub) = cmd.find_subcommand(name).cloned() else {
            break;
        };
        cmd = sub;
    }
    Box::new(UsageError(
        cmd.error(clap::error::ErrorKind::ArgumentConflict, message),
    ))
}

/// The refusal of `-q, --quiet` beside a flag whose only effect is on output
/// a quiet run drops, `why` saying which. Worded like clap's own conflict
/// errors.
fn quiet_refused(path: &[&str], flag: &str, why: &str) -> Box<dyn std::error::Error> {
    usage(
        path,
        format!("the argument '--quiet' cannot be used with '{flag}': {why}"),
    )
}

/// A short flag a command used to have with a meaning that is not the
/// short's meaning in the one vocabulary every subcommand shares
/// (`docs/cli/commands.md`, "Short flags"). The letter stays reserved
/// on that command as a hidden argument whose only job is to refuse, naming
/// the long flag to spell instead, so an old command line never silently
/// means something else.
struct RetiredShort {
    /// Subcommand path, e.g. `["inspect", "tags"]`.
    path: &'static [&'static str],
    id: &'static str,
    short: char,
    /// The long flag the short used to stand for on this command.
    now: &'static str,
}

const RETIRED_SHORTS: &[RetiredShort] = &[
    RetiredShort {
        path: &["cat"],
        id: "retired-short-c",
        short: 'c',
        now: "--clean",
    },
    RetiredShort {
        path: &["extract"],
        id: "retired-short-c",
        short: 'c',
        now: "--config",
    },
    RetiredShort {
        path: &["extract"],
        id: "retired-short-s",
        short: 's',
        now: "--simple",
    },
    RetiredShort {
        path: &["renumber"],
        id: "retired-short-s",
        short: 's',
        now: "--start-id",
    },
    RetiredShort {
        path: &["getparents"],
        id: "retired-short-s",
        short: 's',
        now: "--add-self",
    },
    RetiredShort {
        path: &["inspect", "tags"],
        id: "retired-short-s",
        short: 's',
        now: "--sort",
    },
    RetiredShort {
        path: &["inspect"],
        id: "retired-short-e",
        short: 'e',
        now: "--extended",
    },
    RetiredShort {
        path: &["tags-filter"],
        id: "retired-short-t",
        short: 't',
        now: "--remove-tags",
    },
    RetiredShort {
        path: &["getid"],
        id: "retired-short-t",
        short: 't',
        now: "--remove-tags",
    },
    RetiredShort {
        path: &["tags-filter"],
        id: "retired-short-i",
        short: 'i',
        now: "--invert-match",
    },
];

/// The value parser of a retired short: it refuses whatever it is given.
#[derive(Clone)]
struct RetiredShortParser {
    short: char,
    now: &'static str,
}

impl clap::builder::TypedValueParser for RetiredShortParser {
    type Value = String;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        _arg: Option<&clap::Arg>,
        _value: &std::ffi::OsStr,
    ) -> Result<String, clap::Error> {
        Err(cmd.clone().error(
            clap::error::ErrorKind::UnknownArgument,
            format!(
                "-{} no longer stands for {} on this command (every short flag now has \
                 one meaning across all subcommands); spell it {}",
                self.short, self.now, self.now
            ),
        ))
    }
}

impl RetiredShort {
    fn arg(&self) -> clap::Arg {
        // `Set` with an optional value: the parser runs whether the letter is
        // given bare (`-s`) or with the value it used to take (`-s 5`), and
        // never when the letter is absent (no default value is parsed).
        clap::Arg::new(self.id)
            .short(self.short)
            .hide(true)
            .action(clap::ArgAction::Set)
            .num_args(0..=1)
            .default_missing_value("")
            .value_parser(RetiredShortParser {
                short: self.short,
                now: self.now,
            })
    }
}

fn mut_subcommand_at(
    cmd: clap::Command,
    path: &[&str],
    f: &dyn Fn(clap::Command) -> clap::Command,
) -> clap::Command {
    match path {
        [] => f(cmd),
        [name, rest @ ..] => cmd.mut_subcommand(*name, |sub| mut_subcommand_at(sub, rest, f)),
    }
}

/// A long flag renamed to a different spelling. The old spelling stays as a
/// hidden argument whose only job is to refuse, naming the new flag.
struct RetiredLong {
    path: &'static [&'static str],
    id: &'static str,
    long: &'static str,
    now: &'static str,
}

const RETIRED_LONGS: &[RetiredLong] = &[RetiredLong {
    path: &["getid"],
    id: "retired-long-verbose-ids",
    long: "verbose-ids",
    now: "-v, --verbose",
}];

#[derive(Clone)]
struct RetiredLongParser {
    long: &'static str,
    now: &'static str,
}

impl clap::builder::TypedValueParser for RetiredLongParser {
    type Value = String;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        _arg: Option<&clap::Arg>,
        _value: &std::ffi::OsStr,
    ) -> Result<String, clap::Error> {
        Err(cmd.clone().error(
            clap::error::ErrorKind::UnknownArgument,
            format!(
                "--{} was renamed (every command spells \"say more\" the same way); \
                 spell it {}",
                self.long, self.now
            ),
        ))
    }
}

impl RetiredLong {
    fn arg(&self) -> clap::Arg {
        clap::Arg::new(self.id)
            .long(self.long)
            .hide(true)
            .action(clap::ArgAction::Set)
            .num_args(0..=1)
            .default_missing_value("")
            .value_parser(RetiredLongParser {
                long: self.long,
                now: self.now,
            })
    }
}

pub use io_reach::Direct;

/// The O_DIRECT directions the reach table claims for a subcommand path,
/// `None` for a path it has no row for. The seam the CLI direct cells
/// check their coverage against; not an API.
#[doc(hidden)]
#[must_use]
pub fn direct_claim(path: &[&str]) -> Option<Direct> {
    io_reach::direct_claim(path)
}

/// The command tree production parses: the derived one, plus the retired
/// shorts and longs.
#[must_use]
pub fn cli_command() -> clap::Command {
    let mut cmd = <Cli as clap::CommandFactory>::command();
    for retired in RETIRED_LONGS {
        cmd = mut_subcommand_at(cmd, retired.path, &|sub| sub.arg(retired.arg()));
    }
    for retired in RETIRED_SHORTS {
        cmd = mut_subcommand_at(cmd, retired.path, &|sub| sub.arg(retired.arg()));
    }
    for reach in io_reach::REACH {
        cmd = mut_subcommand_at(cmd, reach.path, &|sub| {
            if sub.get_arguments().any(|arg| arg.get_id() == "direct_io") {
                sub.mut_arg("direct_io", |arg| arg.help(reach.help()))
            } else {
                sub
            }
        });
    }
    cmd
}

/// tags-filter's input kind and its checked expressions, as validation
/// resolved them.
type TagsFilterPlan = (InputKind, Vec<TagExpression>);

/// Whether `id` was given on the command line of subcommand `name`, as
/// opposed to taking its default.
fn given(matches: &clap::ArgMatches, name: &str, id: &str) -> bool {
    matches
        .subcommand_matches(name)
        .and_then(|sub| sub.value_source(id))
        == Some(clap::parser::ValueSource::CommandLine)
}

/// The flag rules clap cannot express, one function per command that has
/// any. They run before any input is opened, except tags-filter's OSC-mode
/// rules when the input kind is autodetected: those need the kind, which the
/// four-byte sniff (the read that has always decided it) provides.
///
/// The rule behind every refusal: a flag the command line itself makes
/// ineffective is refused. A fallback the host or the input selects at run
/// time (an unindexed input taking a sequential path, a one-core host) is
/// not grounds for refusal: the same command line would then be valid on one
/// machine or file and invalid on another.
///
/// Returns tags-filter's resolved input kind and checked expressions (the
/// expressions, and an `-e` file, are read before the kind sniff opens the
/// input).
fn validate_command(
    command: &Command,
    matches: &clap::ArgMatches,
    quiet: bool,
    host: &pbfhogg::host::Host,
) -> Result<Option<TagsFilterPlan>, Box<dyn std::error::Error>> {
    match command {
        Command::TagsFilter { .. } => validate_tags_filter(command, matches, host).map(Some),
        Command::Export {
            resolve_way_locations: true,
            type_filter,
            ..
        } if *type_filter != Some(ExportKinds::Ways) => Err(usage(
            &["export"],
            "--resolve-way-locations requires --type way",
        )),
        Command::Diff { .. } => validate_diff(command, quiet).map(|()| None),
        // `-q` is global, so its conflicts are checked here rather than by
        // clap: a clap conflict on a global flag is not seen when the flag is
        // given before the subcommand.
        Command::Getid {
            verbose_ids: true, ..
        } if quiet => Err(quiet_refused(
            &["getid"],
            "--verbose",
            "it only prints the requested and missing IDs, which a quiet run drops",
        )),
        Command::AddLocationsToWays {
            index_type, force, ..
        } => {
            let index_type = index_type
                .resolve()
                .map_err(|e| usage(&["add-locations-to-ways"], e))?;
            if *force && index_type == LocationIndex::External {
                return Err(usage(
                    &["add-locations-to-ways"],
                    "--force has no effect with --index-type external, which requires indexed \
                     input whatever --force says (its ID bucket ranges come from per-blob \
                     indexdata)",
                ));
            }
            Ok(None)
        }
        Command::Degrade {
            unsort,
            unsort_intra,
            elements_per_blob,
            ..
        } if elements_per_blob.get() < degrade_min_cap(*unsort, *unsort_intra) => Err(usage(
            &["degrade"],
            if *unsort_intra {
                "--unsort-intra needs --elements-per-blob >= 2: an intra-blob inversion requires \
                 at least two same-kind elements inside one output block"
            } else {
                "--unsort needs --elements-per-blob >= 2: single-element blobs of distinct IDs \
                 never have overlapping ranges, so a cap of 1 cannot produce the overlap"
            },
        )),
        Command::Check { .. } => validate_check(command, matches, quiet).map(|()| None),
        // A quiet `inspect --indexed` prints nothing: its answer is the exit
        // code, as for check and diff.
        Command::Inspect {
            indexed: true,
            json: true,
            ..
        } if quiet => Err(quiet_refused(
            &["inspect"],
            "--json",
            "it only shapes the --indexed verdict line, which a quiet run does not print",
        )),
        Command::MergeChanges { .. } => validate_merge_changes(command).map(|()| None),
        _ => Ok(None),
    }
}

/// The OSC output name, and `--tmp-dir` only where the run may write
/// scratch: output produced for a later input while an earlier one is
/// still being written. The first reason that rules that out is named.
fn validate_merge_changes(command: &Command) -> Result<(), Box<dyn std::error::Error>> {
    let Command::MergeChanges {
        changes,
        output,
        simplify,
        jobs,
        tmp,
        ..
    } = command
    else {
        return Ok(());
    };
    validate_osc_output(&["merge-changes"], &output.output)?;
    if tmp.tmp_dir.is_none()
        || command_paths::merge_changes_writes_scratch(*simplify, changes.len(), *jobs)
    {
        return Ok(());
    }
    let why = if *simplify {
        "--simplify writes no scratch files"
    } else if changes.len() == 1 {
        "a single input writes no scratch files: its output goes straight to the output file"
    } else {
        "-j 1 writes no scratch files: it reads one input at a time, each after the one before \
         it is written"
    };
    Err(usage(
        &["merge-changes"],
        format!(
            "--tmp-dir is only valid with several inputs, without --simplify and not at -j 1: {why}"
        ),
    ))
}

/// The name rule every OSC producer shares: `.osc` is written plain,
/// `.osc.gz` gzipped, anything else is a usage error before any work.
fn validate_osc_output(
    path: &[&str],
    output: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    pbfhogg::changes::output_is_gzip(output)
        .map(|_| ())
        .map_err(|e| usage(path, e))
}

/// The refusal of `--force` on a command line whose run would not refuse
/// unindexed input (it skips no blob on indexdata), which the expressions,
/// not clap, decide.
fn force_refused(path: &[&str]) -> Box<dyn std::error::Error> {
    usage(
        path,
        "the argument '--force' has no effect here: this configuration accepts unindexed \
         input without it",
    )
}

/// tags-filter's switches that shape its library options.
#[derive(Clone, Copy)]
struct TagsFilterFlags {
    omit_referenced: bool,
    remove_tags: bool,
    invert_match: bool,
    distrust_metadata: bool,
    direct_io: bool,
    force: bool,
}

/// The library options a PBF tags-filter run executes, built in one place so
/// the `--force` check in `validate_tags_filter` asks about exactly the run
/// the dispatch makes.
fn tags_filter_options(
    flags: TagsFilterFlags,
    compression: Compression,
    jobs: pbfhogg::Parallelism,
    header: HeaderOverrides,
) -> FilterByTagsOptions {
    // Clap has refused `-R` beside `--remove-tags` or an explicit `-j`, so
    // `-R` drops nothing here.
    FilterByTagsOptions {
        references: if flags.omit_referenced {
            References::Omit
        } else if flags.remove_tags {
            References::IncludeWithoutTags
        } else {
            References::Include
        },
        invert: flags.invert_match,
        parallelism: jobs,
        distrust_blob_indexes: flags.distrust_metadata,
        compression,
        backend: output_backend(flags.direct_io, false),
        direct_reads: flags.direct_io,
        allow_unindexed: flags.force,
        header,
    }
}

fn validate_tags_filter(
    command: &Command,
    matches: &clap::ArgMatches,
    host: &pbfhogg::host::Host,
) -> Result<(InputKind, Vec<TagExpression>), Box<dyn std::error::Error>> {
    let Command::TagsFilter {
        file,
        expressions_file,
        expressions,
        input_kind,
        omit_referenced,
        invert_match,
        remove_tags,
        distrust,
        io,
        force,
        header,
        output,
        compression,
        jobs,
        ..
    } = command
    else {
        return Ok((InputKind::Pbf, Vec::new()));
    };
    // The expressions first: they need no input, and the sniff below opens it.
    let expressions = filter_expressions(expressions_file.as_deref(), expressions)?;
    // `--force` where the PBF run would not refuse unindexed input is
    // ineffective, and the options alone settle that, so it is refused
    // before the sniff. (On OSC input `--force` is refused below either way.)
    if *force {
        let opts = tags_filter_options(
            TagsFilterFlags {
                omit_referenced: *omit_referenced,
                remove_tags: *remove_tags,
                invert_match: *invert_match,
                distrust_metadata: distrust.distrust_metadata,
                direct_io: io.direct_io,
                force: *force,
            },
            compression.compression,
            *jobs,
            HeaderOverrides::default(),
        );
        if !opts.requires_indexdata(&expressions) {
            return Err(force_refused(&["tags-filter"]));
        }
    }
    let kind = input_kind.unwrap_or_else(|| detect_input_kind(file, host));
    if matches!(kind, InputKind::Pbf) {
        return Ok((kind, expressions));
    }
    let how = if input_kind.is_some() {
        "selected by --input-kind osc"
    } else {
        "detected from the file; pass --input-kind pbf if it is a PBF"
    };
    // Each flag that only means something for a PBF: an OSC is XML, with no
    // blobs, no indexdata and no PBF header. `-j` is not among them: it sizes
    // the OSC filter's workers too.
    let refused: [(bool, &str, &str); 8] = [
        (
            *omit_referenced,
            "-R/--omit-referenced",
            "OSC filtering keeps direct matches only",
        ),
        (
            *invert_match,
            "--invert-match",
            "the OSC filter has no inverted mode",
        ),
        (
            *remove_tags,
            "--remove-tags",
            "the OSC filter emits no referenced objects",
        ),
        (
            distrust.distrust_metadata,
            "--distrust-metadata",
            "OSC input carries no blob metadata",
        ),
        (
            header.is_set(),
            "--generator/--output-header",
            "OSC output has no PBF header",
        ),
        (
            given(matches, "tags-filter", "compression"),
            "--compression",
            "OSC output is not a PBF; its framing comes from the output name",
        ),
        (
            io.direct_io,
            "--direct-io",
            "the OSC path reads and writes through buffered I/O",
        ),
        (*force, "--force", "OSC input has no indexdata to require"),
    ];
    if let Some((_, flag, why)) = refused.iter().find(|(set, _, _)| *set) {
        return Err(usage(
            &["tags-filter"],
            format!("{flag} is not valid in OSC mode ({how}): {why}"),
        ));
    }
    validate_osc_output(&["tags-filter"], &output.output)?;
    Ok((kind, expressions))
}

fn validate_diff(command: &Command, quiet: bool) -> Result<(), Box<dyn std::error::Error>> {
    let Command::Diff {
        suppress_common,
        verbose,
        osmium_summary,
        output,
        type_filter,
        locations,
        format,
        increment_version,
        update_timestamp,
        tmp,
        ..
    } = command
    else {
        return Ok(());
    };
    let refuse = |message: &str| Err(usage(&["diff"], message));
    match format {
        DiffFormat::Osc => {
            // Deliberately require output before rejecting text-only flags.
            // `-q` is not one: it is global, and a quiet OSC diff writes its
            // output like any other command, without the summary.
            let Some(output) = output else {
                return refuse("--output is required with --format osc");
            };
            for (set, flag) in [
                (*suppress_common, "--suppress-common"),
                (*verbose, "--verbose"),
                (*osmium_summary, "--osmium-summary"),
                (type_filter.is_some(), "--type"),
                // OSC cannot carry a way-coordinate change.
                (*locations, "--locations"),
            ] {
                if set {
                    return refuse(&format!("{flag} is not valid with --format osc"));
                }
            }
            validate_osc_output(&["diff"], output)?;
        }
        DiffFormat::Text => {
            for (set, flag) in [
                (*increment_version, "--increment-version"),
                (*update_timestamp, "--update-timestamp"),
            ] {
                if set {
                    return refuse(&format!("{flag} is only valid with --format osc"));
                }
            }
            // A quiet text diff discards its text and summary: its answer is
            // the exit code. The flags that only shape them are refused.
            if quiet {
                for (set, flag, why) in [
                    (
                        output.is_some(),
                        "--output",
                        "a quiet text diff writes no diff text",
                    ),
                    (
                        tmp.tmp_dir.is_some(),
                        "--tmp-dir",
                        "a text diff writes no scratch files",
                    ),
                    (
                        *suppress_common,
                        "--suppress-common",
                        "it only shapes the diff text, which a quiet diff discards",
                    ),
                    (
                        *verbose,
                        "--verbose",
                        "it only shapes the diff text, which a quiet diff discards",
                    ),
                    (
                        *osmium_summary,
                        "--osmium-summary",
                        "it only shapes the summary, which a quiet diff drops",
                    ),
                ] {
                    if set {
                        return Err(quiet_refused(&["diff"], flag, why));
                    }
                }
            }
            // A text diff's workers hand their text straight to the output
            // at any -j, so it writes no scratch. (`--format osc` keeps its
            // per-action fragments, so it keeps --tmp-dir.)
            if tmp.tmp_dir.is_some() {
                return refuse(
                    "--tmp-dir is only valid with --format osc: a text diff writes no \
                     scratch files",
                );
            }
        }
    }
    Ok(())
}

fn validate_check(
    command: &Command,
    matches: &clap::ArgMatches,
    quiet: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let Command::Check {
        ids,
        refs,
        index,
        locations,
        agreement,
        check_relations,
        show_ids,
        full,
        type_filter,
        json,
        io,
        ..
    } = command
    else {
        return Ok(());
    };
    // A quiet check prints no report: its answer is the exit code. The flags
    // that only shape the report are refused, first, as clap refused them
    // when `--quiet` was check's own flag.
    if quiet {
        for (set, flag) in [
            (*json, "--json"),
            (*show_ids, "--show-ids"),
            (given(matches, "check", "max_errors"), "--max-errors"),
        ] {
            if set {
                return Err(quiet_refused(
                    &["check"],
                    flag,
                    "it only shapes the report, which a quiet check does not print",
                ));
            }
        }
    }
    // With no selector the --ids + --refs pair runs; --index or --locations
    // alone runs only that verification.
    let any_selector = *ids || *refs || *index || *locations;
    let run_ids = *ids || !any_selector;
    let run_refs = *refs || !any_selector;
    let refuse = |message: &str| Err(usage(&["check"], message));
    if *agreement && !*locations {
        return refuse("--agreement requires --locations");
    }
    // Name what the user can do from the command line they gave: add the
    // selector, or drop every selector to get the default pair.
    if !run_ids {
        if *full {
            return refuse(
                "--full applies to the ID check: add --ids, or pass no selector \
                 to run the default --ids + --refs pair",
            );
        }
        if type_filter.is_some() {
            return refuse(
                "--type applies to the ID check: add --ids, or pass no selector \
                 to run the default --ids + --refs pair",
            );
        }
    }
    if !run_refs {
        if *check_relations {
            return refuse(
                "--check-relations applies to the ref check: add --refs, or pass \
                 no selector to run the default --ids + --refs pair",
            );
        }
        if *show_ids {
            return refuse(
                "--show-ids applies to the ref check: add --refs, or pass no \
                 selector to run the default --ids + --refs pair",
            );
        }
    }
    // The ID, index and location checks each retain up to --max-errors
    // details; the ref check retains them only under --show-ids. With the
    // ref check alone and no --show-ids an explicit cap reaches nothing (the
    // default reaches nothing too, and is not a request). After the quiet
    // refusal, which would refuse the --show-ids named here.
    if given(matches, "check", "max_errors")
        && run_refs
        && !run_ids
        && !*index
        && !*locations
        && !*show_ids
    {
        return refuse(
            "--max-errors caps the violation details a check retains, and the ref check \
             retains them only under --show-ids: add --show-ids, add --ids, --index or \
             --locations, or omit --max-errors",
        );
    }
    // O_DIRECT reaches the ID check's front read (a pinned input included)
    // and the index check's reader. The ref and location checks read
    // through parallel unaligned preads, buffered, so with neither of the
    // other two selected the flag reaches nothing. A selection that holds
    // either takes it and gives it to the checks that read it, with no note
    // about the rest, as --max-errors does: the per-check reach is in the
    // check flag table and the capability matrix. The plain bool has no
    // default, so its value is its presence; a build without the feature
    // refused it while parsing.
    if io.direct_io && !run_ids && !*index {
        return refuse(
            "--direct-io applies only to the ID check's front read and --index; --refs \
             and --locations use buffered parallel unaligned preads: add --ids or \
             --index, or omit --direct-io",
        );
    }
    Ok(())
}

/// Every free-form flag is parsed here at the argument boundary, by its
/// `value_parser`, into the typed value the library consumes, so a malformed
/// value is refused before any input is opened. Nothing downstream re-parses
/// a flag string: `run_*` takes `Compression`, `TypeFilter`, `Bbox`,
/// `StartIds` and friends, not `&str`. The exceptions are values that only
/// mean something together with another flag (positional IDs depend on
/// `--default-type`) or that live in a file the flag names (expression
/// files, `--polygon`, `--config`): those are checked by the command's
/// validation step, still before the command's main input is opened.
fn parse_type_filter(value: &str) -> Result<TypeFilter, String> {
    value.parse::<TypeFilter>().map_err(|e| e.to_string())
}

/// `--type` on a command that acts on one element kind: the shared
/// comma-list grammar, refusing a list of more than one kind.
fn parse_single_type(value: &str) -> Result<TypeFilter, String> {
    let filter = parse_type_filter(value)?;
    if filter.count() != 1 {
        return Err(format!(
            "this command acts on one element type, so --type takes exactly one of \
             node, way, or relation (got '{value}')"
        ));
    }
    Ok(filter)
}

/// `--type` on export: the shared grammar, refusing `relation`, which export
/// cannot write. `node,way` is both kinds, i.e. no restriction.
fn parse_export_type(value: &str) -> Result<ExportKinds, String> {
    let filter = parse_type_filter(value)?;
    if filter.relations {
        return Err(format!(
            "export cannot export relations, so --type takes node, way, or node,way \
             (got '{value}')"
        ));
    }
    Ok(match (filter.nodes, filter.ways) {
        (true, false) => ExportKinds::Nodes,
        (false, true) => ExportKinds::Ways,
        _ => ExportKinds::NodesAndWays,
    })
}

fn parse_compression(value: &str) -> Result<Compression, String> {
    value.parse::<Compression>().map_err(|e| e.to_string())
}

fn parse_bbox(value: &str) -> Result<pbfhogg::geo::Bbox, String> {
    value.parse().map_err(|e: pbfhogg::Error| e.to_string())
}

/// An element cap (`repack` and `degrade` `--elements-per-blob`): non-zero by
/// type in the library, so zero is refused here, where the flag can be named.
fn parse_element_cap(value: &str) -> Result<std::num::NonZeroUsize, String> {
    match value.parse::<usize>() {
        Ok(cap) => std::num::NonZeroUsize::new(cap).ok_or_else(|| "must be > 0".to_owned()),
        Err(_) => Err(format!("'{value}' is not an element count")),
    }
}

fn parse_drop_ids(value: &str) -> Result<DropSpec, String> {
    DropSpec::parse(value).map_err(|e| e.to_string())
}

fn parse_output_header(value: &str) -> Result<pbfhogg::OutputHeaderEntry, String> {
    value
        .parse::<pbfhogg::OutputHeaderEntry>()
        .map_err(|e| e.to_string())
}

/// `renumber --start-id`: one value for all three kinds, or
/// `node,way,relation`.
#[derive(Clone, Copy, Debug)]
struct StartIds {
    node: i64,
    way: i64,
    relation: i64,
}

fn parse_start_ids(value: &str) -> Result<StartIds, String> {
    let parse = |part: &str, what: &str| -> Result<i64, String> {
        part.trim()
            .parse()
            .map_err(|_| format!("invalid {what}start ID: {part}"))
    };
    let parts: Vec<&str> = value.split(',').collect();
    match parts[..] {
        [one] => {
            let id = parse(one, "")?;
            Ok(StartIds {
                node: id,
                way: id,
                relation: id,
            })
        }
        [node, way, relation] => Ok(StartIds {
            node: parse(node, "node ")?,
            way: parse(way, "way ")?,
            relation: parse(relation, "relation ")?,
        }),
        _ => {
            Err("must be a single value or 3 comma-separated values (node,way,relation)".to_owned())
        }
    }
}

/// The one help text of `-j/--jobs`, on every command that has it.
const JOBS_HELP: &str = "Worker threads: 0 (default) sizes the worker pools automatically, \
     1 runs one worker (the sequential path where there is one), N caps the worker pools at N threads";

/// `-j/--jobs`: `0` is auto, any other count a cap.
fn parse_jobs(value: &str) -> Result<pbfhogg::Parallelism, String> {
    value
        .parse::<usize>()
        .map(pbfhogg::Parallelism::from_jobs)
        .map_err(|_| format!("'{value}' is not a worker count (0 for automatic, or N >= 1)"))
}

/// The one help text of `--force`, on every command that has it.
const FORCE_HELP: &str = "Proceed on input without blob-level indexdata, which this command \
     would otherwise refuse, through its slower fallback path";

/// A switch that asks for a platform feature this build may lack. Refused
/// while the arguments are parsed, as a usage error, rather than when a
/// reader or writer is first opened - which on some commands comes minutes
/// into the run.
#[derive(Clone)]
struct CompiledSwitch {
    backend: OutputBackend,
    flag: &'static str,
    feature: &'static str,
}

impl clap::builder::TypedValueParser for CompiledSwitch {
    type Value = bool;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        _arg: Option<&clap::Arg>,
        value: &std::ffi::OsStr,
    ) -> Result<bool, clap::Error> {
        let on = value == "true";
        if on && !self.backend.is_compiled() {
            return Err(cmd.clone().error(
                clap::error::ErrorKind::ArgumentConflict,
                format!(
                    "{} requires the {} feature, which this build was compiled without",
                    self.flag, self.feature
                ),
            ));
        }
        Ok(on)
    }
}

const fn direct_io_switch() -> CompiledSwitch {
    CompiledSwitch {
        backend: OutputBackend::Direct,
        flag: "--direct-io",
        feature: "linux-direct-io",
    }
}

const fn io_uring_switch() -> CompiledSwitch {
    CompiledSwitch {
        backend: OutputBackend::Uring,
        flag: "--io-uring",
        feature: "linux-io-uring",
    }
}

/// The output backend the switches ask for. `--io-uring` decides the output
/// where both are given, and `--direct-io` then only the reads; without
/// either, the command writes the way it does by default.
const fn output_backend(direct_io: bool, io_uring: bool) -> Option<OutputBackend> {
    if io_uring {
        Some(OutputBackend::Uring)
    } else if direct_io {
        Some(OutputBackend::Direct)
    } else {
        None
    }
}

#[derive(Args)]
struct CompressionArg {
    /// Compression: none, zlib (default), zstd. Append :LEVEL for custom (e.g. zlib:9, zstd:19)
    #[arg(long, default_value = "zlib", value_parser = parse_compression)]
    compression: Compression,
}

#[derive(Args)]
struct DirectIoArg {
    /// Use O_DIRECT to bypass page cache (requires linux-direct-io feature)
    #[arg(long, value_parser = direct_io_switch())]
    direct_io: bool,
}

#[derive(Args)]
struct DistrustMetadataArg {
    /// Ignore per-blob sidecar metadata (indexdata, tag index) and decode every
    /// blob. Slower, but the answer then depends only on element data.
    #[arg(long = "distrust-metadata")]
    distrust_metadata: bool,
}

#[derive(Args)]
struct ForceArg {
    #[arg(long, help = FORCE_HELP)]
    force: bool,
}

#[derive(Args)]
struct UringArg {
    /// Use io_uring for output I/O (requires linux-io-uring feature)
    #[arg(long, value_parser = io_uring_switch())]
    io_uring: bool,
}

#[derive(Args)]
struct HeaderOverrideArg {
    /// Override the writing program name in the output header
    #[arg(long)]
    generator: Option<String>,
    #[arg(
        long = "output-header",
        value_name = "KEY=VALUE",
        help = "Set output header fields.",
        long_help = pbfhogg::HeaderOverrides::output_header_help(),
        value_parser = parse_output_header
    )]
    output_headers: Vec<pbfhogg::OutputHeaderEntry>,
}

impl HeaderOverrideArg {
    fn overrides(self) -> HeaderOverrides {
        HeaderOverrides::from_entries(self.generator, self.output_headers)
    }

    fn is_set(&self) -> bool {
        self.generator.is_some() || !self.output_headers.is_empty()
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum DiffFormat {
    Text,
    Osc,
}

#[derive(Clone, Copy, ValueEnum)]
enum InputKind {
    Pbf,
    Osc,
}

#[derive(Clone, Copy, ValueEnum)]
enum DefaultTypeArg {
    Node,
    Way,
    Relation,
}

impl From<DefaultTypeArg> for ElementKind {
    fn from(arg: DefaultTypeArg) -> Self {
        match arg {
            DefaultTypeArg::Node => Self::Node,
            DefaultTypeArg::Way => Self::Way,
            DefaultTypeArg::Relation => Self::Relation,
        }
    }
}

/// `digest --form`: which canonical form the report is in.
#[derive(Clone, Copy, ValueEnum)]
enum DigestForm {
    Full,
    Content,
    ContentLocations,
}

impl From<DigestForm> for pbfhogg::inspect::DigestForm {
    fn from(arg: DigestForm) -> Self {
        match arg {
            DigestForm::Full => Self::Full,
            DigestForm::Content => Self::Content,
            DigestForm::ContentLocations => Self::ContentLocations,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum ExportFormatArg {
    Geojsonseq,
    Geojson,
}

/// Metadata attribute accepted by `--clean`. The set is closed, so it is
/// a `ValueEnum` rather than a string matched in a helper: `--help`
/// enumerates it and shell completion knows it.
#[derive(Clone, Copy, ValueEnum)]
enum CleanAttrArg {
    Version,
    Changeset,
    Timestamp,
    Uid,
    User,
}

fn clean_attrs(attrs: &[CleanAttrArg]) -> CleanAttrs {
    let mut clean = CleanAttrs::default();
    for attr in attrs {
        match attr {
            CleanAttrArg::Version => clean.version = true,
            CleanAttrArg::Changeset => clean.changeset = true,
            CleanAttrArg::Timestamp => clean.timestamp = true,
            CleanAttrArg::Uid => clean.uid = true,
            CleanAttrArg::User => clean.user = true,
        }
    }
    clean
}

/// Node-index strategy for `add-locations-to-ways`.
///
/// `Dense` is hidden rather than absent: it was a real value until it was
/// removed, and a user carrying an old command line deserves the pointer
/// at `sparse` instead of a bare "invalid value". Repository search cannot
/// establish whether downstream command lines still use it.
#[derive(Clone, Copy, ValueEnum)]
enum IndexTypeArg {
    Auto,
    Sparse,
    External,
    #[value(hide = true)]
    Dense,
}

impl IndexTypeArg {
    fn resolve(self) -> Result<LocationIndex, Box<dyn std::error::Error>> {
        match self {
            Self::Auto => Ok(LocationIndex::Auto),
            Self::Sparse => Ok(LocationIndex::Sparse),
            Self::External => Ok(LocationIndex::External),
            // Kept so that the old value is refused with a pointer to what
            // replaced it, instead of as unknown.
            Self::Dense => Err(
                "index type 'dense' was removed in favor of 'sparse'. Sparse \
                 (rank-indexed flat) is faster than dense at every measured \
                 scale and works in regimes dense doesn't. Use 'sparse' \
                 instead. For this command, pass --index-type sparse."
                    .into(),
            ),
        }
    }
}

/// `count` and `name` were accepted as shorthands by the hand-written
/// parser this replaced. They stay as hidden aliases because repository
/// search cannot establish whether downstream command lines still use them.
#[derive(Clone, Copy, ValueEnum)]
enum TagSortArg {
    #[value(alias = "count")]
    CountDesc,
    CountAsc,
    #[value(alias = "name")]
    NameAsc,
    NameDesc,
}

impl From<TagSortArg> for TagCountOrder {
    fn from(value: TagSortArg) -> Self {
        match value {
            TagSortArg::CountDesc => Self::CountDesc,
            TagSortArg::CountAsc => Self::CountAsc,
            TagSortArg::NameAsc => Self::NameAsc,
            TagSortArg::NameDesc => Self::NameDesc,
        }
    }
}

#[derive(Subcommand)]
enum Command {
    /// Concatenate PBF files with optional type filtering
    #[command(group(
        clap::ArgGroup::new("cat_indexed_paths")
            .args(["type_filter", "dedupe"])
            .multiple(true)
    ))]
    Cat {
        /// Input PBF files
        #[arg(required = true)]
        files: Vec<PathBuf>,
        #[command(flatten)]
        output: OutputArg,
        /// Strip metadata attribute (version, timestamp, changeset, uid, user).
        /// Can be specified multiple times, e.g. --clean changeset --clean uid
        #[arg(long = "clean", value_name = "ATTR", conflicts_with = "dedupe")]
        clean: Vec<CleanAttrArg>,
        /// Filter by element type (comma-separated: node, way, relation)
        #[arg(
            short = 't',
            long = "type",
            value_parser = parse_type_filter,
            conflicts_with = "dedupe"
        )]
        type_filter: Option<TypeFilter>,
        /// Sorted k-way merge with dedup by (type, id). Requires sorted inputs.
        #[arg(long)]
        dedupe: bool,
        /// Rewrite every data blob's indexdata and tagdata from its payload,
        /// keeping the payload and every other header field byte for byte:
        /// the repair for false indexdata. One input; refuses a block no
        /// single index can describe
        #[arg(
            long,
            conflicts_with_all = ["clean", "type_filter", "dedupe", "force", "generator", "output_headers"]
        )]
        reindex: bool,
        /// Decode and validate every data blob, and rewrite a blob refused
        /// for a repeated Info or DenseInfo into the message protobuf merges
        /// it into, instead of failing. Accepted blobs are written as plain
        /// cat writes them. With --type it needs --clean
        #[arg(long, conflicts_with_all = ["dedupe", "reindex"])]
        repair: bool,
        #[command(flatten)]
        compression: CompressionArg,
        #[command(flatten)]
        io: DirectIoArg,
        /// Use io_uring for output I/O (requires linux-io-uring feature).
        /// Supported by plain passthrough and --dedupe.
        #[arg(long, value_parser = io_uring_switch(), conflicts_with_all = ["clean", "type_filter", "repair", "reindex"])]
        io_uring: bool,
        /// Proceed on input without blob-level indexdata, which --type and
        /// --dedupe would otherwise refuse, through the slower fallback path.
        /// Plain cat adds the indexdata and --clean decodes every blob
        /// anyway, so neither refuses, and --force needs --type or --dedupe
        #[arg(long, requires = "cat_indexed_paths")]
        force: bool,
        #[command(flatten)]
        header: HeaderOverrideArg,
    },
    /// Sort PBF into standard order (nodes → ways → relations, by ID)
    Sort {
        /// Input PBF file
        file: PathBuf,
        #[command(flatten)]
        output: OutputArg,
        #[command(flatten)]
        compression: CompressionArg,
        #[command(flatten)]
        io: DirectIoArg,
        #[command(flatten)]
        uring: UringArg,
        #[command(flatten)]
        force: ForceArg,
        /// Believe no claim the input makes about itself (the header's
        /// Sort.Type_then_ID, indexdata, tagdata): decode every blob, rewrite
        /// any found out of order and reframe any whose indexdata or tagdata
        /// its payload contradicts. The repair for a file refused as unsorted.
        /// Needs no indexdata, so --force is not needed alongside it.
        #[arg(long = "distrust-metadata")]
        distrust_metadata: bool,
        #[command(flatten)]
        header: HeaderOverrideArg,
    },
    /// Re-encode a PBF with a different per-blob element cap.
    ///
    /// Element semantics, tags, refs, members, metadata, and DenseNodes
    /// encoding all round-trip. Output is type-sorted (nodes, ways,
    /// relations); the `Sort.Type_then_ID` flag is propagated when the
    /// input has it.
    ///
    /// Primary use case: producing same-corpus-different-encoding pairs
    /// for the blob-density measurement matrix. The cap applies both
    /// ways: a larger cap coalesces elements across input blobs, a
    /// smaller one splits them.
    Repack {
        /// Input PBF file
        file: PathBuf,
        #[command(flatten)]
        output: OutputArg,
        /// Per-blob element cap. The default matches the PBF interop
        /// convention; passing a small cap against a `planet.openstreetmap.org`-
        /// packed input (~228 k/blob) produces a Geofabrik-style packing.
        #[arg(
            long = "elements-per-blob",
            default_value_t = pbfhogg::write::DEFAULT_ELEMENT_CAP,
            value_parser = parse_element_cap
        )]
        elements_per_blob: std::num::NonZeroUsize,
        #[command(flatten)]
        compression: CompressionArg,
        #[command(flatten)]
        io: DirectIoArg,
        #[command(flatten)]
        uring: UringArg,
        #[command(flatten)]
        force: ForceArg,
        #[command(flatten)]
        header: HeaderOverrideArg,
    },
    /// Produce a valid-but-adversarial PBF by stripping properties or
    /// perturbing structure.
    ///
    /// At least one transformation flag is required. Flags compose, except
    /// `--unsort` and `--unsort-intra`, which are mutually exclusive.
    /// `--unsort` swaps elements across a block boundary when a kind has
    /// more than the block cap elements. `--unsort-intra` swaps the first
    /// two elements of each kind inside a block. Smaller kinds pass through.
    /// Used to produce inputs for benchmarking non-optimal code paths.
    #[command(group(
        clap::ArgGroup::new("degrade_transform")
            .args([
                "unsort", "unsort_intra", "strip_locations", "strip_indexdata",
                "strip_tagdata", "corrupt_tagdata", "corrupt_indexdata",
                "corrupt_indexdata_kind", "strip_bbox", "drop_ids",
            ])
            .multiple(true)
            .required(true)
    ))]
    #[command(group(
        clap::ArgGroup::new("degrade_decode")
            .args(["unsort", "unsort_intra", "strip_locations", "drop_ids"])
            .multiple(true)
    ))]
    Degrade {
        /// Input PBF file
        file: PathBuf,
        #[command(flatten)]
        output: OutputArg,
        /// Clear `Sort.Type_then_ID`; pack blobs to the cap so exactly one
        /// adjacent same-kind blob pair per kind has overlapping ID ranges
        /// (cross-blob overlap). Fires `sort`'s overlap-rewrite path. Needs
        /// `--elements-per-blob` of at least 2.
        #[arg(long, conflicts_with = "unsort_intra")]
        unsort: bool,
        /// Clear `Sort.Type_then_ID`; leave one same-kind blob per kind with
        /// an internal ID-order inversion but non-overlapping blob ranges
        /// (the intra-blob shape a range-only overlap check misses).
        #[arg(long = "unsort-intra")]
        unsort_intra: bool,
        /// Drop inline way-node coordinates (`LocationsOnWays`).
        #[arg(long)]
        strip_locations: bool,
        /// Clear `BlobHeader.indexdata` on every OsmData blob.
        #[arg(long)]
        strip_indexdata: bool,
        /// Clear `BlobHeader.tagdata` (the per-blob tag key index) on every
        /// OsmData blob, forcing `tags-filter`'s no-hint fallback path.
        /// Leaves `indexdata` intact - a tagdata-stripped file is still
        /// indexed.
        #[arg(long)]
        strip_tagdata: bool,
        /// Replace `BlobHeader.tagdata` on every OsmData blob with a
        /// tag index naming only pbfhogg:degrade:no-such-key. The payload
        /// is not checked, so this can match the actual key set. Header-only.
        #[arg(
            long = "corrupt-tagdata",
            conflicts_with_all = ["strip_tagdata", "degrade_decode"]
        )]
        corrupt_tagdata: bool,
        /// Change the count and raise the maximum ID up to the signed
        /// 64-bit limit. Requires readable indexdata on every data blob.
        #[arg(
            long = "corrupt-indexdata",
            conflicts_with_all = ["strip_indexdata", "degrade_decode"]
        )]
        corrupt_indexdata: bool,
        /// Rotate the element *kind* in every OsmData blob's
        /// `BlobHeader.indexdata` - node to way to relation to node - leaving
        /// count and ID range alone. Requires readable indexdata on every
        /// data blob. The kind is what per-kind blob
        /// schedules select on, so this is the corruption that makes a
        /// consumer skip a blob entirely rather than misreport it. Header-only.
        #[arg(
            long = "corrupt-indexdata-kind",
            conflicts_with_all = ["strip_indexdata", "degrade_decode"]
        )]
        corrupt_indexdata_kind: bool,
        /// Clear the `HeaderBlock.bbox` from the OSMHeader so the output
        /// declares no file-level bounding box. Header-only change; every
        /// OsmData blob passes through untouched.
        #[arg(long)]
        strip_bbox: bool,
        /// Drop exactly N distinct element IDs, every record of each, chosen
        /// deterministically from their kind, ID, and SEED. Format: N:SEED
        /// (for example 5000:42).
        #[arg(long = "drop-ids", value_name = "N:SEED", value_parser = parse_drop_ids)]
        drop_ids: Option<DropSpec>,
        /// Per-blob element cap on the decode path, the most elements any
        /// output data blob holds. Output blobs follow the input's blob
        /// boundaries, except under --unsort, which packs each kind
        /// continuously to the cap. Only the decode path re-encodes, so given
        /// explicitly it needs a decode-path flag
        // The default is not an explicit value and does not trip `requires`.
        #[arg(
            long = "elements-per-blob",
            default_value_t = pbfhogg::write::DEFAULT_ELEMENT_CAP,
            value_parser = parse_element_cap,
            requires = "degrade_decode"
        )]
        elements_per_blob: std::num::NonZeroUsize,
        /// Proceed on input without blob-level indexdata, which the decode
        /// path (--unsort, --unsort-intra, --strip-locations, --drop-ids)
        /// would otherwise refuse; it falls back to scanning every blob for
        /// every kind. --force requires a decode-path flag
        #[arg(long, requires = "degrade_decode")]
        force: bool,
        #[command(flatten)]
        compression: CompressionArg,
        #[command(flatten)]
        io: DirectIoArg,
        #[command(flatten)]
        uring: UringArg,
        #[command(flatten)]
        header: HeaderOverrideArg,
    },
    /// Renumber all element IDs sequentially, remapping cross-references.
    ///
    /// Input must be sorted. Negative IDs are renumbered like any other, in
    /// canonical order (0, then -1, -2, ..., then 1, 2, ...). A reference to
    /// an element absent from the input gets an ID outside its kind's
    /// renumbered range, one per absent ID.
    Renumber {
        /// Input PBF file (must be sorted)
        file: PathBuf,
        #[command(flatten)]
        output: OutputArg,
        /// Starting ID(s): single value or comma-separated node,way,relation.
        /// A positive start counts up, a negative one counts down; 0 means 1
        #[arg(
            long,
            default_value = "1",
            allow_hyphen_values = true,
            value_parser = parse_start_ids
        )]
        start_id: StartIds,
        /// Compression: none, zlib (level 6), zstd. Append :LEVEL for custom (e.g. zlib:9, zstd:19)
        #[arg(long, default_value = "zlib:1", value_parser = parse_compression)]
        compression: Compression,
        #[command(flatten)]
        io: DirectIoArg,
        #[command(flatten)]
        header: HeaderOverrideArg,
    },
    /// Filter elements by tag expressions.
    ///
    /// Default mode (without `-R`) resolves relation members transitively:
    /// matched relations pull in member ways, member nodes, nested member
    /// relations, and node refs of included ways.
    ///
    /// With `--input-kind osc`, filters an OSC change file instead, always
    /// preserving deletions, creates and modifies with `visible="false"`
    /// included. Flags that only mean something for a PBF are refused in OSC
    /// mode.
    #[command(group(
        clap::ArgGroup::new("tags_filter_expressions")
            .args(["expressions", "expressions_file"])
            .multiple(true)
            .required(true)
    ))]
    TagsFilter {
        /// Input file (PBF or OSC)
        file: PathBuf,
        #[command(flatten)]
        output: OutputArg,
        // Deliberately keep the extension-default help contract alongside the
        // four-byte sniff. Promising stricter content detection misstates fallback.
        /// Input kind override: pbf or osc (autodetect from extension by default)
        #[arg(long = "input-kind")]
        input_kind: Option<InputKind>,
        /// Omit referenced objects (faster, single pass, direct matches only)
        #[arg(short = 'R', long = "omit-referenced", conflicts_with_all = ["remove_tags", "jobs"])]
        omit_referenced: bool,
        /// Invert match: exclude matching objects, keep non-matching
        #[arg(long = "invert-match")]
        invert_match: bool,
        /// Remove tags from referenced objects not directly matched (not with -R)
        #[arg(long = "remove-tags")]
        remove_tags: bool,
        /// Read filter expressions from file (one per line, # comments)
        #[arg(short = 'e', long = "expressions")]
        expressions_file: Option<PathBuf>,
        /// Tag filter expressions (e.g. "highway=primary", "amenity", "w/building=yes")
        expressions: Vec<String>,
        #[command(flatten)]
        compression: CompressionArg,
        #[command(flatten)]
        io: DirectIoArg,
        /// Proceed on input without blob-level indexdata, which this command
        /// would otherwise refuse, through its slower fallback path. Not
        /// with --invert-match or --distrust-metadata, which never refuse,
        /// nor with -R unless the expressions together leave some element
        /// type out (the one-pass filter then skips no blob on indexdata)
        #[arg(long, conflicts_with_all = ["invert_match", "distrust_metadata"])]
        force: bool,
        #[command(flatten)]
        distrust: DistrustMetadataArg,
        #[arg(
            short = 'j',
            long = "jobs",
            value_name = "N",
            default_value = "0",
            value_parser = parse_jobs,
            help = JOBS_HELP
        )]
        jobs: pbfhogg::Parallelism,
        #[command(flatten)]
        header: HeaderOverrideArg,
    },
    /// Export a PBF to GeoJSON or newline-delimited GeoJSONSeq.
    Export {
        /// Input PBF. Way export reads LocationsOnWays or resolves locations with --resolve-way-locations.
        file: PathBuf,
        /// Output file. Omit to write to stdout.
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[command(flatten)]
        overwrite: OverwriteOutputArg,
        /// Output format: geojsonseq or geojson.
        #[arg(long = "format", default_value = "geojsonseq")]
        format: ExportFormatArg,
        /// Only export these element types (comma-separated: node, way;
        /// relations cannot be exported)
        #[arg(short = 't', long = "type", value_parser = parse_export_type)]
        type_filter: Option<ExportKinds>,
        /// Read filter expressions from file, one per line.
        #[arg(short = 'e', long = "expressions")]
        expressions_file: Option<PathBuf>,
        /// Tag filter expressions, such as highway or w/building=yes.
        expressions: Vec<String>,
        /// Comma-separated whitelist of tag keys to retain.
        #[arg(long = "properties", value_delimiter = ',')]
        properties: Option<Vec<String>>,
        /// Spatial filter min_lon,min_lat,max_lon,max_lat. Way overlap is vertex-only and lossy.
        #[arg(short = 'b', long = "bbox", value_parser = parse_bbox)]
        bbox: Option<pbfhogg::geo::Bbox>,
        /// Include OSM metadata properties.
        #[arg(long = "metadata")]
        metadata: bool,
        /// Look the locations of the ways up in the input, which must be sorted and indexed.
        /// Requires --type way and an output file.
        #[arg(long, requires_all = ["type_filter", "output"])]
        resolve_way_locations: bool,
        /// Accept ways with nodes that the input does not have, and take these to be at (0, 0).
        #[arg(long, requires = "resolve_way_locations")]
        ignore_missing_nodes: bool,
        /// Scratch directory for the sparse node index. Defaults to the output's directory.
        #[arg(long, value_name = "DIR", requires = "resolve_way_locations")]
        tmp_dir: Option<PathBuf>,
    },
    /// Compare two PBF files and show differences.
    ///
    /// Uses content equality (coordinates, tags, refs, members) - not version/timestamp
    /// ordering. This means diff output is deterministic regardless of whether metadata
    /// is present, partial, or absent in either input.
    Diff {
        /// Old PBF file
        old: PathBuf,
        /// New PBF file
        new: PathBuf,
        /// Hide unchanged elements (show only created/modified/deleted)
        #[arg(short = 'c', long = "suppress-common")]
        suppress_common: bool,
        /// Show detailed changes for modified elements
        #[arg(short = 'v', long)]
        verbose: bool,
        /// Print the summary to stderr in the form of osmium's diff -s:
        /// the elements only in the old file (left), only in the new
        /// one (right), the same in both, and different in both. Blobs
        /// skipped with -c are on a line of their own. The
        /// pbfhogg-format summary always fires on
        /// stderr unless `--quiet` - this flag only swaps the
        /// format, it does not control whether a summary is shown.
        /// Not with -q, which drops the summary
        #[arg(short = 's', long = "osmium-summary")]
        osmium_summary: bool,
        /// Write diff output to file instead of stdout. Not with -q on a
        /// text diff, which writes no diff text
        #[arg(short = 'o', long = "output")]
        output: Option<PathBuf>,
        #[command(flatten)]
        overwrite: OverwriteOutputArg,
        /// Filter by element type (comma-separated: node, way, relation)
        #[arg(short = 't', long = "type", value_parser = parse_type_filter)]
        type_filter: Option<TypeFilter>,
        /// Also compare inline LocationsOnWays way coordinates, at 1e-7
        /// degrees. Both inputs must declare LocationsOnWays. Text format
        /// only
        #[arg(long = "locations")]
        locations: bool,
        // Diff's N is the worker count of the block-pair merge over work
        // units streamed from both inputs; their text reaches the output in
        // unit order. It needs both inputs indexed; unindexed, the run uses
        // the sequential element stream with a note, whatever -j says.
        #[arg(
            short = 'j',
            long = "jobs",
            value_name = "N",
            default_value = "0",
            value_parser = parse_jobs,
            help = JOBS_HELP
        )]
        jobs: pbfhogg::Parallelism,
        /// Output format: text (default) or osc
        #[arg(long, default_value = "text")]
        format: DiffFormat,
        /// Bump version of deleted elements by 1 (--format osc only)
        #[arg(long)]
        increment_version: bool,
        /// Set delete timestamp to current time (--format osc only)
        #[arg(long)]
        update_timestamp: bool,
        #[command(flatten)]
        tmp: TmpDirArg,
        #[command(flatten)]
        io: DirectIoArg,
    },
    /// Print a digest of a PBF, in full (default) or a content form.
    ///
    /// `--form full`: two files get the same digest exactly when they
    /// have the same header and the same elements field for field, metadata,
    /// way coordinates and declared prepass fields included. `--form
    /// content`: exactly when `diff --suppress-common` finds no
    /// difference. `--form content-locations`: exactly when `diff --locations
    /// --suppress-common` does; refuses a file not declaring LocationsOnWays.
    /// Each is independent of compression, blob boundaries,
    /// string-table order and indexdata. Prints `xxh128 vN HEX`, then
    /// `node|way|relation COUNT HEX` per kind. Refuses, printing nothing,
    /// unsorted input, out-of-order or duplicate IDs, mixed blocks, partial
    /// or inaccurate indexdata and unresolvable string references, and in
    /// the full form malformed declared prepass fields.
    Digest {
        /// Input PBF file
        file: PathBuf,
        /// Canonical form: `full`, `content` (diff's equality) or
        /// `content-locations` (diff --locations' equality)
        #[arg(long, value_enum, default_value_t = DigestForm::Full)]
        form: DigestForm,
        #[command(flatten)]
        io: DirectIoArg,
    },
    /// Extract or remove elements by ID
    ///
    /// By default, keeps only the listed IDs. With `--invert`, removes the
    /// listed IDs and keeps everything else.
    #[command(group(
        clap::ArgGroup::new("getid_ids")
            .args(["ids", "id_file", "id_osm_file"])
            .multiple(true)
            .required(true)
    ))]
    Getid {
        /// Input PBF file
        file: PathBuf,
        #[command(flatten)]
        output: OutputArg,
        /// Invert selection: remove listed IDs instead of keeping them
        #[arg(long)]
        invert: bool,
        /// Include referenced objects: relation members (recursively) and way nodes
        #[arg(short = 'r', long = "add-referenced", conflicts_with = "invert")]
        add_referenced: bool,
        /// Remove tags from referenced objects not explicitly requested (requires -r)
        #[arg(long = "remove-tags", requires = "add_referenced")]
        remove_tags: bool,
        /// Print requested IDs and report which were not found
        #[arg(short = 'v', long = "verbose", conflicts_with = "invert")]
        verbose_ids: bool,
        /// Read IDs from text file (one per line, e.g. n123 or node/123)
        #[arg(short = 'i', long = "id-file")]
        id_file: Option<PathBuf>,
        /// Read IDs from an OSM/PBF file (all element IDs are collected)
        #[arg(short = 'I', long = "id-osm-file")]
        id_osm_file: Option<PathBuf>,
        /// Type for bare numeric IDs. Without this, each ID must name its type.
        #[arg(long = "default-type", value_enum)]
        default_type: Option<DefaultTypeArg>,
        /// Element IDs (e.g. n123 w456 r-789, or node/123 way/456 relation/789)
        #[arg(allow_negative_numbers = true)]
        ids: Vec<String>,
        #[command(flatten)]
        compression: CompressionArg,
        #[command(flatten)]
        io: DirectIoArg,
        #[command(flatten)]
        force: ForceArg,
        #[command(flatten)]
        header: HeaderOverrideArg,
    },
    /// Find ways/relations referencing given IDs (reverse lookup)
    #[command(group(
        clap::ArgGroup::new("getparents_ids")
            .args(["ids", "id_file", "id_osm_file"])
            .multiple(true)
            .required(true)
    ))]
    Getparents {
        /// Input PBF file
        file: PathBuf,
        #[command(flatten)]
        output: OutputArg,
        /// Also include the queried objects themselves in the output
        #[arg(long = "add-self")]
        add_self: bool,
        /// Read IDs from text file (one per line, e.g. n123 or node/123)
        #[arg(short = 'i', long = "id-file")]
        id_file: Option<PathBuf>,
        /// Read IDs from an OSM/PBF file (all element IDs are collected)
        #[arg(short = 'I', long = "id-osm-file")]
        id_osm_file: Option<PathBuf>,
        /// Type for bare numeric IDs. Without this, each ID must name its type.
        #[arg(long = "default-type", value_enum)]
        default_type: Option<DefaultTypeArg>,
        /// Element IDs (e.g. n123 w456 r-789, or node/123 way/456 relation/789)
        #[arg(allow_negative_numbers = true)]
        ids: Vec<String>,
        #[command(flatten)]
        compression: CompressionArg,
        #[command(flatten)]
        io: DirectIoArg,
        #[command(flatten)]
        header: HeaderOverrideArg,
    },
    /// Extract elements within a geographic region (bbox or polygon)
    Extract {
        /// Input PBF file
        file: PathBuf,
        /// Output file (required for single extract, omit with --config)
        #[arg(short, long, required_unless_present = "config")]
        output: Option<PathBuf>,
        /// Replace outputs that already exist, including every output a
        /// --config names. Without it any existing output is refused before
        /// any work is done. A symlink is refused either way.
        #[arg(short = 'O', long)]
        overwrite: bool,
        /// Directory to stage the output, or every output a --config names,
        /// in instead of beside it. It must exist, be on the same mount as
        /// every output's directory, and not be or contain any of them. A run
        /// killed outright leaves its staging entries there and nowhere else,
        /// so a caller that gives each run a private directory can remove it
        /// once the run has stopped
        #[arg(long = "staging-dir", value_name = "DIR")]
        staging_dir: Option<PathBuf>,
        /// Bounding box: minlon,minlat,maxlon,maxlat
        #[arg(
            short = 'b',
            long,
            group = "area",
            required_unless_present_any = ["polygon", "config"],
            conflicts_with = "config",
            value_parser = parse_bbox
        )]
        bbox: Option<pbfhogg::geo::Bbox>,
        /// Polygon GeoJSON file
        #[arg(short = 'p', long, group = "area", conflicts_with = "config")]
        polygon: Option<PathBuf>,
        /// Multi-extract JSON config file
        #[arg(long, conflicts_with_all = ["bbox", "polygon", "output"])]
        config: Option<PathBuf>,
        /// Rebase config outputs under this directory (only with --config)
        #[arg(short = 'd', long, requires = "config")]
        directory: Option<PathBuf>,
        /// Simple strategy (single pass, may have dangling refs)
        #[arg(long, conflicts_with = "smart")]
        simple: bool,
        /// Smart strategy (three passes, complete multipolygon/boundary relations)
        #[arg(long, conflicts_with = "simple")]
        smart: bool,
        /// Write the extract region bounding box to the output header
        #[arg(long)]
        set_bounds: bool,
        /// Strip metadata attribute (version, timestamp, changeset, uid, user).
        /// Can be specified multiple times, e.g. --clean changeset --clean uid
        #[arg(long = "clean", value_name = "ATTR")]
        clean: Vec<CleanAttrArg>,
        #[command(flatten)]
        compression: CompressionArg,
        #[command(flatten)]
        io: DirectIoArg,
        /// Proceed on input without blob-level indexdata, which the
        /// complete-ways and smart strategies would otherwise refuse, through
        /// their slower fallback path. Not with --simple, which never refuses
        #[arg(long, conflicts_with = "simple")]
        force: bool,
        #[command(flatten)]
        header: HeaderOverrideArg,
    },
    /// Embed node coordinates in ways
    AddLocationsToWays {
        /// Input PBF file
        file: PathBuf,
        #[command(flatten)]
        output: OutputArg,
        /// Keep all untagged nodes in output (default: drop untagged nodes unless referenced by a relation)
        #[arg(long)]
        keep_untagged_nodes: bool,
        /// Node coordinate index type:
        ///   auto     - route by input eligibility and estimated node-store size:
        ///              unsorted or unindexed input uses sparse; sorted, indexed
        ///              input uses external when the estimate exceeds the
        ///              fixed share of the page-cache budget. When available
        ///              memory is unknown or below the sparse run's anon
        ///              allowance, sparse is kept. See reference/pipeline.md.
        ///              This is the default.
        ///   sparse   - one table of node locations: a memory-mapped temporary
        ///              file of 8 bytes per referenced node or, for indexed
        ///              input with memory to spare, all nodes in memory. Does
        ///              not need sorted input.
        ///   external - double radix join with bounded working memory and
        ///              sequential I/O. Requires sorted input with indexdata and
        ///              has high temporary-disk demand. See reference/performance/README.md.
        #[arg(long, default_value = "auto")]
        index_type: IndexTypeArg,
        /// Emit pbfhogg's opt-in WayMembers-v1 and SharedNodePins-v1 metadata.
        #[arg(long)]
        inject_prepass: bool,
        /// Accept ways whose node references are missing from the input,
        /// writing those vertices as (0, 0). Without this the run fails:
        /// (0, 0) is Null Island, a real coordinate, so a placeholder vertex
        /// is indistinguishable from genuine data in the output.
        #[arg(long)]
        ignore_missing_nodes: bool,
        #[command(flatten)]
        compression: CompressionArg,
        #[command(flatten)]
        io: DirectIoArg,
        /// Proceed on input without blob-level indexdata, which this command
        /// would otherwise refuse, through its slower fallback path. Not with
        /// --inject-prepass or --index-type external, which need indexdata
        /// whatever --force says
        #[arg(long, conflicts_with = "inject_prepass")]
        force: bool,
        #[command(flatten)]
        header: HeaderOverrideArg,
        #[command(flatten)]
        tmp: TmpDirArg,
    },
    /// Filter history PBF to a snapshot at a timestamp
    TimeFilter {
        /// Input history PBF file
        file: PathBuf,
        #[command(flatten)]
        output: OutputArg,
        /// Snapshot cutoff timestamp (UNIX seconds or RFC3339 UTC: YYYY-MM-DDTHH:MM:SSZ)
        #[arg(value_parser = pbfhogg::subset::parse_cutoff, allow_negative_numbers = true)]
        timestamp: i64,
        #[command(flatten)]
        compression: CompressionArg,
        #[command(flatten)]
        io: DirectIoArg,
        #[command(flatten)]
        header: HeaderOverrideArg,
    },
    /// Inspect PBF file: metadata, block breakdown, ordering analysis
    #[command(subcommand_negates_reqs = true, args_conflicts_with_subcommands = true)]
    Inspect {
        #[command(subcommand)]
        subcommand: Option<InspectCommand>,
        /// Input PBF file
        #[arg(required = true)]
        file: Option<PathBuf>,
        /// Check if PBF has blob-level indexdata (exit code 0/1). Reads the
        /// first data blob only; later blobs are not checked.
        ///
        /// A verdict mode of its own: its answer is the exit status, so it
        /// takes no report flag. The full report carries its own all-blob
        /// `Indexed:` line, so there is nothing a combined run could add
        /// that is not either a second, possibly disagreeing, verdict or
        /// output a quiet run would have to drop.
        #[arg(
            long,
            conflicts_with_all = [
                "nodes", "blocks", "id_ranges", "locations", "anomalies",
                "extended", "get", "distrust_metadata",
            ],
        )]
        indexed: bool,
        /// Analyze node coordinate statistics for FOR compression sizing
        #[arg(long)]
        nodes: bool,
        // Only the `--nodes` scan has a worker pool, so `-j` is refused
        // outside `--nodes` rather than ignored.
        #[arg(
            short = 'j',
            long = "jobs",
            value_name = "N",
            default_value = "0",
            value_parser = parse_jobs,
            requires = "nodes",
            help = JOBS_HELP
        )]
        jobs: pbfhogg::Parallelism,
        /// Show per-block distribution stats and optional block listing
        #[arg(long, num_args = 0..=1, default_missing_value = "0")]
        blocks: Option<usize>,
        /// Show min/max element IDs per type and monotonicity
        #[arg(long)]
        id_ranges: bool,
        /// Show locations-on-ways diagnostics
        #[arg(long)]
        locations: bool,
        #[arg(
            long,
            help = "Show blocks outside inspect's per-type median thresholds, plus mixed and empty blocks"
        )]
        anomalies: bool,
        /// Extended scan: timestamp range, data bbox, metadata coverage, ordering
        #[arg(long)]
        extended: bool,
        /// Show a single element by type/ID (e.g. "n123" or "node/123").
        ///
        /// A mode of its own: it returns one element and nothing else, so
        /// every other inspect flag but --distrust-metadata and --direct-io
        /// is rejected alongside it rather than silently discarded (which is
        /// what used to happen).
        #[arg(
            long,
            value_name = "TYPE_ID",
            value_parser = clap::value_parser!(ElementId),
            conflicts_with_all = [
                "indexed", "nodes", "jobs", "blocks", "id_ranges", "locations",
                "anomalies", "extended", "get", "json", "force",
            ],
        )]
        show: Option<ElementId>,
        /// Get a single value by key path (e.g. "header.bbox", "data.timestamp.first").
        /// Data and metadata paths decode the file, for what the key needs.
        /// Not with --blocks, --anomalies or --id-ranges, which only shape
        /// the full report, nor --nodes, whose report is not a value: the
        /// output is the one value and nothing else. --extended, --locations
        /// and --distrust-metadata stay legal: each makes the scan decode
        /// payloads, which can change an elements.* count. A header.* or
        /// file.* key refuses --distrust-metadata: no blob metadata can
        /// change its value.
        #[arg(
            short,
            long,
            value_name = "KEY",
            value_parser = parse_get_key,
            conflicts_with_all = ["blocks", "anomalies", "id_ranges", "nodes"]
        )]
        get: Option<GetKey>,
        /// Machine-readable JSON output. Not with --nodes (node stats have no
        /// JSON form) or --get
        #[arg(long, conflicts_with_all = ["nodes", "get"])]
        json: bool,
        #[command(flatten)]
        io: DirectIoArg,
        #[command(flatten)]
        distrust: DistrustMetadataArg,
        /// Proceed on input without blob-level indexdata, which the --nodes
        /// scan would otherwise refuse, through its slower fallback path.
        /// Only --nodes refuses, so --force requires --nodes
        #[arg(long, requires = "nodes")]
        force: bool,
    },
    /// Apply OSC diffs to a PBF file
    ApplyChanges {
        /// Base PBF file
        base: PathBuf,
        /// OSC diff file (.osc.gz)
        changes: PathBuf,
        #[command(flatten)]
        output: OutputArg,
        #[command(flatten)]
        compression: CompressionArg,
        #[command(flatten)]
        io: DirectIoArg,
        #[command(flatten)]
        uring: UringArg,
        /// Proceed on a base without blob-level indexdata, which this command
        /// would otherwise refuse, through its slower fallback path. Not with
        /// --locations-on-ways, which needs an indexed base whatever --force
        /// says
        #[arg(long, conflicts_with = "locations_on_ways")]
        force: bool,
        /// Keep inline way-node locations (LocationsOnWays) current through
        /// the merge. A base way the OSC does not modify or delete keeps its
        /// inline locations except for nodes the OSC creates or modifies,
        /// which take the OSC's location. A way the OSC creates or modifies
        /// is written with locations from the OSC's nodes and the base's
        /// node records, and the run fails if one is missing. Requires a sorted, indexed base with
        /// LocationsOnWays. Make it with
        /// add-locations-to-ways --keep-untagged-nodes: a base without its
        /// untagged nodes can fail on an ordinary daily diff.
        #[arg(long)]
        locations_on_ways: bool,
        /// Permit unresolved references to use the legacy (0,0) fallback.
        #[arg(long, requires = "locations_on_ways")]
        ignore_missing_nodes: bool,
        /// Accept a change whose version is lower than the one already
        /// held for that object, by an earlier change or by the base.
        /// Off by default: an out-of-order or stale diff otherwise
        /// downgrades objects to an older state and reports success. An
        /// equal version is always accepted; the later change wins.
        #[arg(long)]
        allow_version_regression: bool,
        // Auto keeps the `nproc - 2` heuristic (two cores left for the
        // scanner and drain threads, minimum 2 workers); `-j 1` runs one.
        #[arg(
            short = 'j',
            long = "jobs",
            value_name = "N",
            default_value = "0",
            value_parser = parse_jobs,
            help = JOBS_HELP
        )]
        jobs: pbfhogg::Parallelism,
        #[command(flatten)]
        header: HeaderOverrideArg,
    },
    /// Merge multiple OSC files into one OSC file
    MergeChanges {
        /// Input OSC files (.osc or .osc.gz)
        #[arg(required = true)]
        changes: Vec<PathBuf>,
        #[command(flatten)]
        output: OutputArg,
        /// Keep only the last change per object (type + id)
        #[arg(long)]
        simplify: bool,
        /// Accept an incoming change whose version is lower than the
        /// highest version already claimed for that object, deletes
        /// included. An equal version is always accepted, and the later
        /// change wins. Off by default: --simplify keeps the LAST
        /// change per object by input position, so inputs listed out of
        /// sequence order otherwise downgrade objects to older versions
        /// and report success. Requires --simplify: without it every change
        /// is kept in input order and no version is compared.
        #[arg(long, requires = "simplify")]
        allow_version_regression: bool,
        // Sizes the encoding pool and the concurrent reader cap (capped by
        // input count), and the per-action chunk fan-out in `simplify::run`.
        #[arg(
            short = 'j',
            long = "jobs",
            value_name = "N",
            default_value = "0",
            value_parser = parse_jobs,
            help = JOBS_HELP
        )]
        jobs: pbfhogg::Parallelism,
        #[command(flatten)]
        tmp: TmpDirArg,
    },
    /// Validate PBF file integrity (IDs + referential integrity; opt-in
    /// blob metadata and inline way locations)
    Check {
        /// Input PBF file
        file: PathBuf,
        /// Check ID uniqueness and ordering
        #[arg(long)]
        ids: bool,
        /// Check referential integrity
        #[arg(long)]
        refs: bool,
        /// Verify blob-level metadata (BlobHeader indexdata + tagdata) against
        /// the blobs themselves. Decompresses every blob. Opt-in: not part of
        /// the default --ids + --refs pair.
        #[arg(long)]
        index: bool,
        /// Verify a LocationsOnWays file's inline way-node coordinates
        /// against its node records. References to nodes the file does not
        /// contain are counted, not failed. Opt-in: not part of the default
        /// --ids + --refs pair.
        #[arg(long)]
        locations: bool,
        /// Also require every inline coordinate of a node the file does not
        /// contain to agree across the ways referencing it (use with
        /// --locations). Needs a slot per referenced node, not per present
        /// one, so it can take more passes.
        #[arg(long)]
        agreement: bool,
        /// Also check relation member references (use with --refs)
        #[arg(long)]
        check_relations: bool,
        /// Show IDs of missing objects (use with --refs)
        #[arg(long)]
        show_ids: bool,
        /// Full duplicate detection via bitmap (use with --ids)
        #[arg(long)]
        full: bool,
        /// Filter by element type for ID check (comma-separated: node, way, relation)
        #[arg(short = 't', long = "type", value_parser = parse_type_filter)]
        type_filter: Option<TypeFilter>,
        /// Retain at most N violation details per check (0 = unlimited);
        /// the scan still runs to the end and the counts stay exact. The ref
        /// check retains details only under --show-ids
        #[arg(long, default_value = "100")]
        max_errors: usize,
        /// Machine-readable JSON output. Not with -q, which drops the report
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        io: DirectIoArg,
    },
    /// Build a reverse geocoding index from a PBF file
    BuildGeocodeIndex {
        /// Input PBF file
        file: PathBuf,
        /// Output directory for index files
        #[arg(short = 'o', long)]
        output_dir: PathBuf,
        /// S2 cell level for streets/addresses; must exceed --coarse-level
        /// and fit the builder limit
        #[arg(
            long,
            default_value_t = GeocodeBuildConfig::default().street_level
        )]
        street_level: u8,
        /// Fallback cell level for rural areas; must be below --street-level
        /// and fit the builder limit
        #[arg(
            long,
            default_value_t = GeocodeBuildConfig::default().coarse_level
        )]
        coarse_level: u8,
        /// S2 cell level for admin boundaries; the builder enforces its work limit
        #[arg(
            long,
            default_value_t = GeocodeBuildConfig::default().admin_level
        )]
        admin_level: u8,
        /// Admin boundary simplification tolerance in meters: queries farther
        /// than this from a boundary get the unsimplified answer; 0 keeps
        /// every vertex
        #[arg(
            long,
            default_value_t = GeocodeBuildConfig::default().admin_tolerance_m
        )]
        admin_tolerance: f32,
        /// Fine-level search distance in meters: queries answer the nearest
        /// closer than this; limited to a fixed number of cell widths at
        /// --street-level
        #[arg(
            long,
            default_value_t = GeocodeBuildConfig::default().fine_search_radius_m
        )]
        search_radius: f32,
        /// Coarse-level search distance in meters, the fallback for a class
        /// with nothing within --search-radius; limited to a fixed number of
        /// cell widths at --coarse-level
        #[arg(
            long,
            default_value_t = GeocodeBuildConfig::default().coarse_search_radius_m
        )]
        coarse_search_radius: f32,
        #[command(flatten)]
        io: DirectIoArg,
        /// Replace an existing index (or empty directory) at --output-dir
        /// after the new build succeeds. Without it an existing --output-dir
        /// is refused before any work is done.
        #[arg(short = 'O', long)]
        overwrite: bool,
        /// Directory to stage the new index in instead of beside
        /// --output-dir. It must exist, be on the same mount as the index's
        /// parent directory, not be or contain that directory, and not lie
        /// inside --output-dir. A run killed outright
        /// leaves its staging directory there and nowhere else, so a caller
        /// that gives each run a private directory can remove it once the run
        /// has stopped
        #[arg(long = "staging-dir", value_name = "DIR")]
        staging_dir: Option<PathBuf>,
        /// Accept input without blob-level indexdata (slower fallback path).
        #[arg(long)]
        allow_unindexed: bool,
        /// Legacy shorthand for both --overwrite and --allow-unindexed; it
        /// warns that it also grants overwrite. Spell the two out instead.
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        tmp: TmpDirArg,
    },
    /// Answer reverse geocoding queries over an index from build-geocode-index
    ///
    /// Reads `LAT LON` (decimal degrees) per line of POINTS and prints one
    /// JSON object per query on stdout, in input order: the nearest address,
    /// street and interpolation and the admin areas containing the point.
    GeocodeQuery {
        /// Index directory written by build-geocode-index
        index: PathBuf,
        /// File of queries, one `LAT LON` per line
        points: PathBuf,
    },
}

#[derive(Subcommand)]
enum InspectCommand {
    /// Count tag keys, or key=value pairs for expressions with =
    Tags {
        /// Input PBF file
        file: PathBuf,
        /// Only show rows with at least this many occurrences
        #[arg(long, default_value = "1")]
        min_count: u64,
        /// Only show rows with at most this many occurrences
        #[arg(short = 'M', long)]
        max_count: Option<u64>,
        /// Sort order: count-desc (default), count-asc, name-asc, name-desc
        #[arg(long, default_value = "count-desc")]
        sort: TagSortArg,
        /// Read tag expressions from file (one per line, # comments)
        #[arg(short = 'e', long = "expressions")]
        expressions_file: Option<PathBuf>,
        /// Tag expressions: a key counts that key ("highway"), key=value or key=* counts pairs ("highway=*", "w/building=yes")
        expressions: Vec<String>,
        /// Filter by element type: node, way, or relation
        #[arg(short = 't', long = "type", value_parser = parse_single_type)]
        type_filter: Option<TypeFilter>,
        #[arg(
            short = 'j',
            long = "jobs",
            value_name = "N",
            default_value = "0",
            value_parser = parse_jobs,
            help = JOBS_HELP
        )]
        jobs: pbfhogg::Parallelism,
        #[command(flatten)]
        io: DirectIoArg,
        #[command(flatten)]
        force: ForceArg,
    },
}

/// `check`'s selectors and reporting booleans.
#[derive(Clone, Copy)]
struct CheckFlags {
    ids: bool,
    refs: bool,
    index: bool,
    locations: bool,
    agreement: bool,
    check_relations: bool,
    show_ids: bool,
    full: bool,
    json: bool,
    quiet: bool,
}

/// `inspect`'s section selectors. `blocks` and `get` stay out: they carry
/// values rather than being part of the interchangeable-boolean run.
#[derive(Clone, Copy)]
struct InspectFlags {
    indexed: bool,
    nodes: bool,
    id_ranges: bool,
    locations: bool,
    anomalies: bool,
    extended: bool,
    json: bool,
    force: bool,
    distrust_metadata: bool,
    /// `-q, --quiet`: `--indexed` prints no verdict line.
    quiet: bool,
}

/// `diff`'s output-shape booleans.
#[derive(Clone, Copy)]
struct DiffFlags {
    suppress_common: bool,
    verbose: bool,
    osmium_summary: bool,
    quiet: bool,
    locations: bool,
}

/// The geocode index's S2 levels and search radii. The three `u8` levels
/// were adjacent positional parameters, as were the two `f32` radii - the
/// same silent-transposition hazard as the boolean runs, and harder to
/// notice because a wrong level still builds a valid-looking index.
#[derive(Clone, Copy)]
struct GeocodeLevels {
    street_level: u8,
    coarse_level: u8,
    admin_level: u8,
    admin_tolerance: f32,
    search_radius: f32,
    coarse_search_radius: f32,
}

// Deliberately sniff only four bytes, then use extensions with unknown = PBF.
// Gzip magic means OSC; no BOM/whitespace skipping or format refusal is added.
// Stricter sniffing would break accepted inputs and the extension fallback contract.
// Only a regular file is sniffed; a stream goes straight to the extension rule.
fn detect_input_kind(path: &std::path::Path, host: &pbfhogg::host::Host) -> InputKind {
    // Content sniffing: read first bytes to distinguish PBF from OSC
    if let Ok(kind) = sniff_input_kind(path, host) {
        return kind;
    }
    // Fall back to extension
    let name = path.to_string_lossy();
    if name.ends_with(".osc") || name.ends_with(".osc.gz") || name.ends_with(".osc.bz2") {
        InputKind::Osc
    } else {
        InputKind::Pbf
    }
}

/// The four-byte content sniff, of a regular file only. The input is read
/// again by the library through its own open, so sniffing a stream would
/// steal its first bytes, and even a read open that reads nothing counts as
/// a FIFO reader: a producer can connect to it and lose what it wrote, or
/// get EPIPE, when the probe closes. The library's input pin judges the type
/// on Linux without opening a reader and refuses anything but a regular
/// file, and the sniff reads the pinned object through `/proc/self/fd`. Where
/// the pin cannot reopen that way (no procfs, or not Linux) its reopen goes
/// by path, and a path swapped to a FIFO would be connected to before the
/// identity check refuses it, so there the kind comes from the extension rule
/// alone. The library still reopens by path afterwards; a replacement in
/// between is parsed as whatever it is, never with bytes missing. Any
/// refusal here (a stream, a missing file) leaves the kind to the extension
/// rule.
fn sniff_input_kind(
    path: &std::path::Path,
    host: &pbfhogg::host::Host,
) -> std::io::Result<InputKind> {
    if !cfg!(target_os = "linux") {
        // The pin's anchor itself is a read open there.
        return Err(std::io::Error::other("no anchored reopen"));
    }
    let pin = pbfhogg::PinnedInput::pin(path, host).map_err(std::io::Error::other)?;
    if !pin.reopens_through_procfs() {
        return Err(std::io::Error::other("no anchored reopen"));
    }
    let open = pbfhogg::InputFile::open(&pin).map_err(std::io::Error::other)?;
    let mut buf = [0u8; 4];
    // A file shorter than four bytes fails the read like any other error,
    // and every error leaves the kind to the extension rule. The read is
    // positional, so a regular file that refuses one (a FUSE file opened
    // non-seekable, `ESPIPE`) also goes to the extension rule: an
    // extensionless OSC there is taken as PBF and refused by the PBF
    // reader, and `--input-kind osc` routes it.
    open.read_exact_at(&mut buf, 0)
        .map_err(std::io::Error::other)?;
    // Gzip magic (1f 8b) - PBF is never gzip-wrapped, so this is OSC (.osc.gz)
    if buf[0] == 0x1f && buf[1] == 0x8b {
        return Ok(InputKind::Osc);
    }
    // XML starts with '<' - this is OSC (.osc)
    if buf[0] == b'<' {
        return Ok(InputKind::Osc);
    }
    // PBF: first 4 bytes are big-endian u32 blob header size (typically 13-50)
    let size = u32::from_be_bytes(buf);
    if size > 0 && size < 1000 {
        return Ok(InputKind::Pbf);
    }
    Err(std::io::Error::other("ambiguous"))
}

/// Combine CLI positional expressions with expressions read from a file.
/// CLI expressions come first, then file expressions (additive, matching
/// osmium). One difference: osmium `tags-count` counts every key when no
/// positional expression is given even if `-e` supplies some; `inspect tags`
/// counts every key only when the combined list is empty (DEVIATIONS.md).
fn combine_expressions(
    file: Option<&std::path::Path>,
    cli_args: &[String],
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let mut all = cli_args.to_vec();
    if let Some(path) = file {
        let from_file = pbfhogg::read_expressions_file(path)?;
        all.extend(from_file);
    }
    Ok(all)
}

/// The advice after an indexdata refusal: names only the switch this command
/// line could have used. A mode that needs indexdata whatever `--force` says
/// (`add-locations-to-ways --inject-prepass` or `--index-type external`,
/// `apply-changes --locations-on-ways`) gets none, since `--force` is refused
/// there. `build-geocode-index` takes `--allow-unindexed`. Every other command
/// that offers `--force` gets it.
fn indexdata_advice(command: &Command, leaf: &clap::ArgMatches) -> Option<&'static str> {
    match command {
        Command::BuildGeocodeIndex { .. } => {
            Some("\n\nOr pass --allow-unindexed to proceed anyway.")
        }
        Command::AddLocationsToWays {
            inject_prepass,
            index_type,
            ..
        } if *inject_prepass || index_type.resolve().ok() == Some(LocationIndex::External) => None,
        Command::ApplyChanges {
            locations_on_ways: true,
            ..
        } => None,
        _ => leaf
            .try_contains_id("force")
            .unwrap_or(false)
            .then_some("\n\nOr pass --force to proceed anyway."),
    }
}

/// The matches of the subcommand actually invoked.
fn leaf_matches(matches: &clap::ArgMatches) -> &clap::ArgMatches {
    let mut leaf = matches;
    while let Some((_, sub)) = leaf.subcommand() {
        leaf = sub;
    }
    leaf
}

/// Whether the invoked subcommand defines the boolean switch `id` and it was
/// left off: only then is naming it advice the operator can act on.
fn switch_on_offer(leaf: &clap::ArgMatches, id: &str) -> bool {
    leaf.try_get_one::<bool>(id)
        .ok()
        .flatten()
        .is_some_and(|on| !*on)
}

/// Whether a degrade command line takes the decode path, which re-encodes
/// every element at its `--elements-per-blob` cap. These four flags are the
/// `degrade_decode` group, and a `Reencode` holds exactly their
/// transformations; the header-only passthrough encodes no data blob.
fn degrade_reencodes(
    unsort: bool,
    unsort_intra: bool,
    strip_locations: bool,
    drop_ids: bool,
) -> bool {
    unsort || unsort_intra || strip_locations || drop_ids
}

/// The smallest `--elements-per-blob` a degrade re-encode accepts: an
/// intra-blob inversion needs two same-kind elements in one output block,
/// and a cross-blob overlap needs blobs whose ranges can meet, which
/// single-element blobs of distinct IDs never do.
fn degrade_min_cap(unsort: bool, unsort_intra: bool) -> usize {
    if unsort || unsort_intra { 2 } else { 1 }
}

/// The element-cap advice for a blob too large to write: the command's cap
/// flag where the run encodes data blobs at that cap and the cap can still
/// be lowered. The hint answers only the data-blob parts of the refusal, so
/// an oversized OSMHeader (whose size its fields set) never gets it.
fn element_cap_advice(command: &Command) -> Option<&'static str> {
    let lowerable = match command {
        Command::Repack {
            elements_per_blob, ..
        } => elements_per_blob.get() > 1,
        Command::Degrade {
            unsort,
            unsort_intra,
            strip_locations,
            drop_ids,
            elements_per_blob,
            ..
        } => {
            degrade_reencodes(*unsort, *unsort_intra, *strip_locations, drop_ids.is_some())
                && elements_per_blob.get() > degrade_min_cap(*unsort, *unsort_intra)
        }
        _ => false,
    };
    lowerable.then_some("--elements-per-blob")
}

/// How this command line goes on without belief in the indexdata. Not for a
/// report of `inspect` beside `--nodes`, whose node statistics the switch does
/// not reach.
fn distrust_advice(command: &Command, leaf: &clap::ArgMatches) -> Option<&'static str> {
    if !switch_on_offer(leaf, "distrust_metadata") {
        return None;
    }
    match command {
        Command::Inspect { show: Some(_), .. } => {
            Some("; pass --distrust-metadata to look in every blob, whatever its indexdata claims")
        }
        // The two switches exclude each other.
        Command::TagsFilter { force: true, .. } => {
            Some("; pass --distrust-metadata in place of --force to filter by the elements alone")
        }
        Command::TagsFilter { .. } => {
            Some("; pass --distrust-metadata to filter by the elements alone")
        }
        Command::Sort { .. } => Some("; pass --distrust-metadata to sort by the elements alone"),
        _ => None,
    }
}

/// What this command line can be advised to do after a typed refusal; see
/// [`exit_code::Advice`].
fn advice(command: &Command, matches: &clap::ArgMatches) -> exit_code::Advice {
    let leaf = leaf_matches(matches);
    let element_cap = element_cap_advice(command);
    exit_code::Advice {
        indexdata: indexdata_advice(command, leaf),
        element_cap,
        allow_version_regression: switch_on_offer(leaf, "allow_version_regression"),
        ignore_missing_nodes: switch_on_offer(leaf, "ignore_missing_nodes"),
        ways_located: match command {
            Command::Export { .. } => Some(
                "; leave out --resolve-way-locations to export the ways with the \
                     locations they have, and without those that have none",
            ),
            Command::AddLocationsToWays { .. } => Some(
                "; if the ways do have them, as the header says, this input needs no \
                 add-locations-to-ways",
            ),
            _ => None,
        },
        merge_locations: leaf
            .try_get_one::<bool>("locations_on_ways")
            .ok()
            .flatten()
            .is_some_and(|on| *on),
        distrust: distrust_advice(command, leaf),
        repairing: matches!(command, Command::Cat { repair: true, clean, .. } if clean.is_empty()),
        several_inputs: matches!(command, Command::Cat { files, .. } if files.len() > 1),
        export_ignores_missing_nodes: matches!(
            command,
            Command::Export {
                ignore_missing_nodes: true,
                ..
            }
        ),
        history: match command {
            Command::AddLocationsToWays { .. } => Some("; pass --keep-untagged-nodes"),
            Command::TagsFilter { .. } => Some(
                "; pass --omit-referenced (-R), which does not go with --remove-tags or \
                 --jobs, to judge each version alone, or make a snapshot with \
                 `pbfhogg time-filter` and filter that",
            ),
            Command::ApplyChanges { .. } => Some(
                "; make a snapshot with `pbfhogg time-filter`, at the time that the changes \
                 start from, and apply them to that",
            ),
            _ => None,
        },
    }
}

/// The whole `pbfhogg` process: parse the command line, run the command and
/// return the exit status. A process entry point, not a repeatable call: it
/// takes SIGINT and SIGTERM, reads the process arguments and environment and
/// sets up process-wide facilities.
#[allow(clippy::too_many_lines)]
pub fn run() -> process::ExitCode {
    // First, before any thread exists: SIGINT and SIGTERM become a
    // cancellation request (see `signals`). Every thread started from here on
    // inherits the blocked mask.
    // The FIFO open starts no thread; the token must exist, with its sink,
    // before the signal waiter takes a clone of it.
    let (cancel, marker_fifo) = host::cli_invocation();
    if let Err(e) = signals::install(cancel.clone()) {
        host::cli_warning(
            "cli.signals",
            format_args!(
                "cannot take SIGINT and SIGTERM ({e}); an interrupted run will not clean up \
                 its staging and scratch files"
            ),
        );
    }
    #[cfg(pbfhogg_test_hooks)]
    signals::test_hooks::arm(&cancel);
    #[cfg(pbfhogg_test_hooks)]
    signals::test_hooks::arm_input_replacement(&cancel);
    #[cfg(pbfhogg_test_hooks)]
    signals::test_hooks::arm_publication(&cancel);
    #[cfg(pbfhogg_test_hooks)]
    signals::test_hooks::arm_merge_changes(&cancel);
    let host = host::cli_host(cancel, host::cli_resources());
    // The profiler runs only in an instrumented build, and there only when
    // a caller asks for a report file: brokkr sets HOTPATH_OUTPUT_PATH (with
    // a JSON format and the metrics server off) on every call it profiles.
    // Without the request an instrumented build stays as quiet as a shipped
    // one: hotpath's guard would otherwise start its metrics server and
    // print its table to stdout at drop, into the command's own output.
    // The measurement sites still read clocks and track callers without a
    // guard, so such a build is quiet, not inert. A shipped build compiles
    // no guard at all.
    #[cfg(feature = "hotpath")]
    let _guard = std::env::var_os("HOTPATH_OUTPUT_PATH").is_some().then(|| {
        hotpath::HotpathGuardBuilder::new("pbfhogg::main")
            .percentiles(&[50.0, 95.0, 99.0])
            .functions_limit(0)
            .build()
    });

    // `Cli::parse()` ends a parse error - and `--help` / `--version` - with
    // `clap::Error::exit`, which calls `process::exit` and so skips every
    // destructor, including the hotpath guard built above. Use
    // `try_parse` and return instead so the guard is dropped normally.
    // `Error::print` writes to the same stream clap would have used
    // (stdout for help and version, stderr for a usage error), so the text
    // a caller sees is clap's. The status is not: `clap_exit` returns
    // pbfhogg's usage status, 64, where clap's own exit would return 2.
    //
    // The tree parsed is `cli_command()`, the derived one plus the retired
    // short flags; the matches are kept so a validation step can ask whether
    // a defaulted flag was given explicitly.
    let parsed = cli_command().try_get_matches().and_then(|matches| {
        <Cli as clap::FromArgMatches>::from_arg_matches(&matches).map(|cli| (cli, matches))
    });
    let (cli, matches) = match parsed {
        Ok(parsed) => parsed,
        Err(err) => {
            // clap's text is this run's final output: a signal notice not
            // printed yet is stale.
            signals::finish();
            return clap_exit(&err);
        }
    };

    // From here on `--quiet` filters every diagnostic. The warnings printed
    // above (a signal or marker FIFO setup failure) are warnings, which it
    // keeps anyway.
    let quiet = cli.quiet;
    host::set_quiet(quiet);
    let advice = advice(&cli.command, &matches);
    let mut outcome = Outcome::Positive;
    let result = finish_invocation(
        &host.invocation,
        || -> Result<(), Box<dyn std::error::Error>> {
            // Every flag rule clap cannot express, before anything else looks at
            // the filesystem. Only tags-filter's autodetected input kind needs a
            // read (the four-byte sniff it always did), so its OSC-mode refusals
            // ride that read.
            let tags_filter_kind = validate_command(&cli.command, &matches, quiet, &host)?;
            // The command line's inputs, outputs and scratch location, stated
            // once; the dispatch below moves the command's fields.
            let paths = CommandPaths::of(&cli.command);
            paths.refuse_aliases()?;
            let mut leftovers = LeftoverScanner::default();
            paths.scan_leftovers(&mut leftovers, &host);
            // The command line is accepted: the CLI's command interval opens
            // here and closes on every return from the dispatch below, before the
            // end-of-run counters (see `host::CommandInterval`).
            let _command_interval = host::CommandInterval::open(marker_fifo.as_ref());
            match cli.command {
                Command::Cat {
                    files,
                    output,
                    clean,
                    type_filter,
                    dedupe,
                    reindex,
                    repair,
                    compression,
                    io,
                    io_uring,
                    force,
                    header,
                } => {
                    let compression = compression.compression;
                    let backend = output_backend(io.direct_io, io_uring);
                    let direct_reads = io.direct_io;
                    if reindex {
                        let [file] = files.as_slice() else {
                            return Err(usage(
                                &["cat"],
                                "--reindex takes exactly one input: it carries that file's header \
                             through unchanged",
                            ));
                        };
                        let ran = pbfhogg::transform::reindex(
                            file,
                            output.open(&host)?,
                            &ReindexOptions {
                                compression,
                                backend,
                                direct_reads,
                            },
                            &host,
                        );
                        reported(ran, |stats| {
                            stats.write_summary(&mut host.diagnostics.summary_writer("cat.summary"))
                        })?;
                        Ok(())
                    } else if dedupe {
                        let options = MergeOptions {
                            compression,
                            backend,
                            direct_reads,
                            allow_unindexed: force,
                            header: header.overrides(),
                        };
                        run_merge_pbf(&files, output.open(&host)?, &options, &host)
                    } else {
                        if repair && type_filter.is_some() && clean.is_empty() {
                            return Err(usage(
                                &["cat"],
                                "--repair with --type needs --clean: the type passthrough copies \
                             selected indexed blobs unread",
                            ));
                        }
                        let options = ConcatenateOptions {
                            type_filter: TypeFilter::or_all(type_filter),
                            clean: clean_attrs(&clean),
                            repair_repeated_info: repair,
                            compression,
                            backend,
                            direct_reads,
                            allow_unindexed: force,
                            header: header.overrides(),
                        };
                        run_cat(&files, output.open(&host)?, &options, &host)
                    }
                }
                Command::Sort {
                    file,
                    output,
                    compression,
                    io,
                    uring,
                    force,
                    distrust_metadata,
                    header,
                } => {
                    let options = SortOptions {
                        distrust_blob_indexes: distrust_metadata,
                        compression: compression.compression,
                        backend: output_backend(io.direct_io, uring.io_uring),
                        direct_reads: io.direct_io,
                        allow_unindexed: force.force,
                        header: header.overrides(),
                    };
                    run_sort(&file, output.open(&host)?, &options, &host)
                }
                Command::Repack {
                    file,
                    output,
                    elements_per_blob,
                    compression,
                    io,
                    uring,
                    force,
                    header,
                } => {
                    let options = RepackOptions {
                        elements_per_blob,
                        compression: compression.compression,
                        backend: output_backend(io.direct_io, uring.io_uring),
                        direct_reads: io.direct_io,
                        allow_unindexed: force.force,
                        header: header.overrides(),
                    };
                    run_repack(&file, output.open(&host)?, &options, &host)
                }
                Command::Degrade {
                    file,
                    output,
                    unsort,
                    unsort_intra,
                    strip_locations,
                    strip_indexdata,
                    strip_tagdata,
                    corrupt_tagdata,
                    corrupt_indexdata,
                    corrupt_indexdata_kind,
                    strip_bbox,
                    drop_ids,
                    elements_per_blob,
                    force,
                    compression,
                    io,
                    uring,
                    header,
                } => {
                    let options = DegradeOptions {
                        compression: compression.compression,
                        backend: output_backend(io.direct_io, uring.io_uring),
                        direct_reads: io.direct_io,
                        allow_unindexed: force,
                        header: header.overrides(),
                    };
                    // One of the decode-path flags given is what asks for the
                    // re-encode (`degrade_reencodes`, which the advice shares).
                    // Clap has already refused `--unsort` with `--unsort-intra`.
                    let reencodes = degrade_reencodes(
                        unsort,
                        unsort_intra,
                        strip_locations,
                        drop_ids.is_some(),
                    );
                    let unsort = if unsort {
                        Some(pbfhogg::transform::Unsort::CrossBlob)
                    } else if unsort_intra {
                        Some(pbfhogg::transform::Unsort::IntraBlob)
                    } else {
                        None
                    };
                    let reencode = reencodes.then_some(pbfhogg::transform::Reencode {
                        block_cap: elements_per_blob,
                        unsort,
                        strip_locations,
                        drop_ids,
                    });
                    let flags = DegradeFlags {
                        reencode,
                        strip_indexdata,
                        strip_tagdata,
                        corrupt_tagdata,
                        corrupt_indexdata,
                        corrupt_indexdata_kind,
                        strip_bbox,
                    };
                    run_degrade(&file, output.open(&host)?, flags, &options, &host)
                }
                Command::Renumber {
                    file,
                    output,
                    start_id,
                    compression,
                    io,
                    header,
                } => {
                    let options = RenumberOptions {
                        start_node_id: start_id.node,
                        start_way_id: start_id.way,
                        start_relation_id: start_id.relation,
                        compression,
                        backend: output_backend(io.direct_io, false),
                        direct_reads: io.direct_io,
                        header: header.overrides(),
                    };
                    run_renumber(&file, output.open(&host)?, &options, &host)
                }
                Command::TagsFilter {
                    file,
                    output,
                    input_kind: _,
                    omit_referenced,
                    invert_match,
                    remove_tags,
                    expressions_file: _,
                    expressions: _,
                    compression,
                    force,
                    distrust,
                    io,
                    jobs,
                    header,
                } => {
                    // `validate_command` read and checked the expressions before
                    // the input was opened: a malformed expression, or an
                    // expressions file with none in it, is refused first.
                    let (kind, expressions) =
                        tags_filter_kind.unwrap_or((InputKind::Pbf, Vec::new()));
                    match kind {
                        InputKind::Osc => run_tags_filter_osc(
                            &file,
                            output.open(&host)?,
                            &expressions,
                            jobs,
                            &host,
                        ),
                        InputKind::Pbf => {
                            let opts = tags_filter_options(
                                TagsFilterFlags {
                                    omit_referenced,
                                    remove_tags,
                                    invert_match,
                                    distrust_metadata: distrust.distrust_metadata,
                                    direct_io: io.direct_io,
                                    force,
                                },
                                compression.compression,
                                jobs,
                                header.overrides(),
                            );
                            run_tags_filter(&file, output.open(&host)?, &expressions, &opts, &host)
                        }
                    }
                }
                Command::Export {
                    file,
                    output,
                    overwrite,
                    format,
                    type_filter,
                    expressions_file,
                    expressions,
                    properties,
                    bbox,
                    metadata,
                    resolve_way_locations,
                    ignore_missing_nodes,
                    tmp_dir: _,
                } => {
                    // The options (expressions included) are built before the
                    // output is reserved, so a malformed expression is refused
                    // first.
                    let options = export_options(
                        format,
                        type_filter,
                        expressions_file.as_deref(),
                        &expressions,
                        properties,
                        bbox,
                        metadata,
                    )?;
                    let output = overwrite.open(output.as_deref(), &host)?;
                    if resolve_way_locations {
                        let output =
                            output.ok_or("--resolve-way-locations requires an output file")?;
                        let scratch = paths.create_scratch(&host)?;
                        // `validate_command` has refused other kinds. The pattern
                        // names every field, so a new one is not lost here.
                        let ExportOptions {
                            format,
                            kinds: ExportKinds::Ways,
                            expressions,
                            properties,
                            bbox,
                            metadata,
                            distrust_blob_indexes: false,
                        } = options
                        else {
                            return Err("--resolve-way-locations requires --type way".into());
                        };
                        let options = LocateAndExportWaysOptions {
                            format,
                            expressions,
                            properties,
                            bbox,
                            metadata,
                            ignore_missing_nodes,
                        };
                        run_locate_and_export_ways(&file, output, scratch, &options, &host)
                    } else {
                        run_export(&file, output, &options, &host)
                    }
                }
                Command::Diff {
                    old,
                    new,
                    suppress_common,
                    verbose,
                    osmium_summary,
                    output,
                    overwrite,
                    type_filter,
                    locations,
                    jobs,
                    format,
                    increment_version,
                    update_timestamp,
                    // Placed by `paths`.
                    tmp: _,
                    io,
                } => match format {
                    DiffFormat::Osc => {
                        // `validate_diff` refused a missing -o.
                        // The output is checked before the scratch directory is
                        // made, so a missing output directory reports the output.
                        let output_handle = overwrite
                            .open(output.as_deref(), &host)?
                            .ok_or("--output is required with --format osc")?;
                        let scratch = paths.create_scratch(&host)?;
                        accept_outcome(
                            &mut outcome,
                            run_derive_changes(
                                &old,
                                &new,
                                output_handle,
                                io.direct_io,
                                increment_version,
                                update_timestamp,
                                std::time::SystemTime::now,
                                jobs,
                                &host,
                                scratch,
                            ),
                        )
                    }
                    DiffFormat::Text => {
                        let flags = DiffFlags {
                            suppress_common,
                            verbose,
                            osmium_summary,
                            quiet,
                            locations,
                        };
                        // A text diff writes no scratch.
                        let output = overwrite.open(output.as_deref(), &host)?;
                        accept_outcome(
                            &mut outcome,
                            run_diff(
                                &old,
                                &new,
                                flags,
                                output,
                                type_filter,
                                jobs,
                                io.direct_io,
                                &host,
                            ),
                        )
                    }
                },
                Command::Digest { file, form, io } => {
                    let options = pbfhogg::inspect::DigestOptions {
                        form: form.into(),
                        direct_reads: io.direct_io,
                    };
                    let digest = pbfhogg::inspect::digest(&file, &options, &host)?;
                    let mut out = output::buffered();
                    digest.write_report(&mut out)?;
                    out.flush()?;
                    Ok(())
                }
                Command::Getid {
                    file,
                    output,
                    invert,
                    add_referenced,
                    remove_tags,
                    verbose_ids,
                    id_file,
                    id_osm_file,
                    default_type,
                    ids,
                    compression,
                    force,
                    io,
                    header,
                } => {
                    let backend = output_backend(io.direct_io, false);
                    // Positional IDs are parsed before the output is reserved; the
                    // ID files are read after, so an existing output is refused
                    // before a full pass over an -I PBF.
                    let sources =
                        IdSources::parse("getid", &ids, id_file, id_osm_file, default_type)?;
                    let output = output.open(&host)?;
                    // getid opens its input more than once, so it is pinned, and
                    // before any ID file is read: every input of the run is
                    // pinned before any is read (the -I PBF in `resolve`), and a
                    // FIFO or missing input is refused before a full -I pass. The
                    // same path given as the input and as -I is two inputs, each
                    // read from one file throughout.
                    let input = pbfhogg::PinnedInput::pin(&file, &host)?;
                    if invert {
                        let options = RemoveByIdOptions {
                            compression: compression.compression,
                            backend,
                            direct_reads: io.direct_io,
                            allow_unindexed: force.force,
                            header: header.overrides(),
                        };
                        run_removeid(&input, output, sources, &options, &host)
                    } else {
                        let options = SelectByIdOptions {
                            // Clap has refused `--remove-tags` without
                            // `--add-referenced`.
                            references: if remove_tags {
                                References::IncludeWithoutTags
                            } else if add_referenced {
                                References::Include
                            } else {
                                References::Omit
                            },
                            report_found: verbose_ids,
                            compression: compression.compression,
                            backend,
                            direct_reads: io.direct_io,
                            allow_unindexed: force.force,
                            header: header.overrides(),
                        };
                        run_getid(&input, output, sources, &options, &host)
                    }
                }
                Command::Getparents {
                    file,
                    output,
                    add_self,
                    id_file,
                    id_osm_file,
                    default_type,
                    ids,
                    compression,
                    io,
                    header,
                } => {
                    let options = SelectParentsOptions {
                        add_self,
                        compression: compression.compression,
                        backend: output_backend(io.direct_io, false),
                        direct_reads: io.direct_io,
                        header: header.overrides(),
                    };
                    let sources =
                        IdSources::parse("getparents", &ids, id_file, id_osm_file, default_type)?;
                    let output = output.open(&host)?;
                    // Pinned before any ID file is read, as getid's input: every
                    // input of the run is pinned before any is read (the -I PBF
                    // in `resolve`), and a FIFO or missing input is refused
                    // before a full -I pass. The same path given as the input
                    // and as -I is two inputs, each read from one file
                    // throughout.
                    let input = pbfhogg::PinnedInput::pin(&file, &host)?;
                    run_getparents(&input, output, sources, &options, &host)
                }
                Command::Extract {
                    file,
                    output,
                    overwrite,
                    staging_dir,
                    bbox,
                    polygon,
                    config,
                    directory,
                    simple,
                    smart,
                    set_bounds,
                    clean,
                    compression,
                    force,
                    io,
                    header,
                } => {
                    let strategy = extract_strategy(simple, smart);
                    let clean = clean_attrs(&clean);
                    let header = header.overrides();
                    let overwrite = overwrite_policy(overwrite);
                    if let Some(config_path) = config.as_deref() {
                        // The regions share one run with a writer of its
                        // own; `--direct-io` reaches its reads.
                        let options = ExtractManyOptions {
                            strategy,
                            set_bounds,
                            clean,
                            compression: compression.compression,
                            direct_reads: io.direct_io,
                            allow_unindexed: force,
                            header,
                        };
                        run_extract_config(
                            &file,
                            config_path,
                            directory.as_deref(),
                            overwrite,
                            staging_dir.as_deref(),
                            &options,
                            &host,
                            &mut leftovers,
                        )
                    } else if let Some(output) = output.as_ref() {
                        let options = ExtractOptions {
                            strategy,
                            set_bounds,
                            clean,
                            compression: compression.compression,
                            backend: output_backend(io.direct_io, false),
                            direct_reads: io.direct_io,
                            allow_unindexed: force,
                            header,
                        };
                        // The region (a polygon file is read here) is parsed
                        // before the output is reserved.
                        let region = extract_region(bbox, polygon.as_deref())?;
                        run_extract(
                            &file,
                            pbfhogg::Output::with_staging(
                                output,
                                overwrite,
                                pbfhogg::Staging::dir(staging_dir.as_deref()),
                                &host.diagnostics,
                            )?,
                            &region,
                            &options,
                            &host,
                        )
                    } else {
                        Err("--output is required without --config".into())
                    }
                }
                Command::AddLocationsToWays {
                    file,
                    output,
                    keep_untagged_nodes,
                    index_type,
                    inject_prepass,
                    ignore_missing_nodes,
                    compression,
                    force,
                    io,
                    header,
                    // Placed by `paths`.
                    tmp: _,
                } => {
                    // `validate_command` refused the hidden `dense` value.
                    let options = AddLocationsToWaysOptions {
                        keep_untagged_nodes,
                        index: index_type.resolve()?,
                        inject_prepass,
                        ignore_missing_nodes,
                        compression: compression.compression,
                        backend: output_backend(io.direct_io, false),
                        direct_reads: io.direct_io,
                        allow_unindexed: force,
                        header: header.overrides(),
                    };
                    // The output is checked before the scratch directory is made,
                    // so a missing output directory reports the output.
                    let output = output.open(&host)?;
                    let scratch = paths.create_scratch(&host)?;
                    run_add_locations_to_ways(&file, output, scratch, &options, &host)
                }
                Command::TimeFilter {
                    file,
                    output,
                    timestamp,
                    compression,
                    io,
                    header,
                } => {
                    let options = SnapshotAtOptions {
                        compression: compression.compression,
                        backend: output_backend(io.direct_io, false),
                        direct_reads: io.direct_io,
                        header: header.overrides(),
                    };
                    run_time_filter(&file, output.open(&host)?, timestamp, &options, &host)
                }
                Command::Inspect {
                    subcommand,
                    file,
                    indexed,
                    nodes,
                    jobs,
                    blocks,
                    id_ranges,
                    locations,
                    anomalies,
                    extended,
                    show,
                    get,
                    json,
                    io,
                    distrust,
                    force,
                } => {
                    if let Some(InspectCommand::Tags {
                        file: tags_file,
                        min_count,
                        max_count,
                        sort,
                        expressions_file,
                        expressions,
                        type_filter,
                        jobs: tags_jobs,
                        io: tags_io,
                        force: tags_force,
                    }) = subcommand
                    {
                        let options = CountTagsOptions {
                            // Parsed by `run_tags_count`.
                            expressions: Vec::new(),
                            type_filter: TypeFilter::or_all(type_filter),
                            min_count,
                            max_count,
                            order: sort.into(),
                            parallelism: tags_jobs,
                            distrust_blob_indexes: false,
                            allow_unindexed: tags_force.force,
                            direct_reads: tags_io.direct_io,
                        };
                        run_tags_count(
                            &tags_file,
                            expressions_file.as_deref(),
                            &expressions,
                            options,
                            &host,
                        )
                    } else {
                        #[expect(
                            clippy::expect_used,
                            reason = "clap requires the file unless a subcommand is given (required = true with subcommand_negates_reqs)"
                        )]
                        let file =
                            file.expect("clap requires a file without an inspect subcommand");
                        if let Some(show_id) = show {
                            return accept_outcome(
                                &mut outcome,
                                run_show_element(
                                    &file,
                                    show_id,
                                    distrust.distrust_metadata,
                                    io.direct_io,
                                    &host,
                                ),
                            );
                        }
                        accept_outcome(
                            &mut outcome,
                            run_inspect(
                                &file,
                                InspectFlags {
                                    indexed,
                                    nodes,
                                    id_ranges,
                                    locations,
                                    anomalies,
                                    extended,
                                    json,
                                    force,
                                    distrust_metadata: distrust.distrust_metadata,
                                    quiet,
                                },
                                jobs,
                                blocks,
                                get.as_ref(),
                                io.direct_io,
                                &host,
                            ),
                        )
                    }
                }
                Command::ApplyChanges {
                    base,
                    changes,
                    output,
                    compression,
                    force,
                    io,
                    uring,
                    locations_on_ways,
                    ignore_missing_nodes,
                    allow_version_regression,
                    jobs,
                    header,
                } => {
                    // Clap has refused `--ignore-missing-nodes` without
                    // `--locations-on-ways`, so `None` drops nothing here.
                    let opts = pbfhogg::changes::ApplyChangesOptions {
                        compression: compression.compression,
                        backend: output_backend(io.direct_io, uring.io_uring),
                        direct_reads: io.direct_io,
                        allow_unindexed: force,
                        header: header.overrides(),
                        locations_on_ways: locations_on_ways.then_some(
                            pbfhogg::changes::LocationsOnWays {
                                ignore_missing_nodes,
                            },
                        ),
                        parallelism: jobs,
                        allow_version_regression,
                    };
                    opts.validate()?;
                    run_apply_changes(&base, &changes, output.open(&host)?, &opts, &host)
                }
                Command::MergeChanges {
                    changes,
                    output,
                    simplify,
                    allow_version_regression,
                    jobs,
                    tmp: _,
                } => {
                    // The output is checked before the scratch directory is made,
                    // so a missing output directory reports the output.
                    let output = output.open(&host)?;
                    let ran = if simplify {
                        let options = pbfhogg::changes::SimplifyChangesOptions {
                            allow_version_regression,
                            parallelism: jobs,
                        };
                        pbfhogg::changes::simplify_changes(&changes, output, &options, &host)
                    } else {
                        // Made only where the run may spill (CommandPaths::of).
                        let scratch = paths.create_scratch_if_any(&host)?;
                        let options = pbfhogg::changes::MergeChangesOptions { parallelism: jobs };
                        pbfhogg::changes::merge_changes(&changes, output, scratch, &options, &host)
                    };
                    reported(ran, |stats| {
                        stats.write_summary(
                            &mut host.diagnostics.summary_writer("merge_changes.summary"),
                            simplify,
                        )
                    })?;
                    Ok(())
                }
                Command::Check {
                    file,
                    ids,
                    refs,
                    index,
                    locations,
                    agreement,
                    check_relations,
                    show_ids,
                    full,
                    type_filter,
                    max_errors,
                    json,
                    io,
                } => accept_outcome(
                    &mut outcome,
                    run_check(
                        &file,
                        CheckFlags {
                            ids,
                            refs,
                            index,
                            locations,
                            agreement,
                            check_relations,
                            show_ids,
                            full,
                            json,
                            quiet,
                        },
                        type_filter,
                        max_errors,
                        io.direct_io,
                        &host,
                    ),
                ),
                Command::BuildGeocodeIndex {
                    file,
                    output_dir,
                    street_level,
                    coarse_level,
                    admin_level,
                    admin_tolerance,
                    search_radius,
                    coarse_search_radius,
                    io,
                    overwrite,
                    allow_unindexed,
                    force,
                    // Placed by `paths`.
                    tmp: _,
                    staging_dir: _,
                } => {
                    // The one --force that is not the indexdata rule: it predates
                    // --overwrite and --allow-unindexed and still grants both, so
                    // say so every time rather than let it replace an index
                    // silently.
                    if force {
                        host::cli_warning(
                            "geocode.force_grants_overwrite",
                            format_args!(
                                "build-geocode-index --force also grants --overwrite: an existing \
                             index at --output-dir is replaced. Pass --overwrite and/or \
                             --allow-unindexed instead to say which you mean."
                            ),
                        );
                    }
                    run_build_geocode_index(
                        &file,
                        &output_dir,
                        GeocodeLevels {
                            street_level,
                            coarse_level,
                            admin_level,
                            admin_tolerance,
                            search_radius,
                            coarse_search_radius,
                        },
                        io.direct_io,
                        overwrite || force,
                        allow_unindexed || force,
                        &paths,
                        &host,
                    )
                }
                Command::GeocodeQuery { index, points } => {
                    geocode_query::run(&index, &points, &host)
                }
            }
        },
    );

    host.report_degradations();
    #[cfg(pbfhogg_test_hooks)]
    signals::test_hooks::write_count(&host.invocation);
    #[cfg(pbfhogg_test_hooks)]
    signals::test_hooks::write_replacement_report(&host.invocation);

    // From here on the outcome is decided; a "stopping" notice the signal
    // thread has not printed yet would be stale.
    signals::finish();
    let signal = signals::first_signal(&host.invocation);
    match result {
        Ok(()) => {
            if let Some(signo) = signal {
                // The work and any publication had completed (every early
                // stop is an error, and publication refuses once the token
                // is tripped before its decision): the result stands.
                host::cli_note(
                    "cli.signal_after_completion",
                    format_args!(
                        "{} arrived after the run had completed; its result stands",
                        signals::name(signo)
                    ),
                );
            }
            completed(outcome.code())
        }
        // A caught panic outranks everything else the run reports, a signal
        // that also arrived included: it is a defect, and no refusal or
        // interruption status may stand in for it.
        Err(e) if is_panic(e.as_ref()) => {
            output::cli_eprintln!("Error: {}", error_report(e.as_ref()));
            process::ExitCode::from(ExitStatus::Panicked.code())
        }
        // Decided before the reader-gone override: an interrupted run whose
        // stdout reader also left must not report success.
        Err(e) if is_cancelled(e.as_ref()) => {
            output::cli_eprintln!(
                "Error: interrupted by {}: the run stopped before completing, removed its \
                 staging and scratch files and published nothing",
                signal.map_or("a cancellation request", signals::name)
            );
            process::ExitCode::from(signals::exit_status(signal))
        }
        // A refusal found by a command's validation step: printed by clap,
        // with the usage status, exactly like a refusal clap found itself.
        Err(e) if e.is::<UsageError>() => match e.downcast_ref::<UsageError>() {
            Some(UsageError(err)) => clap_exit(err),
            None => process::ExitCode::from(ExitStatus::Usage.code()),
        },
        Err(e) => {
            if exit_code::is_stdout_gone(e.as_ref()) {
                // The command stopped because stdout's reader went away
                // (`pbfhogg ... | head`). Nobody is left to read a report
                // and nothing failed, so end quietly with success. Keyed on
                // the returned error, not on whether stdout ever failed: a
                // buffered writer dropped after an input error flushes into
                // the closed pipe too, and that must not erase the input
                // error (see `output`). A failed stderr still makes it `2`.
                completed(Outcome::Positive.code())
            } else {
                output::cli_eprintln!(
                    "Error: {}{}",
                    error_report(e.as_ref()),
                    output_hint(e.as_ref(), &advice).unwrap_or_default()
                );
                let status = if is_platform_unsupported(e.as_ref()) {
                    ExitStatus::PlatformUnsupported
                } else {
                    ExitStatus::Failed
                };
                process::ExitCode::from(status.code())
            }
        }
    }
    // `_guard` drops here, flushing the hotpath JSON report before the
    // returned `ExitCode` is converted to the process exit status.
}

// The closure owns dispatch's early returns. Both counter sets are emitted
// after it returns, including refusals and cancellation, before reporting the
// result or dropping the hotpath guard. This adds no probe, allocation or
// branch to dispatch.
fn finish_invocation<T>(invocation: &pbfhogg::host::Invocation, work: impl FnOnce() -> T) -> T {
    let result = work();
    invocation.emit_counters();
    result
}

#[allow(clippy::too_many_arguments)]
fn run_build_geocode_index(
    file: &std::path::Path,
    output_dir: &std::path::Path,
    levels: GeocodeLevels,
    direct_io: bool,
    overwrite: bool,
    allow_unindexed: bool,
    paths: &CommandPaths,
    host: &pbfhogg::host::Host,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    // The caller has already expanded the legacy `--force` into both
    // permissions. Refusals happen here, before any work.
    let output = pbfhogg::geocode_index::builder::index_output_with_staging(
        output_dir,
        overwrite_policy(overwrite),
        pbfhogg::Staging::dir(paths.staging_dir()),
        &host.diagnostics,
    )?;
    // After the output, so an existing index directory is judged before the
    // run's scratch directory could be made inside it.
    let scratch = paths.create_scratch(host)?;
    // Exhaustive on purpose: a new `BuildConfig` field must be wired here
    // rather than silently taking its default. The clap defaults already
    // come from `BuildConfig::default()`.
    let config = GeocodeBuildConfig {
        allow_unindexed,
        direct_io,
        street_level: levels.street_level,
        coarse_level: levels.coarse_level,
        admin_level: levels.admin_level,
        admin_tolerance_m: levels.admin_tolerance,
        fine_search_radius_m: levels.search_radius,
        coarse_search_radius_m: levels.coarse_search_radius,
    };
    // The library reports the counts itself, ahead of its closing "Done" line.
    pbfhogg::geocode_index::builder::build_geocode_index(file, &config, output, host, scratch)?;
    Ok(())
}

#[allow(clippy::too_many_lines, clippy::cognitive_complexity)]
fn run_check(
    path: &std::path::Path,
    flags: CheckFlags,
    type_filter: Option<TypeFilter>,
    max_errors: usize,
    direct_io: bool,
    host: &pbfhogg::host::Host,
) -> Result<Outcome, Box<dyn std::error::Error>> {
    let CheckFlags {
        ids,
        refs,
        index,
        locations,
        agreement,
        check_relations,
        show_ids,
        full,
        json,
        quiet,
    } = flags;
    // Default: run the --ids + --refs pair when no selector is given.
    //
    // `--index` and `--locations` are selectors like the other two, but NOT
    // part of the default set: each decompresses the entire file (locations
    // the way blobs once per partition), so folding them into a bare `check`
    // would silently multiply the cost of the command everyone already runs,
    // and `--locations` applies only to LocationsOnWays files. Either one
    // suppresses the default, so `check --index` runs only the metadata
    // verification.
    let any_selector = ids || refs || index || locations;
    let run_ids = ids || !any_selector;
    let run_refs = refs || !any_selector;
    let run_index = index;
    let run_locations = locations;
    // Flags that apply to one check mode only were refused by
    // `validate_check`.

    let mut failed = false;
    let file_name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    // On the command line 0 is no limit; in the library it is 0.
    let max_violations = (max_errors > 0).then_some(max_errors);
    // One --max-errors and one --direct-io go to every selected check, each
    // of which retains its own details: there is no shared detail budget.
    // The ref and location checks ignore --direct-io; `validate_check`
    // refused it where no selected check reads it.

    // With two or more checks selected (a bare `check` is ids then refs) the
    // run is several library calls on one input, each opening it afresh, so
    // the input is pinned here, before any of them, and each reads through
    // the pin: a file renamed over the input between two checks cannot have
    // one checked as one file and the next as the other. Alone, each check
    // decides for itself: `--ids` and `--locations` pin (they open more than
    // once), `--index` and `--refs` open once, so `--index` alone still reads
    // a FIFO.
    let pin = if [run_ids, run_index, run_refs, run_locations]
        .into_iter()
        .filter(|&run| run)
        .count()
        > 1
    {
        Some(pbfhogg::PinnedInput::pin(path, host)?)
    } else {
        None
    };
    let input: pbfhogg::InputSource<'_> = pin.as_ref().map_or(path.into(), Into::into);

    // Run checks and collect results. The location check runs first: it
    // sizes its store from the memory the host reports available before it
    // reads a blob, and on a host that charges page cache to the process (a
    // cgroup v2 limit) another check streaming the whole file first would
    // leave that figure far below what the run can use. The report order
    // below is unchanged.
    let locations_report = if run_locations {
        let opts = pbfhogg::inspect::CheckWayLocationsOptions {
            require_agreement: agreement,
            max_violations,
            direct_reads: direct_io,
            ..Default::default()
        };
        let report = pbfhogg::inspect::check_way_locations(input, &opts, host)?;
        if !report.passed() {
            failed = true;
        }
        Some(report)
    } else {
        None
    };

    let ids_opts = pbfhogg::inspect::CheckIdsOptions {
        type_filter: TypeFilter::or_all(type_filter),
        find_duplicates: full,
        max_violations,
        direct_reads: direct_io,
        ..Default::default()
    };
    // Without --show-ids refs retains no details, so --max-errors (still
    // read by the other checks a run may select) does not reach it.
    let refs_opts = pbfhogg::inspect::CheckReferencesOptions {
        relations: check_relations,
        max_violations: if show_ids { max_violations } else { Some(0) },
        direct_reads: direct_io,
        ..Default::default()
    };
    // The ID and reference checks together read the file once. Their
    // outcomes are consumed where the two separate calls stood, so an ID
    // check error still ends the run before the index check, and a
    // reference check error still surfaces after it.
    let mut paired_refs = None;
    let ids_report = if run_ids {
        let report = if run_refs {
            let pair =
                pbfhogg::inspect::check_ids_and_references(input, &ids_opts, &refs_opts, host)?;
            paired_refs = Some(pair.references);
            pair.ids?
        } else {
            pbfhogg::inspect::check_ids(input, &ids_opts, host)?
        };
        if !report.passed() {
            failed = true;
        }
        Some(report)
    } else {
        None
    };

    let index_report = if run_index {
        let opts = pbfhogg::inspect::CheckBlobIndexesOptions {
            max_violations,
            direct_reads: direct_io,
        };
        let report = pbfhogg::inspect::check_blob_indexes(input, &opts, host)?;
        if !report.passed() {
            failed = true;
        }
        Some(report)
    } else {
        None
    };

    let refs_result = if run_refs {
        let result = match paired_refs {
            Some(result) => result?,
            None => pbfhogg::inspect::check_references(input, &refs_opts, host)?,
        };
        if !result.passed() {
            failed = true;
        }
        Some(result)
    } else {
        None
    };

    // Output. The verdict is decided above, before a byte is written, so a
    // reader that stops early (`check x | head -1`) must not cost the exit
    // status that carries it.
    let printed = (|| -> Result<(), Box<dyn std::error::Error>> {
        let mut out = output::buffered();
        if json {
            use pbfhogg::inspect::CheckOutcome;
            let mut combined = serde_json::Map::new();
            if let Some(ref report) = ids_report {
                let value = match report {
                    CheckOutcome::Complete(report) => report.to_json_value(&file_name),
                    CheckOutcome::Stopped(stopped) => stopped.to_json_value(&file_name),
                };
                combined.insert("ids".to_string(), value);
            }
            if let Some(ref report) = index_report {
                combined.insert("index".to_string(), report.to_json_value(&file_name));
            }
            if let Some(CheckOutcome::Stopped(stopped)) = &refs_result {
                combined.insert("refs".to_string(), stopped.to_json_value(&file_name));
            }
            if let Some(CheckOutcome::Complete(result)) = &refs_result {
                // Without --check-relations the relation counts print as 0.
                let relations = result.relations.as_ref();
                let count =
                    |of: fn(&pbfhogg::inspect::RelationReferences) -> u64| relations.map_or(0, of);
                let mut refs_obj = serde_json::json!({
                    "node_count": result.nodes,
                    "way_count": result.ways,
                    "relation_count": count(|r| r.relations),
                    "missing_node_refs": result.missing_nodes.elements,
                    "missing_node_ref_occurrences": result.missing_nodes.references,
                    "missing_way_refs": count(|r| r.missing_ways.elements),
                    "missing_node_members": count(|r| r.missing_nodes.elements),
                    "missing_relation_members": count(|r| r.missing_relations.elements),
                    "missing_relation_member_occurrences":
                        count(|r| r.missing_relations.references),
                    "passed": result.passed(),
                });
                if show_ids {
                    let details: Vec<_> = result
                        .missing
                        .iter()
                        .map(|reference| {
                            serde_json::json!({
                                "missing": reference.missing.to_string(),
                                "referenced_by": reference.referenced_by.to_string(),
                            })
                        })
                        .collect();
                    if let Some(m) = refs_obj.as_object_mut() {
                        m.insert(
                            "missing_details".to_string(),
                            serde_json::Value::Array(details),
                        );
                    }
                }
                combined.insert("refs".to_string(), refs_obj);
            }
            if let Some(ref report) = locations_report {
                let value = match report {
                    CheckOutcome::Complete(report) => report.to_json_value(&file_name),
                    CheckOutcome::Stopped(stopped) => stopped.to_json_value(&file_name),
                };
                combined.insert("locations".to_string(), value);
            }
            writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&serde_json::Value::Object(combined))?
            )?;
        } else if !quiet {
            use pbfhogg::inspect::CheckOutcome;
            match &ids_report {
                Some(CheckOutcome::Complete(report)) => {
                    report.write_human(&mut out, &file_name, full)?;
                }
                Some(CheckOutcome::Stopped(stopped)) => {
                    writeln!(out, "Verify IDs: {file_name}")?;
                    writeln!(out, "ID check stopped: {stopped}")?;
                }
                None => {}
            }
            if let Some(ref report) = index_report {
                if ids_report.is_some() {
                    writeln!(out, "\n---\n")?;
                }
                report.write_human(&mut out, &file_name)?;
                if report.total_violations > report.violations.len() as u64 {
                    host::cli_note(
                        "cli.check_index_capped",
                        format_args!("raise --max-errors to see every violation"),
                    );
                }
            }
            if let Some(CheckOutcome::Stopped(stopped)) = &refs_result {
                if ids_report.is_some() || index_report.is_some() {
                    writeln!(out, "\n---\n")?;
                }
                writeln!(out, "Reference check stopped: {stopped}")?;
            }
            if let Some(CheckOutcome::Complete(result)) = &refs_result {
                if show_ids {
                    for reference in &result.missing {
                        writeln!(out, "{reference}")?;
                    }
                }
                if ids_report.is_some() || index_report.is_some() {
                    writeln!(out, "\n---\n")?;
                }
                writeln!(
                    out,
                    "Elements: {} nodes, {} ways, {} relations",
                    result.nodes,
                    result.ways,
                    result.relations.map_or(0, |found| found.relations)
                )?;
                // The occurrences are named where osmium check-refs counts them.
                let missing = result.missing_nodes;
                let mut total = missing.elements;
                if missing.references > missing.elements {
                    writeln!(
                        out,
                        "Missing node refs in ways: {} ({} references)",
                        missing.elements, missing.references,
                    )?;
                } else if missing.elements > 0 {
                    writeln!(out, "Missing node refs in ways: {}", missing.elements)?;
                }
                if let Some(found) = result.relations {
                    total += found.missing_ways.elements
                        + found.missing_nodes.elements
                        + found.missing_relations.elements;
                    if found.missing_ways.elements > 0 {
                        writeln!(
                            out,
                            "Missing way refs in relations: {}",
                            found.missing_ways.elements
                        )?;
                    }
                    if found.missing_nodes.elements > 0 {
                        writeln!(
                            out,
                            "Missing node members in relations: {}",
                            found.missing_nodes.elements
                        )?;
                    }
                    let missing = found.missing_relations;
                    if missing.references > missing.elements {
                        writeln!(
                            out,
                            "Missing relation members: {} ({} references)",
                            missing.elements, missing.references,
                        )?;
                    } else if missing.elements > 0 {
                        writeln!(out, "Missing relation members: {}", missing.elements)?;
                    }
                }
                if result.passed() {
                    writeln!(out, "Referential integrity: OK")?;
                } else {
                    writeln!(
                        out,
                        "Referential integrity: FAILED ({total} missing references)"
                    )?;
                }
            }
            if let Some(ref report) = locations_report {
                if ids_report.is_some() || index_report.is_some() || refs_result.is_some() {
                    writeln!(out, "\n---\n")?;
                }
                match report {
                    CheckOutcome::Complete(report) => {
                        report.write_human(&mut out, &file_name)?;
                        if report.total_violations() > report.violations.len() as u64 {
                            host::cli_note(
                                "cli.check_locations_capped",
                                format_args!("raise --max-errors to see every violation"),
                            );
                        }
                    }
                    CheckOutcome::Stopped(stopped) => {
                        writeln!(out, "Location check stopped: {stopped}")?;
                    }
                }
            }
        }
        // One note per stop reason met, whichever checks met it: the repair
        // for a false kind claim (`cat --reindex`) is not the one for a
        // partially indexed file (plain `cat`, which keeps carried indexdata
        // and indexes the blobs that lack it), so neither replaces the other.
        let reasons = [
            stop_reason(ids_report.as_ref()),
            stop_reason(refs_result.as_ref()),
            stop_reason(locations_report.as_ref()),
        ];
        let any_contradiction = reasons
            .iter()
            .any(|r| matches!(r, Some(pbfhogg::inspect::StopReason::KindContradiction(_))));
        let any_partial = reasons
            .iter()
            .any(|r| matches!(r, Some(pbfhogg::inspect::StopReason::PartiallyIndexed)));
        if any_partial {
            host::cli_note(
                "cli.check_stopped_on_partial_index",
                format_args!(
                    "`pbfhogg cat {path} -o indexed.osm.pbf` indexes every blob that lacks \
                     indexdata. {otherwise}",
                    path = exit_code::shell_word(path),
                    otherwise = exit_code::if_cat_refuses(&exit_code::shell_word(path)),
                ),
            );
        }
        if any_contradiction {
            host::cli_note(
                "cli.check_stopped_on_kind_claim",
                format_args!(
                    "`pbfhogg check --index {path}` reports every blob whose indexdata \
                     disagrees with its contents. {repair}",
                    path = exit_code::shell_word(path),
                    repair = exit_code::repair_advice(&exit_code::shell_word(path)),
                ),
            );
        }
        out.flush()?;
        Ok(())
    })();
    output::tolerate_reader_gone(printed)?;

    Ok(if failed {
        Outcome::Negative
    } else {
        Outcome::Positive
    })
}

/// Why a check stopped, if it ran and stopped.
fn stop_reason<R>(
    outcome: Option<&pbfhogg::inspect::CheckOutcome<R>>,
) -> Option<pbfhogg::inspect::StopReason> {
    match outcome {
        Some(pbfhogg::inspect::CheckOutcome::Stopped(stopped)) => Some(stopped.reason),
        _ => None,
    }
}

/// `options` without the expressions, which are parsed here.
fn run_tags_count(
    path: &std::path::Path,
    expressions_file: Option<&std::path::Path>,
    expressions: &[String],
    mut options: CountTagsOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    let all_expressions = combine_expressions(expressions_file, expressions)?;
    options.expressions = all_expressions
        .iter()
        .map(|text| text.parse())
        .collect::<pbfhogg::Result<_>>()
        .map_err(|e| usage(&["inspect", "tags"], format!("invalid expression: {e}")))?;
    // `--force` on a run that skips no blob on indexdata, which accepts
    // unindexed input anyway, is ineffective; the expressions decide that,
    // so it is refused here rather than by clap, still before the input.
    if options.allow_unindexed && !options.requires_indexdata() {
        return Err(force_refused(&["inspect", "tags"]));
    }
    let results = pbfhogg::inspect::count_tags(path, &options, host)?;

    use pbfhogg::text_quote::Quoted;
    let mut out = output::buffered();
    for entry in &results.rows {
        // Tab-separated, the key and value as JSON-compatible literals: a tab
        // or newline in the text cannot break field or row framing. A key
        // row has no value field, as in osmium.
        match &entry.value {
            Some(value) => writeln!(
                out,
                "{}\t{}\t{}",
                entry.count,
                Quoted(&entry.key),
                Quoted(value)
            )?,
            None => writeln!(out, "{}\t{}", entry.count, Quoted(&entry.key))?,
        }
    }
    out.flush()?;

    // No `=`: a harness scraping `key=value` lines from stderr would read it as
    // a metric.
    writeln!(
        host.diagnostics.summary_writer("tags_count.summary"),
        "{} key rows and {} key/value rows counted, {} passed the count thresholds",
        results.key_rows,
        results.pair_rows,
        results.rows.len(),
    )?;
    Ok(())
}

/// Print what a run reports about its output once that is in place: after a
/// success, and where only the sync of a directory failed after that. How many
/// locations were made up, say, is told nowhere else, and the output stays. The
/// publication's error is then the one to report, whatever comes of `report`.
fn reported<T: 'static>(
    ran: pbfhogg::Result<T>,
    report: impl FnOnce(&T) -> std::io::Result<()>,
) -> pbfhogg::Result<T> {
    match &ran {
        Ok(result) => report(result)?,
        Err(err) => {
            if let Some(result) = err.published_result() {
                drop(report(result));
            }
        }
    }
    ran
}

/// [`reported`] for text the CLI wrote to `output` itself: publish it, `stats`
/// being what the run returned.
fn publish_reported<T>(
    output: pbfhogg::BoundOutput,
    stats: T,
    report: impl FnOnce(&T) -> std::io::Result<()>,
) -> pbfhogg::Result<T> {
    reported(output.publish(), |()| report(&stats))?;
    Ok(stats)
}

fn run_cat(
    files: &[PathBuf],
    output: pbfhogg::Output,
    options: &ConcatenateOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    let paths: Vec<&std::path::Path> = files.iter().map(AsRef::as_ref).collect();
    reported(
        pbfhogg::transform::concatenate(&paths, output, options, host),
        |stats| stats.write_summary(&mut host.diagnostics.summary_writer("cat.summary")),
    )?;
    Ok(())
}

fn run_sort(
    file: &std::path::Path,
    output: pbfhogg::Output,
    options: &SortOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    reported(
        pbfhogg::transform::sort(file, output, options, host),
        |stats| {
            stats.write_summary(&mut host.diagnostics.summary_writer("sort.summary"))?;
            host::note_unverified_claims(stats.elements_copied_claimed);
            Ok(())
        },
    )?;
    Ok(())
}

fn run_repack(
    file: &std::path::Path,
    output: pbfhogg::Output,
    options: &RepackOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    reported(
        pbfhogg::transform::repack(file, output, options, host),
        |stats| {
            stats.write_summary(
                options.elements_per_blob,
                &mut host.diagnostics.summary_writer("repack.summary"),
            )
        },
    )?;
    Ok(())
}

fn run_degrade(
    file: &std::path::Path,
    output: pbfhogg::Output,
    flags: DegradeFlags,
    options: &DegradeOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    reported(
        pbfhogg::transform::degrade(file, output, flags, options, host),
        |stats| {
            stats.write_summary(
                flags,
                &mut host.diagnostics.summary_writer("degrade.summary"),
            )
        },
    )?;
    Ok(())
}

fn run_renumber(
    file: &std::path::Path,
    output: pbfhogg::Output,
    options: &RenumberOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    reported(
        pbfhogg::transform::renumber(file, output, options, host),
        |stats| {
            stats.write_summary(&mut host.diagnostics.summary_writer("renumber.summary"))?;
            stats.report_warnings(&host.diagnostics);
            Ok(())
        },
    )?;
    Ok(())
}

/// tags-filter's expressions: the positional ones, then the `-e` file's,
/// checked to parse and to be non-empty. clap already refused a command line
/// with neither; this catches an `-e` file that holds none.
fn filter_expressions(
    expressions_file: Option<&std::path::Path>,
    expressions: &[String],
) -> Result<Vec<TagExpression>, Box<dyn std::error::Error>> {
    let all = combine_expressions(expressions_file, expressions)?;
    if all.is_empty() {
        return Err(usage(
            &["tags-filter"],
            "no filter expressions: the --expressions file holds none",
        ));
    }
    all.iter()
        .map(|text| text.parse())
        .collect::<pbfhogg::Result<_>>()
        .map_err(|e| usage(&["tags-filter"], format!("invalid expression: {e}")))
}

fn run_tags_filter(
    file: &std::path::Path,
    output: pbfhogg::Output,
    expressions: &[TagExpression],
    options: &FilterByTagsOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    reported(
        pbfhogg::subset::filter_by_tags(file, output, expressions, options, host),
        |stats| stats.write_summary(&mut host.diagnostics.summary_writer("tags_filter.summary")),
    )?;
    Ok(())
}

fn run_tags_filter_osc(
    changes: &std::path::Path,
    output: pbfhogg::Output,
    expressions: &[TagExpression],
    parallelism: pbfhogg::Parallelism,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    let options = pbfhogg::changes::FilterChangesOptions { parallelism };
    reported(
        pbfhogg::changes::filter_changes(changes, output, expressions, &options, host),
        |stats| {
            stats.write_summary(&mut host.diagnostics.summary_writer("tags_filter.osc.summary"))
        },
    )?;
    Ok(())
}

/// The library reports a missing header feature without naming any CLI
/// flag - a `Display` impl in a library has no idea which front end is
/// reading it. Naming flags is this binary's job, so the advice
/// is attached here, where they actually exist: `--type node` only to a run
/// that asked for nodes.
fn export_error(err: pbfhogg::Error, kinds: ExportKinds) -> Box<dyn std::error::Error> {
    if matches!(
        err.kind(),
        pbfhogg::ErrorKind::MissingFeature(f) if *f == pbfhogg::HeaderBlock::LOCATIONS_ON_WAYS
    ) {
        let hint = match kinds {
            ExportKinds::Ways => {
                "; if the input is sorted and has indexdata, --type way \
                 --resolve-way-locations with -o looks them up in it"
            }
            ExportKinds::NodesAndWays | ExportKinds::Nodes => {
                "; use --type node to export nodes only, or, if the input is sorted and has \
                 indexdata, --type way --resolve-way-locations with -o to look them up in it"
            }
        };
        return Box::new(Hinted::new(err, hint));
    }
    Box::new(err)
}

fn export_options(
    format: ExportFormatArg,
    kinds: Option<ExportKinds>,
    expressions_file: Option<&std::path::Path>,
    expressions: &[String],
    properties: Option<Vec<String>>,
    bbox: Option<pbfhogg::geo::Bbox>,
    metadata: bool,
) -> Result<ExportOptions, Box<dyn std::error::Error>> {
    // A malformed expression is a usage error like any other malformed flag
    // value.
    let expressions = combine_expressions(expressions_file, expressions)?
        .iter()
        .map(|text| text.parse())
        .collect::<pbfhogg::Result<_>>()
        .map_err(|e| usage(&["export"], format!("invalid expression: {e}")))?;
    Ok(ExportOptions {
        format: match format {
            ExportFormatArg::Geojsonseq => ExportFormat::NewlineDelimited,
            ExportFormatArg::Geojson => ExportFormat::FeatureCollection,
        },
        kinds: kinds.unwrap_or_default(),
        expressions,
        properties: properties.map(|keys| keys.into_iter().collect()),
        bbox,
        metadata,
        ..ExportOptions::default()
    })
}

fn run_export(
    file: &std::path::Path,
    output: Option<pbfhogg::Output>,
    options: &ExportOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    let summary = |stats: &pbfhogg::geojson::ExportStats| {
        stats.write_summary(&mut host.diagnostics.summary_writer("export_to.summary"))
    };
    if let Some(output) = output {
        export_to_file(
            output,
            host,
            |out| pbfhogg::geojson::export(file, out, options, host),
            summary,
        )
    } else {
        // `export` flushes its writer when it finishes, so a failed final
        // flush surfaces as an error rather than vanishing in a drop.
        pbfhogg::geojson::export(file, &mut output::buffered(), options, host)
            .and_then(|stats| Ok(summary(&stats)?))
    }
    .map_err(|err| export_error(err, options.kinds))
}

fn run_locate_and_export_ways(
    file: &std::path::Path,
    output: pbfhogg::Output,
    scratch: pbfhogg::scratch::RunScratch,
    options: &LocateAndExportWaysOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    export_to_file(
        output,
        host,
        |out| pbfhogg::geojson::locate_and_export_ways(file, out, scratch, options, host),
        |stats| stats.write_summary(&mut host.diagnostics.summary_writer("export_to.summary")),
    )?;
    Ok(())
}

/// Run an export into a staged file, publish it, and print what is in it once
/// it is in place ([`publish_reported`]). The input/output alias
/// refusal already ran, against the destination, when the command's paths were
/// checked.
fn export_to_file<T>(
    output: pbfhogg::Output,
    host: &pbfhogg::host::Host,
    export: impl FnOnce(&mut pbfhogg::OutputWriter) -> pbfhogg::Result<T>,
    summary: impl FnOnce(&T) -> std::io::Result<()>,
) -> pbfhogg::Result<()> {
    let output = output.bind(&host.invocation)?;
    let mut writer = output.writer()?;
    let stats = export(&mut writer)?;
    // The checked flush that lets the output be published.
    writer.finish()?;
    publish_reported(output, stats, summary).map(drop)
}

/// getid's and getparents' IDs: the positional ones already parsed (they
/// depend on `--default-type`, so they are parsed right after clap, before
/// any input is opened), and the ID files still to read.
struct IdSources {
    positional: ElementIds,
    id_file: Option<PathBuf>,
    id_osm_file: Option<PathBuf>,
    default_type: Option<ElementKind>,
}

impl IdSources {
    /// `command` names the subcommand for a usage error on a malformed ID.
    fn parse(
        command: &str,
        ids: &[String],
        id_file: Option<PathBuf>,
        id_osm_file: Option<PathBuf>,
        default_type: Option<DefaultTypeArg>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let default_type = default_type.map(ElementKind::from);
        Ok(Self {
            positional: pbfhogg::subset::parse_ids(ids, default_type)
                .map_err(|e| usage(&[command], e))?,
            id_file,
            id_osm_file,
            default_type,
        })
    }

    /// Read the ID files and merge everything. clap already refused a
    /// command line naming no ID source; this catches sources that hold no
    /// ID.
    ///
    /// The -I PBF is pinned before either ID file is read, so it is refused
    /// up front when it is not a regular file (a FIFO would
    /// block its open), and its one read goes through the pin.
    fn resolve(
        self,
        direct_io: bool,
        host: &pbfhogg::host::Host,
    ) -> Result<ElementIds, Box<dyn std::error::Error>> {
        let id_osm_pin = self
            .id_osm_file
            .as_deref()
            .map(|path| pbfhogg::PinnedInput::pin(path, host))
            .transpose()?;
        let mut id_set = self.positional;
        if let Some(path) = self.id_file.as_deref() {
            id_set.merge(&pbfhogg::subset::read_id_file(path, self.default_type)?);
        }
        if let Some(pin) = id_osm_pin.as_ref() {
            id_set.merge(&pbfhogg::subset::read_ids_from_pbf(pin, direct_io, host)?);
        }
        if id_set.is_empty() {
            // A runtime failure (exit 2), not a usage error, unlike
            // tags-filter's empty `-e` file: ID files are input data the
            // library reads after the output is checked (a malformed ID in
            // one is a library refusal too), while expressions are the
            // command line's own request, validated before any output.
            return Err("no IDs: the --id-file and --id-osm-file inputs hold none".into());
        }
        Ok(id_set)
    }
}

// `getid --verbose` is a deliberately exhaustive diagnostic: no output cap,
// and `print_missing_ids` collects the missing IDs before printing.
// With `-I` every input ID participates, so output and storage scale with
// the input. Both CLI references document this under getid; capping it
// would make the listing incomplete without saying which IDs were cut.
fn print_requested_ids(ids: &ElementIds) {
    output::cli_eprintln!("Requested IDs:");
    let mut line = None;
    for ElementId { kind, id } in ids.iter() {
        if line != Some(kind) {
            if line.is_some() {
                output::cli_eprintln!();
            }
            output::cli_eprint!("  {kind}s:");
            line = Some(kind);
        }
        output::cli_eprint!(" {id}");
    }
    if line.is_some() {
        output::cli_eprintln!();
    }
}

/// Report the requested IDs that never made it into the output.
///
/// `found` comes from the selection's own write path. This used to decode the
/// finished output PBF a second time, which roughly doubled the
/// command's runtime at planet scale for what is only a diagnostic.
fn print_missing_ids(requested: &ElementIds, found: &ElementIds) {
    let missing: Vec<ElementId> = requested.iter().filter(|&id| !found.contains(id)).collect();
    if missing.is_empty() {
        output::cli_eprintln!("Found all requested objects.");
    } else {
        output::cli_eprintln!("Did not find {} object(s):", missing.len());
        for id in missing {
            output::cli_eprintln!("  {id}");
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_diff(
    old: &std::path::Path,
    new: &std::path::Path,
    flags: DiffFlags,
    output: Option<pbfhogg::Output>,
    type_filter: Option<TypeFilter>,
    parallelism: pbfhogg::Parallelism,
    direct_io: bool,
    host: &pbfhogg::host::Host,
) -> Result<Outcome, Box<dyn std::error::Error>> {
    let DiffFlags {
        suppress_common,
        verbose,
        osmium_summary,
        quiet,
        locations,
    } = flags;

    let compare = pbfhogg::changes::CompareOptions {
        type_filter: TypeFilter::or_all(type_filter),
        locations,
        parallelism,
        direct_reads: direct_io,
    };
    let options = pbfhogg::changes::DiffOptions {
        compare,
        suppress_common,
        verbose,
    };
    let report = |stats: &pbfhogg::changes::DiffStats| {
        if osmium_summary {
            stats.write_osmium_summary(
                &mut host.diagnostics.summary_writer("diff.osmium_summary"),
            )?;
        } else {
            stats.write_summary(&mut host.diagnostics.summary_writer("diff.summary"))?;
        }
        host::note_unverified_claims(stats.common_claimed);
        Ok(())
    };
    let stats = if quiet {
        // The answer is the exit code: count, formatting nothing.
        // `validate_diff` refused every flag that shapes the text.
        pbfhogg::changes::diff_stats(old, new, &compare, host)?
    } else if let Some(output) = output {
        let output = output.bind(&host.invocation)?;
        let mut out = output.writer()?;
        let stats = pbfhogg::changes::diff(old, new, &mut out, &options, host)?;
        out.finish()?;
        // A diff that found differences is a completed answer, not a
        // failure: its output is published like any other.
        publish_reported(output, stats, report)?
    } else {
        // A reader that leaves early stops the diff here, before its verdict
        // exists, so the run ends with success rather than with the
        // differences status `run` cannot know.
        let mut out = output::buffered();
        let stats = pbfhogg::changes::diff(old, new, &mut out, &options, host)?;
        // Past the comparison the verdict exists: a reader met only at the
        // final flush must not cost it.
        output::tolerate_reader_gone(out.flush())?;
        report(&stats)?;
        stats
    };
    Ok(if stats.has_differences() {
        Outcome::Negative
    } else {
        Outcome::Positive
    })
}

// Keep clock resolution at the CLI boundary. The library receives one instant
// for every deletion; the clock is called only when the flag requests it.
fn derive_timestamp(
    update: bool,
    now: impl FnOnce() -> std::time::SystemTime,
) -> Result<Option<u64>, std::time::SystemTimeError> {
    if update {
        Ok(Some(now().duration_since(std::time::UNIX_EPOCH)?.as_secs()))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod derive_clock_tests {
    // Exercise the CLI operation through publication and gzip/XML encoding,
    // with the same injected clock boundary used by the real command.
    #[test]
    #[allow(clippy::expect_used)]
    #[allow(clippy::disallowed_methods)] // test fixture files in scratch, not operator inputs or outputs
    fn fixed_instant_reaches_published_osc() {
        use pbfhogg::Compression;
        use pbfhogg::host::{
            Diagnostics, Executor, Fixed, Host, Invocation, NoProcessActions, PageCachePolicy,
        };
        use pbfhogg::write::PbfWriter;
        use pbfhogg::write::{BlockBuilder, HeaderBuilder, Metadata};
        use std::io::Read;

        let dir = pbfhogg_test_scratch::scratch();
        let old = dir.path().join("old.pbf");
        let new = dir.path().join("new.pbf");
        for (path, populated) in [(&old, true), (&new, false)] {
            let mut writer = PbfWriter::new(
                std::fs::File::create(path).expect("input"),
                Compression::default(),
            );
            writer
                .write_header(&HeaderBuilder::new().sorted().build().expect("header"))
                .expect("write header");
            if populated {
                let mut block = BlockBuilder::new();
                let meta = Metadata {
                    version: 2,
                    timestamp: 17,
                    changeset: 0,
                    uid: 0,
                    user: "",
                    visible: true,
                };
                for id in [1, 2] {
                    block.add_node(id, 0, 0, std::iter::empty::<(&str, &str)>(), Some(&meta));
                }
                writer
                    .write_primitive_block(block.take().expect("block").expect("nonempty"))
                    .expect("write block");
            }
            writer.flush().expect("flush");
        }
        for jobs in [1, 4] {
            let host = Host {
                diagnostics: Diagnostics::discard(),
                process: std::sync::Arc::new(NoProcessActions),
                resources: std::sync::Arc::new(Fixed {
                    parallelism: std::num::NonZeroUsize::new(4),
                    memory_available: Some(8 << 30),
                }),
                page_cache: PageCachePolicy::Keep,
                executor: Executor::Pool(std::sync::Arc::new(
                    rayon::ThreadPoolBuilder::new()
                        .num_threads(4)
                        .build()
                        .expect("test executor pool"),
                )),
                invocation: Invocation::new(),
            };
            let osc = dir.path().join(format!("changes-{jobs}.osc.gz"));
            let output = pbfhogg::Output::new(&osc, pbfhogg::Overwrite::Refuse, &host.diagnostics)
                .expect("output");
            let scratch = pbfhogg::scratch::RunScratch::create(dir.path(), &host).expect("scratch");
            let mut clock_calls = 0;
            let outcome = super::run_derive_changes(
                &old,
                &new,
                output,
                false,
                true,
                true,
                || {
                    clock_calls += 1;
                    // fixture-time: the injected clock's instant, data the output is checked against
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_123)
                },
                pbfhogg::Parallelism::from_jobs(jobs),
                &host,
                scratch,
            )
            .expect("derive and publish");
            assert!(matches!(outcome, super::Outcome::Negative));
            assert_eq!(clock_calls, 1);
            let mut xml = String::new();
            flate2::read::MultiGzDecoder::new(std::fs::File::open(&osc).expect("published OSC"))
                .read_to_string(&mut xml)
                .expect("gzip XML");
            assert_eq!(
                xml.matches("timestamp=\"2023-11-14T22:15:23Z\"").count(),
                2,
                "{xml}"
            );
            assert_eq!(xml.matches("version=\"3\"").count(), 2, "{xml}");
            assert!(xml.contains("<delete"), "{xml}");
        }
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn resolves_one_exact_instant_only_when_requested() {
        // fixture-time: the injected clock's instant, data the result is checked against
        let instant = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_123);
        assert_eq!(
            super::derive_timestamp(true, || instant).expect("valid instant"),
            Some(1_700_000_123)
        );
        assert_eq!(
            super::derive_timestamp(false, || panic!("clock must not be read"))
                .expect("no clock needed"),
            None
        );
        pbfhogg_test_scratch::refused(
            super::derive_timestamp(true, || {
                std::time::UNIX_EPOCH
                // fixture-time: an instant before the epoch, the refused input
                - std::time::Duration::from_secs(1)
            }),
            "second time provided was later than self",
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn run_derive_changes(
    old: &std::path::Path,
    new: &std::path::Path,
    output: pbfhogg::Output,
    direct_io: bool,
    increment_version: bool,
    update_timestamp: bool,
    now: impl FnOnce() -> std::time::SystemTime,
    parallelism: pbfhogg::Parallelism,
    host: &pbfhogg::host::Host,
    scratch: pbfhogg::scratch::RunScratch,
) -> Result<Outcome, Box<dyn std::error::Error>> {
    let options = pbfhogg::changes::DeriveChangesOptions {
        increment_delete_version: increment_version,
        delete_timestamp: derive_timestamp(update_timestamp, now)?,
        parallelism,
        direct_reads: direct_io,
    };
    let stats = reported(
        pbfhogg::changes::derive_changes(old, new, output, scratch, &options, host),
        |stats| stats.write_summary(&mut host.diagnostics.summary_writer("derive.summary")),
    )?;
    // The same verdict as a text diff: an OSC diff that holds changes is a
    // completed answer whose output is published, and exits 1.
    Ok(if stats.creates + stats.modifies + stats.deletes > 0 {
        Outcome::Negative
    } else {
        Outcome::Positive
    })
}

fn run_getid(
    input: &pbfhogg::PinnedInput,
    output: pbfhogg::Output,
    sources: IdSources,
    options: &SelectByIdOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    let id_set = sources.resolve(options.direct_reads, host)?;
    if options.report_found {
        print_requested_ids(&id_set);
    }
    reported(
        pbfhogg::subset::select_by_id(input, output, &id_set, options, host),
        |stats| {
            stats.write_summary(&mut host.diagnostics.summary_writer("getid.summary"))?;
            if let Some(found) = stats.found.as_ref() {
                print_missing_ids(&id_set, found);
            }
            Ok(())
        },
    )?;
    Ok(())
}

fn run_getparents(
    input: &pbfhogg::PinnedInput,
    output: pbfhogg::Output,
    sources: IdSources,
    options: &SelectParentsOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    let id_set = sources.resolve(options.direct_reads, host)?;
    reported(
        pbfhogg::subset::select_parents(input, output, &id_set, options, host),
        |stats| stats.write_summary(&mut host.diagnostics.summary_writer("getparents.summary")),
    )?;
    Ok(())
}

fn run_removeid(
    input: &pbfhogg::PinnedInput,
    output: pbfhogg::Output,
    sources: IdSources,
    options: &RemoveByIdOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    let id_set = sources.resolve(options.direct_reads, host)?;
    reported(
        pbfhogg::subset::remove_by_id(input, output, &id_set, options, host),
        |stats| {
            stats.write_summary(&mut host.diagnostics.summary_writer("getid.summary"))?;
            host::note_unverified_claims(stats.elements_copied_claimed);
            Ok(())
        },
    )?;
    Ok(())
}

fn extract_strategy(simple: bool, smart: bool) -> pbfhogg::subset::ExtractStrategy {
    if simple {
        pbfhogg::subset::ExtractStrategy::Simple
    } else if smart {
        pbfhogg::subset::ExtractStrategy::Smart
    } else {
        pbfhogg::subset::ExtractStrategy::CompleteWays
    }
}

/// The single-extract region. clap made `--bbox` and `--polygon` a required,
/// exclusive pair and already parsed the bbox; a polygon file is read here.
fn extract_region(
    bbox: Option<pbfhogg::geo::Bbox>,
    polygon_path: Option<&std::path::Path>,
) -> Result<pbfhogg::subset::Region, Box<dyn std::error::Error>> {
    match (bbox, polygon_path) {
        (Some(bbox), None) => Ok(pbfhogg::subset::Region::Bbox(bbox)),
        (None, Some(p)) => Ok(pbfhogg::subset::Polygon::from_geojson_file(p)?.into()),
        (None, None) => Err("one of --bbox or --polygon is required".into()),
        (Some(_), Some(_)) => Err("--bbox and --polygon are mutually exclusive".into()),
    }
}

fn run_extract(
    file: &std::path::Path,
    output: pbfhogg::Output,
    region: &pbfhogg::subset::Region,
    options: &ExtractOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    reported(
        pbfhogg::subset::extract(file, output, region, options, host),
        |stats| {
            stats.write_summary(
                options.strategy,
                &mut host.diagnostics.summary_writer("extract.summary"),
            )
        },
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_extract_config(
    file: &std::path::Path,
    config_path: &std::path::Path,
    directory_override: Option<&std::path::Path>,
    overwrite: pbfhogg::Overwrite,
    staging_dir: Option<&std::path::Path>,
    options: &ExtractManyOptions,
    host: &pbfhogg::host::Host,
    leftovers: &mut LeftoverScanner,
) -> Result<(), Box<dyn std::error::Error>> {
    // Under -d an absolute configured output is compared with the configured
    // output directory, which the library derives from the config path. A
    // relative config path would leave that directory relative and the
    // comparison could never match, so the working directory is applied here,
    // where process state belongs.
    let anchored_config;
    let parse_path = if directory_override.is_some() && config_path.is_relative() {
        anchored_config = std::path::absolute(config_path)?;
        anchored_config.as_path()
    } else {
        config_path
    };
    let slots = pbfhogg::subset::parse_extract_config(parse_path, directory_override)?;

    // Every input the run reads: the PBF, the config itself, and each
    // `polygon_file` the config names.
    for slot in &slots {
        let mut inputs: Vec<&std::path::Path> = vec![file, config_path];
        inputs.extend(slots.iter().filter_map(|s| s.polygon_file.as_deref()));
        reject_aliases(&inputs, &slot.output)?;
    }
    // The config names the outputs, so only now are their directories known.
    // Scanned before any output is reserved, each directory once.
    for slot in &slots {
        leftovers.dir(&parent_of(&slot.output), host);
    }
    // Every output the config names is checked here, before any extraction:
    // an existing one (without --overwrite), a symlink, two slots resolving
    // to one file. A config with many regions never fails on a late one
    // after the early ones were extracted. A --staging-dir is checked against
    // every output's directory before any member is reserved. (It was
    // scanned with the command's other locations.)
    //
    // Building the set opens a staging descriptor per region, before
    // `extract_many` asks the host for the descriptors its run holds. The
    // CLI's process policy raises the soft open-file limit to the hard one
    // whenever a command asks and never restores it, so ask here first: a
    // config with more regions than the default soft limit leaves room for
    // then fails only past the hard limit. The answer is a snapshot that
    // reserves nothing; the library's own admission decides the run.
    drop(host.process.fd_allowance(slots.len() as u64));
    let outputs = pbfhogg::OutputSet::files_with_staging(
        slots.iter().map(|slot| &slot.output),
        overwrite,
        pbfhogg::Staging::dir(staging_dir),
        &host.diagnostics,
    )?;
    let destinations: Vec<PathBuf> = outputs
        .iter()
        .map(|output| output.destination().to_path_buf())
        .collect();
    let regions: Vec<pbfhogg::subset::Region> = slots.into_iter().map(|slot| slot.region).collect();

    host::cli_progress(
        "extract.multi.start",
        format_args!("Multi-extract: {} extracts from config", regions.len()),
    );
    // Extraction is all-or-nothing, and so, as far as failures allow, is
    // publication: the set is published as a group, rolling back members
    // already installed if a later one fails.
    let ran = pbfhogg::subset::extract_many(file, &regions, outputs, options, host);
    reported(ran, |all_stats| {
        for (i, stats) in all_stats.iter().enumerate() {
            // One summary writer per region, the region's label written into it
            // ahead of the summary, so the label and the summary's first line
            // are one event and `--quiet` drops both.
            let mut summary = host.diagnostics.summary_writer("extract.summary");
            write!(summary, "  [{}] {} - ", i + 1, destinations[i].display())?;
            stats.write_summary(options.strategy, &mut summary)?;
        }
        Ok(())
    })?;
    Ok(())
}

fn run_add_locations_to_ways(
    file: &std::path::Path,
    output: pbfhogg::Output,
    scratch: pbfhogg::scratch::RunScratch,
    options: &AddLocationsToWaysOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    reported(
        pbfhogg::transform::add_locations_to_ways(file, output, scratch, options, host),
        |stats| {
            stats.write_summary(&mut host.diagnostics.summary_writer("altw.summary"))?;
            // Any of them: three claims need not have a sum.
            host::note_unverified_claims(
                stats
                    .nodes_copied_claimed
                    .max(stats.nodes_dropped_claimed)
                    .max(stats.relations_copied_claimed),
            );
            Ok(())
        },
    )?;
    Ok(())
}

fn run_time_filter(
    file: &std::path::Path,
    output: pbfhogg::Output,
    cutoff: i64,
    options: &SnapshotAtOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    reported(
        pbfhogg::subset::snapshot_at(file, output, cutoff, options, host),
        |stats| stats.write_summary(&mut host.diagnostics.summary_writer("time_filter.summary")),
    )?;
    Ok(())
}

fn run_show_element(
    path: &std::path::Path,
    element_ref: ElementId,
    distrust_metadata: bool,
    direct_io: bool,
    host: &pbfhogg::host::Host,
) -> Result<Outcome, Box<dyn std::error::Error>> {
    let options = pbfhogg::inspect::FindElementOptions {
        distrust_blob_indexes: distrust_metadata,
        direct_reads: direct_io,
    };
    let Some(found) = pbfhogg::inspect::find_element(path, element_ref, &options, host)? else {
        return Ok(Outcome::Negative);
    };
    let mut out = output::buffered();
    found.write_report(&mut out)?;
    out.flush()?;
    Ok(Outcome::Positive)
}

/// A `--get` key that exists, and how it was written.
#[derive(Clone, Debug)]
struct GetKey {
    path: String,
    key: pbfhogg::inspect::InspectGetKey,
}

/// The value parser of `--get`: which keys there are is the library's to say.
fn parse_get_key(path: &str) -> Result<GetKey, String> {
    pbfhogg::inspect::InspectGetKey::parse(path)
        .map(|key| GetKey {
            path: path.to_owned(),
            key,
        })
        .ok_or_else(|| "unknown key".to_owned())
}

impl GetKey {
    /// The value to print, or the error of a file that has none.
    fn require(&self, value: Option<String>) -> Result<String, Box<dyn std::error::Error>> {
        value.ok_or_else(|| format!("key {} has no value in this file", self.path).into())
    }
}

/// Which of `run_inspect`'s four execution shapes a flag combination
/// resolves to, decided once up front.
///
/// clap rejects `--show` and `--indexed` alongside any report flag, `--get`
/// beside `--nodes`, and `-j`/`--force` outside `--nodes`, but
/// `--nodes --extended` and friends remain legal - a combined run does the
/// full scan and folds the node report in, while a flag alone gets its
/// fast path that skips the scan entirely.
enum InspectMode<'a> {
    /// `--indexed` alone: header probe only, no full inspect.
    IndexedOnly,
    /// `--nodes` alone: node stats only, no full inspect.
    NodesOnly,
    /// `--get` with a header/file key and nothing else: read just the
    /// header blob.
    HeaderGet(&'a GetKey),
    /// Everything else: full scan, with any requested extras folded in.
    Full,
}

impl<'a> InspectMode<'a> {
    fn resolve(flags: &InspectFlags, blocks: Option<usize>, get: Option<&'a GetKey>) -> Self {
        let scan_extras = flags.extended
            || flags.id_ranges
            || flags.locations
            || flags.anomalies
            || blocks.is_some();
        // clap refuses `--indexed` beside every report flag.
        if flags.indexed {
            return Self::IndexedOnly;
        }
        if flags.nodes && !scan_extras && get.is_none() {
            return Self::NodesOnly;
        }
        if let Some(get) = get
            && get.key.needs_only_the_header()
            && !scan_extras
        {
            return Self::HeaderGet(get);
        }
        Self::Full
    }
}

/// Say that `--direct-io` had nothing to act on, if `unused`: a report that needs
/// no decode reads the headers of the blobs alone, and those buffered. Said once the
/// answer is known, since only then it is known where it came from. `--nodes`
/// beside the report does use direct reads, so the note is about that scan.
fn note_buffered_report(unused: bool) {
    if unused {
        host::cli_note(
            "cli.inspect_buffered",
            format_args!("the scan of the blob headers did not use direct I/O"),
        );
    }
}

#[allow(clippy::too_many_lines)]
fn run_inspect(
    path: &std::path::Path,
    flags: InspectFlags,
    jobs: pbfhogg::Parallelism,
    blocks: Option<usize>,
    get: Option<&GetKey>,
    direct_io: bool,
    host: &pbfhogg::host::Host,
) -> Result<Outcome, Box<dyn std::error::Error>> {
    let mode = InspectMode::resolve(&flags, blocks, get);
    let InspectFlags {
        indexed: _,
        nodes,
        id_ranges,
        locations,
        anomalies,
        extended,
        json,
        force,
        distrust_metadata,
        quiet,
    } = flags;

    // `--distrust-metadata` applies to `--show`, which never gets here, and
    // to the scanning report. The node
    // statistics go by the kind each blob claims, and the flag does not reach
    // them, so it is refused beside `--nodes` alone, and beside `--nodes`
    // with a report flag it changes the report but not the statistics. A header or file `--get`
    // key is refused on every route, not only the header-only one: beside
    // `--extended` or `--locations` it is answered by the full scan, but
    // from the header block, the file name or the file size, none of which
    // any blob metadata can change. (`--indexed` beside it is a clap
    // conflict.) Rejecting says so rather than accepting a flag that would
    // do nothing. Decided before the input is touched. (`--json` with `--nodes` or
    // `--get`, which have no JSON shape, is refused by clap.)
    let header_key = get.is_some_and(|get| get.key.needs_only_the_header());
    if distrust_metadata && (header_key || !matches!(mode, InspectMode::Full)) {
        return Err(usage(
            &["inspect"],
            "--distrust-metadata applies to --show and the scanning report only, not to \
             --nodes alone or a header/file --get key",
        ));
    }

    let node_options = pbfhogg::inspect::MeasureNodeCoordinatesOptions {
        parallelism: jobs,
        distrust_blob_indexes: false,
        allow_unindexed: force,
        direct_reads: direct_io,
    };
    match mode {
        InspectMode::IndexedOnly => {
            // Reads frame headers up to the first data blob, checking the
            // token before each; decided before and after like every
            // read-only command.
            host.invocation.check()?;
            let options = pbfhogg::ProbeBlobIndexesOptions {
                direct_reads: direct_io,
            };
            // A file without a data blob has none that lacks indexdata. The JSON
            // carries no schema version: the exit code gives the same answer, and
            // the one of the report would say that this is the report, whose
            // `indexed` is about every data blob and not only the first.
            let has_index = pbfhogg::probe_blob_indexes(path, &options, host)?
                .is_none_or(|blob| blob.indexdata);
            host.invocation.check()?;
            let mut out = output::buffered();
            let printed = if quiet {
                Ok(())
            } else if json {
                writeln!(out, "{}", serde_json::json!({"indexed": has_index}))
            } else if has_index {
                writeln!(out, "Indexed: yes")
            } else {
                writeln!(out, "Indexed: no")
            };
            // The answer is the exit status; a reader that left early must
            // not cost it.
            output::tolerate_reader_gone(printed.and_then(|()| out.flush()))?;
            return Ok(if has_index {
                Outcome::Positive
            } else {
                Outcome::Negative
            });
        }
        InspectMode::NodesOnly => {
            let report = pbfhogg::inspect::measure_node_coordinates(path, &node_options, host)?;
            let mut out = output::buffered();
            report.write_report(&mut out)?;
            out.flush()?;
            return Ok(Outcome::Positive);
        }
        InspectMode::HeaderGet(get) => {
            // One open: the header and the file size both come from it, so
            // `file.size` is the size of the file the header was read from.
            // A file without a header is the library's single missing-header
            // error.
            host.invocation.check()?;
            let read = pbfhogg::inspect::inspect_header(path, direct_io, host)?;
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            let v = get.require(get.key.of_header(&file_name, read.file_size, &read.header))?;
            // The completion decision, as for `--indexed`.
            host.invocation.check()?;
            let mut out = output::buffered();
            writeln!(out, "{v}")?;
            out.flush()?;
            return Ok(Outcome::Positive);
        }
        InspectMode::Full => {}
    }

    let request = pbfhogg::inspect::InspectRequest {
        blocks: match blocks {
            _ if anomalies => Some(pbfhogg::inspect::BlockDetail::Anomalies),
            // 0 is no limit.
            Some(limit) => Some(
                std::num::NonZeroUsize::new(limit)
                    .map_or(pbfhogg::inspect::BlockDetail::All, |ends| {
                        pbfhogg::inspect::BlockDetail::Ends(ends)
                    }),
            ),
            None => None,
        },
        id_ranges,
        way_locations: locations,
        extended,
        distrust_blob_indexes: distrust_metadata,
        direct_reads: direct_io,
    };
    // With `--nodes` the run is two library calls on one input (the scan and
    // the node statistics), each opening it afresh, so the input is pinned
    // here, before either, and each reads through the pin: a file renamed
    // over the input mid-run cannot answer one question from each file.
    // Alone, the scan decides for itself (it pins when it may read twice),
    // so a full-decode-only scan still reads a FIFO.
    host.invocation.check()?;
    // clap refuses `--get` beside `--nodes`, so a value is all there is to print.
    if let Some(get) = get {
        // A key without a value fails the command whatever stdout does.
        let found = pbfhogg::inspect::inspect_get(path, get.key, &request, host)?;
        let value = get.require(found.text)?;
        // The completion decision, as for `--indexed`.
        host.invocation.check()?;
        let mut out = output::buffered();
        note_buffered_report(direct_io && found.from_blob_indexes);
        let printed = writeln!(out, "{value}").and_then(|()| out.flush());
        output::tolerate_reader_gone(printed)?;
        return Ok(Outcome::Positive);
    }
    let pin = if nodes {
        Some(pbfhogg::PinnedInput::pin(path, host)?)
    } else {
        None
    };
    let input: pbfhogg::InputSource<'_> = pin.as_ref().map_or(path.into(), Into::into);
    let report = pbfhogg::inspect::inspect_report(input, &request, host)?;

    // --nodes combined with other flags: run node stats, printed below.
    //
    // A full-decode report beside --nodes reads the payload twice, on
    // purpose. Sharing that read would still need everything node stats
    // owns: its admission (unindexed refused without --force, a partial
    // index refused at its walk), its schedule of node-claimed blobs with
    // their claims checked (the report never routes by claim, so it counts
    // a node hidden in a way-claimed blob that node stats skips, and accepts
    // a node-claimed blob holding a way that node stats refuses), and its
    // -j-sized pool. The report's ordered pipeline would have to hand each
    // node blob to that pool as an owned replay record or a retained
    // decompressed buffer, with a slow node pool throttling the report, and
    // node errors deferred behind the report's. For a combination no
    // workload or bench runs, that is not worth it.
    let node_report = if nodes {
        Some(pbfhogg::inspect::measure_node_coordinates(
            input,
            &node_options,
            host,
        )?)
    } else {
        None
    };
    // The completion decision, as for `--indexed`.
    host.invocation.check()?;

    // Everything is computed; only output remains.
    note_buffered_report(direct_io && report.from_blob_indexes());
    let printed = (|| -> Result<(), Box<dyn std::error::Error>> {
        let mut out = output::buffered();
        if let Some(ref node_report) = node_report {
            node_report.write_report(&mut out)?;
        }
        if json {
            writeln!(out, "{}", report.to_json())?;
        } else {
            report.write_report(&mut out)?;
        }
        out.flush()?;
        Ok(())
    })();
    output::tolerate_reader_gone(printed)?;
    Ok(Outcome::Positive)
}

fn run_apply_changes(
    base: &std::path::Path,
    changes: &std::path::Path,
    output: pbfhogg::Output,
    opts: &pbfhogg::changes::ApplyChangesOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    reported(
        pbfhogg::changes::apply_changes(base, changes, output, opts, host),
        |stats| {
            stats.write_summary(&mut host.diagnostics.summary_writer("apply_changes.summary"))?;
            // Any of them: three claims need not have a sum.
            host::note_unverified_claims(
                stats
                    .nodes_copied_claimed
                    .max(stats.ways_copied_claimed)
                    .max(stats.relations_copied_claimed),
            );
            Ok(())
        },
    )?;
    Ok(())
}

fn run_merge_pbf(
    inputs: &[PathBuf],
    output: pbfhogg::Output,
    options: &MergeOptions,
    host: &pbfhogg::host::Host,
) -> Result<(), Box<dyn std::error::Error>> {
    let paths: Vec<&std::path::Path> = inputs.iter().map(AsRef::as_ref).collect();
    reported(
        pbfhogg::transform::merge(&paths, output, options, host),
        |stats| {
            stats.write_summary(&mut host.diagnostics.summary_writer("cat.dedupe.summary"))?;
            host::note_unverified_claims(stats.elements_copied_claimed);
            Ok(())
        },
    )?;
    Ok(())
}

/// The short-flag vocabulary: every short letter has one meaning across all
/// subcommands. `docs/cli/commands.md` "Short flags" is the same table
/// for readers, and a test keeps the two equal.
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod short_flag_tests {
    use super::{
        ExportKinds, RETIRED_LONGS, RETIRED_SHORTS, cli_command, parse_export_type,
        parse_single_type, parse_type_filter,
    };

    /// Letter, then the long flag(s) it stands for. `-o` is the output
    /// location: `--output`, or build-geocode-index's `--output-dir`.
    const VOCABULARY: &[(char, &[&str])] = &[
        ('b', &["bbox"]),
        ('c', &["suppress-common"]),
        ('d', &["directory"]),
        ('e', &["expressions"]),
        ('g', &["get"]),
        ('h', &["help"]),
        ('i', &["id-file"]),
        ('I', &["id-osm-file"]),
        ('j', &["jobs"]),
        ('M', &["max-count"]),
        ('o', &["output", "output-dir"]),
        ('O', &["overwrite"]),
        ('p', &["polygon"]),
        ('q', &["quiet"]),
        ('r', &["add-referenced"]),
        ('R', &["omit-referenced"]),
        ('s', &["osmium-summary"]),
        ('t', &["type"]),
        ('v', &["verbose"]),
        ('V', &["version"]),
    ];

    fn is_retired(arg: &clap::Arg) -> bool {
        arg.get_id().as_str().starts_with("retired-short-")
    }

    /// Every (command path, short, long) in the built tree, retired shorts
    /// excluded.
    fn shorts() -> Vec<(String, char, String)> {
        fn walk(cmd: &clap::Command, path: &str, out: &mut Vec<(String, char, String)>) {
            for arg in cmd.get_arguments() {
                if is_retired(arg) {
                    continue;
                }
                let long = arg.get_long().unwrap_or("<none>").to_owned();
                for short in arg
                    .get_short()
                    .into_iter()
                    .chain(arg.get_all_short_aliases().unwrap_or_default())
                {
                    out.push((path.to_owned(), short, long.clone()));
                }
            }
            for sub in cmd.get_subcommands() {
                walk(sub, &format!("{path} {}", sub.get_name()), out);
            }
        }
        let mut cmd = cli_command();
        cmd.build();
        let mut out = Vec::new();
        walk(&cmd, "pbfhogg", &mut out);
        out
    }

    #[test]
    fn the_command_tree_is_well_formed() {
        cli_command().debug_assert();
    }

    #[test]
    fn every_short_flag_has_one_meaning_across_all_subcommands() {
        let mut problems = Vec::new();
        for (path, short, long) in shorts() {
            match VOCABULARY.iter().find(|(letter, _)| *letter == short) {
                None => problems.push(format!(
                    "`{path}` uses -{short} (--{long}), which the vocabulary does not define"
                )),
                Some((_, longs)) if !longs.contains(&long.as_str()) => problems.push(format!(
                    "`{path}` uses -{short} for --{long}; in the vocabulary -{short} is --{}",
                    longs.join(" / --")
                )),
                Some(_) => {}
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    #[test]
    fn every_vocabulary_letter_is_used() {
        let used = shorts();
        for (letter, _) in VOCABULARY {
            assert!(
                used.iter().any(|(_, short, _)| short == letter),
                "-{letter} is in the vocabulary but no command uses it"
            );
        }
    }

    /// A command line that parses, per retired-short command path.
    fn valid_argv(path: &[&str]) -> Vec<&'static str> {
        match path {
            ["cat"] => vec!["cat", "in.pbf", "-o", "out.pbf"],
            ["extract"] => vec!["extract", "in.pbf", "-b", "0,0,1,1", "-o", "out.pbf"],
            ["renumber"] => vec!["renumber", "in.pbf", "-o", "out.pbf"],
            ["getparents"] => vec!["getparents", "in.pbf", "-o", "out.pbf", "n1"],
            ["getid"] => vec!["getid", "in.pbf", "-o", "out.pbf", "n1"],
            ["inspect", "tags"] => vec!["inspect", "tags", "in.pbf"],
            ["inspect"] => vec!["inspect", "in.pbf"],
            ["tags-filter"] => vec!["tags-filter", "in.pbf", "-o", "out.pbf", "highway"],
            other => panic!("no valid command line for {other:?}: add one"),
        }
    }

    fn parse(argv: &[&str]) -> Result<(), String> {
        cli_command()
            .try_get_matches_from(std::iter::once("pbfhogg").chain(argv.iter().copied()))
            .map(drop)
            .map_err(|e| e.render().to_string())
    }

    #[test]
    fn a_retired_short_is_refused_naming_its_long_flag_and_only_when_given() {
        for retired in RETIRED_SHORTS {
            let valid = valid_argv(retired.path);
            parse(&valid).unwrap_or_else(|e| {
                panic!(
                    "{:?} without -{} must parse:\n{e}",
                    retired.path, retired.short
                )
            });
            let flag = format!("-{}", retired.short);
            // Bare, as a flag; and followed by a value, as an option.
            let bare: Vec<&str> = valid.iter().copied().chain([flag.as_str()]).collect();
            let with_value: Vec<&str> = valid.iter().copied().chain([flag.as_str(), "5"]).collect();
            for argv in [bare, with_value] {
                let err = parse(&argv).expect_err(&format!("{argv:?} must be refused"));
                assert!(
                    err.contains(retired.now) && err.contains(&flag),
                    "{argv:?}: the refusal must name {flag} and {}:\n{err}",
                    retired.now
                );
            }
        }
    }

    #[test]
    fn a_retired_long_is_refused_naming_its_replacement() {
        for retired in RETIRED_LONGS {
            let valid = valid_argv(retired.path);
            let flag = format!("--{}", retired.long);
            let argv: Vec<&str> = valid.iter().copied().chain([flag.as_str()]).collect();
            let err = parse(&argv).expect_err("a retired long flag must be refused");
            assert!(
                err.contains(retired.now) && err.contains(&flag),
                "{argv:?}: the refusal must name {flag} and {}:\n{err}",
                retired.now
            );
        }
    }

    #[test]
    fn type_parsers_share_one_grammar_and_refuse_by_command() {
        assert_eq!(
            parse_type_filter("node,way").map(pbfhogg::TypeFilter::count),
            Ok(2)
        );
        pbfhogg_test_scratch::refused(
            parse_single_type("node,way"),
            "--type takes exactly one of node, way, or relation",
        );
        assert!(parse_single_type("way").is_ok());
        pbfhogg_test_scratch::refused(
            parse_export_type("relation"),
            "export cannot export relations",
        );
        pbfhogg_test_scratch::refused(
            parse_export_type("node,relation"),
            "export cannot export relations",
        );
        assert!(matches!(
            parse_export_type("node,way"),
            Ok(ExportKinds::NodesAndWays)
        ));
        assert!(matches!(parse_export_type("way"), Ok(ExportKinds::Ways)));
    }

    #[test]
    #[allow(clippy::disallowed_methods)] // reads a repository document, not an operator input
    fn the_reference_table_is_the_vocabulary() {
        let doc = std::fs::read_to_string(
            pbfhogg_test_scratch::repository_root().join("docs/cli/commands.md"),
        )
        .unwrap();
        let visible = crate::markdown::visible_lines(&doc);
        let (start, end) = crate::markdown::level2_region(&visible, "Short flags")
            .expect("docs/cli/commands.md has exactly one `## Short flags` section");
        let mut documented: Vec<(char, Vec<String>)> = Vec::new();
        for line in crate::markdown::table_rows(&visible[start..end]) {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            // | `-x` | `--long` (, `--long`) | ... |
            let [_, short, longs, ..] = cells[..] else {
                continue;
            };
            let Some(letter) = short
                .strip_prefix("`-")
                .and_then(|s| s.strip_suffix('`'))
                .filter(|s| s.chars().count() == 1)
                .and_then(|s| s.chars().next())
            else {
                continue;
            };
            let longs = longs
                .split(',')
                .filter_map(|l| {
                    l.trim()
                        .strip_prefix("`--")
                        .and_then(|l| l.strip_suffix('`'))
                        .map(str::to_owned)
                })
                .collect();
            documented.push((letter, longs));
        }
        let expected: Vec<(char, Vec<String>)> = VOCABULARY
            .iter()
            .map(|(letter, longs)| (*letter, longs.iter().map(|l| (*l).to_owned()).collect()))
            .collect();
        documented.sort();
        let mut expected = expected;
        expected.sort();
        assert_eq!(documented, expected);
    }
}

/// The element-cap advice after an oversized blob names the cap only where
/// the command line encodes data blobs at it and could still lower it.
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod advice_tests {
    use super::{Cli, advice, cli_command, element_cap_advice};

    /// An export too large for the memory names a first command that parses and
    /// has the switches the file asks for: history needs its nodes kept, and what the export was told
    /// of missing nodes holds for the lookup of all.
    #[test]
    #[allow(clippy::disallowed_methods)] // fixture files in test scratch, not operator input
    fn an_export_over_budget_names_a_first_command_with_the_right_switches() {
        use pbfhogg::host::{
            Diagnostics, Executor, Fixed, Host, Invocation, NoProcessActions, PageCachePolicy,
        };
        use pbfhogg::write::{BlockBuilder, HeaderBuilder, PbfWriter};

        let dir = pbfhogg_test_scratch::scratch();
        let input = dir.path().join("in.osm.pbf");
        for (history, ignore) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut header = HeaderBuilder::new().sorted();
            if history {
                header = header.historical();
            }
            let mut writer = PbfWriter::new(
                std::fs::File::create(&input).expect("create"),
                pbfhogg::Compression::None,
            );
            writer
                .write_header(&header.build().expect("header"))
                .expect("write header");
            let mut block = BlockBuilder::new();
            block.add_node(1, 0, 0, [], None);
            let nodes = block.take().expect("block").expect("nonempty").to_vec();
            writer.write_primitive_block(&nodes).expect("nodes");
            block.add_way(1, [("highway", "path")], &[1, 1], None);
            let ways = block.take().expect("block").expect("nonempty").to_vec();
            writer.write_primitive_block(&ways).expect("ways");
            writer.flush().expect("flush");
            drop(writer);

            let host = Host {
                diagnostics: Diagnostics::discard(),
                process: std::sync::Arc::new(NoProcessActions),
                resources: std::sync::Arc::new(Fixed {
                    parallelism: std::num::NonZeroUsize::new(2),
                    // One byte more than what is never judged.
                    memory_available: Some((3 << 30) + 1),
                }),
                page_cache: PageCachePolicy::Keep,
                executor: Executor::Pool(std::sync::Arc::new(
                    rayon::ThreadPoolBuilder::new()
                        .num_threads(2)
                        .build()
                        .expect("test executor pool"),
                )),
                invocation: Invocation::new(),
            };
            let error = pbfhogg::geojson::locate_and_export_ways(
                input.as_path(),
                &mut Vec::new(),
                pbfhogg::scratch::RunScratch::create(dir.path(), &host).expect("scratch"),
                &pbfhogg::geojson::LocateAndExportWaysOptions::default(),
                &host,
            )
            .expect_err("no table fits");

            let mut argv = vec!["pbfhogg", "export", "-t", "way", "--resolve-way-locations"];
            argv.extend(["in.osm.pbf", "-o", "out"]);
            if ignore {
                argv.push("--ignore-missing-nodes");
            }
            let matches = cli_command().try_get_matches_from(argv).expect("parses");
            let cli = <Cli as clap::FromArgMatches>::from_arg_matches(&matches).expect("parses");
            let hint = super::output_hint(&error, &advice(&cli.command, &matches))
                .expect("the refusal has advice");

            let command = hint
                .lines()
                .find_map(|line| line.strip_prefix("  "))
                .expect("a command on a line of its own");
            assert!(command.contains(&input.display().to_string()), "{command}");
            let words: Vec<&str> = command.split(' ').collect();
            assert_eq!(
                words.contains(&"--keep-untagged-nodes"),
                history,
                "{command}"
            );
            assert_eq!(
                words.contains(&"--ignore-missing-nodes"),
                ignore,
                "{command}"
            );
            cli_command()
                .try_get_matches_from(words)
                .unwrap_or_else(|e| panic!("{command}:\n{}", e.render()));
        }
    }

    fn element_cap(argv: &[&str]) -> Option<&'static str> {
        let matches = cli_command()
            .try_get_matches_from(std::iter::once("pbfhogg").chain(argv.iter().copied()))
            .unwrap_or_else(|e| panic!("{argv:?} must parse:\n{}", e.render()));
        let cli = <Cli as clap::FromArgMatches>::from_arg_matches(&matches).unwrap();
        element_cap_advice(&cli.command)
    }

    #[test]
    fn the_cap_is_advised_where_the_run_encodes_data_blobs_at_a_lowerable_cap() {
        let degrade = ["degrade", "in.pbf", "-o", "out.pbf"];
        let cases: &[(&[&str], bool)] = &[
            (&["repack", "in.pbf", "-o", "out.pbf"], true),
            (
                &[
                    "repack",
                    "in.pbf",
                    "-o",
                    "out.pbf",
                    "--elements-per-blob",
                    "1",
                ],
                false,
            ),
            // The passthrough encodes no data blob, whatever its default cap.
            (&["--strip-indexdata"], false),
            (&["--strip-bbox", "--corrupt-indexdata"], false),
            // Each decode-path flag encodes at the cap.
            (&["--unsort"], true),
            (&["--unsort-intra"], true),
            (&["--strip-locations"], true),
            (&["--drop-ids", "1:1"], true),
            (&["--strip-indexdata", "--strip-locations"], true),
            // At the mode's smallest cap there is nothing to lower to.
            (&["--strip-locations", "--elements-per-blob", "1"], false),
            (&["--strip-locations", "--elements-per-blob", "2"], true),
            (&["--unsort", "--elements-per-blob", "2"], false),
            (&["--unsort", "--elements-per-blob", "3"], true),
            (&["--unsort-intra", "--elements-per-blob", "2"], false),
            (&["--unsort-intra", "--elements-per-blob", "3"], true),
            (&["inspect", "in.pbf"], false),
        ];
        for (words, advised) in cases {
            let argv: Vec<&str> = if words[0].starts_with("--") {
                degrade.iter().chain(words.iter()).copied().collect()
            } else {
                words.to_vec()
            };
            let want = advised.then_some("--elements-per-blob");
            assert_eq!(element_cap(&argv), want, "{argv:?}");
        }
    }
}

/// The slice of Markdown the tests over `docs/cli/commands.md` read: fences,
/// the document's ATX headings and its leading-pipe table rows. Fences follow
/// CommonMark, as `scripts/check_doc_links.py` does: an opener of at most
/// three spaces and a run of at least three backticks or tildes (a backtick
/// info string holds no backtick); a closer of the same character, at least
/// the opener's length, at most three spaces of indent and only trailing
/// whitespace; an unclosed fence hides the rest of the document. Indented
/// code, list items and other containers are not modelled, so this is the
/// document's convention, not renderer equivalence.
#[cfg(test)]
mod markdown {
    pub(crate) struct Heading {
        pub(crate) level: usize,
        pub(crate) text: String,
        pub(crate) line: usize,
    }

    /// The fence run that opens or closes a fence on `line`, and the text
    /// after it: at most three spaces, then three or more of one character.
    fn fence_run(line: &str) -> Option<(u8, usize, &str)> {
        let indent = line.bytes().take_while(|b| *b == b' ').count();
        if indent > 3 {
            return None;
        }
        let rest = &line[indent..];
        let ch = *rest.as_bytes().first()?;
        if ch != b'`' && ch != b'~' {
            return None;
        }
        let len = rest.bytes().take_while(|b| *b == ch).count();
        (len >= 3).then(|| (ch, len, &rest[len..]))
    }

    /// One entry per source line, as `str::lines` splits it: the line, or
    /// `None` for a fence delimiter or a line inside a fence. Indexes match
    /// the source's, so a heading found here slices the raw lines too.
    pub(crate) fn visible_lines(doc: &str) -> Vec<Option<&str>> {
        let mut open: Option<(u8, usize)> = None;
        doc.lines()
            .map(|line| {
                let run = fence_run(line);
                match (open, run) {
                    (Some((ch, len)), Some((c, l, tail)))
                        if c == ch && l >= len && tail.trim().is_empty() =>
                    {
                        open = None;
                        None
                    }
                    (Some(_), _) => None,
                    (None, Some((c, l, tail))) if c == b'~' || !tail.contains('`') => {
                        open = Some((c, l));
                        None
                    }
                    (None, _) => Some(line),
                }
            })
            .collect()
    }

    /// The document's ATX headings outside fences: at most three literal
    /// spaces, one to six `#`, a space, then the text. `line` indexes the
    /// source.
    pub(crate) fn headings(visible: &[Option<&str>]) -> Vec<Heading> {
        let mut out = Vec::new();
        for (line, raw) in visible.iter().enumerate() {
            let Some(raw) = raw else { continue };
            let indent = raw.bytes().take_while(|b| *b == b' ').count();
            if indent > 3 {
                continue;
            }
            let rest = &raw[indent..];
            let level = rest.bytes().take_while(|b| *b == b'#').count();
            if (1..=6).contains(&level) && rest[level..].starts_with(' ') {
                out.push(Heading {
                    level,
                    text: rest[level..].trim().to_owned(),
                    line,
                });
            }
        }
        out
    }

    /// Table rows outside fences: a `|` line in an example block is not part
    /// of a rendered table. A lexical convention, a line whose first
    /// non-blank character is `|`; it does not model tables in list items.
    pub(crate) fn table_rows<'a>(visible: &[Option<&'a str>]) -> Vec<&'a str> {
        visible
            .iter()
            .flatten()
            .filter(|line| line.trim_start().starts_with('|'))
            .copied()
            .collect()
    }

    /// The source lines of the one level-2 heading titled `title`, up to the
    /// next heading of level 2 or above; `None` unless exactly one exists.
    pub(crate) fn level2_region(visible: &[Option<&str>], title: &str) -> Option<(usize, usize)> {
        let heads = headings(visible);
        let mut found = heads.iter().filter(|h| h.level == 2 && h.text == title);
        let start = found.next()?.line;
        if found.next().is_some() {
            return None;
        }
        let end = heads
            .iter()
            .find(|h| h.line > start && h.level <= 2)
            .map_or(visible.len(), |h| h.line);
        Some((start, end))
    }

    mod tests {
        use super::{headings, level2_region, table_rows, visible_lines};

        fn shown(doc: &str) -> Vec<&str> {
            visible_lines(doc).into_iter().flatten().collect()
        }

        #[test]
        fn a_closer_matches_the_opener_character_and_length() {
            let cases = [
                ("````\n```\n# no\n````\nafter", vec!["after"]),
                ("~~~\n```\n# no\n~~~\nafter", vec!["after"]),
                ("```\n~~~\n# no\n```\nafter", vec!["after"]),
                ("```\n``` suffix\n# no\n```\nafter", vec!["after"]),
                ("   ```rust\n# no\n```\nafter", vec!["after"]),
                ("~~~~\n~~~\n# no\n~~~~~\nafter", vec!["after"]),
                ("```\n    ```\n# no\n```\nafter", vec!["after"]),
            ];
            for (doc, want) in cases {
                assert_eq!(shown(doc), want, "{doc:?}");
            }
        }

        #[test]
        fn an_unclosed_fence_hides_the_rest() {
            assert_eq!(shown("before\n```\n# no\n| no |"), vec!["before"]);
        }

        #[test]
        fn a_backtick_info_string_with_a_backtick_is_text() {
            assert_eq!(shown("``` a`b\n# yes"), vec!["``` a`b", "# yes"]);
            assert_eq!(shown("~~~ a`b\n# no\n~~~\nafter"), vec!["after"]);
        }

        #[test]
        fn four_spaces_open_no_fence() {
            assert_eq!(shown("    ```\n# yes"), vec!["    ```", "# yes"]);
        }

        #[test]
        fn fenced_headings_and_rows_are_hidden_and_indexes_hold() {
            let doc = "## A\n````\n```\n## Fake\n| `--fake` |\n```\n````\n| `--real` |\n## B";
            let visible = visible_lines(doc);
            let heads: Vec<(usize, String)> = headings(&visible)
                .into_iter()
                .map(|h| (h.line, h.text))
                .collect();
            assert_eq!(heads, vec![(0, "A".to_owned()), (8, "B".to_owned())]);
            assert_eq!(table_rows(&visible), vec!["| `--real` |"]);
            assert_eq!(level2_region(&visible, "A"), Some((0, 8)));
            assert_eq!(level2_region(&visible, "Fake"), None);
        }

        #[test]
        fn headings_take_at_most_three_spaces() {
            let visible = visible_lines("   ## Yes\n    ## No\n\t## No");
            let found: Vec<String> = headings(&visible).into_iter().map(|h| h.text).collect();
            assert_eq!(found, vec!["Yes"]);
        }
    }
}

/// `docs/cli/commands.md` is the CLI reference, written by hand. These tests
/// keep its surface in step with the built command tree: every visible
/// command has exactly one section under `## Commands`, every visible option
/// exactly one table row in its own command's section, every visible
/// enumerated value a mention in that row, every positional a mention in its
/// section, and every global option a row under `## Global flags`. They
/// check presence only, never what the prose says about a flag.
///
/// They stay here, in every build that tests this package, rather than
/// joining the source audits in `crates/source-policy` or reading an
/// exported command schema: the tree they check is `cli_command()` as this
/// build shape compiles it, and the backend features change it, so no one
/// export stands for every shape.
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod doc_coverage_tests {
    use super::cli_command;
    use super::markdown::{Heading, headings, table_rows};

    /// True when `token` occurs in `hay` with no option-name character
    /// (`[A-Za-z0-9-]`) on either side, so `--output` is not found inside
    /// `--output-header` and `sync` not inside `async`.
    fn has_token(hay: &str, token: &str) -> bool {
        let is_name = |c: char| c.is_ascii_alphanumeric() || c == '-';
        hay.match_indices(token).any(|(at, _)| {
            let before = hay[..at].chars().next_back();
            let after = hay[at + token.len()..].chars().next();
            !before.is_some_and(is_name) && !after.is_some_and(is_name)
        })
    }

    /// The tokens a reader would look for: `--long` and every visible long
    /// alias, or `-x` for an option with no long.
    fn option_tokens(arg: &clap::Arg) -> Vec<String> {
        let mut tokens: Vec<String> = Vec::new();
        if let Some(long) = arg.get_long() {
            tokens.push(format!("--{long}"));
            for alias in arg.get_visible_aliases().unwrap_or_default() {
                tokens.push(format!("--{alias}"));
            }
        } else if let Some(short) = arg.get_short() {
            tokens.push(format!("-{short}"));
        }
        tokens
    }

    fn visible_values(arg: &clap::Arg) -> Vec<String> {
        if !arg.get_action().takes_values() {
            return Vec::new();
        }
        arg.get_possible_values()
            .iter()
            .filter(|value| !value.is_hide_set())
            .map(|value| value.get_name().to_owned())
            .collect()
    }

    fn is_generated(arg: &clap::Arg) -> bool {
        matches!(arg.get_id().as_str(), "help" | "version")
    }

    /// Check `cmd`'s own arguments against its section: `rows` are the
    /// section's table rows, `text` all of it.
    fn check_args(
        path: &str,
        cmd: &clap::Command,
        rows: &[&str],
        text: &str,
        globals: bool,
        problems: &mut Vec<String>,
    ) {
        for arg in cmd.get_arguments() {
            if arg.is_hide_set() || is_generated(arg) || arg.is_global_set() != globals {
                continue;
            }
            let id = arg.get_id().as_str();
            if arg.is_positional() {
                let names: Vec<String> = arg.get_value_names().map_or_else(
                    || vec![id.to_ascii_uppercase()],
                    |names| names.iter().map(ToString::to_string).collect(),
                );
                for name in names {
                    if !text.contains(&format!("<{name}>")) && !text.contains(&format!("[{name}]"))
                    {
                        problems.push(format!(
                            "`{path}`: positional <{name}> appears nowhere in its section"
                        ));
                    }
                }
                if !visible_values(arg).is_empty() {
                    problems.push(format!(
                        "`{path}`: positional <{id}> takes enumerated values; give it a table row \
                         and extend this test to check them there"
                    ));
                }
                continue;
            }
            let tokens = option_tokens(arg);
            let matching: Vec<&&str> = rows
                .iter()
                .filter(|row| {
                    let first = row.split('|').nth(1).unwrap_or_default();
                    tokens.iter().any(|token| has_token(first, token))
                })
                .collect();
            let shown = tokens.join(" / ");
            match matching.as_slice() {
                [] => problems.push(format!("`{path}`: {shown} has no table row")),
                [row] => {
                    let first = row.split('|').nth(1).unwrap_or_default();
                    for token in &tokens {
                        if !has_token(first, token) {
                            problems.push(format!(
                                "`{path}`: the row for {shown} does not name {token}"
                            ));
                        }
                    }
                    for value in visible_values(arg) {
                        if !has_token(row, &value) {
                            problems.push(format!(
                                "`{path}`: {shown} accepts `{value}`, which its row does not name"
                            ));
                        }
                    }
                }
                _ => problems.push(format!(
                    "`{path}`: {shown} has {} table rows; it must have one",
                    matching.len()
                )),
            }
        }
    }

    fn visible_subcommands(cmd: &clap::Command) -> Vec<&clap::Command> {
        cmd.get_subcommands()
            .filter(|sub| !sub.is_hide_set() && sub.get_name() != "help")
            .collect()
    }

    #[test]
    #[allow(clippy::disallowed_methods)] // reads a repository document, not an operator input
    #[allow(clippy::too_many_lines, clippy::cognitive_complexity)]
    fn the_cli_reference_covers_the_command_tree() {
        let doc = std::fs::read_to_string(
            pbfhogg_test_scratch::repository_root().join("docs/cli/commands.md"),
        )
        .unwrap();
        let lines: Vec<&str> = doc.lines().collect();
        let visible = super::markdown::visible_lines(&doc);
        let heads = headings(&visible);
        let mut cmd = cli_command();
        cmd.build();
        let mut problems = Vec::new();

        // The end of the region a heading opens: the next heading for which
        // `ends` holds, or the end of the file.
        let region_end = |from: usize, ends: &dyn Fn(&Heading) -> bool| -> usize {
            heads
                .iter()
                .find(|h| h.line > from && ends(h))
                .map_or(lines.len(), |h| h.line)
        };

        let level2 = |name: &str| -> Vec<&Heading> {
            heads
                .iter()
                .filter(|h| h.level == 2 && h.text == name)
                .collect()
        };

        // Global options, in their own section.
        match level2("Global flags").as_slice() {
            [global] => {
                let end = region_end(global.line, &|h| h.level <= 2);
                let region = &lines[global.line..end];
                check_args(
                    "pbfhogg",
                    &cmd,
                    &table_rows(&visible[global.line..end]),
                    &region.join("\n"),
                    true,
                    &mut problems,
                );
            }
            found => problems.push(format!(
                "expected one `## Global flags` heading, found {}",
                found.len()
            )),
        }
        check_args("pbfhogg", &cmd, &[], "", false, &mut problems);

        let container = level2("Commands");
        let [container] = container.as_slice() else {
            panic!(
                "expected one `## Commands` heading, found {}",
                container.len()
            );
        };
        let container_end = region_end(container.line, &|h| h.level <= 2);
        let in_container = |h: &&Heading| h.line > container.line && h.line < container_end;

        let commands = visible_subcommands(&cmd);
        for h in heads.iter().filter(in_container).filter(|h| h.level == 3) {
            if !commands.iter().any(|c| c.get_name() == h.text) {
                problems.push(format!(
                    "`### {}` under `## Commands` names no visible command",
                    h.text
                ));
            }
        }

        for command in &commands {
            let name = command.get_name();
            let path = format!("pbfhogg {name}");
            let sections: Vec<&Heading> = heads
                .iter()
                .filter(in_container)
                .filter(|h| h.level == 3 && h.text == name)
                .collect();
            let [section] = sections.as_slice() else {
                problems.push(format!(
                    "`{path}` needs exactly one `### {name}` section, found {}",
                    sections.len()
                ));
                continue;
            };
            let children = visible_subcommands(command);
            let child_heading = |h: &Heading| {
                h.level == 4
                    && children
                        .iter()
                        .any(|child| h.text == format!("{name} {}", child.get_name()))
            };
            let end = region_end(section.line, &|h| h.level <= 3 || child_heading(h));
            let region = &lines[section.line..end];
            check_args(
                &path,
                command,
                &table_rows(&visible[section.line..end]),
                &region.join("\n"),
                false,
                &mut problems,
            );

            let section_end = region_end(section.line, &|h| h.level <= 3);
            for child in children {
                let child_path = format!("{path} {}", child.get_name());
                if !visible_subcommands(child).is_empty() {
                    problems.push(format!(
                        "`{child_path}` has subcommands of its own; extend this test to a deeper \
                         heading level"
                    ));
                }
                let title = format!("{name} {}", child.get_name());
                let found: Vec<&Heading> = heads
                    .iter()
                    .filter(|h| h.line > section.line && h.line < section_end)
                    .filter(|h| h.level == 4 && h.text == title)
                    .collect();
                let [child_section] = found.as_slice() else {
                    problems.push(format!(
                        "`{child_path}` needs exactly one `#### {title}` section inside `### \
                         {name}`, found {}",
                        found.len()
                    ));
                    continue;
                };
                let child_end = region_end(child_section.line, &|h| h.level <= 4);
                let region = &lines[child_section.line..child_end];
                check_args(
                    &child_path,
                    child,
                    &table_rows(&visible[child_section.line..child_end]),
                    &region.join("\n"),
                    false,
                    &mut problems,
                );
            }
        }

        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }
}
