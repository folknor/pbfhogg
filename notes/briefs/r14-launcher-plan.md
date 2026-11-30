Task: fix the pbfhogg verifier's launcher copy losing brokkr's companion
launch plan. Every recent `brokkr run --with pbfhogg pbfhogg-verify -- ...`
run needed `--pbfhogg <brokkr-built artifact>` because the default path
fails. The previous agent found the cause: brokkr's peer launcher looks for
`.brokkr-plan` beside the executable resolved through /proc/self/exe, and
the verifier copies only the launcher into its run directory (see
reference/verify.md around "Executable contract" and the verifier code that
stages the pbfhogg-under-test executable).

Fix it in the verifier so the default path works again, in the way that
fits the documented executable contract: copy or link the companion plan
alongside, or stop copying and reference the original, or whatever the
contract and the reasons for the copy (read them; the copy may exist to pin
the binary's identity) support. Do not weaken the pinning or identity
checks the verifier makes. Add a test in the verifier's process or harness
fixtures that fails without the fix. Update reference/verify.md.

You may run brokkr yourself, one command at a time: tests, `brokkr check`,
and `brokkr run --with pbfhogg pbfhogg-verify -- cat --dataset denmark
--variant indexed` without --pbfhogg to show the default path works. Do not
commit.

Report: cause confirmed, fix, files, evidence.
