# Contributing to emblema

Thanks for looking. Read
[`docs/architecture.md`](https://github.com/jwinarske/emblema/blob/main/docs/architecture.md)
before proposing a structural change: a fair number of alternatives were
considered and rejected for recorded reasons, and the rules that govern the
codebase are written down there.

## Before committing

Run these in order before committing, and do not commit on a failure:

```sh
cargo clippy --workspace --all-targets --fix --allow-dirty   # lint, applying fixes
cargo fmt --all                                              # format
cargo build --workspace --all-targets                        # smoke test
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps   # resolve doc links
cargo test --workspace
```

`cargo xtask gate` is all of that as one exit code. Read the test count rather
than the exit code when running the pieces by hand: a suite that compiled
nothing and a suite that passed everything both exit zero.

It also prints what the suite said about its own coverage -- how many catalog
plates were drawn and how many compared -- because those are different numbers
and only one of them is in the total. A plate needing a capability one backend
lacks is reported and skipped, correctly, and the suite still passes; "834
passed" reads the same whether it compared every plate or four fifths of them.

Read `gate`'s own output whole, though, and not through a filter. Test binaries
run in parallel and one can write over another's summary line; the count is then
short by however many tests that binary held, and by its failures too. That is
detected and said out loud -- "N test binaries said nothing this could read" --
and the run fails. But it is said in a line that a grep for `passed` or `FAILED`
does not match, and a pipe hides the exit code that would have caught it. A
count four short with no failures and no skips is what that looks like from
behind a narrow filter.

## Local gate versus CI

**A green gate is not a green CI, and the difference is not cosmetic.** CI runs
the same suite against lavapipe with software GL forced, and with the Vulkan
validation layer installed. Two things follow. A device the machine in front of
you does not have will disagree — one lavapipe version writes outside a scissor
where three other drivers do not, and a threshold fitted to one GPU can clear it
by one per cent there and fail everywhere else. And the validation layer is the
only thing that reports a Vulkan object outliving its device; without it those
tests still pass, and on a machine that has no layer they say so in skips nobody
reads. A hundred and forty-nine of them, measured on 2026-09-02 rather than
estimated, and measurable again in one command:

```sh
mkdir -p /tmp/no-layers && VK_LAYER_PATH=/tmp/no-layers cargo xtask verify
```

Which hides the layer's manifest from the loader and leaves everything else
alone: the same 954 tests pass either way, with six skips when the layer is
there and a hundred and fifty-five when it is not. This said a hundred and
twenty once and the suite outgrew it, which is what the command is for.

The gate says what CI last said, in a line beside the skip census and the
timing drift, and for the same reason both of those are there: it is something
this machine cannot check, so it is reported rather than enforced. It went
unreported once and CI stayed red for twenty-six commits on one assertion while
every local gate passed. No `gh`, no network or no run is itself a line -- the
outcome this must not have is silence.

To run what CI runs:

```sh
cargo xtask verify --software
```

Which finds the CPU drivers wherever the distribution put them and prints the
variables it set, so the run says which drivers answered it. `gate` takes the
flag too.

## Feature combinations

The feature axes are meant to compose independently, so check that they still
do — a backend and a presentation path are orthogonal, and a combination that
only builds because another feature happened to be on is a coupling:

```sh
for f in vulkan gles vulkan,gles,drm present-wsi gles,present-egl vulkan,gles,drm,present-wsi,present-egl vulkan,gbm; do
  cargo check -p emblema --no-default-features --features "$f" || break
done
```

## Writing

Two conventions about writing rather than building. American English
throughout — code, comments, documentation, commit messages. And a commit
message should explain why a change is shaped the way it is rather than
restate what moved, in prose paragraphs rather than bullet lists; the diff
already says what changed, and the reasoning is the part that is expensive to
recover later.

## Sign-off

Every commit carries a `Signed-off-by:` line in the name and email it is
authored under, certifying the
[Developer Certificate of Origin](https://developercertificate.org/): that you
wrote the change, or otherwise have the right to submit it under this
project's license. `git commit -s` adds the line.

## Porting from upstream

Code ported from Impeller, or from Skia by way of it, keeps its copyright.
Say so at the top of the file, with the upstream notice and the name of what
was ported, and list the file under its project in
[`LICENSE-THIRD-PARTY`](https://github.com/jwinarske/emblema/blob/main/LICENSE-THIRD-PARTY).
A crate holding such a file links `LICENSE-THIRD-PARTY` beside its `LICENSE`
so the notice publishes with it; `xtask/tests/licensing.rs` fails until it
does. Reimplementing a published algorithm from its description is not a
port; copying its code or its fitted constants is.

## Development tasks

Development tasks run through `cargo xtask`. `report` says what this machine's
devices can do, `drm` whether it can drive a display directly, `verify` runs
the suite and reports what did *not* run, and `gallery` renders every corpus
scene onto one sheet to look at. `cargo xtask help` lists them.

A test that finds no device prints why and returns, and `cargo test` captures
the output of a passing test — so a run with nothing to run on looks exactly
like a run that covered everything. `cargo xtask verify` runs the same suite
and prints what did *not* run, which is the number worth reading.

The Vulkan backend's suites go further: where no context can be made on the
default device they fail, saying why, since a layer that will not load or a
driver that has stopped loading otherwise passes every test. On a machine
with no Vulkan at all, set `EMBLEMA_NO_VULKAN=1` to have them skip. A device
asked for by name, such as the software rasterizer, still skips on its own.

The GLES suites of the backend and the test kit skip where no context can be
made, and print `GLES NOT TESTED` where the capture does not hide it. Set
`EMBLEMA_REQUIRE_GLES=1` to have them fail instead, as CI does on Linux and in
the Android emulator.

## Toolchains

`rust-toolchain.toml` pins the compiler this is *built* with to 1.94.1, which
is a separate question from the floor and answered from a different place: it
is the version Yocto's wrynose release ships, so a build here uses the compiler
an embedded target will. The floor stays lower deliberately — at 1.85 it also
admits whinlatter's 1.90, which is checked. Walnascar's 1.84.1 misses by one
release on a dependency's edition, and scarthgap's 1.75 would cost a `naga`
downgrade that changes the emitted SPIR-V; `docs/architecture.md` has the
measurements.

## Releasing

A release is ordered, because
`cargo publish` verifies a packaged crate against the registry rather than against
the workspace: nothing can go up before what it depends on, and there is no way to
rehearse the whole sequence in advance. A crate published for the first time also
spends a token from a bucket that holds five and refills one every ten minutes, so
adding several new crates at once waits on the clock rather than on this
repository. [`CHANGELOG.md`](https://github.com/jwinarske/emblema/blob/main/CHANGELOG.md)
records what each version carried.
