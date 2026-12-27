# Running the suite on a board

A workstation cannot answer the question this suite is mostly built to ask.
`conformance` renders every corpus scene on two devices and requires them to
agree, which is the check that scales: adding a scene extends coverage across
every device the corpus runs on without anyone certifying a reference image.
On a machine whose only Vulkan devices are llvmpipe and a software reference,
those two devices are the same kind of thing, and a difference that only a
real driver produces cannot appear.

A Raspberry Pi 5 has both halves: v3d, which is a tiler with a real shader
compiler, and llvmpipe beside it. Pointing `conformance` at that pair is what
the following is for.

## Cross-building without a target libc

Fedora's `gcc-aarch64-linux-gnu` installs a compiler and leaves
`/usr/aarch64-linux-gnu/sys-root` empty, so compilation succeeds and linking
fails on everything at once — `cannot find -lc`, `cannot find crtn.o`. That
reads as a broken toolchain and is not one; there is simply nothing to link
against.

Take the sysroot from the board. It runs the exact glibc, gcc runtime and
kernel headers the binary will meet, which makes it a better sysroot than a
packaged one and a worse thing to forget you depend on. About twenty-seven
megabytes, once.

`PI` is whichever name your `known_hosts` carries the board's *current* key under,
which is not always the one written here. This board's host key has been regenerated
at least once, and the entries left behind do not all point at the same key: on one
workstation `raspberrypi.local` and the board's address carry the current key while
`raspberrypi.lan` still holds the old one, so `ssh joel@raspberrypi.lan` fails with
`REMOTE HOST IDENTIFICATION HAS CHANGED` and `ssh joel@raspberrypi` fails with
`Host key verification failed` for the plainer reason that no entry exists under the
bare name.

Neither is an attack and neither is a reason to pass `StrictHostKeyChecking=no`.
Fingerprint what the host offers, compare it against the entries you already trust,
and use a name that matches:

```sh
ssh-keyscan -t ed25519 raspberrypi.local 2>/dev/null | ssh-keygen -lf -
```

If that fingerprint is already in `known_hosts` under another name, the key is one
you have trusted before and the stale entry is the thing to fix. If it is not, stop
and find out why before typing a password at it.

```sh
S=$HOME/.cache/pi-sysroot
PI=joel@raspberrypi.local

mkdir -p "$S/usr/lib/aarch64-linux-gnu" "$S/usr/lib/gcc"
rsync -a \
  --include='*.o' --include='*.a' \
  --include='libc.so*' --include='libm.so*' --include='libmvec.so*' \
  --include='libdl.so*' --include='libpthread.so*' --include='librt.so*' \
  --include='libutil.so*' --include='libanl.so*' --include='libgcc_s.so*' \
  --include='ld-linux-aarch64*' --exclude='*' \
  "$PI:/usr/lib/aarch64-linux-gnu/" "$S/usr/lib/aarch64-linux-gnu/"
rsync -a "$PI:/usr/lib/gcc/aarch64-linux-gnu" "$S/usr/lib/gcc/"

ln -sfn usr/lib "$S/lib"
ln -sfn aarch64-linux-gnu/ld-linux-aarch64.so.1 "$S/usr/lib/ld-linux-aarch64.so.1"
```

Include `*.o` rather than `crt*.o`: the glob is case-sensitive, and `Scrt1.o` —
the start file for a position-independent executable — is what Rust asks for.

```sh
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="\
-C link-arg=--sysroot=$S \
-C link-arg=-B$S/usr/lib/aarch64-linux-gnu \
-C link-arg=-L$S/usr/lib/aarch64-linux-gnu \
-C link-arg=-L$S/usr/lib/gcc/aarch64-linux-gnu/14"

cargo test --workspace --exclude xtask --target aarch64-unknown-linux-gnu --no-run
```

All four link arguments earn their place, and each is missed differently:
without `--sysroot` the linker scripts resolve `/lib/...` against the host;
without `-B` the start files are not found; without the multiarch `-L`, `-lc`
is not found; without the gcc `-L`, `-lgcc_s` is not found. The `14` is gcc's
major version on the board — check it rather than assume.

Nothing above installs Vulkan, EGL, GBM or libdrm for the target, and nothing
needs to: `ash` opens the loader at runtime and `drm-rs` issues ioctls through
`rustix`, so neither reaches the linker.

## Running them there

`--no-run` prints each binary it built. Copy those across and run them; there is
no cargo on the board and none needed.

Ask cargo which ones they are rather than globbing the directory they landed in.
`deps/` also holds every build script and every stale artifact from earlier
builds: 1865 files and 5.0 GB here against 59 test binaries, and 179 of those
files are executable, so a glob copies eighty times what is needed and the loop
then runs 120 build scripts as though they were tests. It is not merely
wasteful. `/tmp` on a Pi 5 is a 4.0 GB tmpfs, so the copy cannot finish, and it
fails after filling the board's memory rather than at the start.

```sh
cargo test --workspace --exclude xtask --target aarch64-unknown-linux-gnu \
  --no-run --message-format=json 2>/dev/null \
  | python3 -c 'import sys, json
for line in sys.stdin:
    try: m = json.loads(line)
    except ValueError: continue
    if m.get("reason") == "compiler-artifact" and m.get("profile", {}).get("test") and m.get("executable"):
        print(m["executable"])' > /tmp/pibins.txt

ssh "$PI" 'rm -rf /tmp/pibins && mkdir -p /tmp/pibins'
tar cf - -C target/aarch64-unknown-linux-gnu/debug/deps $(sed 's#.*/##' /tmp/pibins.txt) \
  | ssh "$PI" 'cd /tmp/pibins && tar xf - && chmod +x *'
tar cf - tests/shader-snapshots tests/golden \
  crates/emblema-testkit/tests/cost-baseline.txt | ssh "$PI" 'cd /tmp/pibins && tar xf -'
ssh "$PI" 'cd /tmp/pibins &&
  export EMBLEMA_SHADER_SNAPSHOTS=$PWD/tests/shader-snapshots \
         EMBLEMA_GOLDEN_IMAGES=$PWD/tests/golden \
         EMBLEMA_COST_BASELINE=$PWD/crates/emblema-testkit/tests/cost-baseline.txt &&
  for b in *; do [ -f "$b" ] && ./$b --test-threads=1; done'
```

`profile.test` is the field that matters: it is what separates a test binary from
a build script, and both are `compiler-artifact` messages with an `executable`.
One `tar` through the pipe rather than `scp` per file, because 59 round trips to
a board over a home network is the slowest part of the whole exercise.

Four things the harness needs, each of which looks like a failure when missing.

`--test-threads=1`, for anything taking DRM master: two tests racing for it
report the second as unable to open a card, which reads as a device problem and
is a scheduling one.

`EMBLEMA_SHADER_SNAPSHOTS`, naming a copy of the `tests/shader-snapshots`
directory. The snapshot tests find their files from `CARGO_MANIFEST_DIR`,
which is baked in at compile time and names a path on the machine that did the
compiling. Without it they cannot run from a bare binary, and a board run can
never come out clean.

`EMBLEMA_COST_BASELINE`, naming a copy of
`crates/emblema-testkit/tests/cost-baseline.txt`, for the same reason and with
the same failure. The cost table is counted rather than measured, so a board is
where the claim that it is device-independent gets tested against a different
architecture instead of a different driver -- which is worth doing and cannot
be done from a binary that looks for its baseline on the machine that compiled
it. Recorded on x86-64, it matched byte for byte on the Pi 5.

`EMBLEMA_GOLDEN_IMAGES`, naming a copy of the `tests/golden` directory itself,
not its parent, for the same reason again. The golden test renders only through a
software device, so it is skipped on a board without lavapipe, but on one with
it, every scene was reported as having no stored image until this existed.

`EMBLEMA_WRITEBACK_DEVICE=auto` is what makes a board session of
`writeback.rs` worth more than the desktop one. The test renders through the
software device by default, because on this workstation's RADV the kernel's
read of an exported buffer is the frame only in its last stretch -- the section
below has the figures. That is a property of a controller compositing with the
CPU, which is what vkms does and what a display controller does not, so on a
board with a real one the reason for the default does not apply and a real GPU
export is the stronger thing to check. Unset, or `software`, keeps the default.
It is also the one-command reproduction of that finding here.

`EMBLEMA_DRM_CARD` matters on a board with more than one display controller. A
Pi 5 has two, and a test that opens the first `/dev/dri/cardN` gets `rp1-dsi`
rather than `vc4`. A suite that passes on the controller that works says nothing
about the one beside it; `emblema-present-drm`'s crate documentation has the
table of what each board actually does.

## Benchmarking there, which has two rules of its own

The suite above runs from a debug build and should. `cargo xtask bench` must
not, and refuses to: cross-build it with `--release` and copy that binary.

```sh
# with $S and the two CARGO_TARGET_* exports above already set
cargo build -p xtask --release --target aarch64-unknown-linux-gnu
scp target/aarch64-unknown-linux-gnu/release/xtask "$PI:/tmp/xtask"
ssh "$PI" 'chmod +x /tmp/xtask && /tmp/xtask bench --skip llvmpipe'
```

The comment is there because this block looks self-contained and is not. Run it
in a fresh shell and the link fails four times over, each time differently and
each time in a way that reads as a broken cross toolchain: `incompatible with
elf64-x86-64` while the host linker is still being used, then `cannot find -ldl`,
then `cannot find -lgcc_s`, then `cannot find Scrt1.o`. Every one of those is
answered by the paragraph under the export block above, which is worth reading
before improvising a fix for any of them.

The reason is not that debug is slower. The benchmark compares a path that
submits a hundred and sixty draws against one that submits a single merged
draw, so unoptimized per-draw cost lands on one side of the comparison and not
the other. On this board that is the difference between a real number and a
five percent regression that is not there — see the distance-field section of
[`architecture.md`](architecture.md), which records how one was chased. The two
binaries are easy to tell apart when you are not sure which got copied: the
release one is about 1.7 MB and the debug one about 30 MB.

`--skip llvmpipe` leaves the software rasterizer unstarted. Measuring on it
holds all four of the Pi 5's cores flat out for minutes at 1920x1080, and the
board locked up at that stage four times in a row, each time having come
through V3D's configurations first — once leaving the DSI panel full white with
the network gone, which looks more like a kernel or display hang than a supply
that cannot hold up. Whether it is power or heat is not established: throttle
flags read clean beforehand and two of the four were from a cold boot. The
board's own GPU is the number worth having and it is measurable without ever
starting that stage.

**Pin the frequency governor before benching, or the numbers are the governor's.**
The Pi 5 defaults to `ondemand` over 1.5 to 2.4 GHz, and anything with processor
work in it reads whichever clock it caught:

```sh
for c in /sys/devices/system/cpu/cpu[0-9]*; do
  echo performance | sudo tee $c/cpufreq/scaling_governor
done
```

Measured 2026-09-18. The recording rows -- which are pure processor work -- landed
in two or three states under `ondemand`, up to forty per cent apart, and held
inside one per cent pinned. Two GPU rows moved with it as well, and they are the
two with enough processor work to notice: the cheap stroked path and the
twelve-draw frame, each about two per cent. Everything GPU-bound did not move.
Several four and five per cent GLES outliers that had been put down to contention
went away too.

It does not survive a reboot, so `cargo xtask bench` prints the governor in its
header and the baseline names the one it was recorded under. A run whose header
says `ondemand` is not comparable with that file.

**Pinning it also settled the Vulkan bimodality, which this document and the
baseline had both carried as unexplained.** Four Vulkan rows used to land in one of
two states from one process to the next, 4.3 per cent apart on the distance field;
ten pinned runs put all eighteen rows in one cluster each, the distance field
spreading 0.14 per cent. Nine unpinned runs had shown the slow state five times.
Heat and accumulated session state had both been recorded as the cause and both
been tested and disproved -- with a fan, a cold boot and a power cycle -- so the
lesson is less about frequency than about which mechanisms get written down: this
one was settled by removing it and seeing the effect go, which neither of the
others ever was.

The tolerances that existed to cover the slow state are down from 5.0 to 2.0, and
that is the point rather than tidiness. A tolerance wide enough to hold two states
is wide enough to hide a real regression, and this file was doing both: the shader
change found the same day cost 2.35 per cent on that row and its check passed on
the merits, failing only because the run happened to land slow.

**Check the board is quiet first, because it is not always.** `pgrep homescreen`
before a run, and a glance at `ps -eo pcpu,comm --sort=-pcpu | head`. A Flutter
embedder left running on the Pi 5 -- about a sixth of a core, drawing through the
same V3D, and not a service, so nothing restarts it and nothing announces it --
made a verification fail three times over on 2026-09-18, one run's GLES group
reading 57 and 71 per cent slow while its Vulkan group was perfect to four
tenths. That asymmetry is what it looks like: the two devices are measured in
sequence, so contention lands on whichever group was running. A group several per
cent slow together while the other device's group is clean is interference and not
a renderer.

**Run it from `/tmp` because that is where the numbers were recorded, not only
because it is convenient.** A byte-identical binary builds the stroked path in
0.238 ms from an ext4 filesystem and 0.283 from tmpfs -- eighteen per cent, on the
longest-running of the `recording` rows, while the shorter ones do not move at all.
Measured on an x86-64 desktop by copying one file between the two and hashing it
each time; consistent with how a text segment is mapped, and the mechanism is not
established from here. The board's baseline was recorded with the binary in `/tmp`,
as the block above puts it, so a run from a home directory or a mounted share is not
comparable with that file even at the same commit.

It cost an afternoon's confusion before it was found: the eighteen per cent was
first taken for the effect of moving the bench's frame definitions into their own
module, since the two measurements happened to come from two checkouts on two
filesystems. Two things settled it -- the binaries hashed the same, and copying each
one to the other's filesystem moved the number with the filesystem rather than with
the file.

`/tmp` is wiped on reboot, so a lockup costs the binary as well as the run.
A bench that dies instantly with `nohup: failed to run command './xtask'` is
that, not the board.

## What every fragment was paying for draws that never asked

Three fixes of one kind, found by pulling on a single unexplained row and
measured on the Pi 5 with three runs a side agreeing to a hundredth of a
millisecond. Each is work every fragment did that its own draw had not asked
for.

`shade` dispatched on the material kind with a chain of `if`s, each testing an
upper and a lower bound, so a fragment paid two float comparisons for every kind
ahead of its own -- and a solid color, kind zero and the commonest material
there is, matched none of the fourteen and fell through all of them to reach the
return at the bottom. It is a `switch` now with solid answered first.

`fs_main` called `blend_tint` unconditionally, to combine a vertex color with
the material. That function carries twenty-nine modes and the non-separable tail
behind them, and the mode a draw that asked for nothing gets is `Modulate` --
which is `src * dst`, one multiply. Written out at the call site, so the common
case does not enter the function at all.

`dithered` computed which kinds are dithered -- four comparisons -- before the
amplitude test that discards the answer for every draw that is not a gradient's
into a quantized target. The amplitude is tested first now.

| row | 2026-08-26 | now |
|---|---|---|
| Vulkan distance field, 1 sample | 13.363 | 9.225 |
| Vulkan tessellated, 4 samples | 15.976 | 4.523 |
| Vulkan tessellated, 1 sample | 13.661 | 3.694 |
| Vulkan full frame, mixed content | 21.199 | 14.623 |
| GLES distance field, 1 sample | 13.442 | 8.714 |
| GLES tessellated, 4 samples | 15.971 | 5.459 |
| GLES tessellated, 1 sample | 13.530 | 3.653 |
| GLES full frame, mixed content | 20.397 | 15.033 |

**Hash every scene before and after, and do not skip it.** No test in this tree
would have caught a mistake in any of the three: both backends run the same
WGSL, and the "software reference" the corpus compares against is lavapipe
running it too, so a shared error passes every comparison the suite makes. What
was done instead was to hash the pixels of all four hundred and twenty-six
catalog and corpus scenes on each side of each change. Zero differed, twice, and
that is what separates a dispatch cost from a shortcut.

**One wrong turn is worth keeping.** The first attempt at the dispatch reordered
the chain rather than replacing it: it recovered the rows it was aimed at and
made the mixed frame three per cent *worse*, because moving one kind up moves
every kind below it down. A switch removes that property rather than rebalancing
it.

The general lesson is about where this was visible from, which is nowhere except
the board. Not from a diff -- all three had been correct and unremarkable for as
long as they existed. Not from `cost.rs`, which counts passes, draws and
vertices and was right about all three. Not from the catalog, whose pixels do
not move. The chain had been there since the shader had kinds to dispatch on,
and the numbers it cost had been recorded as the baseline and read as the cost
of the work.

## A group's advanced blend, when the group does not fill the frame

`cargo xtask gate --software` is the command that runs what CI runs, and on this
machine it used to be unclean. Fourteen `blend/blend-mode-src-alpha-*` plates --
a group composited at half alpha with an advanced mode -- came out up to ninety
levels apart between llvmpipe's Vulkan and its GLES. CI does not see it: that
machine has llvmpipe from LLVM 20.1.2 and this one has 22.1.8, and the same
plates agree there.

**The lane is clean again as of 2026-10-05**, and the count had grown to
nineteen plates at up to 211 levels by then -- the image and atlas sources and
the clipped case joined the group family as Mesa moved. `catalog.rs` probes for
the defect rather than asserting through it: a group whose contents do not reach
its edge, composited under `Multiply`, has to match the same circle drawn
directly, and where it does not the twenty affected plates are skipped and named
in the gaps census. A device whose advanced blending is sound still compares all
four hundred and thirty-eight.

That probe cost a long re-derivation that this section would have saved, which is
worth saying here because this is the section that would have saved it: the
answer below was already written, already reduced to bare `ash`, and already
filed. Read it before investigating an advanced-blend disagreement.

Narrowed by varying one thing at a time, and the answer is not what any of the
obvious guesses said. Not the gradient behind the group, not whether the layer
was given bounds, not the mode, and not the size of the group's contents. It is
**where the group's contents sit inside it**:

| the group's contents | Vulkan | GLES |
|---|---|---|
| a rect covering the frame | composites | composites |
| a rect one pixel narrower, same origin | composites | composites |
| the same rect moved one pixel right | draws nothing at all | composites |
| a rect inset on all sides | draws nothing at all | composites |

Nothing about the recording changes across those four rows except the rect. Both
passes are the frame's size in all of them, the clears are the same, and the
compositing draw is vertex-for-vertex identical -- so what reaches the driver
differs only in the texels pass one leaves behind. Where it fails, the frame
comes back exactly as it was before the group.

It is the composite and not the mode. The same fifteen modes drawn *as draws*,
on a circle covering a third of the frame, agree between the two backends on
this machine -- that is the `blend/blend-mode-*` family, which the run that
found this compared and passed. What differs is compositing a layer's texture
with one of those modes when the layer's contents do not reach its edge.

What it is at the Vulkan level took five tries to say, and the first four were
wrong. Not a `renderArea` offset: this backend never sets one. Not the negative
viewport offset that crops a narrowed target. Not the *submission*: two
submissions with a fence between them fail exactly as one does. And not the
attachment's coverage either, which was the fourth answer and the one that got
filed -- partial coverage does fail, but only because of what it puts in one
particular place.

The fifth came from writing it out in bare `ash` with no renderer in it, which
is what should have happened before any of the other four were written down.
**The source is sampled once for the whole primitive rather than per fragment,
and every fragment is blended against that one value -- its color and its alpha
-- whatever the shader emitted there.**

That single sentence predicts every measurement taken across both
investigations, including the ones taken before there was a rule to predict
them. Destination `(0.264, 0.396, 0.616, 1.0)`, multiply:

| what the one source value is | predicted | measured |
|---|---|---|
| orange, alpha 1 | 60, 40, 24 | 60, 40, 23 |
| the intermediate's clear, alpha 1 | 7, 81, 47 | 7, 81, 47 |
| alpha 0 | 67, 101, 157 | 67, 101, 157 |
| orange, alpha 0.25 | 65, 86, 124 | 65, 86, 124 |

The three that pin it need no sampling at all, only a fragment shader whose
alpha varies. A rounded rectangle's coverage, alpha zero to one: not one pixel
of 1024 changes, including the interior ones where coverage is one and the
fragment is byte-identical to a constant-color shader's -- while the same
shader under ordinary alpha blending draws the antialiased shape, 572 pixels,
soft edges and all. Floor that alpha at a quarter so it never reaches zero and
the whole frame comes back one color, exactly the blend at a quarter, including
where the shader emits one. Turn the ramp inside out -- alpha one at the edges,
a quarter in the middle -- and the whole frame comes back at one. So it is one
fragment's value and not the minimum.

Everything else follows. A layer is cleared to transparent black, so a group
whose contents do not reach its edge has a transparent texel where the driver
looks, and the composite contributes nothing -- which is the table above. A
group whose contents *do* cover its target composites correctly even when its
alpha varies across it, which is measured and is what the rule requires. And
the fifteen catalog plates that were reporting a mode they never drew were
multisampled, which is not something a blend can see: four samples makes the
executor ask for antialiasing and draw the shape from its distance field, and a
distance field is exactly a fragment shader whose alpha varies. Single-sampled
they tessellate, and a tessellated shape's fragments all carry the paint's own
alpha.

Ruled out along the way, each by measurement rather than argument: the sample
count, the derivative -- stating the per-pixel rate as a constant instead of
taking `dpdx`/`dpdy` changes nothing -- a translucent source as such, since a
constant alpha of 0.92 blends correctly and matches the formula, the scissor,
the render area, a stencil attachment, a discarded multisample store, and the
submission.

Reported as gitlab.freedesktop.org/mesa/mesa/-/work_items/16243.

Which side is at fault the earlier drafts stopped short of saying, on the
grounds that a renderer accusing a driver had better be sure. The bare program
settles it: there is no renderer in it to be wrong. What was already true of
this side is still worth stating, since it is what made the reduction credible
-- the use of the extension is plain, `VK_EXT_blend_operation_advanced` named in
the pipeline's blend op, both operands declared premultiplied, `UNCORRELATED`
overlap, no framebuffer fetch and no barrier -- and the same recording is
correct on GLES, correct on the older llvmpipe, and correct against the
specification's own formula wherever it draws at all.
`every_advanced_mode_composites_a_group_by_its_equation` is what says the last
of those: fifteen modes at two layer alphas, thirty comparisons per device, all
within a unit.

That test exists because of this note. Nothing in the tree computed the expected
value for a group composite -- the blend-equation check pushes a single draw --
so there was no way to adjudicate. Now there is, and what is left is a question
about one driver version rather than about the renderer.

## A clear is rounded by the driver, and the drivers disagree

Two of them here put `[0.06, 0.07, 0.10]` on the screen as different colors.
Vulkan and GLES on this machine's hardware give 25 in the blue channel and the
software rasterizer gives 26, because a tenth of 255 is 25.5 exactly and nothing
says which way a half goes.

It is only the *clear*. The same tie in a fill does not do it -- a rectangle
filled with `0.5` comes back 128 on all three -- because a fill reaches the
target through the fragment stage and the fixed-function store, which round the
same way everywhere, while a clear is converted by the driver's own path. There
are a hundred and fifty-odd fills on a half across the two scene collections and
none of them costs anything.

What it cost was a unit on every pixel of ground a scene left uncovered, which
is inside the per-channel budget and is the reason it went unnoticed: the budget
is there for the arithmetic of drawing, and it was being spent on the color the
frame started at. On a pale ground the same mistake is louder -- nine tenths of
255 is 229.5, and a shadow scene written that way differed from GLES on 79 per
cent of the frame, all of it background.

State a ground in eighths of a byte and there is nothing to round.
`no_scene_clears_to_a_color_on_a_rounding_tie` checks both collections.

## Advanced blending on this machine's Vulkan, in two disguises

Two arrangements answer an advanced blend with an empty frame on lavapipe, and
GLES -- the same Mesa through a different extension -- is correct for both.
Neither is this renderer: the pipeline state is the same either way and the
pictures agree on GLES.

They were written down here as two defects and they are one. The section above
has the rule and how it was reduced; what belongs here is what each looked like
before there was a rule, because that is what a reader will meet first.

The first was filed as "any advanced blend under multisampling". A sample count
is not something a blend can see. What four samples changes is the *route*: the
executor asks for antialiasing and the shape is drawn from its distance field
rather than tessellated, and a distance field is a fragment shader whose alpha
varies. So the claim was naming the switch that selected the failing
arrangement. Fifteen catalog plates were reporting a mode they never drew, and
they are single-sampled now, which costs them nothing -- their subject is what a
blend computes rather than where an edge falls. That fix still holds and now for
a stated reason: a tessellated shape's fragments all carry the paint's own
alpha.

The second is a *group* whose contents do not reach the edge of its own target,
composited with an advanced mode -- which is every group a plate is likely to
draw. A layer is cleared to transparent black, so such a group has a transparent
texel where the driver takes its one source value, and the composite contributes
nothing. It fails at any alpha and any sample count, where the same mode on an
ordinary draw works and the same group filling its target composites correctly.
There is no workaround here -- the composite is what a group is -- so the sweep
that asks whether a plate can show its mode asks every device and passes if any
can.

Both were found by writing the plate and looking at the output, and neither is
visible from a diff, from `cost.rs`, or from the cross-backend comparison, which
skips these scenes because the *preferred* Vulkan device has no advanced-blend
extension at all.

## Saying when it was last checked

`cargo xtask gate` prints one line about the timing baseline, beside the skip
census and read the same way: how many commits have touched what the bench times
since a board run last passed. It is not a threshold and it cannot fail; timing
needs a quiet machine, and the one the gate runs on spreads its own medians by
up to half.

The count is from a line in the baseline itself -- `# Last checked against the
board:` and a commit -- rather than from when the file last changed. The
difference matters, because the ordinary outcome of a check is that the numbers
*pass* and are not re-recorded, and keying on the file would count those as
drift. Update the line when a `--check` run passes, whether or not you re-record.
A test asserts the line is there and parses, since nothing else would notice a
comment in a data file going missing, and a baseline that has stopped saying
when it was checked reports "current" forever.

### Which commit it names, and the way that went wrong

A hash cannot be recorded inside the object it names, so the line always names a
commit older than the one writing it -- and choosing which older one is where
this went wrong once, in a way worth keeping because the failure looked like a
correction.

The line had named the commit before the one whose numbers were recorded, so the
gate read one commit of drift where the answer was none. That was fixed by moving
the line forward one commit. The reasoning was right and the commit it landed on
was not: the commit it moved to *changes what the bench times*, and says so in
its own message -- "the distance-field benchmark came back four per cent faster
on the Pi 5". So the line came to name a state no board run had ever passed
against, and the drift count started from the wrong place.

Nothing could see it. A `--check` was not run at the moment the line moved,
because moving it was a documentation fix; and when one was run eight commits
later it failed, on a row that had nothing to do with any of those eight.

The rule that comes out of it: **the line may only name a commit that touches
nothing the bench times, or the commit whose state a run actually passed
against.** A commit that only edits the baseline file qualifies, so the ordinary
case -- re-record and name the commit you measured, in the same commit -- is
both legal and the shortest path. Moving the line onto a renderer commit is what
is not allowed, however plausible the arithmetic looks.

### What that hid

Finding it needed three commits benched, three runs each, in one sitting on one
board -- the commit the numbers came from, the commit the line had been moved
to, and the tip. The first reproduced the recorded numbers to within four tenths
of a percent and passed. The tip was level with the middle one everywhere, the
largest gap between them a fifth of a percent. So all of the movement belonged
to the middle commit, which drew a stroke as the difference of two offset shapes:

| row | before | after | |
|---|---|---|---|
| vulkan distance field | 9.225 | 8.857 | -4.0%, which its message claimed |
| gles distance field | 8.714 | 8.919 | +2.4%, which nobody noticed |
| vulkan full frame | 14.623 | 14.442 | -1.2% |
| gles full frame | 15.033 | 14.530 | -3.3% |

The four tessellated rows do not move at all, which is the check on that
attribution: the change is to the analytic stroke and those rows never take it.

The commit is a net win on this board and one row of it is a loss. Both
full-frame numbers improve, and a frame of mixed content is what an interface
pays; the GLES analytic-stroke row costs two and a half per cent for it. Worth
recording rather than averaging away, because the two backends run the same
WGSL: a change that moves them in opposite directions is a fact about the two
compilers, and the next such change wants this one to have been written down.

It went unseen because of what sits beside it. The Vulkan row it is paired with
carries a five per cent tolerance of its own, for a bimodality documented in the
baseline's header -- so the run that would have failed on GLES was the only one
that could have said anything, and it was never made.

### A function nothing called, compiled by every driver

The same measurement has a corollary nobody had drawn from it. A shader is not
a program with a linker that drops what nothing reaches: naga emits an uncalled
function into the GLSL exactly as it emits a used one, so dead code in a shader
source is code every driver parses and compiles for the life of the program.

`solid.wgsl` had one. `outline_if_asked` went in with the commit that traced an
outline from the same distance field, was never called by anything, and stayed
for every commit after -- two hundred and seven bytes of GLSL and seventy-eight
words of SPIR-V. Whether that is measurable is not established and this document
will not guess; what is established, in the section below, is that this shader's
cost is a step function of its size on this board, and that is enough reason not
to carry code nothing runs.

`every_function_in_a_shader_is_either_called_or_a_stage` in
`crates/emblema-shaders/tests/sources.rs` is what would have said so. It reads
the WGSL rather than the generated output, since a call graph is legible there
and not in the GLSL, and it catches a chain one link at a time: a helper called
only from a dead function still reads as called, so removing the root is what
names the next one.

### And a smaller shader is not a faster one

The corollary above says not to carry code nothing runs. It does not say that
removing code makes anything quicker, and the same board says plainly that it
does not.

Two commits shrank `solid.wgsl` in one afternoon. `1f64a28` folded a rounded
rectangle's fill and its outline into one expression, which took 431 bytes of
GLSL and 68 SPIR-V words out; `e9833c8` deleted the uncalled function above,
another 207 bytes and 78 words. Benched three commits over sixteen runs, four a
side in the faster of the two Vulkan states:

| row | before | after | |
|---|---|---|---|
| vulkan full frame | 14.444 | 13.955 | -3.4% |
| vulkan tessellated x4 | 4.481 | 4.522 | +0.9% |
| vulkan tessellated x1 | 3.661 | 3.691 | +0.8% |
| gles full frame | 14.540 | 14.835 | +2.0% |

All of it is `1f64a28`. The deletion measures at nothing at all -- four runs of
the tip against four of `1f64a28` alone are indistinguishable on every row --
which is the answer to the question that commit deliberately left open, and is
what should happen if a driver drops unreachable code from the program it
actually compiles even though naga emits it into the source.

Three things worth keeping from the rest of it. The change went *four* ways at
once, not one: a frame three per cent cheaper on one backend and two per cent
dearer on the other, from the same source. Neither distance-field row moved,
and that is the path the folded function serves -- so what the other four rows
responded to is not the arithmetic that changed but the size and shape of the
program around it. And the direction is not predictable from the size: a
strictly smaller shader made the row that matters most faster on Vulkan and
slower on GLES.

The lesson is the one above it, with the sign removed. Shader size is a step
function on this board, the steps are not all downhill, and the only way to know
which way one goes is to run it.

### The two per cent is not lying around to be picked up

The obvious next question is whether the GLES row can have its two per cent back
without Vulkan giving up its three. Four shapes of the same function were
benched on the board, three runs each, all in one sitting, and the answer is no
-- at least not from rewriting this function.

| the function's shape | vulkan frame | gles frame |
|---|---|---|
| folded, as it is now | 13.95 | 14.83 |
| the fill given its own call, tail still shared | 13.86 | **14.98** |
| the redundant `select` deleted | 13.93 | **14.96** |
| two paths and an early return, as before the fold | **14.55** | 14.49 |

The middle two are the interesting rows. Both are perfectly reasonable
rewrites, one splits the shape in two and one merges it further, and *both* make
the GLES frame worse than what is there now. So the current shape is not merely
the one nobody has looked past -- among the shapes tried it is a local minimum
on that row, and the two per cent is not slack waiting to be reclaimed.

The last row is the trade stated plainly: put the function back the way it was
and GLES returns to 14.49, better than the 14.54 it had, while Vulkan goes to
14.55 from 13.95. It is the same change read from either end. Nothing here
splits the difference.

Two things are worth carrying out of it. The GLES *distance-field* row does not
move across any of the four -- 8.91, 8.92, 8.83, 8.92 -- so this function's own
cost is not what is being measured on the frame row at all; what moves is the
rest of the program compiled around it. And the `select` really is redundant,
since `outer_radius` already carries the clamped radius wherever the stroke is
zero. Deleting it costs a per cent of the GLES frame, which is a strange price
for removing something that does nothing, and is the clearest statement in this
file of how little the generated source predicts.

## What a shader costs on this board, measured the hard way

The baseline went sixteen renderer commits unchecked, and checking it found
every row between five and eleven per cent slower. The board had not changed:
the baseline commit, cross-built and run the same afternoon, reproduced its own
numbers to a tenth of a tenth of a per cent -- 13.362 against 13.363 -- which is
what makes the rest of this a statement about the code.

Bisected on the board, one cross-build and one run per step, reading the
tessellated single-sample row:

| commit | ms | against the baseline |
|---|---|---|
| the baseline | 13.661 | — |
| a nine-patch in one draw | 13.663 | +0.0% |
| a point field in one draw | 14.148 | +3.6% |
| a blend as a color filter | 14.713 | +7.7% |
| a gradient at a mesh's coordinates | 15.125 | +10.7% |

Three shader changes, each individually reasonable, each about three points.
None of them added work to the path being measured: a tessellated rectangle
filled with a solid color takes no gradient, no point field and no color filter.
What they added was *size* -- another material kind, another branch in the
filter tail, another coordinate -- to a shader every draw compiles.

One of the three was also a plain mistake, and fixing it recovered all of them.
`select` in this language evaluates both of its operands, so choosing between two
calls to the gradient mapping ran it twice per fragment; and it had been hoisted
above the branch chain, so a solid fill ran it twice as well. Selecting the
*input* and calling the mapping once, from inside a gradient's arm, put the
tessellated rows at 1.6 to 1.7 per cent *below* the baseline.

That the last three points of a ten-point regression were worth twelve is the
part to remember. The cost of a fragment shader here is not the sum of what its
branches do; it is a step function of what the whole thing needs at once, and
the compiler's register budget is the step. So a change that adds nothing to the
measured path can still cost three per cent, and a change that removes a little
can recover much more. Neither is visible from a diff, and neither is visible
from `cost.rs`, which counts passes, draws and vertices and is right about all
three.

**Measure through GLES on this board. One Vulkan configuration will not hold
still, and it is the one worth measuring.** Ten runs of a binary gave a GLES
distance-field figure spread over 0.017 ms and a Vulkan one that jumped between
13.35 and 13.82 — same process, same GPU, printed minutes apart in the same
run, and only one of them moving. So it is not heat, not the clock (V3D sat at
960 MHz throughout) and not the board.

Narrower than that: within one run the other two Vulkan configurations are
steadier than the GLES row. Over six runs the tessellated single-sampled figure
spread 0.008 ms and the four-sample one 0.05, while the distance field beside
them spread 0.277. What separates that configuration is draw count — an
analytic shape carries its geometry inside its material and cannot merge, so it
is a hundred and sixty draws where the tessellated ones are a single merged
draw. The variability is therefore in something the Vulkan backend does per
draw rather than per frame, and it does it differently from one process to the
next.

It scales with the draws, which is the next thing that was worth measuring
rather than assuming. Tripling the shape count from a hundred and sixty to four
hundred and eighty took the gap from 0.45 ms to 1.06 -- about two and a half
microseconds per draw either way. So the two states differ in what a draw
costs, not in a fixed charge per frame.

One candidate is ruled out and it is the obvious one. Every submission
allocates, fills and frees its buffers, and the analytic configuration's
materials buffer is forty kilobytes against the tessellated one's two hundred
and fifty-six — so host-visible bytes written looks like the culprit until the
geometry is counted. The analytic frame carries 640 vertices and 960 indices;
the tessellated frame carries 3840 and 10560. The *stable* configuration writes
several times more host-visible memory per frame than the unstable one, so the
quantity written is not what varies.

What is left is per-draw work: a hundred and sixty descriptor rebinds, pipeline
lookups and draw calls against one of each. Hashing is not enough to explain it
— two `HashMap` lookups a draw at tens of nanoseconds against a gap of two and
a half *micro*seconds a draw.

Memory placement is not it either, which was the next guess and is now ruled
out. Printing what `gpu-allocator` chose for a submission's first host-visible
buffer gave the same answer in every run — `DEVICE_LOCAL | HOST_VISIBLE |
HOST_COHERENT`, offset 8294656, size 23040, byte for byte — across runs that
came out fast and one that came out slow. Same memory type, same offset, same
size, different speed.

So: not the quantity written, not where it was written, not the hashing. What
remains is the driver's own cost of a draw — and which half of that, recording
or executing, turns out to be answerable without `perf`, which is not installed
here anyway. Timing the two phases separately inside the backend, around the
`vkCmd*` loop and around the submit-and-wait, separates them cleanly. Over
thirty-one runs, per frame at a hundred and sixty draws:

| | recording | submit and wait | frame |
|---|---|---|---|
| fast, 26 runs | 0.66 ms | 12.66 ms | 13.36 ms |
| slow, 5 runs | 1.01 ms | 12.70 ms | 13.81 ms |

**The gap is in recording commands, not in running them.** Recording separates
the two states by 57 percent; submit-and-wait, which contains all of the GPU's
work, differs by 0.3 and accounts for a twelfth of the gap. Every slow frame
had a slow recording phase and no fast frame did — the correlation is exact
across all thirty-one. The extra 0.35 ms over a hundred and sixty draws is 2.2
microseconds each, which is the same per-draw figure the shape-count sweep
above arrived at from the outside.

The GLES device is the control and reads zero on both counters, since they
count only what the Vulkan backend does.

Two more per-process candidates are ruled out, both of them things fixed when a
process starts. Pinned to one core with `taskset -c 2`, one run in ten still
came out slow; with address-space randomization off under `setarch -R`, two in
ten did. So it is neither which core the recording runs on nor where the
driver's code and buffers land in the address space.

What is left is narrow: something the V3D driver decides once per process that
changes how expensive it is to *write* a command, with the commands themselves
costing the same to execute. A memory type for the command pool that is
uncached on one path and cached on the other would have exactly this shape, and
that is invisible from this side of the API — settling it wants Mesa
instrumentation. But the search space is now half its size, and the GPU, the
scheduler and the board's thermals are all out of it.

That is a diagnosis of where, not yet of what. Until it is both, establish a
difference on the GLES row, where a three-run cluster is tight to a couple of
hundredths.

**One run is not a measurement: the Vulkan figure lands in one of two speeds.**
Five consecutive runs of one binary, on a cool fanned board minutes after a
power cycle, came back 13.374, 13.820, 13.368, 13.809 and 13.805 ms. Not a
spread — two clusters, 13.37 and 13.81, each internally tight to a few
hundredths, 0.44 ms apart. Which one a run gets appears to be settled when the
process starts and holds for its whole two hundred frames, which is why every
individual run looks impeccable: its own p99 sits within 0.06 ms of its median
and says nothing.

Three percent is the gap, and it is the same size as differences worth
reporting, so a one-run-each comparison can invent one or hide one.

What it is not: heat, and not accumulated session state. It was read as heat
first, because the afternoon's slow numbers followed hours of running at 77 to
85 degrees. Then a fan brought idle to 67 and the number did not move; then a
power cycle brought it to 61 on a fresh boot and it still did not. Two
plausible mechanisms, tested, both wrong. `vcgencmd get_throttled` is still
worth reading after a run and still latches, but a clean reading does not make
two runs comparable.

The rule that follows does not depend on knowing the cause: **alternate the two
builds in one sitting and take at least three runs of each, then check the
clusters do not overlap.** A difference established that way survives whatever
this is. The three percent an uber-shader charges for one more material kind
was measured so: three runs of each build, 13.376/13.419/13.385 against
12.960/13.019/13.006, neither side straying into the other's band, and it
reproduced in a later session. A single run either side would have proved
nothing at that size.

A whole-frame figure seems less sensitive to the drift than the micro-benchmark
paths -- 21.2 ms held across it -- but that is an observation rather than
something to rely on.

## Why the timing baseline lives here and not on the workstation

Asked directly, because "the desktop is too noisy" had been an impression
rather than a number. Three runs of `xtask bench --skip llvmpipe`, release
build, on the development machine — a sixteen-core Ryzen with an integrated
Radeon and a desktop session running — and the spread of the *median* across
those three runs, per row:

| row | min | max | spread |
| --- | --- | --- | --- |
| vulkan tessellated, 1 sample | 0.743 | 0.749 | 0.8% |
| vulkan distance field | 0.804 | 0.818 | 1.7% |
| gles distance field | 0.913 | 0.932 | 2.1% |
| gles tessellated, 1 sample | 0.791 | 0.813 | 2.8% |
| gles tessellated, 4 samples | 1.523 | 1.591 | 4.5% |
| gles full frame | 1.997 | 2.139 | 7.1% |
| vulkan full frame | 2.002 | 2.383 | 19.0% |
| vulkan tessellated, 4 samples | 1.270 | 1.927 | **51.7%** |

Three per cent is the size of a difference worth reporting. A tolerance loose
enough to admit the bottom row would admit anything, and one tight enough to
mean something would fire on half the runs. That is the whole answer: this
machine cannot gate a timing baseline, and the reason is not the tail but the
median — two of eight rows move by more than any regression this project would
be trying to catch.

The tails are worse and are worth seeing once. In these three runs a row with a
median of 2.068 ms reported a ninety-ninth percentile of **374.752 ms**, and
another with a median of 0.748 ms reported 63.432 ms. Those are this process
being descheduled, not a frame taking that long, which is what the bench's own
preamble warns about.

Against that, the Pi 5 on the same day: seven of eight rows within 0.3% of a
recorded baseline across two runs, and the four GLES rows within a tenth of a
per cent. That is five hundred times steadier on the rows that matter, and it
is why the recorded baseline is a board's and why `--check` is run there.

Scoped honestly: this is a statement about *this machine as configured*, with a
compositor competing for the same GPU. A quiet, headless x86 runner might do
better and has not been tried. What is settled is that the workstation someone
is working on is not that machine, and that the cheap version of a perf gate —
record a baseline here, check it in CI — cannot work.

The gate that does work on every commit is a different quantity entirely: see
`crates/emblema-testkit/tests/cost.rs`, which counts what a frame does rather
than timing it.

## A second board, and what it says about reading a green run

A Radxa Zero 3 (RK3566, Mali-G52, Debian 12) is the other target here, and
almost everything above needs adjusting for it. Its name resolves as `.local`
and not `.lan`. It has no `rsync`, so the sysroot comes over `tar` piped
through `ssh` instead. And it needs its *own* sysroot: glibc 2.36 against the
Pi's newer one, so Pi-built binaries will not run there, while binaries built
against this one run on both. Its gcc is 12, so the last link argument ends
`/12` rather than `/14`.

Take the binary paths from `cargo test --no-run --message-format=json`,
filtering for `.profile.test == true` and reading `.executable`. Not from
`ls -t`: a stale binary from an earlier build otherwise gets shipped, and reads
as the change not having worked.

**Vulkan does not reach the Mali GPU there, and a run will not say so.** The
loader lists a `panfrost_icd.json`, and asking for Vulkan with only that ICD
fails inside `enumerate_physical_devices` with `ERROR_INITIALIZATION_FAILED`.
Leave the other ICDs in place and Vulkan succeeds -- on **llvmpipe**, which is
also installed, so a Vulkan suite runs to completion on a software rasterizer
while a GPU sits beside it unused. The backend that does reach the Mali part is
GLES. On it the public API suite is 228 passed, 0 failed.

**Two failures turned up there, and this paragraph got both of them wrong the
first time.** It said Debian 12's llvmpipe was "old enough to be wrong" and that
neither failure was this renderer's. One of those is half right and the other is
backwards, and both were settled by CI rather than by a board.

The clip one is a driver defect, and not an age. An antialiased line writes half
coverage one pixel outside a rectangular clip -- `(55, 87)` where the scissor
begins at 56 -- on llvmpipe at Mesa 15.0.6 and again at Mesa 25.2.8, which is
current. Mesa 26.1.7, RADV and PanVK are clean. The scissor this renderer
records is right either way, and identical whether the paint asks for
antialiasing or not; what differs is that antialiasing opens a multisampled
pass. Half coverage is two of four sample positions, which reads as a per-sample
scissor test half a pixel out. `public_api` probes for it now and skips the clip
half by name where it finds it.

The dithering one was ours. The test compared a dithered eight-bit render
against the same gradient in a half-float target, and a half-float's step near
six tenths is larger than the error being measured -- so it was measuring its
own reference, and its threshold had been fitted to whatever that came to on one
device. Calling it a driver defect was the comfortable reading and the wrong one.

The moral is not about llvmpipe. **A board tells you a device disagrees; it
cannot tell you who is wrong.** Both of these needed a third device and a fourth
driver before the answer was clear, and one of them needed the answer to be
"us".

The other lesson from that board. **`test result: ok` is not a result.** A suite here reported three
passing tests in a quarter of a second having rendered nothing, because the
context it wanted could not be created and the test returned early. Read the
skip lines. `cargo xtask verify` counts them for you on a workstation; running
bare binaries on a board loses that, so grep for `skipping` alongside
`test result`, and read the "drew N of M" line the catalog prints.

**Grepping for them needs `--nocapture`, and forgetting it looks like success.**
A skip is an `eprintln!` inside a test that then passes, and the harness holds
the output of a passing test. Without the flag the skips are not in what you
grep, so the count comes back zero -- which is indistinguishable from a run
that skipped nothing, and is the more reassuring of the two readings. A full
run on the Pi 5 read as zero skips that way and has a hundred and twenty-one.

Count them with `grep -c skipping` and not by adding up a `uniq -c` by eye. The
first number written here was a hundred and fifteen and was wrong twice over:
the categories were mis-added, and the pattern had a colon in it, which four
lines saying "skipping validation assertions" do not.

Most of those say the validation layer is unavailable,
which is a statement about the board rather than about the renderer: the layer
is not packaged there, so the API use those tests make goes unchecked while
their pixels are still compared. The rest are capability gaps that name
themselves -- no device offering advanced blending, a swapchain returning one
image for every acquisition, a C shared library not built beside its test.

## What it found

Recorded because the point of the exercise is not the procedure. Every one of
these was invisible on a workstation, and each was a defect rather than a
tolerance that needed widening.

- **A display controller was chosen without asking which CRTCs a plane can
  drive.** `possible_crtcs` was not consulted, so plane and CRTC were paired by
  order. Pi 5 HDMI went from one mode in five to five in five.
- **The outlier budget had never worked.** `Tolerance::outlier_fraction` is
  documented as the fraction of pixels allowed to exceed the per-channel bound,
  and was counted as the fraction differing at all — so ordinary rounding was
  charged to it, and rounding is what the per-channel bound exists to absorb.
  The board is where it showed: four pixels of sixteen thousand a sample apart
  on a circle's edge, against a budget of sixteen, rejected on the 148 pixels
  that were a single level out.
- **The per-channel bound counted draws rather than stores.** A group is
  rendered into a target of its own and composited out of it, so its fragments
  are quantized twice — two devices whose arithmetic differs in the last bits
  land two levels apart, on interior pixels rather than edges.
- **An aliased edge can fall either side of a pixel center.** Neither
  specification requires two implementations to compute the same matrix-vector
  product to the last bit, and a fused multiply-add is enough to move an edge by
  a hair. Without multisampling there is no partial coverage to soften it, so
  the pixel goes one way here and the other there at full scale.

The tiler also answered an open design question that a desktop had been giving
the wrong answer to: four samples cost 1.17× on V3D against 1.78× on a desktop
GPU, which closes the margin the architecture had been reasoning about.
`docs/architecture.md` carries the measurement.

**The KMS lane runs on a real display controller, not only on VKMS.** All
forty-six tests in `emblema-present-drm` pass on the Pi 5 -- nineteen unit,
five over the `IN_FORMATS` parser, twelve against the scanout stand-in, and the
ten that take DRM master and commit a frame. Measured 2026-10-06 at 9dc1a2e,
on an idle board at 64.8 C.

These are the run rather than the tree, so nothing updates them when a test is
added: a later number means the board was run again. The figure stood at
thirty-four for a while and was wrong in the understating direction even then,
because the count left `in_formats.rs` out entirely -- which is the direction
that reads as a gap someone might set out to fill. The board
has two display controllers, `vc4` driving HDMI and `drm-rp1-dsi` driving the
panel, and a separate `v3d` render node, which is the split render/display
topology `architecture.md` says VKMS stands in for. It is now checked against
the thing itself rather than only against the stand-in.

They need no display server running to get master, and there is none on this
board. Note that `cargo test --workspace` does *not* build them -- the crate is
reached through the facade's `drm` feature -- so a cross-compiled suite has to
ask for `-p emblema-present-drm` by name or silently leave the whole crate
behind. Mine did, on the first run: the total was 809 where it should have been
834, a gap of twenty-five, which is what the crate held that day.

## What a second full run found, and why none of it was the renderer

The findings above were defects. A full run on 2026-09-22, after the crates were
published, found four failures and **not one of them was in the renderer.** Each
was a test claiming more than it could know, and the four together say something
the individual entries do not: a suite whose only two devices are software
rasterizers cannot tell its own assumptions from the code's behavior. Four
separate assertions had quietly recorded lavapipe's arithmetic as an invariant.

- **A coverage bound was measuring a driver's guard band.** A stroke `1e30` wide
  was required to cover more than a quarter of the frame. The vertices reaching
  the device are finite and enormous -- in clip space the largest is 7.8e27,
  against a unit cube -- with no NaN and no infinity, which is the part this
  renderer decides. lavapipe clips such a triangle in float and covers about half
  the frame; v3d bins into a bounded fixed-point format, cannot express the
  coordinate, and drops the primitives for a coverage of exactly zero. Both are
  defensible, and `1e9` covers the frame on both at 7.8e6. Any coverage assertion
  above `MAX_COORDINATE` is an assertion about a rasterizer.
- **A texture filter had no term in the tolerance.** Four corpus scenes diverged,
  every one at a maximum delta of exactly three and every one sampling a texture.
  Established by reduction: one scene, an eight-texel sheet magnified about
  fourteen times, is byte for byte identical across the two devices through
  `Sampling::Nearest` and reaches three across seventy-two per cent of the frame
  through `Sampling::Linear`. Nothing else changed. This is the fourth time a
  board run has found the tolerance model wrong in a new way, after the outlier
  budget, the per-store bound and the tie budget above -- which is worth reading
  as a pattern rather than as four accidents.
- **Two orders of one operator were required to agree bit for bit.** A channel
  swap and a blur commute exactly in real arithmetic; where the rounding falls
  does not, since one order quantizes the swapped color before the weighted sum
  and the other quantizes the sum before the swap. One level on a hundred and
  twenty-seven pixels, reported as a dropped filter.
- **A capability was confused with a result.** A plate no device could render and
  a plate every device rendered identically both arrived as one `false`. No device
  on the board has advanced blending -- v3d has not got the extension, the GLES
  context is the same v3d, and that board's llvmpipe reports it absent where the
  desktop's newer one has it -- so nothing was asked, and the message said the
  mode was not reaching the picture. The skip written for exactly that machine
  could never run, because the per-plate assertion reached it first.
  *Corrected 2026-12-07:* V3D's GLES offers the extension on Mesa 26.2, and
  the backend declines it (*V3D's advanced blend equations are not used*
  below), so the GLES context still has none.

The shape to take from it: a cross-device assertion states a property of this
renderer or a property of a rasterizer, and the two are easy to write down in the
same sentence. A board is the only thing on this bench that tells them apart.

## Measuring pacing there, and what a number will have to say

The suite says the frame loop works. It does not say the display kept up, and a frame
rate cannot: sixty frames a second to a sixty-hertz panel and sixty to a
hundred-and-twenty-hertz one read the same on a counter. `docs/architecture.md` has
the mechanism -- blanks counted from the kernel's flip sequence, not intervals timed
in userspace -- and this is the recipe and the preconditions.

The number comes from the panel example, **built release**, because the suite here is
cross-compiled without it and a debug frame against a real sixteen-millisecond budget
measures the optimizer:

```sh
cargo build -p emblema-present-drm --release --example panel \
  --target aarch64-unknown-linux-gnu
scp target/aarch64-unknown-linux-gnu/release/examples/panel "$PI:/tmp/"
ssh "$PI" 'cd /tmp && EMBLEMA_DRM_CARD=/dev/dri/card0 SECONDS=30 ./panel'
```

`/tmp` for the reason the bench rows want it, `card0` because that is `vc4` and the
one that scans out what this renderer exports -- the crate documentation has the
table, and `cargo xtask drm` says what a given machine could host.

A figure taken here has to carry what the timing baseline's header carries, and for
the same reason: the governor pinned to `performance`, `vcgencmd get_throttled` clean
before and after, nothing else on the board, three runs rather than one, and the
commit it was taken at. Two more belong to this measurement rather than to the bench:
the **ring depth**, because a deeper ring hides a slow frame instead of missing a
blank, and the **CPU-wait count**, because a run with no misses and a wait on every
frame is a pipeline carrying a frame of latency rather than one that is keeping up.

Read a zero carefully. It means no frame was late *enough* to miss a blank at that
ring depth, which is not the same as headroom -- and calibrating the example's stall
probe showed the difference is a whole frame period wide. Two things say there was
headroom: the offscreen figure beside it, which is what `cargo xtask bench` measures,
and the same run at `DEPTH=2`, where there is no spare buffer for a late frame to hide
behind.

### What it did, measured 2026-09-22 at 251e1e0

Both display controllers, three runs of ten seconds each, governor pinned, board at
61 C with `vcgencmd get_throttled` clean, nothing else running and no display server,
release build run from `/tmp`. Ring depth three, the scene's default three cards.

| controller | mode | period | frames | flips / blanks | missed | cpu waits |
|---|---|---|---|---|---|---|
| `vc4`, HDMI | 1280x1440 at 60 Hz | 16.668 ms | 600, 599, 599 | 594/593, 593/592, 593/592 | 0, 0, 0 | 1, 1, 1 |
| `rp1-dsi`, DSI | 800x1280 at 60 Hz | 16.645 ms | 600, 600, 600 | 594/593 each | 0, 0, 0 | 1, 1, 1 |

**Every vertical blank was latched, on both controllers, in all six runs.** Sixty
frames a second at 1280x1440 and at 800x1280, with one CPU wait apiece -- the
modesetting commit, and nothing after it. The kernel's timestamps agree with the
blanks counted to a millisecond over ten seconds in every run.

Three things that number says, and one it does not.

It says the **fence-on-commit path works on hardware at scale**. One CPU wait in six
hundred frames means five hundred and ninety-nine commits handed their fence to the
kernel and every one of them latched. The eight-frame test asserted that already; this
is the same claim three orders of magnitude further along, on two different
controllers.

It says the **counter would have noticed**. Under `STALL=10` on the same controller
and the same pinned board, five hundred and forty-six frames produced fifty-four
stalls and fifty-four missed blanks. A zero from this measurement is "nothing was late
enough", not "nothing is counting", and that distinction was measured rather than
assumed.

It says the **rounded refresh would have been the wrong period for both**. HDMI's mode
is 59.995 Hz and DSI's is 60.08, and both report "60.00" to the whole-hertz figure the
wait budget uses -- in opposite directions. `exact_frame_nanos` is why the
cross-check above lands to a millisecond rather than to a few.

What it does **not** say on its own is that there was headroom. At ring depth three a
frame taking nearly the whole period and one taking a tenth of it both miss nothing,
so this figure and `cargo xtask bench`'s offscreen rows answer different questions and
neither substitutes for the other. The run below is what says it.

### What depth two said, measured 2026-09-23 at f190736

A two-deep ring has nowhere to hold a finished buffer back, so a frame that overran
its period misses a blank instead of being absorbed. The same scene at depth two is
therefore the stronger claim, and it was run the same way: three runs of ten seconds
on each controller with a depth-three control in the same session, governor pinned,
board from 62.0 C to 65.3 C with `vcgencmd get_throttled` clean throughout, load
average 0.00 before, no display server, release build from `/tmp`.

| controller | depth | frames | flips / blanks | missed | cpu waits |
|---|---|---|---|---|---|
| `vc4`, HDMI | 2 | 600, 600, 600 | 594/593 each | 0, 0, 0 | 1, 1, 1 |
| `vc4`, HDMI | 3 | 600 | 594/593 | 0 | 1 |
| `rp1-dsi`, DSI | 2 | 599, 599, 600 | 593/592, 593/592, 594/593 | 0, 0, 0 | 1, 1, 1 |
| `rp1-dsi`, DSI | 3 | 600 | 594/593 | 0 | 1 |

**Zero at depth two, on both controllers, in all six runs.** So the ring was not
covering for anything: the renderer fits a frame inside the period with no spare
buffer to hide behind, and the sixty-a-second figure above is a statement about the
renderer rather than about the ring.

That is only worth reading if the depth axis does anything, which it does. Scaling the
scene with `CARDS` on HDMI, ten seconds per point, same session:

| cards | depth 2 | depth 3 |
|---|---|---|
| 3 (default) | 0 missed, 59.9 fps | 0 missed, 60.0 fps |
| 12 | 294 missed, 30.1 fps | 111 missed, 48.7 fps |
| 24 | 294 missed, 30.0 fps | 242 missed, 35.3 fps |
| 48 | 388 missed, 20.0 fps | 363 missed, 22.8 fps |
| 3, `STALL=10` | 86 missed | 54 missed |

Two things to read off it. The deeper ring is worth a great deal once the scene is
over budget -- at twelve cards it turns 294 missed blanks into 111 -- which is what
says the two-deep result above was not measuring an inert knob. And the depth-two
rates are clean submultiples of sixty where the depth-three rates are not: with no
spare buffer a late frame waits a whole period, so the loop locks to 60/n, while at
depth three rendering overlaps scanout and lands in between. That is the mechanism
`target::DrmScanoutTarget` describes, observed rather than inferred.

The headroom is real and it is not large. At depth two the scene still misses nothing
at **four** cards and misses 119 blanks at five, so what the published figure has in
hand is more than one card's worth of work and less than two. A frame budget is not
the same as a frame rate, and this is the frame budget.

## A third board, and two tile GPUs disagreeing

A StarFive VisionFive 2 -- JH7110, four SiFive U74 cores, Imagination PowerVR
B-Series BXE-4-32 -- answers a question the other two boards could not. V3D and
Mali are both tile architectures, so a conclusion drawn from one and confirmed on
the other reads as a fact about tile GPUs. PowerVR is the third, and it is the
oldest and most committed of the tile designs: deferred, with hidden-surface
removal. If a conclusion is about tiling rather than about V3D, it should hold
here.

One does and one does not.

### Getting a binary onto it, which the Pi's recipe does not do

The sysroot instructions at the top of this file assume the board can supply one.
This image cannot: it is Ubuntu 24.04 with no toolchain, so
`/usr/lib/riscv64-linux-gnu` holds `libc.so.6` and no `libc.so`, no `Scrt1.o`,
and there is no `/usr/lib/gcc/riscv64-linux-gnu` at all. Nothing to rsync. The
host's `riscv64-linux-gnu-gcc` is no better off -- `-print-file-name=Scrt1.o`
echoes the name back, which is how that compiler says it has no C library.

What worked, and is the recipe for any board whose image carries no development
packages: read the board's glibc version, then assemble the sysroot on the host
from the distribution's own packages for that exact version.

```sh
S=$HOME/.cache/starfive-sysroot
P=http://ports.ubuntu.com/ubuntu-ports/pool/main/g/glibc
# `ldd --version` on the board said 2.39-0ubuntu8.9; match it rather than approximate.
curl -fsSLO --output-dir /tmp "$P/libc6_2.39-0ubuntu8.9_riscv64.deb"
curl -fsSLO --output-dir /tmp "$P/libc6-dev_2.39-0ubuntu8.9_riscv64.deb"
dpkg-deb -x /tmp/libc6_2.39-0ubuntu8.9_riscv64.deb "$S"
dpkg-deb -x /tmp/libc6-dev_2.39-0ubuntu8.9_riscv64.deb "$S"
# `libgcc_s.so.1` ships in a package whose version does not track glibc's; the
# board already has the file, and one `scp` is cheaper than finding the deb.
scp user@starfive.lan:/usr/lib/riscv64-linux-gnu/libgcc_s.so.1 \
  "$S/usr/lib/riscv64-linux-gnu/"
ln -sfn libgcc_s.so.1 "$S/usr/lib/riscv64-linux-gnu/libgcc_s.so"
ln -sfn usr/lib "$S/lib"

export CARGO_TARGET_RISCV64GC_UNKNOWN_LINUX_GNU_LINKER=riscv64-linux-gnu-gcc
export CARGO_TARGET_RISCV64GC_UNKNOWN_LINUX_GNU_RUSTFLAGS="\
-C link-arg=--sysroot=$S \
-C link-arg=-B$S/usr/lib/riscv64-linux-gnu \
-C link-arg=-L$S/usr/lib/riscv64-linux-gnu"

cargo build -p xtask --release --target riscv64gc-unknown-linux-gnu
```

Three link arguments rather than the Pi's four: there is no gcc directory to add,
because `libgcc_s` went into the multiarch directory beside libc instead.

Two things about the invocation there. `--skip llvmpipe` is the Pi's flag and is
wrong here -- this image's software driver calls itself `softpipe`, the skip
matches any part of the name a device gives itself, so the Pi's command benches
the software rasterizer on this board. And the account must be in `render` or EGL
cannot open `/dev/dri/renderD128`, falls back to softpipe, and reports a GLES
figure that measures Mesa.

Vulkan does not depend on that group -- enumeration succeeded before it was set --
but it is not indifferent to the node either: sampling `/proc/<pid>/fd` while
`vulkaninfo` runs shows the ICD holding `renderD128` once it can. So the group is
worth setting on both counts, and this entry used to say Vulkan "does not care",
which was true only of whether it works.

The account was added to `render` on 2026-09-29, and the consequence was not the
six GLES rows this entry expected. See below: they arrived, and they are skipped
for a different reason.

### What it measured, 2026-09-29 at bf6bbbd

Desktop stopped, all four governors pinned to `performance` -- which matters more
here than anywhere: `ondemand` idles these cores at 750 MHz against 1.5 GHz
pinned, so an unpinned run halves the clock rather than nudging it. Board at 44.5
C before and 46.5 C after, no heatsink, load 0.11. Three runs, then `--check`
three times over.

**It is the steadiest board here.** All six timed rows inside six tenths of a per
cent across three runs, against the Pi 5's three tenths on its best rows and
worse on others, and with none of the bimodality that makes the Pi want three
runs a side. The reason is dull and worth copying: no desktop, and one governor
state. The exception is `recording / distance field`, the row the bench marks
noisy, which moved fifteen per cent between runs because it is a millisecond on a
slow core and a scheduler hiccup is a large fraction of one.

That count is six because the frame was one row at the time. It is nine now, and
one of the three added rows does not hold to six tenths -- see below. The claim
above is about these six and stays true of them; it was never a property of the
board that would survive adding rows to it.

| route | PowerVR BXE-4-32 | V3D 7.1.7.0 | draws |
|---|---|---|---|
| distance field, 1 sample | 26.617 ms | 8.852 ms | 160 |
| tessellated, 4 samples | 26.874 | 4.525 | 1 |
| tessellated, 1 sample | **10.242** | **3.688** | 1 |
| stroked field, 1 sample | 33.072 | 9.431 | 160 |
| stroked path, 1 sample | **5.569** | **1.184** | 1 |
| full frame, mixed content | 63.919 | 13.908 | 12 |

### Two thirds of that frame is one gradient, measured 2026-09-29 at 1ef0205

The 63.9 ms row above is a budget four times a 60 Hz period, and until this run
nothing attributed it. The frame is now measured in four stages, each adding one
element to the one before, so the difference between two rows is what that element
cost. Same conditions as the run above -- desktop stopped, all four governors
pinned, 46.0 C before and 50.5 C after, load 0.19, three runs and `--check` three
times over.

| stage | PowerVR BXE-4-32 | draws | this element cost |
|---|---|---|---|
| gradient ground | 43.149 ms | 1 | **43.149** |
| plus cards | 45.498 | 4 | 2.349 |
| plus shadows | 48.717 | 7 | 3.219 |
| full frame, mixed content | 64.019 | 12 | 15.302 |

**The gradient ground is 67 per cent of the frame in a single draw.** Three
rounded rectangles and three blurred shadows together are 5.6 ms, or under nine
per cent, and the blurred layer over the top is 15.3.

That is a statement about this scene at this size before it is one about the
renderer: the ground is one draw covering every one of 2.07 million pixels, and
the cards cover a fraction of it, so the two are not comparable per element. What
it does say is where to look, and it is not the shapes or the blurs that put
this board over budget. A full-screen tabulated gradient is one draw that reads a
ramp and writes every pixel, which is the most bandwidth the frame asks for in one
place, on the slowest part measured here -- 4.6 times V3D on this same frame.

It also relocates the earlier finding. The draw-count work above moved the
`distance field` row by nothing at all here, and this says why that was never
going to rescue the frame: the frame's cost is not in its draw count either. One
draw is two thirds of it.

Read the deltas only within one device on one run. The `gradient ground` row is
the one device row on this board that does not hold to a third of a per cent --
it spread 1.6 across three runs where every other held under 0.4 -- so it carries
a 2.0 tolerance in the baseline, and the differences taken from it are worth about
one decimal.

**Confirmed on V3D, 2026-09-30 at 50b64f4, and it leans harder there.** The Pi 5's
stage rows were recorded the same way, after a reboot with the governor pinned. The
figures below are the baseline's current ones, first re-recorded 2026-10-01 at e026ac8 and
re-recorded three times since, most recently at 1502b2a, and they have moved by a tenth
of a per cent or less across all four -- none of the rectangle route flip, the convexity walk
or the occlusion culling touches this scene, whose cards are rounded and analytic:

| route | ground | plus cards | plus shadows | frame | ground's share |
|---|---|---|---|---|---|
| Pi 5 Vulkan | 10.423 ms | 11.066 | 11.912 | 13.928 | **74.8%** |
| Pi 5 GLES | 11.768 | 12.446 | 13.329 | 14.859 | **79.2%** |
| VisionFive 2 Vulkan | 43.149 | 45.498 | 48.717 | 64.019 | **67.4%** |

So a single full-screen five-stop gradient is three quarters of the frame on V3D and
two thirds on PowerVR -- two unrelated tile architectures, the same answer, and the
one with a mature driver is the one that leans on it more. It is not a PowerVR quirk.
The three cards and their three shadows together are between nine and eleven per cent
of the frame on every row here -- 10.7 and 10.5 on the Pi, 8.7 on the VisionFive 2 --
so the shapes are not where the frame goes on any of them.

**What that share is made of is the next section, and it is not what this paragraph
originally said.** The obvious reading -- that a gradient sampling a ramp texture per
fragment is where three quarters of the frame goes, so a different gradient path
would return it -- is wrong twice over. Four fifths of that draw is the fill
underneath, and of the evaluation that remains, the ramp texture is the cheaper of
the two methods available rather than the dearer. Read on before reaching for
`non-parity.md` 1.

### Four fifths of that gradient is fill, and the ramp texture is the cheap half

Measured on the Pi 5, 2026-09-30, after the rows above: same conditions, 57.6 C at
the start, `throttled=0x0` and 2400000 throughout, three runs agreeing to within
0.08 per cent. **This is the measurement that says what the 75 per cent above is
made of, and it contradicts what this file and `non-parity.md` previously implied
about it.**

The ground was drawn three ways, full screen at 1920x1080, in one run so the rungs
are comparable: a flat fill, which evaluates nothing; the same gradient with four
stops, which is `MAX_STOPS`, so the colors ride in the paint block and the shader
walks them; and with five, one past it, so the recorder bakes a 256-texel ramp and
the shader takes a filtered fetch per fragment. Five stops is what the bench's
ground uses, and the probe reproduced `frame, gradient ground` to three
thousandths of a millisecond, which is what says the rungs are the same draw.

| route | flat fill | 5 stops (ramp texture) | 4 stops (paint block) |
|---|---|---|---|
| Pi 5 Vulkan | 8.494 ms | 10.424 | **14.958** |
| Pi 5 GLES | 8.843 | 11.767 | **16.308** |

Two results, and the second was not the expected one.

**Most of the gradient is not the gradient.** Fill alone is 81 per cent of the
five-stop figure under Vulkan and 75 under GLES. Evaluating the ramp adds 1.930 ms
on Vulkan and 2.924 on GLES -- so of a 13.911 ms frame, everything to do with
deciding a gradient's color is 13.9 per cent, and the rest of that draw is the cost
of covering two million pixels once.

**The ramp texture is the cheaper way to evaluate it, by a factor of three.** The
four-stop path walks its stops per fragment and costs 6.464 ms of evaluation
against the ramp's 1.930 -- 3.3 times as much on Vulkan, 2.6 on GLES. A filtered
fetch from a 256-texel table that fits in any texture cache beats a per-fragment
walk with comparisons and interpolation on this hardware, and it beats it by more
than the whole remaining evaluation cost.

So `non-parity.md` 1 is not the debt it reads as, and this file said the opposite of
the truth about it for two entries. Upstream carries 256 stops in uniforms and
reaches a texture only past that; this renderer reaches a texture past four. **The
measurement says the renderer's side of that is faster here**, and closing the gap
-- raising `MAX_STOPS` toward upstream's 256 -- would move every gradient between
five and two hundred and fifty-six stops onto a path 3.3 times more expensive in
its evaluation. That is exactly the kind of question the opening of
`non-parity.md` says is answered against the target devices rather than against
upstream's shape.

It also bounds `non-parity.md` 19, which has since landed. A vertex-interpolated path
does no per-fragment gradient work at all, so the most it can recover is the evaluation
share: about 1.9 ms of a 13.9 ms frame under Vulkan, 2.9 of 14.9 under GLES.

**Measured 2026-10-05, and the bound above does not hold.** One binary, the route
turned off by an environment variable so both sides are the same code and the same
layout, three runs a side on a Pi 5 with all four cores pinned to `performance`,
nothing throttled, load zero, `--skip llvmpipe`, from `/tmp`:

| row | Vulkan, route off → on | GLES, route off → on |
|---|---|---|
| `stacked, wash` | 9.804 → **4.519** ms, −54% | 11.107 → **4.866**, −56% |
| `stacked, plus panels` | 4.057 → **3.667**, −9.6% | 5.110 → **4.634**, −9.3% |
| `stacked interface` | 4.770 → **4.377**, −8.2% | 5.995 → **5.525**, −7.8% |
| `full frame, mixed content` | 13.194 → 13.196, -- | 14.065 → 14.063, -- |

Medians of three; the spread within a side is at most 0.013 ms against gaps of 0.4 to
6.2, so the clusters do not come close to overlapping and the bimodality this board
shows on other work does not arise. `full frame` is the control: its wash is diagonal,
so it never takes the route, and it does not move -- which is what says the switch
changes only what it claims to.

**Two things to read out of it, and the first contradicts the paragraph above.** The
wash alone saves 5.285 ms under Vulkan where the ceiling said at most 1.930, so the
evaluation-share argument underestimates what this route removes. Why is not settled:
the 1.930 figure was taken on a differently shaped frame, and with the route the
material shades as a solid and takes the cheapest branch in `shade()` rather than the
gradient chain, so more than the fetch goes away. That is a candidate and not a
measurement, and it is left as one.

The second is that **an interface frame saves an eighth of what its wash does** --
0.39 ms against 5.29. Occlusion culling is why: the bar, the sidebar and the panel
cover most of the wash, and culling already removed those fragments, so the gradient
work the route would have saved is work that was no longer being done. The two
optimizations overlap, and the order they landed in is why this looks small.

**These numbers are not gated, which is a weakness and is stated rather than
hidden.** They came from a throwaway probe -- three extra rows built from the
ground alone with the stop count as a parameter -- run on the board and then
reverted, so no baseline holds them and no test will notice if they rot. They are
here because the conclusion changed two entries and the evidence should be findable,
not because this is the way to keep a number. Making them permanent means three
more bench rows and a re-recording on both boards; the probe is twenty lines and
`git log` for this paragraph has it.

### A square rectangle was on the wrong route, by thirty per cent

Measured 2026-09-30, interleaved: two binaries differing only in which route
`draw_rect` takes for an unrounded rectangle, alternating in one session on each
board. Pi 5 pinned at 2400000 with `throttled=0x0`; VisionFive 2 with its desktop
stopped and governors pinned.

`draw_rect`'s own comment gave the reason for the analytic route: a shape computing
its own coverage spares the pass multisampling, "four times the fill and four times
the bandwidth saved on a frame made mostly of rectangles". `stacked interface` is
eleven rectangles, so it can test that.

| frame | route | Pi 5 V3D | VisionFive 2 | x86-64 |
|---|---|---|---|---|
| stacked, plus panels | analytic, 1 sample | 18.767 ms | 74.083 | 2.216 |
| | tessellated, 4 samples | **13.687** | **56.780** | **1.631** |
| stacked interface | analytic, 1 sample | 24.508 | 93.981 | 2.758 |
| | tessellated, 4 samples | **16.077** | **66.100** | **1.786** |

Tessellated wins by 34 per cent on V3D, 30 on PowerVR, 35 on x86-64. Three
architectures, one direction.

`full frame, mixed content` is the control: 13.917 against 13.929 on V3D, 64.066
against 64.157 on PowerVR. Its cards are *rounded* rectangles and take the analytic
route either way, so the switch moved what it was meant to and nothing else.

The arithmetic the comment had wrong. Multisampling shades once per pixel and pays in
attachment bandwidth and a resolve, which is 1.23 times on V3D and 2.62 on PowerVR
rather than four. The analytic route pays a distance-field evaluation per fragment
across a quad covering the shape, and for a rectangle that field evaluates to a
constant.

**Flipped 2026-10-01, for fills only.** What that cost is measured too, on the edge of a
rotated rectangle: the field gives 70 distinct partial coverage levels across 268 edge
pixels and the area to 0.0015 per cent, the tessellated route gives 3 levels -- 64, 128,
191 -- across 164 pixels and 0.028 per cent. Near-continuous against three steps, both
areas right. And three steps is the edge upstream gives a rectangle:
`FillRectGeometry::GetPositionBuffer`, read at tip on 2026-10-01, emits a four-vertex
triangle strip under `Mode::kNormal`, with no fragment-evaluated rectangle fill upstream
at all -- so the flip closed a divergence.

Strokes stay on the field. What was measured is a fill, and the stroke route is careful
about a corner the field would otherwise round -- a nine-wide miter differs by 253 of 255
on the corner pixel.

Confirmed here after the flip, interleaved against the previous commit: `stacked
interface` 2.760 ms before against 1.791 after on x86-64 Vulkan, two runs a side with no
overlap, which reproduces the 2.758 and 1.786 above.

The cost baseline did not move. Both routes emit four vertices and six indices, which is
what `draw_rect`'s old comment meant by the vertex count being the same either way --
the difference was never geometry.

It also delivered `non-parity.md` 21 its occluders: the stacked frame now has eleven safe
occluders out of twelve draws, where it had none.

### A rounded rectangle's fill followed it, measured 2026-11-12

Two binaries differing only in whether `draw_rrect` fills from the field or from
triangles in a pass already multisampled, alternated four times a side in one session on
the Pi 5 with `--skip llvmpipe --skip gles`. `throttled=0x0`, nothing else running.
The governor was left at `ondemand`, since pinning it needed a password the session
did not have; every row below is GPU-bound, which is the kind that did not move with
the governor when that was measured, and each spread is under two tenths of a per
cent.

| Vulkan, V3D 7.1.7.0 | field | tessellated |
|---|---|---|
| frame, gradient ground | 10.790 ms | 10.789 |
| frame, plus cards | 11.429 | **11.077** |
| frame, plus shadows | 12.259 | **11.902** |
| full frame, mixed content | 14.458 | **14.103** |
| stacked interface | 4.729 | 4.726 |

Medians of the four runs. The cards cost 0.64 ms from the field and 0.29 from
triangles, and the stages above them carry the same 0.35 ms down. `stacked
interface` has no rounded rectangle in it and is the control.

What had kept the fill on the field was the pass it could leave at one sample,
which the rectangle's flip above took away: since then one antialiased rectangle
multisamples the pass, and the cards in this frame were already drawn into four
samples on either route. Inside such a pass the field is the per-fragment
evaluation without the saving, and the bench's own pair says what that is worth --
the field at one sample is 1.96 times the triangles at four here, as it has been
since 2026-09-30.

The flip is only for a pass already multisampled. Before anything has turned
multisampling on, the field is what keeps it off, so it stays: a frame of rounded
rectangles alone still renders at one sample, and a frame with no background never
becomes a multisampled pass with nothing to clear to, which the backends refuse.
The bench's `distance field, 1 sample` row is that case and still reads 8.06 ms
under the final rule, while the frame reads 14.08 and 14.12 in two runs. Strokes
stay on the field throughout, as the rectangle's did.

Upstream agrees. `Canvas::DrawRoundRect` in the pinned engine sends a fill to the
SDF only behind `impeller_use_sdfs`, which defaults to false, and otherwise to
`RoundRectGeometry`, whose position buffer is `Tessellator::FilledRoundRect`.

What prompted it: a Flutter counter app's frame, at 1920x1080 on this board, spent
7.5 of its 9.4 ms of GPU time on two full-frame rectangles that reached `draw_rrect`
with a radius of zero and were drawn as fields.

### The whole shader, compiled four times, and the variants that replaced it, measured 2026-11-13

With Mesa's shader cache empty, the first pipeline at each sample count took
V3D 1.8 s to build, so 3.6 s inside an app's first frames, and `fl-dart prepare`
existed to pay it once on a fresh board. `V3D_DEBUG=perf,shaderdb` says where it
went. The fragment stage was 3,376 instructions and 527 uniforms, and V3D's
compiler keeps the first register allocation that fits without spilling,
retrying from four threads down:

| attempt | result | time |
|---|---|---|
| 4 threads, default | allocation fails | ~410 ms, the front end included |
| 4 threads, pressure-raising optimizations off | fails | ~230 ms |
| 2 threads, default | 119 spills, rejected | ~840 ms |
| 2 threads, those optimizations off | fits | ~330 ms |

No one part was responsible. Taking out one material arm at a time saved at most
half a second (images, whose cubic filter reads sixteen taps, then meshes); the
color filter and the tint's blend modes, in the tail every fragment runs, were as
heavy as any arm; and even a near-minimal shader stayed at two threads. Split
instead, a solid color with the gradients and glyphs compiled in 40 to 60 ms.

An RK3566's Mali-G52 (Radxa Zero 3, Mesa 24.2) took about five seconds for the
same shader through PanVK at each sample count, and five through GLES, which
links once whatever the count.

So `solid.wgsl` carries six `override` flags now -- images, meshes, shapes,
passes, filters, tint blends -- each guarding a branch, and the build step
resolves them into twenty variants with the branches turned off taken out and
the functions only they reached dropped. Every draw is built with the variant
its material, filter and tint blend need (`BatchDraw::shader_variant`), and
`prepare_pipelines` builds the core one.

Cold, Mesa's cache disabled, whole `run-app` wall time for five frames at
1920x1080 with a PNG written, three alternating runs a side:

| Pi 5, V3D, Vulkan | before | variants |
|---|---|---|
| text | 3.69 to 3.72 s | 0.55 |
| counter | 1.95 to 1.97 | 0.31 |
| material | 1.94 to 1.95 | 0.20 |
| rounded | 1.95 to 2.06 | 0.20 |
| `fl-dart prepare` | 3.59 to 3.62 | 0.18 |

| RK3566, Mali-G52, GLES | before | variants |
|---|---|---|
| text | 6.27 to 6.68 s | 2.05 to 2.19 |
| counter | 6.58 to 8.65 | 1.77 to 1.90 |
| material | 6.33 to 7.31 | 1.11 to 1.24 |
| rounded | 6.49 to 7.52 | 1.17 to 1.26 |
| `fl-dart prepare` | 6.03 to 6.13 | 0.43 to 0.47 |

Every PNG is identical between the two builds on both boards. The RK3566 rows
are through GLES because PanVK on this board's kernel fails at the first draw,
as the G52 section below records; its pipeline builds still time cleanly, and
`prepare_pipelines` there came to 0.27 s at one sample against about five.
Warm, the runs are unchanged or slightly faster.

**The frames got faster too.** `xtask bench --skip llvmpipe`, four alternating
runs a side, medians, and every row's two clusters apart:

| row | Vulkan before | variants | GLES before | variants |
|---|---|---|---|---|
| distance field, 1 sample | 8.056 | 6.383 | 13.376 | 6.762 |
| tessellated, 4 samples | 4.106 | 2.833 | 7.904 | 4.900 |
| tessellated, 1 sample | 3.324 | 2.362 | 6.583 | 2.524 |
| frame, gradient ground | 10.779 | 6.933 | 15.467 | 6.857 |
| frame, plus cards | 11.069 | 7.119 | 16.035 | 7.049 |
| full frame, mixed content | 14.041 | 9.717 | 19.703 | 9.489 |
| stacked interface | 4.707 | 3.050 | 8.526 | 5.262 |
| concave, 72 points | 1.875 | 1.515 | 3.406 | 1.736 |

That is 12 to 36 percent through Vulkan and 34 to 62 through GLES. The core
variant still runs at two threads, as the whole shader did; what changed is a
program of 743 instructions and 110 uniforms in place of 3,376 and 527. Which of
those the board was paying for -- the uniform stream, the instruction cache, the
branches -- is not separated here. "And a smaller shader is not a faster one",
above, found that size alone predicts nothing; this change is faster on every
row through both APIs.

**And GLES's advanced blends came right on this board.** All 512 catalog and
corpus scenes were hashed before and after on each backend. On the workstation's
RADV and on the RK3566 nothing moved. On the Pi, Vulkan did not move and 40 GLES
scenes did, every one an advanced blend mode, some by a channel's whole range.
The before is the wrong side: `blend_modes` run on the board fails
`advanced_blending_is_coherent_within_a_batch_on_gles` before, with overlay, hue
and luminosity far from their equations, and passes all nine tests after, 29 of
29 modes matching. The state around an advanced draw barely changed -- its
blend, its barrier and its buffers are as they were; the image sampler's unit is
now set once when a program is linked rather than as textures are bound -- and
the program it draws with did: the whole shader's blend-qualified form before,
the variant's now. Which of those V3D's GLES was getting wrong has not been
reduced.

The variants add about 0.9 MB of SPIR-V and GLSL to a binary built with both
backends; fl-dart, Vulkan only, grew by 0.85 MB.

### A gradient on its own, measured 2026-12-19

fl-engine timed AGL's home screen on a Raspberry Pi 5 and found two radial
gradients costing 6.5 of its 18.9 ms of GPU time a frame, more than the
background photo. They were drawn by the core variant, which holds every
gradient with the solid color and glyphs. One quad over 1280x1440 pixels,
V3D through Vulkan, one sample, with one part at a time taken out:

| the core variant, a radial gradient of two stops | ms |
|---|---|
| as it was: 745 instructions, 2 threads, 4 loops | 7.48 |
| no dither | 6.43 |
| one mix for the stops, no loop | 6.42 |
| no tile modes | 6.80 |
| no perspective divide | 7.34 |
| radial alone, the rest as it was | 5.81 |
| all of these at once | 2.58 |

No one part was the cause. V3D runs both sides of nearly every branch, so each
pixel paid for tile modes, a ramp texture and a division per stop that its
gradient did not use. So the commonest gradients have a variant of their own:
linear and radial, two to four stops, clamped, not read at a mesh's
coordinates. Everything else stays with the core.

| one quad | core | gradient variant |
|---|---|---|
| radial, 2 stops | 7.48 | 3.85 |
| radial, 3 stops | 8.82 | 3.85 |
| radial, 4 stops | 10.12 | 3.85 |
| linear, 2 stops | 7.15 | 3.85 |
| linear, 4 stops | 9.19 | 3.85 |
| a solid color, for scale | 1.83 | |

The new one is 122 instructions at 4 threads. Every pixel of those quads is
the same from both. What did not work is worth keeping: the same changes made
in the core variant saved 3 per cent with two stops and 22 with four, and the
shorter dither made its solid color a fifth slower.

`xtask bench` did not move in any row, up or down: its washes are rectangles
along an axis, which the rasterizer interpolates without either shader.

### Mesa's GLES arrived on this board and is still not wanted in the baseline

The `render` group turned GLES on, and the rows it produces are a trap the
baseline's own columns cannot show.

Both backends report the device as `PowerVR B-Series BXE-4-32`. They are not the
same stack. Vulkan is Imagination's DDK (`libVK_IMG.so`). GLES is Mesa:
`EGL_LOG_LEVEL=debug` shows the loader opening
`/usr/lib/riscv64-linux-gnu/dri/pvr_dri.so`, Mesa's in-progress PowerVR Gallium
driver, because `50_mesa.json` is the only EGL vendor on this image and there is
no IMG GLES. On the Pi 5 a `vulkan` row and a `gles` row are one Mesa either
side; here they would cross a vendor boundary under identical device names.

The numbers make that worse rather than better:

| route | gles (Mesa pvr) | vulkan (IMG DDK) |
|---|---|---|
| tessellated, 1 sample | 7.289 ms | 10.181 |
| stroked path, 1 sample | 3.100 | 5.567 |
| full frame, mixed content | 57.940 | 64.025 |

Mesa's GLES is *faster* on every row. The tempting reading -- that the community
driver beats the vendor's -- is not available: this is also a different renderer
backend, with its own pass setup and its own sample handling, so the gap
attributes to neither the driver nor the architecture. Two variables moved.

So `--skip gles` joins `--skip softpipe` in the documented invocation, and the
baseline stays Vulkan-only. Take a GLES row here only with a question about
Mesa's pvr driver specifically, and label it as that driver rather than as this
board.

### The field costs more than the triangles on both, and that is now a fact about tiling

A filled rounded rectangle through the analytic field costs 2.60 times the
tessellated one here and 2.40 times on V3D. Stroked, it is 5.94 times here and
7.96 on V3D. Two unrelated tile architectures, the same direction and nearly the
same magnitude.

A mechanism was proposed for it here and has since been tried and mostly
disproved, which is worth keeping in full rather than quietly replacing.

The proposal was that the two routes do not submit the same number of draws.
Every tessellated shape carries the same solid material, so the batch merged all
hundred and sixty into one; an analytic shape carried its geometry inside its
material and merged with nothing. The comparison was one draw against a hundred
and sixty, and this entry concluded that reading it as fragment work against
fragment work was reading it wrong, and that moving a shape's parameters out of
its material was worth more than any policy picking between routes.

**The move was made and the second half of that is not what happened.** A rounded
rectangle now carries its own space on its vertices rather than in its material,
so identical shapes merge. Pinned, three runs a side:

| device | draws | distance field | stroked |
|---|---|---|---|
| Adreno 640 | 160 -> 44 | 13.78 -> 13.15 ms | 15.33 -> 14.50 ms |
| PowerVR BXE-4-32 | 160 -> 44 | 26.78 -> 26.78 | 33.00 -> 33.31 |

About five per cent on the Adreno and **nothing at all on the PowerVR**. Taking
away nearly three quarters of the draws moved that part's frame by less than the
run-to-run spread, so on it the comparison *was* fragment work against fragment
work, and this entry had that backwards. The field is simply expensive there --
the same shapes take it twice what they take the Adreno.

Forty-four rather than one because the grid is not a single size: `shapes()`
builds each rectangle as `left + width` less `left`, which in f32 gives three
widths and three heights, and only exactly equal sizes merge. Content with
genuinely identical shapes collapses further, so the draw count above is a floor
on what merging can do rather than a ceiling.

What survives is the narrower claim: the draw count is part of what the analytic
route pays on one part and none of what it pays on another, and a mechanism that
holds on two tile GPUs can still fail to explain a third.

### Multisampling is where they disagree, and it inverts

Four samples against one, on the same tessellated shapes:

| board | 4 samples | 1 sample | cost of MSAA |
|---|---|---|---|
| V3D 7.1.7.0 | 4.525 ms | 3.688 ms | **1.23x** |
| PowerVR BXE-4-32 | 26.874 ms | 10.242 ms | **2.62x** |

On V3D four samples are nearly free, which is the property that makes
multisampling the obvious way to antialias on a tiler: the samples live in tile
memory and resolve on chip. On PowerVR they cost more than twice the frame.

This is the entry to point at when someone -- including whoever wrote the
sentence above -- generalizes from one tile GPU to tile GPUs. "Cheap on a tiler"
was a V3D fact wearing an architecture's clothes. Sample count is therefore the
one decision in this renderer that wants to follow the device rather than sit in
the code, and it is currently `samples: 4` written into `Canvas::new`.

**`SampleCounts` cannot carry that decision, which this entry used to imply it
could.** `framebufferColorSampleCounts`, read on every device on the bench:

| device | Vulkan | color sample counts |
|---|---|---|
| V3D 7.1.7.0 | 1.3.305 | 1, 4 |
| PowerVR BXE-4-32 | 1.3.225 | 1, 2, 4 |
| Adreno 640, SA8155P | 1.1.128 | 1, 2, 4 |

`max()` is four on all three. It returns the same answer for the device where
four samples cost 1.23x and the device where they cost 2.62x, because it reports
what is *supported* and there is no query in Vulkan or GLES for what is *cheap*.
A part advertising eight would be told to take eight, which is the wrong
direction on the evidence above. So wiring it in would not have implemented the
decision; what carries it today is `Canvas::with_samples`, which the executor
already threads from a scene's own count.

What the masks do say is narrower and more useful. **Two samples exist on both
devices where four are dear, and not on the one where four are nearly free** --
the middle setting is available exactly where it might help, and absent where it
would not.

### Two samples do not rescue PowerVR

Measured by adding a two-sample tessellated route to the bench, running it, and
taking the route back out; the rows below are the tessellated rounded rectangle
at each count, on Vulkan. PowerVR with the desktop stopped and all four
governors pinned, 43.5 C before and 49.3 C after, three runs. Adreno with the
eight CPU governors and the `kgsl-3d0` devfreq pinned to `performance`, three
runs, restored to `schedutil` and `msm-adreno-tz` after. V3D's pair is the
committed baseline, and it has no two-sample row because the device does not
offer one.

| device | 1 | 2 | 4 | 2 over 1 | 4 over 1 |
|---|---|---|---|---|---|
| V3D 7.1.7.0 | 3.688 ms | — | 4.525 ms | — | **1.23x** |
| Adreno 640 | 6.92 | 7.49 | 8.24 | **1.08x** | **1.19x** |
| PowerVR BXE-4-32 | 10.25 | 18.12 | 26.93 | **1.77x** | **2.63x** |

**PowerVR pays per sample.** One to two costs 7.87 ms and two to four costs
8.81 ms -- two nearly equal steps, which is what a part resolving somewhere other
than tile memory looks like. Adreno and V3D both spend under a quarter to go from
one sample to four, and the Adreno's two-sample row buys almost nothing because
there is almost nothing to buy.

So the middle setting is not the answer it looked like. Dropping four to two on
PowerVR recovers 8.81 ms of the 16.68 ms that antialiasing costs there, a little
over half, and leaves the row still 1.77x its unantialiased self. **Sample count
is not the lever on that part; the antialiasing strategy is.** Which also means
the device-property framing this section began with resolves to something smaller
than it promised: two of the three parts do not care what the count is, and the
third is not fixed by changing it.

Worth stating for the vertical this renderer aims at: the automotive part is one
of the two that do not care. Four samples cost it nineteen per cent.

The Adreno's `1.1.128` is worth noticing while the table is here: the automotive
part is the one sitting on the Vulkan 1.1 floor this renderer targets, where the
other two are well past it. The floor is load-bearing rather than theoretical.

### The number that outranks the routes

A mixed frame of 1080p content costs **63.9 ms** here: sixteen frames a second,
nearly four times a sixty-hertz budget, where the Pi 5 does the same frame in
13.9. Tuning the fill route on the hundred-and-sixty-rectangle scene moves
sixteen milliseconds in a synthetic frame; this is the realistic one, it is
reported as a single number over twelve draws, and nothing attributes it.

That is the case for per-route rows in the bench rather than for per-device
policy in the renderer. A blur, a shadow, a tabulated gradient and a layer are
all in that frame and none of them has a row of its own, so on the board where
the frame is furthest over budget there is no way to say what it is spending on.

Two smaller findings from the same runs. These cores are about ten times slower
per core than the Pi 5's A76 -- the field's recording row is 0.87 ms here against
0.099 -- and the stroker is the most expensive recording row in the file at 6.33
ms, eight times the tessellated fill's, which on a slow core is a cost in its own
right rather than a detail of the comparison. And this device reports no
advanced-blend support, so all fifteen of those modes refuse here.

### A cap set from the desktop was wrong by four points, measured 2026-10-01 at 0cebdf4

`emblema-geometry`'s ear-clipping fast path is bounded by what it costs to *prove* a
contour simple, and that bound is a property of the machine rather than of the
algorithm. The cap went in at twenty-four, from a sweep taken here on x86-64 where the
two routes cross at thirty. The Pi 5 says they cross at twenty.

`cargo run --release -p emblema-geometry --example ear-crossover`, cross-built with the
recipe at the top of this file and run from `/tmp`, governor `performance`, 57 to 59 C,
`throttled=0x0`, 2.4 GHz throughout, nothing else on the board. Three runs, which agreed
to within two hundredths:

| points | x86-64 | Pi 5, A76 |
|---|---|---|
| 8 | 1.59x | 1.57x |
| 12 | 1.53x | 1.25x |
| 16 | 1.39x | 1.19x |
| 20 | 1.25x | 1.00x |
| 24 | 1.15x | **0.93x** |
| 32 | 0.94x | 0.76x |

So the shipped cap of twenty-four was serving twenty- and twenty-four-point contours on
the reference board at a loss, and the cap is now sixteen -- under the nearer crossover
rather than under the one machine that was measured first.

The A76 is the narrower machine here, which is the part worth carrying forward: it wins
less at every size and runs out sooner. Seeing the crossover at all needs
`MAX_EAR_POINTS` raised first, since a contour past the cap takes lyon in both columns
and the ratio reads 1.00 -- which is what the rows above twenty-four read on the shipped
build, and is how that build was confirmed to be declining them.

**The general lesson, since this is the second cap this route has had wrong.** A margin
guessed from one machine is not a margin. The first cap was five hundred and twelve,
which let `earcutr` hang; the second was twenty-four, which the board measured at a
loss. Both were set without the board.

### Multisampled depth is what V3D cannot afford, measured 2026-10-02 at 5b85aaa

`non-parity.md` 21 wanted a depth buffer to reorder opaque draws, and said the
attachment was "already allocated and already paid for on every target that clips". The
frame the prize was measured on clips nothing -- `stacked interface` records twelve draws,
none stencilled and none scissored -- so it would pay for the attachment from scratch.
Measured before building anything, with two binaries differing only in whether the pass
carries a depth-stencil attachment and no reordering in either:

| row | samples | without | with | |
|---|---|---|---|---|
| distance field | 1 | 8.212 ms | 8.217 | +0.1% |
| tessellated | 1 | 3.696 | 3.702 | +0.2% |
| tessellated | 4 | 4.530 | **18.51** | **+309%** |
| stacked, wash | 4 | 10.42 | 24.59 | +136% |
| stacked interface | 4 | 16.07 | 30.20 | +88% |

Three runs a side, interleaved, 58.2 to 63.7 C, `throttled=0x0`, 2400000 throughout,
load average 0.00. The clean numbers reproduce the baseline to a hundredth.

**At one sample the attachment is free and at four it costs four times the pass.** That
is the whole finding, and it is not what the entry assumed. x86-64 puts the same cost at
9.4 per cent on `stacked interface` -- 1.790 against 1.958, three runs a side -- so this
is a property of the tiler rather than of depth testing, and a desktop measurement would
have waved it through.

Not established here: *why*. A 1920x1080 four-sample D24S8 alongside four-sample color is
more than this tile memory holds, and either smaller tiles or a spill would explain the
factor. Which one it is wants a counter this project does not read, and the number above
does not depend on knowing.

**It leaves entry 21 in a bind that this repository created.** A draw is a safe occluder
when the rasterizer decides its coverage, and asking the rasterizer for coverage is what
raises the pass to four samples. Before the rectangle route flip the stacked frame was one
sample and had no occluders; after it the frame has eleven and is four samples. The
property that makes reordering possible is the property that makes its attachment
unaffordable, on this device.

So reordering by depth is not the way here, and the entry records the alternative it
already named: overlap analysis on the CPU, which needs no attachment and is indifferent
to the sample count.

### Culling hidden pixels by scissor, measured 2026-10-02 at 452b783

The route `non-parity.md` 21 was left with after the depth attachment was ruled out above.
`Batch::cull_occluded` confines each draw to the pixels no later opaque draw replaces --
order preserved, no attachment, indifferent to the sample count.

Three runs a side, interleaved, 57.1 to 63.1 C, `throttled=0x0`, 2400000 throughout, load
average 0.08, nothing else on the board:

| row | device | before | after | |
|---|---|---|---|---|
| stacked, plus panels | Vulkan | 13.686 ms | **4.478** | −67% |
| stacked interface | Vulkan | 16.074 | **5.198** | **−68%** |
| stacked, plus panels | GLES | 14.977 | **5.195** | −65% |
| stacked interface | GLES | 17.304 | **6.134** | **−65%** |
| full frame, mixed content | Vulkan | 13.924 | 13.923 | -- |
| stacked, wash | Vulkan | 10.423 | 10.423 | -- |

Sixty-two frames a second to a hundred and ninety-three. `full frame` is the control --
its cards are rounded, so nothing in it occludes -- and `stacked, wash` is a single draw
with nothing to cull against. Both hold still to a hundredth, which is what says the change
moved only what it was meant to.

**It beats what the depth route was estimated to save.** `non-parity.md` 21 put reordering
at 9.81 ms, from culling the wash alone. This takes 10.88, because the panel under the rows
is hidden too and a scissor does not care how many layers deep the covering goes.

**The draw count was the worry and the board says it is not one.** (For the wash's own
pieces. The rest of that count was draws cut around occluders nowhere near them, which
did cost, and went with #525: the frame is 40 draws now.) Twelve draws become a
hundred and thirty-one, and a tiler charges binning per draw that an immediate-mode renderer
does not -- so the expectation going in was that `MAX_PIECES` would want lowering here. The
opposite: at a cap of sixteen the frame keeps 68 draws and reads **6.975 ms**, against 5.198
at thirty-two. Fewer draws is slower, by a third of the remaining frame. The cap stays at
thirty-two, now set from this board rather than from a desktop -- which is the lesson the
ear-clipping cap taught twice.

What it costs is processor time, and the ratio is not close: the recording row goes from
0.016 ms to 0.036, so twenty microseconds buy nearly eleven milliseconds of fill.

x86-64 agrees on direction and understates the size, which is the usual way round for a fill
change: `stacked interface` 1.790 to 0.838 on Vulkan and 2.100 to 1.078 on GLES, about half
rather than two thirds.

The pictures are identical, which is checked rather than argued:
`culling_hidden_pixels_changes_no_pixel` renders six scenes with the pass and without it and
compares every byte. One of them puts an opaque bar half a pixel off the grid, because
rounding an occluder outward instead of inward passes every other scene and leaves one row
of seam.

### Culling on two more architectures, measured 2026-10-02 at 7155090

The Pi 5 numbers above are V3D. Two other boards, same two binaries, to see whether the
result is a property of that tiler or of the idea.

**SA8155P, Adreno 640, Vulkan 1.1.128.** Three runs a side over `adb`:

| row | before | after | |
|---|---|---|---|
| stacked, plus panels | 22.43 ms | **9.62** | −57% |
| stacked interface | 27.23 | **11.03** | −60% |
| full frame, mixed content | 24.52 | 24.57 | -- |
| stacked, wash | 15.21 | 15.17 | -- |

Three tile architectures now agree on direction and roughly on size: 68 per cent on V3D,
60 on Adreno. The controls hold on both. This board is not quiet -- it runs its own
services and the ninety-ninth percentiles are wide -- but the medians repeat to under a
per cent across runs, which is enough for a two-thirds effect.

**i.MX8MP, Vivante GC7000UL: the device half does not run on a stock driver stack, and that
is not this change's doing.** It *does* run behind an inlining layer; the section below has
that, and it is the correction to the sentence this used to open with, which was "does not
run at all". `cargo xtask bench` segfaults in the Vulkan section -- exit 139, `sig=11`
in the kernel audit log -- and the binary built from the commit *before* occlusion culling
segfaults in the same place. So it is a standing fault on that device rather than something
to attribute here.

`xtask report` succeeds, so the device opens and its capabilities read back: Vulkan 1.3.0,
max texture 8192, sample counts 1 and 4. Vulkan is the only path this renderer can take there,
so there is no second one to compare against -- but **not because the board has no GLES**, which
is what this said first. It has `libGLESv2` and that advertises
`GL_KHR_blend_equation_advanced`; what it has not got is `EGL_MESA_platform_surfaceless`, the
one way `DisplayTarget` knows how to ask. The GLES section below has the reading.

### The in-source workaround does not work here, measured 2026-10-07

One candidate rule for this crash is narrow enough to dodge in the shader
source: that it needs an `OpCompositeConstruct` taking an
`OpFunctionParameter` result as an operand, in a non-entry-point function. If
that were the whole rule, making the operand any other instruction's result
would avoid it, and no driver-side workaround would be needed at all. **It was
tried. The crash does not move.**

Our SPIR-V did carry the pattern, twice, both in `solid.wgsl`:
`gradient_color` building `vec2<f32>(t, 0.5)` from its `t` parameter, and
`rounded_rect_distance` splatting its `radius`. Routing both through a `var`
makes the operand an `OpLoad` and takes the module to **zero** instances, which
a scan of the built SPIR-V confirms on the aarch64 artifact actually shipped.

The board then crashes exactly as before: `exit=139`, `sig=11` in the audit
log, on the first test that creates a pipeline, and `gdb` gives the same frame
it always gave --
`VIR_Shader_CompositeConstruct` in `libVSC.so`, under `gcSPV_Decode`, under
`vkCreateGraphicsPipelines`. Not a different crash; the same one.

**So the trigger is broader than that pattern, or there is a second one.**
`SOLID_SPV` holds **51 `OpCompositeConstruct` in 18 non-entry functions**
against 2 in its two entry points, so a rule about *called functions* rather
than about *parameters* would fit everything measured just as well.

### The whole Vulkan backend runs there behind an inlining layer, 2026-10-07

An implicit Vulkan layer that runs SPIRV-Tools' exhaustive inlining pass over
every shader module before the driver sees it is available for this board. With
it loaded, **the Vulkan backend works**:

| binary | with the layer | with `VIV_SPV_INLINE_DISABLE=1` |
|---|---|---|
| `draw` | 10 passed | `exit=139` |
| `batch` | 8 passed | -- |
| `pixels` | 8 passed | -- |
| `blend` | 10 passed | -- |

Thirty-six tests on a device this document called unable to create a pipeline.
Six modules get rewritten per run. The layer is a prebuilt binary that this
repository does not ship or track, so nothing here depends on it and the A/B
above is how a claim about it gets made: loaded (the loader's own
`Insert instance layer` line), doing work (an `inlined module` line per
module), and still crashing when disabled.

### The second trigger, named: an extract from a value parameter

Found by bisection rather than by another guess, since guessing had produced
two wrong shapes already. Stubbing each of `solid.wgsl`'s thirty-nine callable
functions to a constant return and halving put it in `shade` alone; cutting
`shade`'s body at function-body depth put it between its lines 126 and 154 --
the `switch` on the material kind. The line is

```wgsl
case 7: { return rounded_rect_coverage(select(in.clip, vec3<f32>(in.uv, 1.0), ...)); }
```

`in` is `shade`'s value parameter, `in.uv` an extract from it, and
`vec3<f32>(in.uv, 1.0)` a composite construct taking that extract. A probe
variant of exactly that shape crashes; so **the rule is an
`OpCompositeConstruct`, in a non-entry-point function, one of whose operands is
a value parameter *or a component extracted from one*.**

| shape | Vivante |
|---|---|
| construct in an entry point | 0 |
| construct in a called function, operand a loaded global | 0 |
| operand a load *through a pointer* parameter | 0 |
| operand another call's result | 0 |
| **operand extracted from a value parameter** | **139** |
| **operand the value parameter itself** | **139** |

The extract is what makes it reach a renderer, and it is why every earlier
attempt missed: `solid.wgsl` holds **seven** of these, in `gradient_color`,
`gradient_space`, `rounded_rect_distance`, `blend_tint` (two), `dithered` and
`shade` -- and the two in the direct form were the only ones a scan for
"operand is a parameter" could see. Removing those two changed nothing because
five remained. The other four modules have none, which is why only `solid.wgsl`
crashes.

Bisection cost eight board runs and the board answers in seconds. The two
guesses before it cost more than that and were both wrong, which is the whole
argument for having gone to it earlier.

### The in-source fix, done: the pipeline compiler stops crashing

Each of the seven operands now goes through a `var`, which makes it a load --
`called-extract-var` in the probe is that shape and passes. Six of the edits
are a local `var`; the seventh needed a function, `rounded_rect_space`, because
`shade`'s `case 7` arm is an expression with nowhere to put one.

**Measured on the i.MX8MP with `VIV_SPV_INLINE_DISABLE=1`, so no layer is in
play:**

| binary | before | after |
|---|---|---|
| `draw` | `exit=139` | 9 passed |
| `batch` | `exit=139` | 8 passed |
| `pixels` | `exit=139` | 8 passed |
| `blend` | `exit=139` | 10 passed |

Thirty-five tests, on a stock driver stack, where the first pipeline used to
segfault. **That is a claim about pipeline creation and not about the board**,
and the section below is why the distinction matters: `cargo xtask bench`
reaches a *second* defect that this does not touch.

**It changes no pixels.** The gate's seventy-four corpus scenes still match
their stored images, and every cross-backend and cross-device comparison is
unchanged -- which is the thing to check, since seven edits to a shader for a
driver's sake is exactly where a quiet rendering change would hide.

Checked on a fourth driver family rather than assumed: on a Raspberry Pi 5,
`cross_backend` passes eight of eight and `catalog` thirty-three of
thirty-three, which compares the plates across V3D's Vulkan and its GLES. So
the four the bench can reach all agree -- RADV and radeonsi through the gate,
lavapipe and llvmpipe beside them, Vivante through its own suites, and V3D
here.

**What it costs, measured on a Pi 5, 2026-10-07.** `solid.wgsl`'s SPIR-V goes
from 9,974 words to 10,234, two and a half per cent, and the GLSL gains the
same stores and loads. Three bench runs a side, alternating, governor pinned
to `performance` at 2.4 GHz throughout, 56 to 66 degrees, `get_throttled`
clean.

**Vulkan does not pay.** No V3D Vulkan row moves more than two tenths of a per
cent, every cluster overlaps, and the two largest moves point in opposite
directions -- `concave, 12 points` +0.60 and `concave, 72 points` -0.49, which
is what noise looks like. The recording rows are flat to three decimals, as
they must be: nothing there touches a shader.

**GLES pays a little, and it is real.** All fourteen V3D GLES rows moved *up*
and eight have clusters that do not overlap, which no amount of noise does in
one direction. The frame rows cost between five and seven hundredths of a per
cent; the dear ones are `concave, 72 points` at +1.00, `stroked path` at +0.48
and `concave, 12 points` at +0.35.

So the GLES compiler does not fully eliminate the stores and loads and the
SPIR-V path does. A per cent on the heaviest tessellation row, nothing
measurable on a frame, in exchange for a part that could not create a pipeline
at all. `shader-cost-is-a-step-function` is why this was measured rather than
assumed, and the asymmetry between the backends is the half it predicts.

`tests/bench-baselines` is not updated here. It was recorded several commits
back and what to do about that is its own decision, which
`baseline-line-names-a-quiet-commit` is about.

`the_shader_builds_no_vector_from_a_parameter` in `emblema-shaders` is what
keeps the seven from being tidied away by someone who does not know why they
are there. It reads the built SPIR-V rather than the WGSL, covers every module
through a table `build.rs` emits, and names the file and the count when it
fails.

**What that says about the second trigger.** Inlining removes every call, and
it fixes this. So whatever reaches emblema is call-related, like the
documented pattern and unlike it: taking `solid.wgsl` to zero direct
value-parameter operands changed nothing, and removing the calls entirely
fixes everything. The shape is narrower than "any call" and wider than "a
value parameter in a composite construct", and bisecting `solid.wgsl` is still
what would name it.


### The first bench rows from that board, and a second defect under them

`cargo xtask bench` had never produced a row there. It does now, which is the
pipeline fix working, and then it segfaults -- so "Vulkan runs on a stock
stack" is true of the four test binaries and not of the renderer at large.

Eight of fourteen Vulkan rows, 1920x1080, governor pinned to `performance`,
clock already at its 1.6 GHz maximum:

```
vulkan:0 VeriSilicon
  distance field, 1 sample 355.6 ms      stroked path, 1 sample    13.2 ms
  tessellated, 4 samples    74.9 ms      frame, gradient ground   324.0 ms
  tessellated, 1 sample     61.3 ms      frame, plus cards        352.9 ms
  stroked field, 1 sample  389.7 ms      frame, plus shadows      379.2 ms
```

A GC7000UL at three frames a second on content a Pi 5 runs in under a
millisecond. The rows repeat to a tenth across runs, so they are measurements
rather than noise, and they are the first numbers anyone has from this part.

**Then it dies, and not of the decoder.** The crash is in
`libvulkan_VSI.so.1` under `emblema_hal_vulkan::render::record_draw` -- command
recording, not pipeline creation, and nothing from `libVSC.so` or
`libSPIRV_viv.so` in the backtrace. The inlining layer does not change it. So
it is a second defect, unrelated to the composite construct, and the shader fix
neither caused nor cures it.

### What the second defect is: sampling a texture, 2026-10-07

Localized by running every suite the crate has, one process each, rather than
by reading the bench. Ten pass -- `batch`, `blend`, `device`, `draw`, `msaa`,
`paint`, `pixels`, `stencil`, `validation`, `assume_layout` -- and two
segfault: **`sampling` and `runtime_effect`**.

Inside `sampling`, three of four tests crash and the fourth is
`a_batch_that_samples_nothing_still_binds_a_valid_descriptor`, which passes.
So the trigger is stated by the suite's own names:

```
a_batch_that_samples_nothing_still_binds_a_valid_descriptor   exit=0
sampling_a_rendered_target_is_valid                           exit=139
sampling_an_uploaded_texture_is_valid                         exit=139
sampling_several_textures_in_one_batch_is_valid               exit=139
```

**A draw that samples a texture segfaults in `vkCmdDrawIndexed`.** The
Khronos validation layer is loaded through all of this and says nothing, which
is why `sampling_an_uploaded_texture_is_valid` -- upload a texture, draw
sampling it -- is the whole reproduction. One draw.

That explains everything above it. A layer composites by sampling its target,
a blur samples twice, a backdrop samples what is behind, an image samples an
image: those are the nineteen catalog plates that crash and the one bench
stage that does. `an_empty_layer_composites_nothing_at_all` crashes for the
same reason an image does.

**The pipeline-creation rule is confirmed in the vendor reproducer**, which
is a stronger place for it than ours. `probe-the-composite-rule --dump <dir>`
writes each variant out as a `.spv`, and all nine run in that reproducer
unchanged: only the two that take a value parameter or an extract of one
crash, and the vendor's own pair behaves as it documents. Its entry point is
`cs_main` for exactly this reason.

A trap worth naming, because it produced a completely wrong reading first
time: **a module whose entry point the pipeline cannot find segfaults on this
driver**, in a way indistinguishable from the bug. Every one of the nine
"crashed" until the name matched what the reproducer passes in `pName`. The
control that caught it was a module with no called function at all, which
cannot be the shape and crashed anyway.

### The sampling crash is narrower than "a draw that samples", 2026-10-08

`probe-the-sampling-crash` is the bare-API attempt, and it **does not
reproduce**. Five variants, each a step up from the last, all of them passing
on the board in the same session in which the renderer's own
`sampling_an_uploaded_texture_is_valid` exits 139:

| variant | what it adds | Vivante | RADV |
|---|---|---|---|
| `dispatch-plain` | a compute dispatch, storage buffer only | 0 | 0 |
| `dispatch-sampled-unused` | a sampled image bound, never read | 0 | 0 |
| `dispatch-sampled` | the shader samples it | 0 | 0 |
| `draw-plain` | a graphics `vkCmdDrawIndexed`, no descriptors | 0 | 0 |
| `draw-sampled-unused` | a sampled image bound, never read | 0 | 0 |
| `draw-sampled` | the fragment shader samples it | 0 | 0 |
| `draw-sparse-set` | four image bindings declared, one written | 0 | 0 |
| `draw-full-set` | the same four, all written | 0 | 0 |

So three guesses are eliminated. It is not sampling as such, in compute or in
graphics. It is not an indexed draw. And it is **not** the renderer's sparse
descriptor set -- the layout declares four sampled-image bindings whatever the
shader uses, the path that binds a real texture writes only the ones the
caller supplied, and a probe that copies that exactly still passes. That was
the best hypothesis and it is wrong.

What the renderer still has that this does not: push constants, the paint
storage buffer, a fifteen-hundred-line shader rather than a twenty-line one,
and a pipeline built from `solid.wgsl`'s own state.

### The shader was bisected too, and it is an interaction

Same method as the composite rule: stub each of the thirty-nine callable
functions to a constant return, halve, then cut `shade`'s body at
function-body depth. The oracle is
`sampling_an_uploaded_texture_is_valid` on the board, 139 against 0.

It lands on `shade` alone again, and inside `shade`:

| `shade` cut to | result |
|---|---|
| 10 lines, the solid arm | 0 |
| 125 lines, through the gradient chain | 0 |
| 154 lines, through the material switch | 0 |
| 172 lines, adding the glyph arm | **139** |

The glyph arm is the only place `shade` samples directly:

```wgsl
let coverage = textureSampleLevel(image_texture, image_sampler, in.uv, 0.0).r;
```

-- a sample whose coordinate is extracted from `shade`'s own value parameter,
which rhymes with the composite rule next door. **It is not that on its own.**
`draw-sampled-param-coord` in the probe is exactly that shape, a callee taking
a struct and sampling at a component of it, and it passes. So does
`draw-sampled-in-callee`.

**That it is an interaction was the wrong conclusion, and carving says so.**
Truncation can only ever ask "the first N lines", so it never tried the glyph
arm *without* the gradient chain and the switch. A tool that keeps named
ranges does, and the answer is that the arm needs neither:

| `shade` kept as | result |
|---|---|
| preamble + gradient chain + switch + glyph arm | 139 |
| **preamble + glyph arm, twenty-eight lines** | **139** |

So the minimal `shade` is small and exact:

```wgsl
fn shade(in: VertexOutput) -> vec4<f32> {
    var color: vec4<f32> = paint.stops[0];
    let kind = paint.params.y;
    if (kind < 0.5) { return vec4<f32>(color.rgb * color.a, color.a); }
    if (kind > 4.5 && kind < 5.5) {
        let coverage = textureSampleLevel(image_texture, image_sampler, in.uv, 0.0).r;
        let tint = paint.stops[0];
        let alpha = tint.a * coverage;
        return vec4<f32>(tint.rgb * alpha, alpha);
    }
    return vec4<f32>(color.rgb * color.a, color.a);
}
```

**The branch was the next guess and it is also wrong.**
`draw-sampled-in-branch` puts the sample inside a conditional on a value the
caller passed, which is the one thing that arm had and every earlier variant
lacked. It passes.

**Where that leaves it.** Twenty-eight lines is the floor for `shade`'s *body*,
and the module around it is still the renderer's whole module: the `paint`
block, the four-image descriptor layout, `VertexOutput`, a real `vs_main`. The
probe has none of those and does not crash. So the remaining ingredient is in
the module's own declarations or the pipeline built around them rather than in
`shade`'s statements, and the next carve is of those -- not of more lines.

**The wording this corrects** is from the census: "a draw that samples a
texture segfaults". That is an accurate description of *which renderer tests*
crash and it is not a sufficient condition, which the table above settles.

**A warning this board keeps earning.** Invalid usage does not produce a
validation message here, it produces a crash that looks exactly like a find.
Twice in one afternoon: a module whose entry point the pipeline could not
locate, and a descriptor layout whose binding numbers had drifted out of step
with the shader. The first read as "every SPIR-V shape crashes", the second as
"binding any image crashes", and both were mine. The control that catches it
is the variant that cannot exhibit the effect -- when that crashes too, the
harness is broken and nothing it says counts.

**Still owed before the driver is named** for the *sampling* crash, by this
document's own rule: a reproduction that actually reproduces. A silent validation layer and a one-draw case are
strong and are not that. The section below pays it a different way.

### The sampling crash is a bounds check the driver does not do, 2026-10-08

Named from inside the driver with gdb rather than by elimination. The fault is
one instruction, and the six instructions above it say what it is:

```
ldr  w1, [x26, #12056]      ; count
mov  x6, #0x48              ; 72 bytes an entry
mov  w0, w1
add  w1, w1, #1             ; count + 1
str  w1, [x26, #12056]      ; written back unconditionally
mul  x0, x0, x6
add  x1, x26, x0
str  w4, [x1, #2840]        ; entries[count], and this is the faulting store
```

A table of 72-byte entries at `+2840`, its count at `+12056`, and no compare
between the two. `(12056 - 2840) / 72` is **128 exactly**, so the entry at
index 128 begins precisely on the count field. Watching the count across the
boundary shows the whole failure in three lines:

```
append 130: count field = 127 (0x7f)       entry would land at +11984
append 131: count field = 128 (0x80)       entry would land at +12056
append 132: count field = 538976288        entry would land at +38806295576
```

Append 131 writes its record over the count. The record's first word is
`0x20202020` -- uninitialized stack, copied in from `[sp]` -- so the count
reads back as 538976288, and append 132 multiplies that by 72 and segfaults.
The overflow is the defect; the segfault is two appends later and in a
different place, which is why every backtrace points at `vkCmdDrawIndexed`
and none of them at the cause.

**What crosses 128.** The count is observable, so this is measured rather
than reasoned:

| draw | appends |
|---|---|
| renderer, solid fill | 1 |
| renderer, anything that samples | **132** |
| `probe-the-sampling-crash`, every variant | 0 |

One `textureSampleLevel` takes the renderer from one record to 132 against a
table that holds 128. Four records of headroom, and the renderer needs four
more than it has.

**132 is a constant.** It does not move for any of these, each varied on its
own with the count read off the board:

| varied | from | to | appends |
|---|---|---|---|
| functions in the module | 42 | 3 | 132 |
| `Paint`, in `vec4`s | 16 | 5 | 132 |
| bound uniform range, bytes | 256 | 80 | 132 |
| draws in the batch | 1 | 2 | 132 |
| sampler filter | linear | nearest | 132 |
| tile mode | clamp | repeat | 132 |
| target side | 16 | 64 | 132 |
| advanced blend | enabled | withheld | 132 |

So it is neither per-draw nor per-anything the shader or the sampler says. It
is emitted once, and a draw that samples emits 131 of them.

**The probe appends nothing, and that is the open question.** Four more
variants were built to close the gap, each valid under the layer on RADV and
each passing on the board: `draw-two-sets` (the paint uniform in set one, as
`solid.wgsl` declares it), `draw-dynamic-offset` (that set bound as
`UNIFORM_BUFFER_DYNAMIC` at `firstSet` one with an offset, which is the line
immediately above the faulting draw), `draw-vertex-attributes` (three
attributes out of a real vertex buffer) and `draw-many-functions` (forty
functions nobody calls). Enabling the six device extensions the renderer asks
for and this does not changes nothing either.

The renderer enters the append path for a *solid* draw, where the probe does
not enter it at all, so what opens it is not the sample. Two bit tests gate
it -- `[x24+8408]`, then bit 16 of `+496` and bit 15 of `+504` -- and both
have to be clear. Breakpoints on the five driver return addresses put the
divergence inside one function: the probe reaches the same call site at
`+0x27fe4` and never reaches `+0x26224` one frame in. That is the next thing
to find, and it is now a bounded search rather than a guess.

**This corrects the section above it.** "Twenty-eight lines is the floor for
`shade`'s body, and the module around it is still the renderer's whole
module" was half right and the inference drawn from it was wrong. naga keeps
a function that nothing calls, so stubbing the other thirty-nine left them in
the module: the carved module measured **2,495 words and 42 functions**, not
the small thing the line implies. Deleting them instead gets to 3 functions,
1,029 words, 116 lines of WGSL and a five-`vec4` `Paint` -- which is the
probe's shader, near enough -- and it still exits 139. So "the remaining
ingredient is in the module's own declarations" is eliminated as well. It is
not in the shader at all.

**Naming the driver** is what this document said was still owed, and the rule
it set was a reproduction that reproduces. There still is not one. What there
is instead is the faulting instruction, the table's capacity computed from
its own layout, and the count stepping over the edge -- direct evidence of
where the defect lives, which is what the rule was asking for and a bare-API
repro was only ever a means to.

**A trap that produced a confident wrong reading, twice over.** Absolute
addresses do not survive a change of process. `break *0xfffff7917b20` resolved
in the renderer and came back `<PENDING>` in the probe, because the driver
loads at `0xfffff7900000` in one and `0xfffff7b10000` in the other; a pending
breakpoint is never hit, and a hit count of zero reads exactly like "this code
is never reached". That is what "the probe never enters the path" rested on
before the bases were compared. It happens to be true, but nothing had shown
it. A breakpoint listing that says `PENDING` is to be read as a broken
measurement rather than as a result. Resolving the base at run time is four
lines of gdb's Python, and every count in this section was taken with it:

```python
gdb.execute("break ash::device::Device::create_image")
gdb.execute("run")
gdb.execute("delete")
base = next(int(l.split()[0], 16)
            for l in gdb.execute("info proc mappings", to_string=True).splitlines()
            if "libvulkan_VSI" in l)
bp = gdb.Breakpoint("*%#x" % (base + 0x17B20))
bp.silent, bp.ignore_count = True, 10**7
gdb.execute("continue")
print("appends:", bp.hit_count)
```

The breakpoint on `create_image` is only there to stop somewhere after the
driver is loaded, since it is opened with `dlopen` and no address in it
resolves before that.

### What opened the path: a sentinel used as a loop bound, 2026-10-08

One line, and it was never in the shader.

The loop that appends is a nested pair of ranges read out of a structure:

```
ldp  w0, w4, [x19, #4]      ; outer base, outer count
add  w2, w0, w4             ; outer end
cmp  w0, w2
b.cs ...                    ; nothing to do
...
bl   VSI+0x177e0            ; the appender
add  w23, w23, #0x1
```

Read at the breakpoint, the counts are sane for the two buffer-to-image
copies and not for the draw:

```
visit 1 (vkCmdCopyBufferToImage): outer count = 1
visit 2 (vkCmdCopyBufferToImage): outer count = 1
visit 3 (cmd_draw_indexed):         outer count = 4294967295
```

`4294967295` is `0xFFFFFFFF`, which is `VK_REMAINING_MIP_LEVELS`, which the
sampled image view asked for:

```rust
// crates/emblema-hal-vulkan/src/sampling.rs
.level_count(vk::REMAINING_MIP_LEVELS)
```

The spec permits the sentinel there and defines it as every remaining level.
This driver does not resolve it -- it uses it as a literal upper bound, and
the loop appends a record per level for four billion levels into a table that
holds 128. It gets 130 records in before entry 128 lands on the count field,
and dies two appends later.

**So the shape of the whole investigation was wrong, and the measurement that
should have given it away is the one I read as reassuring.** "132 is a
constant, unmoved by eight things" is not a fixed cost per sampling draw. It
is how far a runaway loop gets before it overwrites its own bound and
segfaults, which is of course the same number every time. Invariance under
everything is what a self-terminating runaway looks like, and I read it as a
budget being exceeded by four.

**The sentinel alone is not sufficient, which this section got wrong.** Said
above: "a sampled image view created with `VK_REMAINING_MIP_LEVELS` ... this
driver uses it as a literal upper bound". True of the renderer and not true on
its own. Writing the bare-API reproducer for the vendor is what found the rest
of it: a minimal program asking for the sentinel on a sampled view **does not
crash**. The probe does not either, with the sentinel on the sampled image's
view and nothing else.

The second factor is the image's usage. One run per cell, in C, with no
project code in it:

| `levelCount` | the sampled image's usage | result |
|---|---|---|
| `1` | any of the four below | completes |
| `REMAINING` | `SAMPLED` | completes |
| `REMAINING` | `SAMPLED \| TRANSFER_SRC \| TRANSFER_DST` | completes |
| **`REMAINING`** | **`SAMPLED \| COLOR_ATTACHMENT`** | **SIGSEGV** |

`COLOR_ATTACHMENT` is the bit that matters, on an image that is then sampled
rather than rendered into -- and the renderer's textures are
`TextureDescriptor::offscreen`, whose usage carries it. That is why the
renderer hit this and a probe asking only for `SAMPLED` never did, through nine
variants.

**And the sentinel is not resolved, which `mip_levels` being 1 proves.** The
texture has one level, so `.level_count(1)` and `.level_count(REMAINING_MIP_LEVELS)`
denote the same single level. One crashes and one does not, so the driver is
carrying `0xFFFFFFFF` rather than the count it stands for -- which is what the
loop header reads.

**The fix is to say the number.**

```rust
.level_count(texture.mip_levels)
```

Identical meaning, and the sentinel never reaches the driver:

| | before | after |
|---|---|---|
| appends in `sampling_an_uploaded_texture_is_valid` | 132, then SIGSEGV | **2** |
| `sampling` | 1 of 4, three segfaults | **4 of 4** |
| Vulkan suites that segfault | 2 of 14 | **0 of 14** |

The two remaining appends are the copies, which were never the problem.

**Two corrections to the section above.**

- "The renderer enters the append path for a solid draw where the probe never
  enters it, so what opens it is not the sample." The solid draw's single
  append is not from a draw at all -- its backtrace is
  `vkCmdCopyBufferToImage` under the texture upload. A solid draw appends
  nothing. The table is simply shared between staged uploads and draws, and
  reading one append as "the renderer enters it for a solid draw" put the
  divergence in the wrong place.
- The probe appends nothing because it builds its view with an explicit level
  count, like everything else written by hand. That is why nine variants
  could not reproduce it: explicit LOD, a sample on an extracted parameter, a
  sample in a branch, a second descriptor set, a dynamic offset, real vertex
  attributes, forty uncalled functions, module scale and the device extension
  set are all things about the shader or the draw, and the difference was one
  field of a `VkImageViewCreateInfo`. A probe grown toward the renderer can
  only find what the person growing it thinks to add.

**Where the sentinel stays.** `transition` is handed a `vk::Image` and not a
texture, so it has no count to say instead, and threading one through its
eight callers would be chasing a hazard the measurement does not show: a
barrier's `REMAINING_MIP_LEVELS` read back as `1` on this device and a view's
as `0xFFFFFFFF`. The two sites that can say the number now do, and that one is
annotated.

**Two failures this uncovered**, both previously behind the segfault and
neither caused by the fix:

- `runtime_effect`, 4 of 7: every one of them `[0, 0, 255, 255]` against an
  expected `[255, 0, 0, 255]`. Read as red and blue swapped, which a later
  section shows it is not -- one failing assertion cannot distinguish a
  channel swap from the three other things that produce that pixel.
- `device`, 2 of 15: `capability_flags_are_internally_consistent` and
  `a_restricted_device_reports_flags_that_match_its_extensions` both assert
  `caps.sync.export_sync_file == ctx.has_extension("VK_KHR_external_semaphore_fd")`,
  and this device enables that extension while exporting nothing. The
  equivalence is the one the sync work already disproved; the tests still
  encode it, and only a device where the two disagree can say so. The right
  assertion is the implication, not the equality.

### The effect's varyings arrive as the position builtin, 2026-10-08

**"Red and blue swapped" was wrong**, and it was wrong because a single failing
assertion cannot tell a channel swap from anything else that produces the same
pixel. `[0, 0, 255, 255]` where `[255, 0, 0, 255]` was expected is what a
swapped pair looks like, and also what a mirrored split looks like, and also
what the effect reading one color for the whole quad looks like. It was the
third.

Printing instead of asserting says so in one run. The effect draws a vertical
split at a threshold the caller sets, in two colors the caller gives:

| threshold | RADV | Vivante |
|---|---|---|
| -0.5 | edge at x=8 | **no edge, all of it `stops[1]`** |
| 0.0 | edge at x=16 | no edge, all of it `stops[1]` |
| +0.5 | edge at x=24 | no edge, all of it `stops[1]` |

No edge at any threshold, and `stops[1]` reads back exactly right -- so the
uniform block is fine and the *condition* is false everywhere. The condition is
`in.clip.x / in.clip.z < threshold`.

**What `clip` actually contains.** Returning it as a color:

| | `clip.x` across the row | `clip.y` | `clip.z` |
|---|---|---|---|
| RADV | 0.969 both ends, correct | 0.03 | 1.0 |
| Vivante | 0.5 at x=0, 1.0 from x=1 | 1.0 | **0.0** |

`clip.z` of zero makes the division infinite or NaN, and either is less than
nothing. The values are `gl_FragCoord`: at x=0 it is `(0.5, 16.5, 0.0)`, which
saturates to `[128, 255, 0]`, and at x=31 `(31.5, 16.5, 0.0)` to
`[255, 255, 0]` -- both measured exactly. Asking for `uv.x` and `tint.x`
instead gets `FragCoord.x` as well. **Every varying the effect names arrives as
the position builtin.**

**It is not the interface, and it is not the two-module pipeline.** Four things
were checked and each came back identical or negative:

- the declared interfaces of `SOLID_SPV` and `EFFECT_SPV` are the same variable
  for variable -- `FragCoord` first, then `clip`, `uv`, `tint` at locations 0,
  1 and 2, same types, same names, same decorations, same entry point names;
- an effect pipeline takes its vertex stage from the renderer's module and its
  fragment stage from the caller's, so mixing was the obvious suspect. Taking
  **both** stages from the effect's own module changes nothing;
- the renderer's own `clip` arrives perfectly on that device. A linear gradient
  is pixel-identical to RADV, `[249, 0, 2]` through `[6, 2, 253]` across the
  row. Nothing that passes on this board had read `clip` before -- `paint.rs`
  is solid colors throughout -- which is why this looked like an effect problem
  rather than a varying problem;
- a smaller fragment shader does not help, and neither does a bigger one.

**What fixes it is a `var`, and a `let` does not.**

```wgsl
var clip: vec3<f32> = in.clip;      // the varying arrives
let clip = in.clip;                 // it does not
```

Measured both ways on the board: with the `var` the edges land at 8, 16 and 24
exactly as on RADV; with the `let` there is no edge at all. The difference is
that a `let` is another name for the same `OpCompositeExtract` and the `var`
becomes a real `OpVariable` with a store and a load. That is the same shape the
composite-construct defect wanted, which is why `solid.wgsl` already has it and
has had it since that fix went in -- the fixtures never got the same treatment
because nothing had made them fail.

**And that makes it the composite-construct defect again, not a new one.** The
translated output says why, in one line:

```glsl
VertexOutput in_ = VertexOutput(gl_FragCoord, _vs2fs_location0, _vs2fs_location1, _vs2fs_location2);
```

naga rebuilds the entry point's struct parameter from the separate input
variables, and `@builtin(position)` is its **first member**. Reading `in.clip`
is then an extract of member 1 from that composite, `in.uv` member 2 and
`in.tint` member 3. A driver that answers every extract with member 0 hands
back the position builtin for all three -- which is exactly the three
measurements above, each taken before this explanation existed. The `var`
works because a store and a load are not an extract.

So this is the defect already filed from `solid.wgsl`, reached through the
entry point's own parameter rather than through a called function. The earlier
rule -- a composite construct fed by a value parameter or an extract of one --
was narrower than the defect.

So all four effect fixtures route their varying through a `var`, and
`runtime_effect` goes from 3 of 7 to **7 of 7**. Thirteen of the board's
fourteen Vulkan suites are green, and the fourteenth is the next section.

**Why this is not a renderer fix.** An effect is somebody else's fragment
program. The renderer cannot write a caller's shader, so this is a constraint a
caller has to know: on this device, read a varying through a `var` before using
it. The fixtures demonstrate the shape; they do not fix anything for anybody
else.

### The sync flags were asserted as equalities, 2026-10-08

Two `device.rs` tests asserted
`caps.sync.export_sync_file == ctx.has_extension("VK_KHR_external_semaphore_fd")`,
which is the equivalence the sync work disproved a day earlier -- the extension
says the entry points exist, not that any handle type is exportable. This
device enables it and exports nothing, so it is the only one in the fleet that
could fail the assertion, and it did.

The comment above them already said the right thing: "the extension backing
each flag must actually have been enabled, or the flag is a promise the device
cannot keep." That is an implication. The assertion claimed the converse too.

**Weakening it to the implication loses something real**, which is the trap
here. Every test in `sync.rs` skips on a false flag, so a device query that
regressed to answering false everywhere would make the suite go quiet rather
than red, and the equality was the only thing that would have caught it.

**The first replacement was tautological and the measurement said so.** A test
that a device claiming it cannot export really cannot -- submit, then assert
the fence is not exportable and the export fails -- passes with the query
forced to false, because the renderer does not build an exportable semaphore
when its own flag is false. It asserts that the renderer honors its own flag,
which nothing was in doubt about.

What has force is asking Vulkan again: a second instance, the same physical
device found by its UUID, and the same two-part question the capability asks
of the semaphore and the fence. The flag has to equal the extension **and** the
device's own answer. Forcing `export_sync_file` to false fails it with
`extension true, device true`, which is the regression the equality caught, and
it holds on a device where the two legitimately disagree. `device.rs` is 16 of
16 there.

### The sync failures were ours, and are fixed

Eight of nine in `sync.rs` failed there, every one on the validation layer
rather than on a wrong pixel, and every one reporting
`VUID-VkExportSemaphoreCreateInfo-handleTypes-01124`. Including tests that
never export anything: the deferred submission path builds an exportable
semaphore for every submission.

**The capability was read off the extension list.** `export_sync_file` was
`enabled.contains(VK_KHR_external_semaphore_fd)`, and that extension says the
entry points exist, not that any handle type is exportable. This device offers
it and exports nothing.

Asking the device is the fix, and it takes **both** halves of the question.
`vkGetPhysicalDeviceExternalSemaphoreProperties` reports an `EXPORTABLE`
feature bit *and* a set of compatible handle types, and this driver sets the
bit while listing something other than `SYNC_FD` -- so the first attempt, which
checked only the feature bit, changed nothing. The same pair is now asked of
`vkGetPhysicalDeviceExternalFenceProperties` for the import direction.

| device | before | after |
|---|---|---|
| Vivante GC7000UL | `sync_file export yes, import yes`; **1 of 9** | `export no, import no`; **9 of 9** |
| V3D, Pi 5 | 9 of 9 | 9 of 9 |
| RADV, workstation | 9 of 9 | 9 of 9 |

The capability now says no on that board, which is true, and the suite passes
because nothing asks for what the device cannot do.

### The export failures are the same shape and are *not* fixed here

`export` fails two of six on that board. One is a device fact: it advertises
only linear modifiers, and
`the_device_advertises_layouts_it_can_render_into` asserts a quality bar this
part does not meet. The other is ours in the same way the semaphore was --
`an_exported_image_can_still_be_rendered_into` builds a dma-buf-exportable
image and the device reports only `OPAQUE_FD` as compatible, which cascades
into four validation errors ending in a copy out of an image with no format
features at all.

### What the device answers, measured on five, 2026-10-08

The filter for that was written, reverted once as an over-rejection, and is
now shipped -- because printing what the device actually answers showed the
revert was reasoning from a passing test that had no right to pass.
`probe-the-export-query` asks `vkGetPhysicalDeviceImageFormatProperties2` per
format and modifier, at the usage the allocation uses, and prints the reply:

| device | features | compatible handle types | |
|---|---|---|---|
| RADV | `EXPORTABLE \| IMPORTABLE` | `OPAQUE_FD \| DMA_BUF` | keep |
| V3D, Pi 5 | `EXPORTABLE \| IMPORTABLE` | `OPAQUE_FD \| DMA_BUF` | keep |
| llvmpipe, Mesa 26 | `EXPORTABLE \| IMPORTABLE` | `OPAQUE_FD \| DMA_BUF` | keep |
| llvmpipe, Mesa 19, on the Pi | **`IMPORTABLE`** | `DMA_BUF` | drop |
| Vivante GC7000UL | `EXPORTABLE \| IMPORTABLE` | **`OPAQUE_FD`** | drop |

**Both halves, for the same reason the semaphore needed both.** An older
llvmpipe lists dma-buf as compatible and cannot export at all; the Vivante
says it can export and lists a different handle type. Checking either field
alone is wrong on one of them. `exportFromImportedHandleTypes` is a third
field answering a third question -- `DMA_BUF` on the Vivante -- and is not the
one to read.

**The revert's reasoning was wrong.** It rested on `XR30` at the linear
modifier "demonstrably exporting" on that board, because the test negotiating
it passed. The device reports `compatibleHandleTypes` as `OPAQUE_FD` for that
format, so creating a dma-buf-exportable image of it is invalid usage, and the
test was passing on undefined behavior that happened to work. A passing test
is not a capability.

`DmaBufSupport::export` now also requires that something is exportable, so the
capability means what it says and the five export tests skip on that board
instead of failing. Nothing is dropped where it should not be: the Pi 5 keeps
six of six and the gate is unchanged.

**One more thing that fell out of the A/B.** With the layer loaded the frame
rows are far faster -- `frame, plus cards` 231.9 ms against 352.9, `plus
shadows` 248.2 against 379.2, about a third off -- on the same emblema build,
the only difference being that every shader function has been inlined before
the driver saw it. The no-layer rows repeat to a tenth across three runs, so
the gap is not noise. This driver's own compiler does badly with calls, which
is a different complaint from crashing on them and is worth knowing before
anyone reads these numbers as what the part can do.

### Which it is: the rule is narrow, and it is not ours

`crates/emblema-hal-vulkan/examples/probe-the-composite-rule.rs` settles that.
It builds five modules that differ from each other in one thing, translates
them with naga, reads back out of the SPIR-V what each actually contains
rather than trusting the WGSL, and creates a compute pipeline from one per
invocation -- one per process, since a crash takes the process with it.

| variant | what it has | Vivante | RADV |
|---|---|---|---|
| `entry-only` | the construct, in the entry point | 0 | 0 |
| `called-no-construct` | a called function taking a value, no construct | 0 | 0 |
| `called-no-params` | a construct in a called function, operand a loaded global | 0 | 0 |
| `called-loaded-param` | a construct in a called function, operand a load *through* a pointer parameter | 0 | 0 |
| `called-param-operand` | a construct in a called function, operand the value parameter itself | **139** | 0 |

**The narrow rule is right and the broad one is wrong.** A composite construct
in a called function is fine. A called function taking a parameter is fine.
Loading *through* a pointer parameter and constructing from that is fine. Only
the value parameter used directly as an operand crashes, which is what the
characterization said and what this doubted.

**Which means emblema's crash is a second trigger, not this one.** The fix
above took `solid.wgsl` to zero instances of exactly this shape, verified on
the shipped artifact, and the board still died in the same frame. So there are
two, and the one that reaches this renderer is still unidentified.

Two caveats on the table. The probe builds *compute* pipelines and emblema
dies building a *graphics* one; that does not weaken the conclusion, since what
rules the documented pattern out for emblema is that removing every instance
changed nothing. And five variants is five, not a search -- the second trigger
could be a composite type of parameter, a nesting depth, or something the
graphics path alone reaches.

**What would find it** is bisecting `solid.wgsl` rather than guessing again:
it is the only module that crashes, and halving it is a few runs on a board
that answers in seconds.

No workaround is in the tree. A `var` whose comment claims to dodge a crash it
does not dodge is worse than no `var`, so the change was reverted after being
measured.

**Where it dies, from `gdb` on the board rather than from reasoning:**

```
#0  libVSC.so
#1  VIR_Shader_CompositeConstruct        libVSC.so
#2  libSPIRV_viv.so
#4  gcSPV_Decode                         libSPIRV_viv.so
#5  libvulkan_VSI.so.1
#8  emblema_hal_vulkan ... submit_batch_textured
```

So it is the vendor's SPIR-V decoder, on the first batch that needs a pipeline -- not an
allocation, not multisampling, not contention. The board was idle with nothing holding
`card0`, `card1`, `renderD128` or `/dev/galcore`, and no compositor running, so none of the
usual suspects on that device apply.

**It is the driver, and that took the bare-API reproduction to say.** The backtrace could
not settle it: a crash inside a compiler fits illegal SPIR-V and a compiler bug equally.
`compile-shaders`, an example in `emblema-hal-vulkan`, is that reproduction -- an instance, a
device, `vkCreateShaderModule`, one `vkCreateGraphicsPipelines`, and nothing of this renderer
but the SPIR-V.

What it found, with the renderer's own pipeline layout and the smallest legal everything else:

| module | i.MX8MP | RADV |
|---|---|---|
| `effect`, `effect-image`, `effect-mesh-uv`, `effect-two-images` | compiled | compiled |
| `solid` | **segfault** | compiled |
| `solid` vertex + `effect` fragment | compiled | compiled |
| `effect` vertex + **`solid` fragment** | **segfault** | compiled |

So pipeline creation works on that device, four of the five modules compile there, and what
crashes it is `solid.wgsl`'s fragment entry point. SPIRV-Tools validates all five clean
against both Vulkan 1.0 and 1.1 rules. A driver that crashes on a validated module which
four of its siblings survive and another driver compiles is the driver's fault, whatever is
in the module.

**The first version of that reproduction was wrong, in the direction that matters.** It used
an empty pipeline layout, on the reasoning that less state asks a cleaner question, and it
segfaulted on RADV -- a driver that compiles these shaders every day. A pipeline whose layout
does not cover the resources its shaders declare is invalid usage, so that crash was the
program's own and the conclusion would have been a false accusation. The layout is now the
renderer's: the texture set from `sampling::create_descriptor_layout` so it cannot drift, and
the material set mirrored from `materials::create_layout`, which is `pub(crate)`. **A
reproduction has to be valid before it is evidence**, and an empty layout is the easy way to
forget that.

**What it is not, which is most of the search space.** Probed with descriptor-free fragment
shaders built by `glslangValidator`, each validated by `spirv-val`, run with an empty pipeline
layout -- legal there, because they declare nothing:

| probe | words | i.MX8MP |
|---|---|---|
| chained arithmetic | 214, 739, 4,915, 19,239, **76,531** | all compiled |
| `dFdx`/`dFdy`/`fwidth` | 205 | compiled |
| 32-iteration loop with a branch inside | 319 | compiled |
| twelve-case `switch` | 612 | compiled |
| derivatives inside branchy control flow, computing coverage from a distance | 503 | compiled |

So **not size** -- a 76,531-word module compiles where our 9,347-word one does not -- and not
derivatives, not loops, not switches. Not descriptors or texture sampling either:
`effect-image` samples through a separate image and sampler and compiles with the same
layout.

What is left is the combination in one entry point: many material branches, descriptors and
derivatives together. Narrowing past that means bisecting fifteen hundred lines of WGSL, and
the vendor can do that faster with the above than this project can.

**It is also not something precompiling could avoid, which is worth stating because it is the
first thing suggested.** `impellerc` upstream is "host side tooling that consumes GLSL and
generates libraries", with metadata "to construct rendering and compute pipelines *at
runtime*" -- so it produces SPIR-V ahead of time, which is exactly what `build.rs` already
does here through naga. `SOLID_SPV` *is* the precompiled artifact. The compiler that crashes
is the vendor's SPIR-V to machine code stage inside `vkCreateGraphicsPipelines`, and nothing
portable skips it: a `VkPipelineCache` blob has to be produced by that driver on that device,
so surviving the compile once is a precondition for having one rather than a way around it.

Where upstream does differ is granularity -- many small shaders against this tree's one
`solid.wgsl` carrying every material -- and the size sweep above is the reason not to expect
that to fix *this*. It would change which module is handed over, and might miss whatever the
fault is, but it would not be addressing it.

One observation from the same work, recorded because it means the suite and the bench do not
compile the same shader: `SOLID_SPV` is 10,036 words in a debug build and 9,347 in a release
one, from one source through one naga. The crash is on the release module, which is what the
bench and every board binary carry, and the gate compiles the other.

**Its recording rows do run, and they price the processor side on a slow core.** A
quad-A53 against the Pi's A76:

| row | before | after | |
|---|---|---|---|
| stacked, plus panels | 0.069 ms | 0.082 | +19% |
| stacked interface | 0.097 | 0.195 | +101% |

Ninety-eight microseconds rather than the Pi's twenty, for the same hundred and
thirty-one draws. On V3D that buys eleven milliseconds of fill, so the trade is not close;
on this board the device half cannot say yet, and the honest position is that culling's cost
there is measured and its benefit is not.

### A real controller composites what a real GPU exported, measured 2026-10-06

The comparison below was written against vkms with a software renderer, and the
section after it records why. On a Raspberry Pi 5 it runs against the thing
itself: `vc4` driving a connected HDMI output at 1280x1440, V3D 7.1.7.0
allocating and exporting the frame, source `ARGB8888` at the linear modifier,
destination `XRGB8888`. **All three tests pass** -- the capture is not one flat
color, a quadrant reads back as the bytes it was drawn, and the composition
matches an ordinary offscreen render of the same batch within
`Tolerance::ROUNDING`. `EMBLEMA_WRITEBACK_DEVICE=auto` is what asks for the
machine's own device instead of the software default.

That is the first time anything here has compared a display controller's output
against the renderer's on hardware, and it is also evidence about the
disagreement below: the same test, same code, with a real GPU's export and a
controller that composites by DMA, agrees to within a byte.

**vc4 has two writeback connectors**, `card0-Writeback-1` and `-2`. A note in a
neighboring project said vc4 and vkms had none, which was `modetest` not
setting `DRM_CLIENT_CAP_WRITEBACK_CONNECTORS` rather than the hardware: `ls
/sys/class/drm/` lists them whatever a client asked for.

**The resize storm ran on real modes.** All seven of `kms.rs`'s tests pass,
including the storm cycling 1280x1440, 640x480 and 720x480 four times over,
which is real modesets on a live HDMI output rather than vkms accepting
whatever it is given. So the mode blob swap, the plane rectangles following it
and the ring rebuild are right against a display controller and not only
against the stand-in.

Ten tests take DRM master between the two files and all ten pass. The board was
idle at 60.4 C on the `ondemand` governor, which is fine here because none of
this is a timing measurement.

**`vc4` registers no CRC source.** `/sys/kernel/debug/dri/0` has `crtc-0`
through `crtc-3` and nothing named `*crc*` anywhere beneath it; the same holds
for `drm-rp1-dsi` and `v3d`. So L4's CRC gap wants different hardware rather
than a privilege -- debugfs there is `root:sudo` and readable without a
password, which is how this was checked.

## The controller's own answer disagrees with the render, on one device

`writeback.rs` asks a CRTC to hand back what it composited and compares it
against an ordinary offscreen render of the same batch. It found a disagreement
on the first run, and the disagreement is not in the picture the renderer drew.

Measured on this workstation, 2026-10-06 at d7b9f31, against `card0`, which is
vkms. Mode 1024x768; source an exported `ARGB8888` image at the linear modifier,
stride 4096 and offset 0; destination a dumb buffer at `XRGB8888`, pitch 4096.

With the Vulkan device the machine picks by itself -- RADV on the Raphael
integrated GPU -- **512 of the 768 rows differ, 524,288 of 786,432 pixels, max
delta 255**. The disagreement is not a shift: rows 512 to 767 of the capture
equal rows 512 to 767 of the render exactly, including the diagonal band
crossing them. The rows above hold regularly blocked content that is not the
frame at all -- 159 distinct colors in a sampled grid, mostly dark -- which is
what some other buffer read through the wrong layout looks like.

Four things were ruled out on the way to the mechanism below.

- **It is not the render.** Reading the same exported image back through Vulkan
  gives the color the scene draws in all fifteen pixels sampled across it. The
  GPU wrote the frame; the kernel did not read the frame.
- **It is not the instrument.** With the software Vulkan device exporting
  instead, the capture is bit-identical to the render: 0 of 768 rows differ, and
  the capture holds exactly the five colors the scene draws. Same commit, same
  card, same mode, same code path.
- **It is not a missing flush.** Putting a transfer out of the image -- which
  takes it through a host-read barrier -- between the render and the commit
  changes nothing; still 512 of 768.
- **It is not a fixed size or a fixed fraction.** At 2560x1600 the part that
  agrees is the last 12 rows of 1600, 120 KiB of 16,000. At 1024x768 it is the
  last 256 of 768, 1 MiB of 3,072. Neither two thirds nor two megabytes.

### What it is: the heap the export lands in, measured 2026-10-06

`crates/emblema-present-drm/examples/read-the-export.rs` is the bare-API
reproduction, in the sense `compile-shaders` is one: plain `ash` and `drm`, no
renderer, no shaders, no pipeline. It allocates a linear `B8G8R8A8` image with
an explicit memory type, fills it **from a staging buffer** so the bytes are the
program's rather than a GPU's, and reads it back three ways -- through Vulkan,
through a userspace `mmap` of the exported descriptor, and through `vkms`
compositing it to a writeback connector, which is the kernel reading the same
memory with `dma_buf_vmap`. The pattern's green channel is the row index, so a
row read from the wrong place says where it came from.

```
cargo run -p emblema-present-drm --example read-the-export --release
```

One run, the three placements an exportable linear image accepts here:

```
placement device-local:   type 0, heap 1
  through Vulkan:   matches the pattern
  through mmap:     failed, Operation not permitted
  through the CRTC: 512 rows wrong, first at 0, whose green says row 255
placement both:           type 3, heap 1
  through Vulkan:   matches the pattern
  through mmap:     matches the pattern
  through the CRTC: 512 rows wrong, first at 0, whose green says row 112
placement host-visible:   type 2, heap 0
  through Vulkan:   matches the pattern
  through mmap:     matches the pattern
  through the CRTC: matches the pattern
```

**The middle row is what rules out the obvious answer.** At type 3 a plain
userspace map of the very same file descriptor returns the frame exactly, byte
for byte against what the GPU wrote, and the kernel's own read of it is still
wrong. So CPU-visibility of the pages is not the discriminator.

What is invariant across every series run so far, both usages and both fill
paths: **an export in the host heap is read correctly, every time.** What is
*not* invariant is the rest of it, and an earlier version of this section said
otherwise.

- The amount wrong changes between series: 512 rows of 768, or 256, at the same
  size and placement.
- A series has been seen where **device-local was read correctly five runs
  running**, so "the device heap always fails" is not true either.
- Within a series it is rigid. Ten consecutive runs gave byte-identical
  verdicts; the answer changed only after a rebuild, which is also when the
  figure first moved under the test harness.

So the device heap is unreliable here rather than reliably wrong, which fits a
read of whatever else is resident at that address: stable while the allocation
pattern is, different once something else has moved.

`COLOR_ATTACHMENT` on the image was suspected, since the renderer asks for it
and the reproduction does not. `--attachment` adds it. It changes nothing.

**Whose it is to fix is still not established, and nothing here names a
driver.** What the reproduction buys is the thing the lavapipe one bought:
"our code is contributing" is no longer among the possibilities.

The test harness says the same from its own side: six consecutive runs at
type 0 read 524,288 of 786,432 pixels wrong, and one run immediately after a
rebuild read 581,448.

What the test does about it is take the software device by default, which is the
device the ladder names for this rung anyway and the one CI would have. That
keeps the comparison sensitive to the thing it exists to catch, a fourcc or a
stride meant differently by the two sides.
`EMBLEMA_WRITEBACK_DEVICE=auto` is both the board setting and the one-command
reproduction of the table above.

**No allocation change was made.** Forcing the export into host memory would
make this lane pass, and it was tried -- that is the third row. It is not
shipped, because the only reader it helps is a software controller nobody ships
against, the cost on a part where device-local matters is unmeasured, and a
change justified by one bench lane is the kind this document exists to argue
against.

One more figure from the same runs: at 2560x1600 the writeback fence does not
signal within two seconds, and does within fifteen. A timeout tuned on the small
mode would read as a hang on a large one.

### Where the second instability is, and that it is intermittent, 2026-10-13

The same two measurements that named the first one's mechanism, neither of
which had been taken here: read the **value** rather than the delta, and ask
**which pixels** differ rather than how many levels.

**It is intermittent, which the table above could not have shown.** One
invocation per row is what produced it, and `as-found` reproduces in about ten
runs of twelve. So a row reading zero once might have been a miss. Re-measured
at twelve runs a row, the conclusions hold and hold harder:

| variant | hits of twelve |
|---|---|
| `as-found` | 10 |
| `others-no-mask-blur` | 10 |
| `no-clips` | 10 |
| `subject-multisampled` | **0** |
| `subject-no-layer-blur` | **0** |
| `subject-no-advanced` | **0** |
| `others-plain` | **0** |
| `others-single-sample` | **0** |
| `others-no-advanced` | **0** |

Nothing moved. A one-in-six miss rate could have turned a necessary ingredient
into a false zero on a single run, and **zero of twelve across six variants**
is what rules that out rather than luck.

**Which render is wrong.** At the worst-differing pixel, (13, 27):

| | first render | second render |
|---|---|---|
| `radeonsi`, on a hit | `[136, 87, 44]` | **`[136, 86, 44]`** |
| `llvmpipe`, every run | `[136, 87, 44]` | `[136, 87, 44]` |

So the subject's **first** render is exact -- it matches a clean driver byte for
byte -- and the re-render after the other frames is the wrong one. That is the
orientation the first instability has and VIV-5 has, and it is worth stating
every time because "unstable" suggests both renders are suspect and they are
not.

**The signature is one-sided and one channel.** Of the 28 differing bytes in
65,536, **all 28 are lower** in the second render and **all 28 are green**:
nothing higher, nothing in red, blue or alpha. Identical across three hits. A
rounding or dither difference scatters both ways and across channels; this does
neither, so something contributes slightly less green the second time.

**And it is an edge.** The differing pixels are a vertical line two pixels
wide, x twelve and thirteen, rows twenty-seven to forty-two:

```
  y= 30 ............--..................................
  y= 31 ............--..................................          (and so on)
```

So both instabilities are confined to an **edge** with the first render
correct -- which is a parallel worth noticing and not a claim that they are one
defect. They are not: this one is clean the moment the subject is
multisampled, and the first one needs it to be. What they share is that the
damage is at a boundary and arrives after the first frame.

**Still not established:** what the state is. The ingredients, the orientation,
the sign, the channel and the geometry are measured; the thing the multisampled
frames leave behind is not.

`AT=x,y` and `MAP=1` on `ablate-the-frame-loop` are the instrument. `AT` prints
its pixel whether or not the two renders differ, which is what a clean driver
has to be asked -- it has no difference to report, and its value is what the
other two are measured against.

## The Radxa Zero 3 writes back, and is LINEAR only, 2026-10-13

This board was carried on the list as "the only fleet member that might scan
out a non-linear modifier". **That premise is false, measured.** Its Rockchip
plane advertises one modifier for every format it takes:

```
scanout side: XR24 [LINEAR], AR24 [LINEAR], XB24 [LINEAR], AB24 [LINEAR],
              RG24 [LINEAR], BG24 [LINEAR], RG16 [LINEAR], BG16 [LINEAR]
```

So the fleet has no part that scans out a tiled or compressed modifier, and
the question [[gles-scanout-needs-gbm-for-the-modifier]] records for V3D --
the renderer exports a tiled layout and the controller takes LINEAR -- has no
counter-example here to answer it with.

**It does have a writeback connector, and the comparison passes on it.**
`card0-Writeback-1` on `rockchip-drm`, kernel 6.1.84, and `writeback.rs` is
**three of three**: the quadrant reads back its own color, the capture is a
picture rather than one flat color, and the controller composited what the
renderer drew. That is the third device the writeback comparison has run on
and the first that is neither vkms nor vc4.

**The suite was getting software Vulkan on this board, and nothing said so.**
The entry above said "PanVK on an RK3566 reports no format-and-modifier pairs"
and named the wrong driver; the first correction to it said there was **no
PanVK ICD at all**, and that was wrong too, from a listing cut off by
`head -4`. What is actually the case, measured 2026-10-13:

`/usr/share/vulkan/icd.d` holds **seven** manifests -- `broadcom`, `dzn`,
`freedreno`, `lvp`, `panfrost`, `radeon`, `virtio` -- and
`libvulkan_panfrost.so` is installed beside them. Mesa is 24.2 from the oibaf
PPA rather than Debian 12's stock. So PanVK is present, and the reason the
suite does not use it is upstream's own:

| configuration | device the suite gets |
|---|---|
| as the board ships | `llvmpipe (LLVM 15.0.7, 128 bits)` |
| `PAN_I_WANT_A_BROKEN_VULKAN_DRIVER=1` | **`Mali-G52 r1 (Panfrost)`** |
| the panfrost ICD forced, no opt-in | `ERROR_INITIALIZATION_FAILED` |

**PanVK refuses to create an instance unless that variable is set**, and the
loader then skips the ICD with nothing louder than
`terminator_CreateInstance: Failed to CreateInstance in ICD 4. Skipping ICD.`
behind `VK_LOADER_DEBUG`. So the fallback to software is **silent**, and every
earlier result recorded for this board -- including this document's "writeback
is three of three on it" -- was a software-Vulkan result wearing a board's
name. That is the part worth fixing in how boards are read, not just here.

**Upstream says so deliberately.** Mesa's own Panfrost page: PanVK is "a
Vulkan implementation for Bifrost and later"; "on GPUs where PanVK support is
experimental, the driver refuses to load by default"; "setting
`PAN_I_WANT_A_BROKEN_VULKAN_DRIVER=1` enables it"; and "experimental support
comes with no guarantees: it may be broken, may require newer kernel driver
versions, and may be removed." The driver prints
`WARNING: panvk is not a conformant Vulkan implementation, testing use only.`
on every run.

That page's hardware table gives **Vulkan 1.3 for Bifrost v6-v7**, which is
where a G52 sits, and **that column is not what ships**. Mesa's own `features.txt`
qualifies every PanVK entry above 1.0 as `panvk/v10+` -- Valhall v10 and later
-- on `25.0`, on `25.3` and on `main`. The device agrees: it reports
`apiVersion 1.0.289`. Read the per-version file and not the hardware table. So a failure on this configuration is not evidence against this
renderer until it has been asked twice, which is the trap this document exists
to keep naming.

**The results hold on the hardware anyway.** With the opt-in, `writeback.rs`
is three of three and `kms.rs` seven of seven with twelve skips -- the same as
on llvmpipe. So nothing recorded for this board was wrong *because* of the
fallback; it was just measuring something other than what it appeared to.

**What each device says about export**, which is the thing scanout
negotiation needs and the reason it fails here either way:

| device | the three render formats |
|---|---|
| `llvmpipe` | renderable at `LINEAR`, **`IMPORTABLE` and not `EXPORTABLE`** |
| PanVK on a G52 | **no modifiers advertised at all** |

So the earlier sentence was right about PanVK and wrong about which driver was
answering: PanVK really does advertise nothing. `llvmpipe` advertises
something and it is not exportable, which is why the renderer's
exportable-format list is empty -- the capability asks for something
exportable and this device has none, which is the filter shipped deliberately.
Either way there is nothing to intersect with the plane's list.

**The validation layer is installed now**, 2026-10-13:
`vulkan-validationlayers` 1.3.239.0-2, matching the loader 1.3.239. Before
that, every run on this board printed "skipping: the validation layer is
unavailable, so API use went unchecked".

**Do not read the suites passing as evidence it loaded.** `validation.rs` is
five of five on this board both before and after the install, because it skips
when the layer is absent -- so a green suite says nothing either way, which is
the shape of fail-open this document keeps finding. The confirmation has to come
from outside: `VK_LOADER_DEBUG=layer` prints
`Loading layer library libVkLayer_khronos_validation.so`, and that is the
evidence the layer is live.

A second trap for anyone reading those skip messages: the harness captures
output unless a test fails, so `--nocapture` is required to see them at all.
Their absence from a captured run is not their absence.

**A newer Mesa is available and does not change the ceiling.**
`bookworm-backports` is already in this board's sources, and every Mesa package
on it offers 25.0.7 against the installed 24.2:

| package | installed | candidate |
|---|---|---|
| `mesa-vulkan-drivers` | `24.2~git2407100600.ae3e0a~oibaf~j` | `25.0.7-2~bpo12+1` |
| `libgl1-mesa-dri`, `libegl-mesa0`, `libgbm1`, `libglx-mesa0` | the same oibaf snapshot | the same backport |
| `libglapi-mesa` | the same oibaf snapshot | **none -- 25.0 dropped libglapi** |

The oibaf source line is **no longer in `/etc/apt`**, so the installed set is
frozen where it is and backports is the only way forward from it. But an
upgrade is a *partial* one: it has to remove a library the working GLES stack
links against, and every GLES number in this document -- including both
instability findings -- was measured on 24.2.

**Neither a newer package nor a newer image lifts this part past Vulkan 1.0**,
because the limit is the GPU generation. Checked at Mesa's tip of tree:
`panvk_physical_device.c` on `main` still gates arch **6, 7, 11 and 14** behind
`PAN_I_WANT_A_BROKEN_VULKAN_DRIVER` as "not well-tested", and leaves 10, 12 and
13 ungated. A G52 is Bifrost v7. So the opt-in and the 1.0 cap are both still
there on main, and there is no release to wait for.

**The kernel is not the constraint for what works today.** This board has two
DRM devices and PanVK walks both:

| node | kernel driver |
|---|---|
| `card0` / `renderD128` | `rockchip-drm` |
| `card1` / `renderD129` | **`panfrost`** |

With the opt-in set, PanVK prints
`device /dev/dri/renderD128 does not use the panfrost kernel driver` for the
display node and then enumerates the G52 off `renderD129` anyway. The message
is noise rather than a failure, and `main` drops the check that emits it --
`create_kmod_dev` goes through `pan_kmod`, which takes either kernel driver. So
the vendor kernel 6.1.84 is answering PanVK correctly today.

**A Yocto image moves three things that the Debian package cannot**, and the
tree to do it already exists at `/mnt/raid10/yocto/master/zero3e` --
`MACHINE = "radxa-zero-3e"`, built with `vulkan` in `DISTRO_FEATURES`:

| | this board, Debian 12 | that tree, as its layers stand |
|---|---|---|
| Mesa | 24.2, frozen | **26.2.4** from `openembedded-core` |
| kernel | vendor `6.1.84-10-rk2410-nocsf` | **mainline `linux-yocto` 6.18 or 7.2** |
| validation layers | `1.3.239.0-2`, needs root on the board | **`1.4.363.0`, by `IMAGE_INSTALL`** |

PanVK does get built there: `meta-rockchip`'s `mesa.bbappend` sets
`MALI_DRIVER = "panfrost"` for every Rockchip part it does not override, and
rk3566 is not overridden, so `panfrost` and `libclc` both land in
`PACKAGECONFIG` and the recipe's `VULKAN_DRIVERS` picks up `panfrost`.

The kernel row is the one that matters, because it is the row upstream's
warning is about -- experimental PanVK "may require newer kernel driver
versions", and a backport cannot give a newer kernel. Two years of PanVK fixes
is the second: "experimental" at 24.2 and at 26.2 are not the same amount of
broken, and the same jump lands on the `panfrost` GLES driver, which is what
both instability findings on this board were actually measured against.

**What no image changes is the ceiling.** 26.2 says `panvk/v10+` exactly as
`main` does, so Bifrost v7 is Vulkan 1.0 and behind the opt-in on every branch
that exists. A Yocto image buys a newer kernel, a newer driver and a layer that
installs without root. It does not buy a conformant Vulkan device, and nothing
upstream suggests one is coming for this part.

One caveat about that tree: its `bblayers.conf` still points at
`sources/poky/meta`, whose master branch is **retired** -- its HEAD commit says
so, dated 2025-11-07. `openembedded-core` and `meta-yocto` are already checked
out beside it, so the repoint is small, but the versions above are what those
two hold and not what a build from the file as it stands would use.

So: hold at 24.2 while the GLES findings are the open work, since that is what
they were measured against; take the opt-in now, because it is free; and spend
the Yocto build when the question is whether a current panfrost still has those
instabilities, which is the question this board cannot answer as it is.

**Which leaves the LINEAR-only finding standing and narrows what it proves.**
The plane's `IN_FORMATS` is a property of `rockchip-drm` and is unaffected by
which ICD is installed, so "no board on this bench scans out a tiled or
compressed modifier" holds. But this board cannot be the one that answers the
V3D question for a second reason as well: the hardware Vulkan driver it does
have advertises no modifiers at all, so there is no tiled export here to meet
the display's LINEAR in the first place.

**`kms.rs` was reporting both of those as six failures**, which is the part
worth fixing rather than noting. A board that has not got the thing a test
drives has not failed it, and this file already has the idiom -- it skips,
saying why, in six other places. Two capability gaps now skip the same way:

- `Error::Unsupported` from building the scanout target, which is the backend
  saying "this device cannot allocate its own scanout buffers; use the GBM
  path" in as many words;
- a render device whose format list is **empty**, where there is nothing to
  negotiate.

Only those two. Every other error still panics, so a defect cannot hide in
the new arms. And the control is that neither skip fires on this desktop's
vkms, where all seven still run -- a skip that fired everywhere would have
hidden the suite instead of describing a board.

`kms.rs` on the Radxa is now seven of seven with six skips naming their
reason, against one passing test -- `committing_a_framebuffer_this_output_did
_not_import_is_refused`, which needs no scanout buffer of its own and is the
one thing on that board this file can still check.

**A trap this cost half an hour to, and it is one this document already
names.** The first run reported
`libc.so.6: version GLIBC_2.39 not found`, which reads as a cross-compile
against the wrong sysroot -- and the Radxa's sysroot is cached and correct.
The binary shipped was a **stale** one: the path came from
`ls target/.../deps/writeback-* | head -1`, which is alphabetical and picked a
Pi-built binary from an earlier session out of the three that were sitting
there. `objdump -T` on the binary actually built showed **zero** GLIBC_2.39
symbols, which is what gave it away. The rule in
[[test-boards-on-the-bench]] says to take test-binary paths from
`cargo test --no-run --message-format=json` and not from `ls`, and it says so
because of this exact failure. A fallback that reaches for `ls` when the json
lookup comes back empty is the same mistake wearing a belt.

## What hardware Vulkan on the G52 actually does, 2026-10-13

With the opt-in taken and the panfrost ICD forced -- so a silent fallback to
llvmpipe cannot be mistaken for a hardware result -- the fifteen
`emblema-hal-vulkan` suites were run on the board. Forcing the ICD is the
point: `PAN_I_WANT_A_BROKEN_VULKAN_DRIVER=1` alone leaves llvmpipe enumerated
beside the G52, and the entry above is about exactly that mistake.

| outcome | suites |
|---|---|
| clean | `assume_layout`, `export`, `pixels`, `validation`, the lib tests |
| one test failed | `device` -- 15 of 16 |
| **`SIGSEGV`** | `batch`, `blend`, `draw`, `msaa`, `paint`, `runtime_effect`, `sampling`, `stencil`, `sync` |

**Nine of fifteen segfault, and the predictor is exact: every suite that draws
dies, and every suite that only allocates, clears, reads back, exports or
queries completes.** Each death is the same three lines -- the conformance
warning, then `MESA: error: mmap() failed (err=22)`, then
`WARNING: Crawling index buffers from the CPU isn't valid in Vulkan` -- and
then exit 139. `err=22` is `EINVAL`.

**The control is the same fifteen binaries on the same board against
`lvp_icd`: fifteen of fifteen clean.** So this is PanVK and not this renderer,
and it is not the harness either -- the binaries are byte-identical between the
two runs and only `VK_DRIVER_FILES` differs.

That control is what the entry above could not have given. A board reporting
nine segfaults reads as a renderer in trouble, and the second ICD is the whole
reason it does not.

**What it is consistent with, and what has not been shown.** An `EINVAL` from
`mmap` on the first draw is consistent with the vendor kernel being older than
what this PanVK asks of it, which is what upstream's "may require newer kernel
driver versions" warns about, and it is the strongest argument yet for the
kernel row of the table above. It is *not* proof: nothing here has traced the
failing `mmap` to a specific kernel interface, and the alternative -- a plain
driver defect at 24.2 that a newer userspace fixed on its own -- fits the same
evidence. Mesa 26.2 carries a `NO_USER_MMAP_SYNC` debug option that routes map
synchronization through the kernel, which suggests the interface is at least
contested; 24.2 is not known here to have it. Telling the two apart needs the
newer stack, which is the Yocto build.

**Under the layer, the segfault is unchanged and the layer says nothing**,
which is the useful part. The call that faults is valid API use, so the fault is
the driver's and not a reaction to anything this renderer did wrong. `gdb` on
the board, with the layer loaded:

```
Thread 2 received signal SIGSEGV
#0  0x...aac in ?? () from /usr/lib/aarch64-linux-gnu/libvulkan_panfrost.so
#1  0x...ce4 in ?? () from /lib/aarch64-linux-gnu/libVkLayer_khronos_validation.so
#2  ash::device::Device::cmd_draw_indexed (index_count=6, instance_count=1,
                                           first_index=0, vertex_offset=0)
#3  emblema_hal_vulkan::render::record_draw (render.rs:1471)
```

**Frame zero is inside the driver**, reached through the layer, from the most
ordinary draw there is: six indices, one instance, no offsets.

**Reduced to the indexed path, by mutation.** Changing that one call to
`cmd_draw` -- non-indexed, drawing the wrong geometry on purpose, since the
question is only whether it faults -- and the suite runs to completion: six
passed, three failed, the three being pixel assertions the wrong geometry was
always going to fail. **No segfault at all.**

**And that corrects the obvious reading of the message order.**
`MESA: error: mmap() failed (err=22)` looks like the cause, and it is not: the
non-indexed run prints it **thirteen times and still finishes**. The `mmap`
failure is ambient on this board and survivable. What is unique to the indexed
path is the line after it --
`WARNING: Crawling index buffers from the CPU isn't valid in Vulkan`, which
appears once in the indexed run and **not at all** in the non-indexed one.

So: PanVK on Bifrost v7 reads index buffers from the CPU on an indexed draw,
says in its own words that this is not valid in Vulkan, and faults on that path.
Both strings are in `libvulkan_panfrost.so`, so both are the driver's. The
`mmap` failure remains the plausible reason the mapping that crawl wants is not
there -- but it is a cause of the crawl failing, not of the crash, and nothing
here has shown the driver checks it.

**The `device` failure is separate and is also the driver.** PanVK reports an
all-zero `deviceUUID`. llvmpipe on this same board, through this same binary,
reports a real one.

`a_device_asked_for_by_uuid_is_the_one_returned` caught it but blamed the wrong
side: its message read "a real device reported no uuid, so the properties2
chain did not reach it", which is an accusation against this renderer for a
fact about the driver. All zeros has two causes pointing opposite ways, and one
assertion cannot tell them apart -- the same shape of error this document keeps
recording.

It now discriminates, because a broken chain is broken for *every* device while
a driver gap is not: on zeros it asks the software reference, skips naming the
driver when the reference reports a real uuid through that same chain, and
**fails** when the reference reports zeros too or when there is no reference to
compare against. The second half matters more than the first -- a skip on
zeros alone would fail open on exactly the regression the assertion existed to
catch. Both branches were forced and watched to fire before this was written.

## Two test binaries, one card, 2026-10-08

`kms.rs` and `writeback.rs` both take modesetting master on the same device,
and `cargo test` runs test targets at the same time. The loser reports itself
skipped and passes, which is the worse failure: a short count behind a green
suite. It was seen once, in a gate whose census carried `no card offers
writeback` while nothing failed.

Within a binary a mutex settled this and always had. Across binaries nothing
did. A file lock in `crates/emblema-present-drm/tests/common/mod.rs` does, and
both take it before reaching for the card.

**It does not reproduce on demand**, which is worth saying rather than
claiming a fix for something demonstrated. Ten concurrent pairs here never
collided; the gate run that did had a dozen other binaries competing for the
machine. So the fix is shown by what it changes rather than by a failure it
removes: the two overlap without it and do not with it.

| | wall clock |
|---|---|
| `kms.rs` alone | 2.20 s |
| `writeback.rs` alone | 1.08 s |
| both at once, before | **2.16 s** -- the maximum, so they overlapped |
| both at once, after | **2.97 s** -- the sum, so they did not |

The lock serializes our own binaries and nothing else. Something *else*
holding master -- a compositor -- is still reported as a skip, which is
correct: waiting for a compositor to exit is not a test's business.

Checked on a Pi 5 as well, where the two run concurrently and come back seven
of seven and three of three.

## Which driver the GLES instability is, measured 2026-10-07

`a_blurred_advanced_blend_layer_is_unstable_on_gles` has carried the sentence
"it is the GLES path" since it was reduced. That was concluded against software
*Vulkan*. Comparing against software *GLES* is what nobody had done, and it is
one command:

| driver | device | reduced instability |
|---|---|---|
| `radeonsi` (raphael_mendocino) | workstation | **3 levels** |
| `llvmpipe` (LLVM 22.1.8) | workstation | 0 -- stable |
| Vivante GC7000UL, `V6.4.11.p2.745085` | i.MX8MP | 0 -- stable |
| Adreno 640, OpenGL ES 3.2 | SA8155P | 0 -- stable |

Same backend code, same scene, same call sequence, four drivers, three of them
vendor stacks on real hardware. **`radeonsi` is the only one.** So the sequence
this renderer issues is not sufficient to produce it, and the bare-GLES
reproduction that is still owed has a target and three controls: unstable on
`radeonsi` and clean on the rest, or it is reproducing something else.

> **Since paid.** `renderer-shape` meets those conditions -- see *And adding
> them reproduces it* below, and *Bisecting the reproduction* after it. The
> paragraph above is left as written because the conditions it set are the
> ones the reproduction was held to.

**Two drivers is the whole sample, and the reason is worth recording** because
it looks like a gap someone could close and is not:

- **V3D on a Raspberry Pi 5** genuinely has no `advanced_blend`; the test
  skips there and that is the hardware, not a gap anyone can close.
  *Corrected 2026-12-07:* not the hardware. On 2026-12-07 V3D's GLES offered
  the extension on the Pi 4 and the Pi 5, and the backend now declines it
  because compositing through it rendered wrong (*V3D's advanced blend
  equations are not used* below), so the test still skips. Whether the
  reading here was wrong or an older Mesa is not established: its Mesa
  version was not recorded.
- **Vivante GC7000UL and Adreno 640 were unreachable, and that was this
  renderer's doing.** Both run now.

`DisplayTarget` had one variant and it demanded
**`EGL_MESA_platform_surfaceless`**, a Mesa client extension no vendor stack
carries, so the backend refused before asking either board anything. Neither
needs a surface -- both have `EGL_KHR_surfaceless_context`, which is the
*context* extension -- and both ship `libgbm` and advertise
`EGL_KHR_platform_gbm`, which is another way to get a display. A
[`DisplayTarget::Gbm`] variant was added for that, and a request for
surfaceless on a stack without the Mesa platform now falls back to it rather
than failing. Two consequences beyond this investigation: the bench can have
Adreno and Vivante GLES rows for the first time, and `a_context_reports_...`
and the other ten GLES context tests pass on both boards.

**A claim above is wrong and is corrected here.** "There is no GLES device on
that board" was written of the i.MX8MP. There is one, with the right
extension; what is missing is a display target this renderer knows how to ask
for. The shape is the one the writeback connectors had -- a capability
declared absent because of how it was asked for.

## What no machine here checks

`cargo xtask gate` prints what the suite says it covered, under the totals, and
the lines are worth reading together rather than one at a time. They say the
same thing three ways: **advanced blending is the capability this bench cannot
reach.**

On the workstation two of three devices check fourteen of twenty-nine blend
modes against their reference equations, and only the software Vulkan device
reaches all twenty-nine. On a Raspberry Pi 5 it is fourteen on all three. In CI
it is fourteen on all three as well, its lavapipe being a version whose answer
to the question differs from the one here.

That paragraph used to end "so the advanced modes are compared against their
formulas on exactly one device anywhere in this building, and on none in CI",
which is not true and understated the coverage in the direction that matters.
What those counts measure is one of the two ways to reach an advanced mode:
applied as a *batch's* blend, against what is already in the target. That is the
fixed-function path the extension provides, and a device without it refuses the
batch.

The shader's own formulas are reached the other way, by a tint. `drawVertices`
and `drawAtlas` combine a per-vertex or per-sprite color with what the paint
produced, and that happens inside the fragment -- no destination read, no
extension, nothing to gate.
`every_advanced_mode_agrees_with_the_reference_formulas` in
`crates/emblema/tests/tint_blend.rs` checks all fifteen against `emblema_hal`'s
reference, which was written first and independently of the shader, on whatever
device the machine has. It passes on a Raspberry Pi 5, where no device has
advanced blending at all.

So what one device alone reaches is the hardware path rather than the arithmetic.
A transcription error in a blend formula is caught everywhere, including on a
board that refuses every advanced mode as a batch blend. What is thin is the
check that the extension is *driven* correctly -- the blend equation and the
coherency, set per pass -- and that is what the counts above are about.

The scene counts say it again from the other side. Twenty of the catalog's
plates and six of the corpus's need the extension on *both* sides of a
comparison, and no pair here has it: the catalog compares two hundred and
forty-six of two hundred and sixty-six, the corpus fifty-three of fifty-nine,
and those are ceilings rather than shortfalls. A third real GPU would move them;
nothing else on this bench will.

None of that is asserted against, and none of it is a defect -- a device without
an extension cannot exercise it. It is written down because a suite that passes
says nothing about the difference, and because a regression in the advanced
blend arithmetic would be caught today by one machine.

## Where it stands

All fifty-nine test binaries on a Raspberry Pi 5: **901 passed, 0 failed, 0
ignored**, measured 2026-09-22. It was 794 passed and 23 failed the first time the
board was run, and 896 passed with 4 failed immediately before the four entries
above were fixed -- the four are what closed that gap, and the extra test is the
one that came with the filter term.

The Pi 4 is a separate case and is not covered by that number. Its vc4 display
controller refuses to import what this renderer exports, for reasons the DRM
crate's documentation states.

This used to add that the board has no IOMMU "so Vulkan does not come up on it at
all", which is wrong and was wrong in one direction only: the missing IOMMU stops
`vc4` importing `v3d`'s memory, so what a Pi 4 cannot do is *scan out* what Vulkan
allocated. Rendering is fine. `emblema-present-drm`'s crate documentation has
always said so -- "works on a Pi 4 ... what a Pi 4 cannot do is *scan out* what
Vulkan allocated" -- so the tree contradicted itself here for as long as this
paragraph stood.

Measured 2026-09-17, kernel 6.18.34+rpt-rpi-v8 on Debian 13: `cargo xtask bench`
reports `vulkan:0 V3D 4.2.14.0` beside `gles V3D 4.2.14.0` and both give all four
rows. So a Vulkan *rendering* failure on that board is a bug like any other, which
is the opposite of what a reader was being told to conclude.

Two things it is worth knowing before benching there. The board is about four
times slower than a Pi 5 -- 34 ms against 8.9 for the distance-field row -- and
its bimodality is the Pi 5's: two runs of the same binary came back 34.386 and
33.668 ms, two per cent apart, so the three-runs-a-side rule applies unchanged.
The cached Pi 5 sysroot links binaries that run on it without alteration; both
boards are glibc 2.41 and gcc 14.

### The bare-GLES probe does not reproduce it, and finds something else, 2026-10-09

> **Superseded in part, later the same day.** The seven variants in this
> section are still zero on `radeonsi` and the GC7000UL findings below still
> stand -- what changed is that the probe gained two more ingredients and one
> of them reproduces. So read "the probe does not reproduce it" as "these seven
> variants do not", and see *And adding them reproduces it*.

`probe-the-blend-instability` is the reproduction this document said was owed:
EGL and GL and nothing else, reaching a display through the surfaceless
platform on Mesa and through GBM on a vendor stack, so all four drivers in the
table above can run it. It renders one frame twice and prints the worst
per-channel difference, with each ingredient of the reduced scene removable on
its own.

**It does not reproduce the radeonsi instability.** Zero on every variant,
every run:

| variant | radeonsi | llvmpipe | Vivante GC7000UL |
|---|---|---|---|
| `full` | **0** | 0 | **8** |
| `single-sample` | 0 | 0 | 0 |
| `no-advanced-inside` | 0 | 0 | 0 |
| `no-advanced-composite` | 0 | 0 | 0 |
| `no-advanced` | 0 | 0 | 0 |
| `no-blur` | 0 | 0 | **8** |
| `barrier-everywhere` | 0 | 0 | **8** |

So the sequence this probe issues is not the one, and by this document's own
rule the driver is not named for the *radeonsi* instability **by these seven
variants**. It is named by `renderer-shape`, two sections below. What the
probe buys is a smaller search space rather than an answer: a multisample
target, an advanced equation inside a layer, a resolve and an advanced
composite that samples it are **not sufficient** on that driver, so whatever
the renderer does additionally is where the rest of it is.

**And the probe is unstable on the board the renderer calls stable.** Eight
levels on a GC7000UL, 3,072 of 4,096 bytes -- which is three channels of every
one of the thousand-and-twenty-four pixels, so it is the whole image computed
differently rather than a stale corner of it. The ingredients bisect cleanly
and the blur is not among them:

- **multisampling is necessary** -- `single-sample` is clean;
- **both advanced equations are necessary** -- taking either one out is clean;
- **the blur is irrelevant** -- `no-blur` is still eight.

`barrier-everywhere` is the control for the obvious explanation and it fails
it. Both radeonsi and the GC7000UL report
`GL_KHR_blend_equation_advanced_coherent` **absent**, so an advanced draw there
needs `glBlendBarrierKHR` before anything it reads has settled; llvmpipe, the
one clean driver in the renderer's table, is the coherent one. A missing
barrier was therefore the first thing to suspect. Calling one before every draw
and after the resolve changes nothing, and the probe already called one before
every advanced draw -- the same placement `render.rs` uses, and for the reason
its comment gives.

`glGetError` is clean on all three after every frame. That is not proof of
valid usage -- GLES has no validation layer, which is the whole reason this is
harder to establish here than in Vulkan -- and the probe asserts on it rather
than printing it so that a driver which does mind the sequence cannot be read
as a find.

**What this is not.** It is tempting to file the GC7000UL result as the same
defect on a second driver. It is not the same: the renderer is *stable* on that
board for the scene it reduced, and this probe is *stable* on the driver where
the renderer is not. Two instabilities that swap drivers are two findings until
something connects them, and the connection is not measured.

**The Adreno 640 has since run it, and is clean on all seven.** So is a C
reimplementation of the same sequence, which agrees with this probe exactly --
eight levels and 3,072 bytes on the GC7000UL, zero on the other three -- and
that is what makes the sequence the subject rather than one program's mistake.
The full table:

| driver | coherent | the probe |
|---|---|---|
| Vivante GC7000UL | no | **8 levels** |
| radeonsi | no | 0 |
| llvmpipe | yes | 0 |
| Adreno 640 | yes | 0 |

**Which kills coherence as the explanation.** `radeonsi` reports the coherent
variant absent and is clean; the Adreno and `llvmpipe` report it present and
are also clean. The one driver that does it is non-coherent, and so is one that
does not, so the flag predicts nothing here. `GL_KHR_debug` was enabled and
synchronous for all four and said nothing.

The GC7000UL result is logged where the other findings from that part are, with
the C reproducer and the four-driver table, as the only one of the five that is
GLES rather than Vulkan.

**What the GC7000UL result actually is, 2026-10-09.** The advanced equation is
applied on the first frame and **replaced by an ordinary source-over from the
second frame on**. Six frames with the center pixel of each:

```
frame  1:                                           center [ 26, 26, 26,255]
frame  2: vs first   8 (3072 bytes), vs previous  8  center [ 18, 18, 18,255]
frame  3: vs first   8 (3072 bytes), vs previous  0  center [ 18, 18, 18,255]
```

Frames three onward are byte-identical to frame two, so there is one permanent
transition rather than a drift, and `llvmpipe` reads 26 on every frame -- so
the first frame agrees with a correct driver exactly and every later one does
not.

**What the later frames do, measured with an operand that distinguishes.** The
scene's layer is black, which makes the composite's source zero, and with a
zero source several explanations give the same 18. A gray layer clear separates
them:

| | center pixel |
|---|---|
| the `Difference` equation, by hand | `[26, 19, 26]` |
| an ordinary source-over | `[18, 26, 18]` |
| the source discarded, destination attenuated | `[18, 18, 18]` |
| **frame 1, measured** | **`[26, 19, 26]`** |
| **frames 2 on, measured** | **`[18, 18, 18]`** |

Frames two on carry **no green excess**, so the source is dropped rather than
added, and only its alpha survives to attenuate the destination. The output
also stops depending on the sampled texture: `[18, 18, 18]` comes back with a
black layer and with a gray one alike.

**And the draw inside the layer keeps its equation.** `inspect-layer` runs the
same frame and reads the *resolved layer* back instead of the output: green 28
on every frame, which is `Multiply` against gray and what `llvmpipe` reads,
where a source-over would be 56. So the first advanced draw is correct
throughout and only the one that **samples** the resolved texture fails.

**Which corrects two sentences this section shipped with, in two days.** First,
"the first frame differs from every later one, so something initialized on
first use is involved" had the inference backwards: the first frame is the
*correct* one. Then the replacement said the equation was "replaced by an
ordinary source-over", which the gray layer disproves -- a source-over adds the
premultiplied source and would show the green.

The two mistakes have one shape. A delta cannot say which side of it is right,
and a number produced from a *degenerate operand* cannot separate the
mechanisms that agree on it. Black made the source zero, and with a zero source
source-over and a discarded source are the same 18. So: read the value and not
the difference, from more than two samples, against a driver you trust, **and
pick operands that make the candidates disagree.**

Three explanations are now eliminated, each by its own variant:

| variant | what it rules out | GC7000UL |
|---|---|---|
| `barrier-everywhere` | a missing `glBlendBarrierKHR` | **8** |
| `re-set-equation` | the driver skipping a redundant equation set | **8** |
| `same-equation` | switching between two advanced equations | **9** |

And a single advanced draw is stable for every frame, so it is not one draw
going wrong: it takes two.

**It is not the frame that is special, it is the framebuffer, 2026-10-09.**
Handing one object at a time a brand-new name every frame -- never deleted, so
nothing can be recycled -- says where the state lives:

| refreshed every frame | center pixel, frame 3 |
|---|---|
| nothing | `[18, 18, 18]` |
| the multisample layer | `[18, 18, 18]` |
| the resolve target | `[18, 18, 18]` |
| **the output** | **`[26, 19, 26]`** |
| the programs, relinked | `[18, 18, 18]` |
| an ordinary frame in between | `[18, 18, 18]` |

A new output framebuffer is enough and nothing else is, so the state is
attached to the framebuffer being *rendered into* -- not the context, not the
programs, not the texture being sampled. The first frame is not special; the
framebuffer's **first use** is, and frame one is merely when that happens.
Relinking the programs changes nothing and neither does an ordinary frame in
between, so it is set once rather than re-established.

So the failing clause is statable, with a control for each part: **an
advanced-blend draw that samples a texture, into a framebuffer that has been
drawn into before, loses its equation.** The draw inside the layer is advanced
and samples nothing and stays correct across frames on its own reused
framebuffer, which is the control for the sampling half; `no-advanced-composite`
is the control for the advanced half; `fresh-output` is the control for the
reuse.

**And VIV-5 gains the workaround it did not have:** a destination framebuffer
that is never reused. The price is an allocation per frame for the target of
any advanced-blend composite, which is the opposite of what pooling layer
targets wants, so it is one to know about rather than to adopt.

**Still open:** what the state is. Only that it is per-framebuffer, set by the
first draw into it, and that it makes a later advanced-blend draw discard its
source.

**Where to take it next**, in the order the evidence suggests:

1. the GC7000UL result is logged where the other findings from that part are,
   with a C reproducer, `GL_KHR_debug` enabled and silent, and the mechanism
   above -- so what is left of it is the one open question named there;
2. the radeonsi one wants what separates the renderer's sequence from this
   probe's, which is now a short list rather than a whole backend: the layer's
   allocation, the stencil attachment, the scissor, and the vertex path.

**All four are eliminated, 2026-10-09, so the list was wrong rather than
exhausted.** Each tried on radeonsi with `llvmpipe` as the clean control and
the GC7000UL as the known positive, so a knob that does nothing can be told
from one that does:

| candidate | variant | radeonsi | llvmpipe | GC7000UL |
|---|---|---|---|---|
| the layer's allocation, never reused | `fresh-output` and friends | 0 | 0 | **clean** |
| the layer's allocation, freed and remade | `churn` | 0 | 0 | **clean** |
| the stencil attachment, test enabled | `stencil` | 0 | 0 | 31 |
| the scissor, enabled over the whole target | `scissor` | 0 | 0 | 31 |
| the vertex path, three attributes and `glDrawElements` | `vertex-path` | 0 | 0 | 31 |
| **all three of those together** | `clip-state` | **0** | 0 | 31 |

The vertex path is the same picture drawn a different way, which is checked
rather than assumed: it reads `[26, 19, 26]` on `llvmpipe`, the same as the
variant it replaces, so a zero there is a stable *correct* frame and not a
stable wrong one.

**Where that leaves it.** The list came from reading the renderer and asking
what the probe lacked, and every item on it is now measured and negative --
including all three clip-and-geometry items at once. So the thing that matters
is not on a list drawn up that way, and the next move is the inversion that
eventually cracked the sampling crash: instrument the **renderer** downward
toward the probe, rather than building the probe upward toward the renderer. A
probe grown toward a renderer only ever finds what the person growing it
thought to add, which is a lesson this document already carries from
`VIV-2`.

### The reduction, from the renderer's side, 2026-10-09

Taking the reduced scene apart one element at a time, on `radeonsi`, each
element removed on its own:

| the scene, minus | worst per channel |
|---|---|
| nothing -- the reduced case | **3** |
| multisampling (one sample) | 0 |
| the layer's advanced blend | 0 |
| the layer's 0.3 alpha (so 1.0) | **8** |
| the advanced blend on the draw inside | 0 |
| the mask blur | 0 |
| the second draw under it | 0 |
| the layer itself | 0 |

And a second round: a layer with neither blend nor alpha is stable, `Difference`
and `Screen` on the inside draw are each as unstable as `Multiply`, and **two**
samples is enough (2 levels).

So what it takes is **multisampling, an advanced blend on the layer, an
advanced blend on a draw inside it, a mask blur, and a second draw under that
one.** The alpha is not among them -- at 1.0 the difference is larger, not
absent -- and the particular advanced mode does not matter.

**Which names what the bare-GLES probe lacks**, and names it from the
renderer rather than from a guess: **a mask blur, and a second draw inside the
layer.** The probe has multisampling and two advanced equations already. Those
two are the first candidates in this investigation that were not thought up by
reading the renderer and wondering.

### And adding them reproduces it, 2026-10-09

| variant | radeonsi | llvmpipe | GC7000UL | Adreno 640 |
|---|---|---|---|---|
| `under-draw` -- a second ordinary draw inside the layer | **4** | 0 | 31 | 0 |
| `renderer-shape` -- that, and a sampling inside draw | **15** | 0 | 0 | 0 |

**`renderer-shape` is the reproduction this document has been owed since the
instability was reduced**: unstable on `radeonsi` and clean on the other three,
which is the condition it set. The three clean drivers also agree on the center
pixel -- `[20, 20, 23]` against `radeonsi`'s `[20, 19, 22]` -- so the frame
`radeonsi` gets wrong is wrong against a quorum rather than against one
opinion. Fifteen levels, byte-identical over five runs, and `glGetError` and
`GL_KHR_debug` are clean throughout.

**The necessary ingredient is the second draw, not the blur.** `under-draw`
alone is four levels; `inside-samples` alone is zero. Adding the sampling draw
on top takes it from four to fifteen, so the blur deepens it rather than
causing it. That is the opposite of what the probe had been built around, and
it is the thing four guessed candidates all missed -- the second draw inside a
layer was never on the list, because reading a renderer prompts questions
about *state* and not about *how many draws there are*.

**So the driver can be named for this**, by the rule this document sets. What
is not yet established is the mechanism; the reproduction is the thing that was
owed, and the ingredient list is now five items long with a control for each.

**A curiosity worth one line, and not more.** `renderer-shape` is *clean* on
the GC7000UL, where `under-draw` shows VIV-5's thirty-one. So a sampling draw
inside the layer avoids VIV-5 as well as deepening the radeonsi defect. Whether
that is a hint about VIV-5 or a coincidence of this scene is unmeasured, and it
should not be read as either until it is.

**A confound that had to be removed first, and it moved four rows.** Run in
one context the cases are not independent: each inherits whatever the one
before it left set, which is the very thing being measured, so a sweep in one
context reports the order as much as the scene. With a fresh context per case
`no layer blend` went from 3 to 0, `inner Screen` from 0 to 3, `two samples`
from 0 to 2, and `plain layer at two samples` from 7 to 0. The table above is
the isolated one, and it repeats byte for byte across three runs.

**Where the variants live, so nobody rebuilds them.** `churn`, `fresh-*`,
`stencil`, `scissor`, `vertex-path` and `clip-state` are all in the C
reproducer in the report repository, which is the one that runs on all four
drivers. The in-tree `probe-the-blend-instability` carries the subset that the
GC7000UL findings rest on -- the ingredient variants, `fresh-*`, `churn` and
`stencil`. The scissor and the vertex path are deliberately only in the C one:
they are negative results and porting them would be work for nothing, but they
exist and should not be written twice.

**The GC7000UL column is what makes those zeros worth anything.** `churn`
turning that board *clean* says the knob reaches the thing VIV-5 is about, and
`stencil` leaving it at 31 says the stencil knob does not disturb it -- so a
zero on radeonsi is a measurement rather than a knob that was never connected.

**And `churn` refines VIV-5.** Deleting the targets and making new ones every
frame is clean, so the state is tied to the framebuffer *object's lifetime*
rather than to its name or its memory -- a recycled name comes back with a
clean slate. That is a cheaper workaround to state than "never delete": an
ordinary create-use-free cycle per frame avoids it.

### Bisecting the reproduction, 2026-10-09

Every `no-*` variant above subtracts from `full`, and `full` is **zero on
`radeonsi`**. So that bisect was run against a scene that never reproduced,
and it could not have named a mechanism whatever it found. The `shape-*`
variants subtract from `renderer-shape`, which does.

One invocation per variant throughout. In a single context the cases are not
independent -- the same confound recorded above -- and a sweep that shares one
context reads `renderer-shape` as **zero**, because the case before it leaves
the state that masks it. Every number below is a fresh process, and the
`radeonsi` column is three runs that agree exactly.

**Necessary. Take any one away and it is clean:**

| ingredient | variant | radeonsi |
|---|---|---|
| multisampling, and so the resolve | `shape-single-sample` | 0 |
| an advanced equation on the inside draw | `shape-no-advanced-inside` | 0 |
| a second draw under it, inside the layer | `shape-no-under-draw` | 0 |
| a layer cleared to something other than black | `shape-black-layer` | 0 |

**Not necessary. It survives without these, smaller:**

| ingredient | variant | radeonsi | bytes of 4,096 |
|---|---|---|---|
| the advanced composite | `shape-no-advanced-composite` | 14 | 318 |
| the mask blur | `shape-no-blur` | **15** | 87 |
| the sampling inside draw | `shape-no-inside-samples` | 4 | 78 |
| *(the reproduction itself)* | `renderer-shape` | 15 | 317 |

**Controls, and none of them explains it:**

| control | variant | radeonsi |
|---|---|---|
| a barrier before and after every draw | `shape-barriers` | **15**, and the same 317 bytes |
| an ordinary equation set before each advanced one | `shape-re-set-equation` | 15 |
| one advanced equation for both draws | `shape-same-equation` | **19** -- worse |
| a depth-stencil attachment, test enabled | `shape-stencil` | 15 |

`llvmpipe` is 0 on all thirteen.

**The barrier explanation is now closed, on evidence.** `barrier-everywhere`
had only ever been run against `full`, which is zero on `radeonsi` -- so it
refuted nothing, and this document's earlier "the control for the obvious
explanation and it fails it" was a control run against a scene with nothing to
control for. `shape-barriers` runs it against the reproduction: a barrier
before and after every draw, and after the resolve, leaves **the same fifteen
levels and the same 317 bytes**. The renderer is not missing a blend barrier.

One caveat on the control that is not `shape-barriers`: `llvmpipe` advertises
`GL_KHR_blend_equation_advanced_coherent` and `radeonsi` does not, so on
`llvmpipe` the probe issues no barriers at all. Its zero is a control for the
*scene*, not for barrier placement. Only `shape-barriers` on `radeonsi` can
answer that, and it does.

**A fourth necessary ingredient, not previously named: the layer's clear.**
With the layer cleared to black the reproduction is clean, and an advanced
equation reading a zero destination is exactly where several of them
degenerate. This also explains the gap this document has been chasing: `full`
clears black, so `full` could not have reproduced it however many other
ingredients it had.

**The blur is not an ingredient at all.** The earlier reading was that it
"deepens rather than causes"; subtracting it from the reproduction leaves
fifteen levels, so it is not required -- what it changes is the extent, 317
bytes down to 87. The same holds the other way for the sampling inside draw:
removing it drops the depth to four but keeps it non-zero.

**So the shape of the defect is four things**, on this driver: a multisampled
layer, an advanced equation, an earlier draw it overlaps, and a destination
that is not zero. That is narrower than the renderer's scene by the blur and
the advanced composite, and it is still not a mechanism -- it is the smallest
scene that does it.

**Two rows coincide with variants that already existed, and agree with them.**
`shape-no-inside-samples` is ingredient-for-ingredient `under-draw`, and both
give four levels and 78 bytes; `shape-no-under-draw` is what the section above
calls `inside-samples`, a name no variant in the probe actually carries, and
both are zero. The agreement is worth having -- the two were written
independently -- and the missing name is worth knowing about before someone
greps for it.

### Where the first instability is: partial coverage, 2026-10-12

The bisect above names four ingredients and says plainly that it is "still not
a mechanism -- it is the smallest scene that does it". Two measurements it did
not take get most of the way there, and both are ones this document has learned
to take first: read the **value** rather than the delta, and ask **which
pixels** differ rather than how many bytes.

**Which frame is wrong.** The reproduction's worst difference is at (7,2), and
with the blur subtracted at (5,2). There:

| | frame 1 | frames 2 on |
|---|---|---|
| `radeonsi` | `[29, 29, 29]` | **`[44, 39, 34]`** |
| `llvmpipe`, every frame | `[30, 30, 30]` | `[30, 30, 30]` |

So **frame one is correct** -- one level off `llvmpipe`, which is rounding --
and every frame after it is wrong. That is the same orientation as VIV-5 and
the opposite of what "unstable" suggests, which is why it is worth stating:
the renderer's first frame of a scene is right and its later ones are not.

The error is *warm* where the correct answer is neutral, and
`[44, 39, 34]` minus `[30, 30, 30]` is `(14, 9, 4)` against a source color in
the ratio `3 : 2 : 1`. So the later frames carry **extra source contribution**
rather than corruption.

**Which pixels.** `MAP=1` draws them. With the blur subtracted -- the variant
that keeps all fifteen levels in 87 bytes -- it is an outline and nothing else:

```
  ................................
  ................................
  ...###############..............
  ................................
  ..#.............................
  ..#.............................          (fourteen more rows like it)
```

The overlapping draw spans 2.56 to 17.92 in both axes, so **row 2 and column 2
are its partially covered pixels** -- and they are the only ones that differ.
An interior pixel is exact on every frame: (10, 10) reads `[25, 25, 25]` on
`radeonsi` for frame one and for every frame after.

**So the blend arithmetic is right and the partial coverage is not.** A defect
in the equation would move the interior, and the interior does not move. What
moves is the contribution at pixels where only some samples are covered, from
the second frame onward.

**That is what the four ingredients were describing.** Multisampling is
necessary because there are no partial samples without it. The second
overlapping draw is necessary because it is what has an edge inside the layer.
The advanced equation is necessary because it is the path that mishandles
them. And the non-black layer clear is necessary for a reason the bisect could
only state as a fact: with a zero destination the wrong contribution and the
right one compute to the same number, so the defect is invisible rather than
absent.

**The asymmetry is the geometry, and it is no longer unexplained**, 2026-10-13.
Only the *top* row and the *left* column differ, not the bottom row or the right
column -- and the reason is that those two edges are not partially covered at
all once samples are counted, though they are at pixel resolution.

The rect spans 2.56 to 17.92. Within the near pixel the covered part is the
fraction 0.56 to 1.0; within the far one it is 0.0 to 0.92. Those are not
equivalent. At four samples, two of the four sample offsets fall above 0.56 and
**none** fall above 0.92, so the near edge has uncovered samples and the far
edge has none. A fully covered pixel is an interior pixel, and interior pixels
are exact.

`FAR=` on `probe-the-blend-instability` moves that far corner, which is what
turns the explanation into a measurement. Sweeping it, at three runs a point:

| fraction of the far pixel | bytes differing | samples covered on that edge |
|---|---|---|
| 0.0 -- 0.12 | 297 | 0 -- the pixel is not drawn |
| 0.13 -- 0.37 | 529 | 1 |
| 0.38 -- 0.62 | **714** | 2 |
| 0.63 -- 0.87 | 600 | 3 |
| 0.88 -- 1.0 | 317 | 4 -- fully covered, nothing differs there |

**Five plateaus, so four thresholds, which is what four samples predicts.**
Bisected to a hundredth, they sit between 0.12 and 0.13, 0.37 and 0.38, 0.62
and 0.63, and 0.87 and 0.88 -- so the sample offsets are **0.125, 0.375, 0.625
and 0.875**, the standard four-sample pattern, recovered from outside the driver
through nothing but the byte count of a two-frame difference. The reduced
scene's 17.92 sits in the top plateau and 18.0 gives the same 317 bytes, which
is the control: a far edge that is already fully covered behaves exactly like
one that is pixel-aligned.

So the scene reproduced the defect on two of its four edges by accident of where
its corners landed, and `FAR=17.5` makes all four edges differ.

**The block shapes are the blur, and that was checked rather than asserted.**
The differing pixels form nine-wide columns but one-tall rows, which is the
nine-tap mask blur stepping one texel horizontally: it reaches four pixels
either side along its own axis, so a vertical edge spreads and a horizontal one
does not. `BLUR=v` transposes the taps, and the map transposes exactly --
nine-tall rows and one-wide columns, the differing region turning from rows 2
to 17 by columns 0 to 21 into rows 0 to 21 by columns 2 to 17.

`AT=x,y` and `MAP=1` on `probe-the-blend-instability` are the instrument, and
they are worth reaching for before another ingredient is added: a count of
differing bytes cannot tell an outline from a filled shape, and a delta cannot
tell which of two frames to trust.

**The second half of that sentence is now paid**, 2026-10-13: the reference can
say, and the wrong value names its own source.

**Everything in the scene is gray except one thing.** The layer clears to mid
gray, both draws are black, and the only non-gray operand is the texture the
blurred draw samples -- filled `0.75, 0.5, 0.25` once and never touched again.
At (7, 2) frame one reads `[29, 29, 29]` and frame two `[44, 39, 34]`, an excess
of `(15, 10, 5)`, which is 20/255 of `(191, 128, 64)` -- that fill, to the level.

**Narrower than it was first written.** This entry said "a correct pixel here is
gray, and the wrong one is not", which is too broad: the composite samples that
texture as well, so a correct pixel is gray only where the texture contributes
nothing. The reference reads `[20, 20, 23]` at the center, legitimately not
gray. The gray test holds at (7, 2) and the reference confirms it there, which
is what the comparison below rests on -- not on the general claim.

**`COV=r,g,b` makes it causal rather than arithmetic.** Changing the fill moves
the excess with it, per channel and in proportion:

| `COV` | frame 1 | frame 2 | excess |
|---|---|---|---|
| `0.75,0.5,0.25` (as found) | `[29, 29, 29]` | `[44, 39, 34]` | `(15, 10, 5)` |
| `1,0,0` | `[29, 29, 29]` | `[48, 29, 29]` | `(19, 0, 0)` |
| `0,0,1` | `[29, 29, 29]` | `[29, 29, 48]` | `(0, 0, 19)` |
| `0.5,0.5,0.5` | `[29, 29, 29]` | `[39, 39, 39]` | `(10, 10, 10)` |
| `1,1,1` | `[29, 29, 29]` | `[48, 48, 48]` | `(19, 19, 19)` |
| `0,0,0` | -- | -- | **no difference anywhere** |

Channel-isolated, linear in the fill, and gone when the fill is zero. **So the
wrong contribution is the sampled texture and nothing else.**

**And frame one does not depend on that fill at all** -- `[29, 29, 29]` in every
row above. That is the sharp statement of the defect, because it is a draw that
*samples* the texture: at a partially covered pixel the first frame takes
nothing from it, and every frame after takes about nineteen levels per channel
at full fill.

**Which one is wrong is a question for the reference, and it answers.** The same
binary under `LIBGL_ALWAYS_SOFTWARE=1`:

| driver | (7, 2), every frame |
|---|---|
| `llvmpipe` (LLVM 22.1.8) | `[30, 30, 30]`, stable across four frames |
| `radeonsi`, frame 1 | `[29, 29, 29]` -- one level off the reference |
| `radeonsi`, frames 2 onward | `[44, 39, 34]` -- **fourteen levels off** |

**Frame one is the correct one.** It agrees with the reference to within the
level of rounding two drivers differ by anyway, and frames two onward do not.
So this is not a first-frame artifact that settles down; it is a correct first
frame followed by wrong ones, which is the opposite of how a warm-up reads.

**One instrument defect found in the doing.** The per-frame readout was labeled
`center` whether or not `AT` had moved it, so a value read at (7, 2) printed
under a word meaning (16, 16). It now prints `at (x,y)` with the coordinates it
used. The reading above was checked against `AT=10,10`, which gives
`[25, 25, 25]` -- the interior value this document already recorded -- before
any of it was believed.

### The state is DCC for MSAA, and two families are ruled out, 2026-10-13

What carries the difference between frame one and the rest. Three answers, two
of them negative, and the negatives took the obvious candidates off the table.

**Not any render target.** `shape-fresh-layer`, `shape-fresh-resolved`,
`shape-fresh-output` and `shape-churn` -- the `fresh` and `churn` ingredients
asked of the scene that reproduces, rather than of `full`, which is zero here
and can answer nothing. All four read `[29, 29, 29]` then `[44, 39, 34]`, the
same as the unchanged scene. **`churn` deletes and remakes all three targets
every frame and does not help.**

**Not shader compilation.** `AMD_DEBUG=nooptvariant`, `mono`, `usellvm` and
`nooptvariant,mono` -- disabling optimized variants, forcing old-style
monolithic shaders, and swapping ACO for LLVM. All four identical to baseline,
so the defect is not in the compiled shader.

**It is DCC for MSAA.** Of nine `AMD_DEBUG` options tried, exactly two move it,
and `nodccmsaa` is the minimal one:

| `AMD_DEBUG` | frames 1 to 4 at (7, 2) |
|---|---|
| *(none)* | `[29,29,29]` then `[44,39,34]` thrice |
| **`nodcc`** | `[44,39,34]` **four times** |
| **`nodccmsaa`** | `[44,39,34]` **four times** |
| `nodccclear`, `nodccstore`, `nofmask`, `forcegfxblit`, `forcecomputeblit`, `forcefastclear` | as baseline |

Three repetitions each: `nodccmsaa` is **0 levels and 0 bytes** across four
frames, every time, against 15 levels and 317 bytes for baseline.

**Which turns the instability inside out.** Against the reference, per pixel:

| pixel | `llvmpipe` | `nodccmsaa` | frame 1 | frames 2+ |
|---|---|---|---|---|
| (7, 2) edge | `[30,30,30]` | `[44,39,34]` | `[29,29,29]` | `[44,39,34]` |
| (2, 2) corner | `[39,39,39]` | `[45,43,41]` | `[39,39,39]` | `[45,43,41]` |
| (2, 10) edge | `[30,30,30]` | `[31,30,30]` | `[29,29,29]` | `[31,30,30]` |
| (10, 10) interior | `[26,26,26]` | `[25,25,25]` | `[25,25,25]` | `[25,25,25]` |
| (16, 16) center | `[20,20,23]` | `[20,19,22]` | `[20,19,22]` | `[20,19,22]` |

**Frame one matches the reference everywhere**, and `nodccmsaa` matches frames
two onward everywhere. So the wrong value is this driver's ordinary answer at a
partially covered pixel, and DCC for MSAA is what produces the right one on a
target's first use. **This is not an unstable renderer settling down; it is a
consistent disagreement that DCC hides once.** Turning DCC off does not fix it,
it removes the one frame that was correct.

**And one tension, recorded rather than smoothed over.** If the mechanism were
fresh DCC metadata per target, then `shape-fresh-layer` -- a brand-new
multisample layer every frame -- should read correctly on every frame. It does
not. So whatever DCC-MSAA state this depends on is not reset by allocating a new
target, and nothing here has established what it is or why one frame per process
gets it. The knob is identified; the mechanism behind the knob is not.

### Export describes every plane now, 2026-10-14

The gap the import found is closed. `export_texture` described plane zero only,
so importing this device's own export was refused --
`ERROR_INVALID_DRM_FORMAT_MODIFIER_PLANE_LAYOUT_EXT` -- and the round trip had
to be tested at a forced LINEAR.

**The plane count is a property of the format *and* the modifier**, not the
format alone: the same `ARGB8888` is one plane linear and two under AMD's DCC,
where the second holds the metadata. `VkDrmFormatModifierPropertiesEXT` carries
it and the modifier query here had been discarding it, which is why export
described half a layout for as long as it did.

Export now asks for the count and walks `MEMORY_PLANE_0..n_EXT`, handing out one
descriptor per plane -- duplicates onto the one allocation, since the planes live
at offsets within a single dma-buf. Import requires the count to match what the
modifier declares, and says so in its own words rather than letting Vulkan refuse
opaquely.

**Measured at the layout the device chooses for itself:** modifier
`0x20000000056bb03`, described in **two** planes, imported, drawn into, every
texel correct. Reverting export to plane zero fails it with `this modifier
declares 2 memory plane(s) and 1 were described`.

The test pins no modifier on purpose: a device that prefers linear runs the same
path with one plane, which is the case that must keep working.

### The Pi 5 proves the GBM path, 2026-10-19

The board the other three could not be. `v3dv` both imports a dma-buf and draws,
which is the pair nothing else on this bench has, so `with_gbm` is testable end
to end for the first time.

**The export suite is eight of eight**, including the round trip at the layout
the device picks for itself: modifier **`0x0700000000000006`**, which is Broadcom
UIF and *tiled*. Every round trip recorded before this one was linear -- on the
workstation because RADV's DCC needed the multi-plane work first, on the Radxa
and the SA8155P because neither could import at all. So this is also the first
non-linear import this renderer has done anywhere.

**The whole `kms.rs` suite is nine of nine**, and that is both paths on one
board:

| | |
|---|---|
| the direct path | `a_rendered_frame_reaches_a_real_display_controller`, driving `card1` at 800x1280 |
| the GBM path | a ring of three at 800x1280, presented, and the display took the allocation |
| pacing, incidentally | 54 flips over 53 blanks, **missed 0**, one CPU wait |

GBM allocated at modifier `0x0` where the renderer's own export prefers UIF,
which is the arrangement this path exists for: the allocation is made on the
display's device, so it is made in a layout the display accepts.

**And a defect of mine that only a one-mode connector could find.** The ring test
skips its resize where a connector offers a single extent, and that skip returned
*before* `PresentTarget::destroy`. On this workstation every connector offers
several extents, so the line never ran; the Pi 5's DSI panel offers exactly one,
and the run left four frames in flight and the ring's textures undestroyed --
reported as a pipeline and a render pass still in use by a command buffer at
`vkDestroyDevice`. A skip that forgets its teardown looks like a driver fault in
the log and is not one. Fixed, and nine of nine is after the fix.

### And the SA8155P cannot answer it either, 2026-10-14

Looking for a board whose renderer *imports*, since the Radxa's does not. The
SA8155P is reachable over `adb`, runs glibc rather than Android, and has a
vendor Vulkan driver rather than Mesa.

It gets further than the Radxa and still cannot answer the question. The
`emblema-hal-vulkan` export suite there is **five of eight**, and what fails is
not import:

```
submit: create_graphics_pipelines: ERROR_UNKNOWN
```

**The driver cannot create this renderer's graphics pipelines at all**, so no
test that draws can run -- including `an_exported_image_can_still_be_rendered_into`,
which predates all of the GBM work and touches neither import nor allocation. So
this is the board's state rather than anything the import changed.

What does work there is the half that does not draw. It exports, and it picks
UBWC when offered the choice: `0x0500000000000001`, described in one plane. The
modifier plumbing is sound on a vendor stack; the pipeline is not.

One hint recorded without a conclusion: `vkCreateDevice` prints
`Unknown struct with type 0x30 provided to vkCreateDevice`, so this 1.1-era
driver does not recognize something in the chain handed to it. Whether that is
the same cause as `ERROR_UNKNOWN` from pipeline creation is not established here,
and the two could be unrelated.

**So the fleet still cannot prove `with_gbm` end to end.** *(Wrong by one board
-- see the entry above. The Pi 5 proves it. The three readings below are each
still true of their own board.)* Three boards, three
different reasons: the Pi family allocates for itself so the path is not the only
one there, the Radxa needs the path and has no device that imports, and the
SA8155P imports nothing because it draws nothing. The proof needs a board whose
renderer both imports *and* draws, and this bench has not got one.

### The board that needs the GBM path cannot use it, 2026-10-14

The run this workstation structurally could not do. A Radxa Zero 3 is where
`DrmScanoutTarget::new` refuses, so `with_gbm` is the only path -- which makes it
the only place the dispatch and the builder are under test at all. Its own census
says so:

```
skipping: this device cannot allocate its own scanout buffers; use
          DrmScanoutTarget::with_gbm, behind the `gbm` feature
```

**And the GBM path cannot run there either.** Three devices, none able to import
a GBM buffer:

| device | what it says |
|---|---|
| PanVK, with the opt-in | `dma_buf.import` is **false** -- refuses at the door |
| lavapipe, Mesa 24.2 | `import: true`, then `ERROR_INVALID_EXTERNAL_HANDLE` |
| Rockchip (display) | cannot allocate; it is why the path exists |

So lavapipe **advertises dma-buf import and refuses a real buffer** -- this
document's standing lesson arriving again: an extension is not a capability, and
trying it is the only way to know. The tests probe rather than trust the flag,
and skip with the driver's own words.

**Two defects found by running it, one of them mine.** The first run aborted:

```
fatal runtime error: IO Safety violation: owned file descriptor already closed
```

`gdb` on the board put it in `import_texture`, dropping the descriptor list on an
error path. The cause is that **lavapipe closes the descriptor on a *failed*
import**, which the specification does not allow -- a failed import does not
transfer ownership -- so the `OwnedFd` closed it again and `std` aborted. The fix
is mine either way: ownership of every descriptor is released *before*
`vkAllocateMemory` rather than after it succeeds, so neither outcome can
double-close. A leaked descriptor down a path already returning an error is the
lesser bug, and it cannot abort.

The second: the driver logs its own refusal through the debug messenger, from
`lvp_device.c`, so a test that skipped correctly still failed when its context
went out of scope. `ValidationLog::acknowledge` exists for that, and its
documentation says what it is not -- anything cleared has to have been reported
where a reader sees it, which here is the skip message quoting the driver.
Otherwise the error is merely hidden, which is what the drop-time check prevents.

**Result:** `kms.rs` is **nine of nine** on that board, with the GBM path named
in the census as unavailable rather than silently absent. What remains unproven
is the thing the board was run for -- that `with_gbm` allocates and presents on a
device that cannot allocate for itself -- because no Vulkan device on this board
imports. That needs a board whose renderer does -- **and the Pi 5 is one**, which
this entry had no reason to expect and did not check. See the entry above.

### The GBM ring presents, and what this machine cannot tell about it, 2026-10-14

`DrmScanoutTarget::with_gbm` builds a ring whose buffers GBM allocates. Each
slot owns its `Allocated` alongside the texture and the framebuffer, because it
owns the memory those two are views of; `PresentTarget::destroy` releases the
framebuffer and destroys the texture before the slot goes, so the drop order is
right by construction. `reconfigure` dispatches: a GBM ring rebuilds through
GBM, since sending it down the renderer-allocated path would ask a device that
cannot allocate scanout buffers to do exactly that, and the failure would arrive
at the `present` after the call that asked -- the shape of the defect that
writing the resize storm found.

Measured on `card0`: a ring of three at 1024x768, four frames presented, resized
to **4096x2160**, four more, resized back, destroyed. Validation clean.

**What this machine cannot tell**, and it is most of what is worth saying. This
workstation's renderer *can* allocate its own scanout buffers, so both paths
present and resize identically from outside: every assertion in that test would
pass on a target that had quietly taken the renderer-allocated path. So
`allocates_through_gbm()` exists and is asserted -- it is the one line that says
which path is under test. Forced to return `false` and the test fails, which is
how it was chosen.

Even that does not say which *builder* filled the slots. A target could report
GBM and have been filled by `build_ring`, and on a device that can allocate the
pixels would be identical. The run that distinguishes it is one where `new`
refuses -- a Radxa Zero 3, whose Rockchip controller says exactly that -- and
that is a board run this entry does not have.

**Two things found by running it rather than reading it.** The first version
ended without `destroy`, and the validation layer reported three images and
three memories outliving the device: exactly the final ring. Before that it
reported a pipeline and a render pass destroyed while a command buffer still
referred to them, because the frames submitted at 4096x2160 were still executing
when the test returned. And a claim written here in between -- that
`DrmScanoutTarget` had no teardown to call -- was **wrong**: `PresentTarget` has
`destroy`, which every other target test in the file already called. The grep
that missed it looked for `pub fn destroy` in one file; the method is a trait
implementation.

### GBM allocates and the renderer draws into it, 2026-10-14

The path is closed. `drmkit-gbm` 0.1.1 from the registry, at
`default-features = false` so `drmkit-core` stays out -- it would bring a second
`drm` surface this crate already has its own view of, which is what
`GbmDevice::from_fd` was asked for. libgbm is opened at run time, so this adds
no build dependency and `deny.toml` is unaffected: the workspace's own
dependency test still passes with the crate in the graph.

**The seam is one defaulted method.** `ScanoutOutput::device_fd()` returns an
`Option<BorrowedFd>`, `None` by default -- the truth for a stand-in output, which
has no card and therefore no GBM path -- and `KmsOutput` returns its device's.
`std` types rather than this crate's or `drm`'s, so implementing the trait
outside the workspace stays possible.

**Measured on `card0`:**

| | |
|---|---|
| GBM allocated | 1024x768, `AR24`, modifier `0x0` |
| the renderer | imported it and drew into **every** texel |
| the display | took the same allocation as a framebuffer |

Two descriptors onto one allocation, because ownership of a descriptor
transfers to whoever imports it and `gbm_bo_get_fd` hands out a new one per
call. The modifier is read back rather than assumed, since a driver may answer
a constrained request with a layout outside the list.

**And the check that matters is the kernel's, not the pixels'.** This is the
part worth keeping. Rendering into the imported image and reading it back
**cannot** catch a stride stated wrongly: the draw and the readback both go
through the layout this code declared, so the error cancels and every texel
comes back perfect. Measured -- doubling the stride in `describe()` passes the
pixel check over a 1024x768 buffer.

What catches it is `drmModeAddFB2`, which validates a stride against the
buffer's size and refuses:

```
add_planar_framebuffer: Invalid argument (os error 22)
```

So the display half of that test **asserts** rather than skips. It had been
written to skip on any failure, which is the fail-open: the one independent
check in the test was being swallowed. It now skips only where the driver
substituted a layout the display never advertised, which is a real and
different thing, and fails where the display refuses a format and modifier it
does advertise.

**And the dependency is behind a feature, for a reason the ban list did not
catch.** `drmkit-gbm` declares `rust-version = 1.94.1`; this workspace publishes
`rust-version = "1.85"`, and CI holds that promise with
`rustup run 1.85 cargo check --workspace --all-targets --locked`. Adding the
dependency outright fails it:

```
error: rustc 1.85.1 is not supported by the following package:
  drmkit-gbm@0.1.1 requires rustc 1.94.1
```

A dependency has **two** published promises to satisfy here, not one. The ban
list was checked first and passed; the MSRV was not, and it is the one that
failed -- the version was visible in `cargo info` the whole time. So `gbm` is an
optional feature: the default build keeps 1.85, and a caller who wants the path
opts into it along with the newer toolchain it needs.

`cargo xtask verify` turns the feature on, because the toolchain it runs under is
pinned at 1.94.1 and because a feature the gate never enables is a feature
nothing tests -- which is what `gate.rs` already says about its own matrix.
Without that line the path would compile nowhere and its test would run nowhere.

**Still absent:** the ring. This proves a GBM buffer can be allocated, imported
and scanned out; `DrmScanoutTarget` still refuses where the renderer cannot
allocate, because its slots hold a texture and a framebuffer and a GBM ring's
slots must also own the `GbmBuffer` -- dropping that while either refers to the
memory is the one way to use this wrongly.

### The GBM path needed an import, and export turns out to be single-plane, 2026-10-14

Adopting `drmkit-gbm` looked like a dependency decision. It is not: the
dependency was never the blocker.

`DrmScanoutTarget::new` refuses with "this device cannot allocate its own
scanout buffers; use the GBM path", `capabilities.rs` models that path
(`import_only_devices_still_support_scanout`, and `supports_scanout()` is true
for an import-only device), and `ExternalImageDesc`'s own doc says it exists
"from day one for the sake of the DRM path" so "the renderer must be able to
draw into images it did not allocate -- buffers GBM made". **Nothing
implemented it.** The HAL had `create_exportable_texture` and `export_texture`
and no import at all; both backends carried only the extension *names* for
capability reporting -- GLES has `EGL_EXT_image_dma_buf_import` as a constant,
Vulkan's `external.rs` had no `ImportMemoryFdInfoKHR`.

So a GBM buffer could reach KMS through `import_dmabuf` while the renderer
still could not draw into it, which is the ring's whole purpose. `import_texture`
is now on the HAL, defaulted to `Unsupported` like its two neighbors, and
implemented for Vulkan: explicit modifier rather than a list, memory type from
`VkMemoryFdPropertiesKHR` intersected with the image's requirements rather than
a property search, dedicated allocation, and the descriptor released from
`OwnedFd` only once `vkAllocateMemory` has taken it.

**And trying to import found something in the export path.** Round-tripping
this device's own export is refused:

```
create_image (imported): ERROR_INVALID_DRM_FORMAT_MODIFIER_PLANE_LAYOUT_EXT
exported 1 plane(s), modifier 0x20000000056bb03
```

That modifier is AMD DCC, which has **two** memory planes. `export_texture`
queries `MEMORY_PLANE_0_EXT` only and returns `vec![one plane]`, so an image
RADV allocated for sharing is exported with half its layout described. **This is
pre-existing and not the import's fault**, and it was latent rather than
observed because no board on this bench scans out a non-linear modifier and
LINEAR has one plane -- but on a device that does, the descriptor handed to
`import_dmabuf` would be incomplete.

> **Closed the same day.** Export describes every plane the modifier declares
> now, and import requires the count to match. See *Export describes every
> plane now* above. The round trip no longer has to be forced to LINEAR.

The round trip is now tested at whatever layout the device prefers, and
separately at a forced **LINEAR**, which is what GBM returns on every
board here and therefore the case the GBM path needs. The test draws into the
imported image and reads **every** texel back, which is not fastidiousness: the
first version checked `pixels[..4]`, and doubling `row_pitch` on import passed
it -- a stride stated wrongly moves later rows and leaves pixel zero perfectly
green. Checking the whole image fails that mutation, which is how the assertion
was chosen.

**Not claimed:** that the memory-type intersection is exercised. Ignoring
`VkMemoryFdPropertiesKHR` entirely still passes here, because this device's
image requirements and its dma-buf's permitted types coincide. It is
correctness by construction against a device where they do not, and nothing
here demonstrates it.

### The second instability never needed the other frame, 2026-12-06

`a_generated_scene_survives_other_frames` turned the gate red on a seed
again (#422), on the development host: `radeonsi` on a Raphael integrated
GPU, Mesa 26.2.8. A single-sample subject rendered one level differently
after one multisampled frame, at two pixels of 16,384, and neither predicate
excluded it. The subject has a layer with no blur and a draw with a mask
blur blending `Overlay`; the second predicate, `reaches_the_multisample_leak`
as it was then, looked for a layer's blur. With the seed the test failed
three runs of three, and the same at `f860463` and `440d0d7`, so nothing of
that day's changes made it.

This entry went through three readings, and the first two are recorded
because each was written down as a result before a review took it apart.

**First reading: the same leak by a mask blur.** Taking parts out of the
other frame, with
`crates/emblema-testkit/examples/ablate-the-late-variant.rs`, read zero each
time, which looked like the table of #180 again: multisampling, an advanced
draw, an advanced layer.

**It was time.** The example takes `WAIT_MS`, a wait before the subject's
second render. Runs of it in which the first repeat differs, of eight:

| | no wait | `WAIT_MS=60` |
|---|---|---|
| as found | 8 | 8 |
| the other frame at one sample | 0 | **8** |
| the other frame an ordinary rectangle, at four samples or one | 0 | **8** |
| the other frame without its layer, or with either blend `SrcOver` | 0 | **8** |
| the subject with **nothing** between its two renders | 0 | **8** |
| the subject of #180 with nothing between | 0 | **8** |

With no wait every way of weakening the other frame reads zero. With sixty
milliseconds every one of them differs, and so does the subject with no
other frame at all. Stepping the wait on the subject alone, eight runs
each: none at 0, 5 and 10 ms, all eight at 14, 20 and 30, and a later
review read five of eight at 12. One review read it earlier, three of eight
at 5 ms and all eight at 10, and nobody reproduced that. The no-wait column
is a race with the change and is not a fixed number: `as-found` has read 15
of 16 as well as 16 of 16, and it counts the first repeat only, where with
no wait a later repeat has differed in its place.

What clears it is what cleared the case of #180:

| | `as-found` differs |
|---|---|
| *(nothing)* | 16 of 16 |
| `radeonsi_inline_uniforms=false` | 0 of 16 |
| `AMD_DEBUG=nooptvariant` | 0 of 16 |

and `llvmpipe` reads zero on every variant. It is the later render that is
wrong: the two pixels read 72 in blue the first time and 71 after, and
`llvmpipe` reads 72 both times. So the reading is that the driver compiles
its inline-uniforms variant of the subject's program on another thread,
draws with the plain one until the variant is ready, and the variant is of
the kind the entries below trace for the hard-light arm. That is inferred from the wait, the two knobs
and the first repeat alone differing; nothing here watches the compile
finish.

**And this is the case of #180 as well.** The entry of 2026-10-09 below
names the second instability a frame-loop defect on the strength of a
control, the subject twice with nothing between being exact; that control
passes because two renders 2 ms apart are both before the change. The entry
of 2026-10-13 that has the same control failing six of six with no change
to the tree is the same thing on a day the compile won. "A multisampled
frame leaves state a single-sample frame reads" is not what happens.

**Second reading: a predicate on the subject alone.** With the other frames
out of it, the subject's own parts were taken out with the wait in. No
layer: 0 of 8. No mask blur: 0 of 8. Its draw swept through the eleven
advanced modes: `Overlay` and `HardLight` 6 of 6, the other nine 0 of 6. So
the predicate became a layer, a blur of either kind, and the hard-light arm,
and 600 generated cases passed with a 40 ms wait and 600 with 100 ms.

**That was wrong too, and for a reason worth more than the predicate.** A
second review ran the property wider and surveyed generated scenes one
context each at 60 ms. Three that the predicate let through, each stable
with no wait and each cleared by the same two knobs:

| `also-` in the example | what it lacks | no wait | `WAIT_MS=60` |
|---|---|---|---|
| `no-layer` | a layer, and `Overlay`: its one advanced blend is `Multiply` | 0 | 8 |
| `split` | a layer; the blur is on one draw and `Overlay` on another | 0 | 8 |
| `difference` | `Overlay`: a layer, a mask blur, and `Difference` | 0 | 8 |

The review reports the first of them failing the property with no wait,
given the other frame it was generated with, 24 runs of 24; the example
has it alone, and nothing in the tree has that other frame. The third was
found by the property itself at 60 ms after 2,119 cases, which is why 600
passing showed nothing: at the rate below, 600 cases pass far more often
than not with the escapes there.

The review's survey, single-sample scenes at 60 ms, by its own count and
not reproducible from the tree:

| | scenes | differ |
|---|---|---|
| named by that predicate | 1,695 | 1 |
| an advanced blend and a blur, not named | 3,272 | 2 |
| neither | 7,581 | 0 |

The predicate named scenes that differ at the rate of the ones it let
through, about six in ten thousand, and skipped 12% of all generated cases
to do it, counted over 40,000 without a device. The only condition those
numbers support is any advanced blend with any blur, which is 35% of
them.

**A zero in an ablation of this does not name an ingredient.** The
difference is rounding at a few pixels, two in #422's case and fifteen in
#180's, so changing any value can clear it. The subject of #422 reads zero
without its layer and `also-no-layer` has none; zero with `Multiply` and
`also-no-layer` has nothing else. The review reports it reading zero with
its mask blur's style `Solid` or `Outer` as well, which no reading of this
would call an ingredient. The mode sweeps in the entry below have
the same weakness: "one equation, not advanced blending" is what one scene
showed, and `Multiply` and `Difference` do it in other scenes under the same
two knobs.

**What the test does now is look and not predict.** When the subject
differs from itself across other frames on GLES, `fresh_contexts_draw`
makes a new context, renders the subject in it once and drops it, three
times over, and asks whether every one of those renders is the later one to
the byte. If so, no frame was needed to get there; if any is not, the
property fails. Both predicates for this are gone, so the 3% of the
generator the first one skipped is run again;
`reaches_the_gles_instability`, which is the first instability and a
different thing, stays.

It rests on something measured and not promised: with the context that
drew the later render still alive, a new context on `radeonsi` draws the
later way on its first render, and goes on doing so. A review surveyed
eight new contexts one after another and they agreed on every scene of this
kind; with the first context dropped beforehand, a new one shows the early
render and then the late. That Mesa shares the compiled variant among live
contexts is the inference. Where a driver does not, the check does not
excuse and the property fails, which is the safe way for it to be wrong.

**It took three forms to get a check that does not excuse state**, and the
measure each time was the mutation `frame_loop.rs` records, both of the
GLES backend's scissor resets removed, with the property's assertion
turned into a count:

| the check | differences over two levels | excused |
|---|---|---|
| the subject over and over in one new context, for a second | 171 in 603 cases | 11 |
| one render per new context, retried for a second | 486 in 2,000 cases | 11 |
| three new contexts, every one, no retry | 368 in 1,500 cases | **0** |

The first is a frame loop of its own: a subject that leaves state for its
own next frame arrives at the leaked render there. A subject of one clipped
rectangle after one unclipped frame differed by 255 levels at 14,848 pixels
and was excused. The second fails differently. Where a frame leaves part
of its target unwritten, what a new context reads there is memory the
driver recycles, the check's own earlier contexts included, and new
contexts' first renders were seen alternating between the two images with
a period of two or three. Some sixty tries in a second find the one that
matches: ten of those eleven were excused on a retry. The recycling is the
review's inference; the alternation is what it recorded. The third has no
retry, and one disagreement is a failure. In that last run one difference
of two levels or less was not excused either, and under the mutation there
is no telling a small leak from this defect, so the wide runs below are
what say the defect itself is still excused.

**What it does not excuse and should.** Variants are per program and land
at different times. A scene built by hand from #422's subject and
`also-difference`'s layer has three renders, the second at about 9 ms and
the third at about 14, and when the later render is the middle one a new
context has already passed it: not excused, 98 times of 98, measured on
the first form and true of all three. The generator would need two draws
that each flip in one scene, which at the survey's rate is something like
one case in a million.

`FRAME_LOOP_WAIT_MS` puts the wait in the property's own renders, and only
there, and `FRAME_LOOP_CASES` sets how many it runs, so it can be run wide
with every case after the change and none of it a race.
`a_mask_blurred_overlay_changes_once_the_variant_lands` holds #422's case
under the bound of two levels with a wait of its own, and checks that new
contexts draw it the later way. The seeds of #422 and of the third scene
above are in `frame_loop.proptest-regressions`; at default settings #422's
reaches the check nearly every run and the other only on a slow one.

What the wide runs show is narrower than their size. On the last form the
property passes 4,000 cases with `FRAME_LOOP_WAIT_MS=60`, 2,000 with 14
and 2,000 with 30. At the survey's rate that is a handful of new scenes of
this kind in 8,000 beside the saved seeds, which run first each time; a
review's 9,000 cases at six waits from 0 to 30 ms met one. So they show
that nothing else in the generator differs on GLES and that no scene of
this kind they met went unexcused, and the evidence that the kind is
excused is the seeds and the `also-` scenes.

The entries below from 2026-10-09 to 2026-10-15 that speak of a frame-loop
defect, of state accumulating, or of what the other frames must hold are
this, read the first way. Two carry a note; the rest are left as written,
and so are the headers of `probe-the-layer-composite` and
`probe-the-blend-instability`, which call it the second instability's
frame loop and its one equation.

What this does not cover: only `radeonsi` was measured. The Pi 4, the
RK3566, the BeaglePlay and the i.MX were not run with the wait.

### The variant is the hard-light arm of Mesa's own blend lowering, 2026-10-14

The entry below left the search seventeen wide and said the key could not
narrow it. The key can: what was compared was the **source hash**, and the
whole `SHADER KEY` carries five more fields.

| | distinct source hashes | distinct whole keys |
|---|---|---|
| `ps,asm` | 5 | **12** |
| `ps,asm,nooptvariant` | 5 | **7** |

The five extra keys are the optimized variants, and they are of two kinds:

| source | shader | what makes it a variant | compiles |
|---|---|---|---|
| `0x10acddac` | GLSL9 | `opt.prefer_mono = 1` | 7 |
| `0x65650582` | GLSL10 | `opt.inline_uniforms = 1 (0x3)` | 8 |
| `0x65650582` | GLSL10 | `opt.inline_uniforms = 1 (0xa)` | 7 |

**A knob separates the two kinds, and it is not an `AMD_DEBUG` one.**
`radeonsi_inline_uniforms` is a driconf option and Mesa reads driconf options
from the environment, so `radeonsi_inline_uniforms=false` turns off uniform
inlining alone and leaves `prefer_mono` compiling. With it:

| | `as-found` nonzero |
|---|---|
| *(nothing)* | **15 of 16** |
| `radeonsi_inline_uniforms=false` | **0 of 16** |

Eight `prefer_mono` variants are still compiled in that run. So the miscompile
is an **inline-uniforms variant of GLSL10**, and GLSL9's monolithic variant is
not it -- which is seventeen down to one shader and one optimization.

**And GLSL10 is not one of this renderer's shaders in the way the entry below
assumed.** GLSL9 and GLSL10 are the *same* source: `with_advanced_blend` takes
the fragment source and injects two lines, `#extension
GL_KHR_blend_equation_advanced : require` and
`layout(blend_support_all_equations) out;`. What the second one gains, from the
NIR:

| | GLSL9 | GLSL10 |
|---|---|---|
| default uniform block | `vec4[1]` | **`vec4[2]`** |
| `num_inlinable_uniforms` | — | **1, at dword 4** |
| `advanced_blend_modes` | — | **`0x0000fffe`** |
| `uses_sample_shading` | — | true |
| NIR | 6,362 lines | **7,172 lines** |

The extra eight hundred lines are the blend equations: load dword 4, `ine 0`,
un-premultiply the source and the destination -- the destination arrives as an
`image_load`, which is the framebuffer fetch -- then a chain of `ieq` against 1
through 13 selecting an equation, then re-premultiply. None of that is ours.
It is **Mesa's lowering of `KHR_blend_equation_advanced`**, appended to our
fragment shader, reading Mesa's own blend-mode uniform; and the variant that
miscompiles is the one where ACO has that uniform's value inlined.

**That the uniform is the blend mode is measured rather than read off.**
Swapping the subject's `Overlay` for `Exclusion` moved the inlined value from
`0x3` to `0xb` and left the other frames' `0xa` where it was -- which is the
`KHR` equation order, Multiply 1 through Overlay 3, Difference 10,
Exclusion 11.

> **Corrected 2026-12-06.** One equation in this scene. Other scenes do it
> with `Multiply` and with `Difference` alone, under the same two knobs, and
> the "other frames" column below is how long those frames took: see *The
> second instability never needed the other frame* above.

**It is one equation, not advanced blending.** `SUBJECT_MODE` and
`OTHERS_MODE` on `ablate-the-frame-loop` sweep the eleven advanced modes, at
twelve runs each:

| mode | on the subject | on the other frames |
|---|---|---|
| multiply | 0 | 11 |
| screen | 0 | 8 |
| **overlay** | **9** | 10 |
| darken | 0 | 10 |
| lighten | 0 | 10 |
| colordodge | 0 | 9 |
| colorburn | 0 | 9 |
| **hardlight** | **12** | 10 |
| softlight | 0 | 11 |
| difference | 0 | 10 |
| exclusion | 0 | 9 |

Only `overlay` and `hardlight` reproduce, and those two are **one equation with
its operands swapped** -- `overlay(Cs, Cb)` is `hardlight(Cb, Cs)`, and the
lowering writes them with one helper. The other frames reproduce under every
one of the eleven, so what they owe is *an* advanced blend and not a particular
one.

**Which render is wrong, and by how much.** The difference is 28 bytes of
65,536, every one of them **green**, every one of them one-sided: the second
render is a level **lower**. At (13,27) the first render reads
`[136, 87, 44, 255]` and the second `[136, 86, 44, 255]`. Four configurations
that do not compile the variant -- `radeonsi_inline_uniforms=false`,
`nooptvariant`, `usellvm`, and llvmpipe -- all read 87 twice. So the optimized
variant is the one that is wrong, and the defect is a one-level green error in
the hard-light arm.

**What that changes about the bare probe.** The entry below argues a
renderer-free probe is the wrong artifact because "the miscompiled thing is one
of this renderer's shaders". It is not: the miscompiled code is Mesa's, and a
fragment shader of three lines carrying
`layout(blend_support_all_equations)` and an `Overlay` draw carries the same
lowering. The *shape* the probe needs is unchanged -- a single-sample subject
rendered twice with multisampled advanced-blend frames between -- but what it
has to carry is no longer a copy of ours.

**And a mitigation exists, unused.** `radeonsi_inline_uniforms=false` is a
driconf option, so a drirc entry naming this application would turn the variant
off for it and nothing else. Not done, and not recommended from here: the
reading above is one machine, one Mesa (26.2.4), and the defect belongs
upstream rather than in a quirk list.

### The gradient routes disagree on a near-step, 2026-10-15

Found by `the_routes_agree_over_generated_gradients` during an unrelated gate
run, and **not yet resolved**: the two linear-gradient routes differ by **six
levels at byte 7197 of 65536** where that file's floor is one.

The shrunk case, kept here because it is not committed as a regression file yet
and would otherwise be lost:

```
cc 8a8a790d06b46a31c087eed1bb0494412abab986adf83cf332502564ddab921d
min [4.0, 14.471816]  max [28.0, 49.928]
LinearGradient start [4.0, 49.928] end [4.0, 14.471816]  tile Clamp  blend SrcOver
stops  black @ 0.0,  black @ 0.9991748,  green(0, 0.628, 0) @ 1.0
```

A near-step: black for the first 99.92 per cent and the whole ramp in the last
eight hundredths of one per cent, on a rectangle about thirty-five units tall.
That file's own header says one level is the floor two precisions give and that
"if a generated one exceeds it, the interesting question is which input did".
This is which.

**A fix was tried and was wrong, both ways it can be.** The reasoning was that
each section of the vertex-interpolated route is a quad carrying the stop colors
on its corners, so a stop pair spanning three hundredths of a pixel is a quad the
rasterizer cannot place -- and that `fast_gradient_sections` should refuse it, the
way it already refuses every tile mode but `Clamp` for a neighboring reason. It
did not fix the case, and it broke
`a_baked_ramp_is_the_coarser_of_the_two_routes`, which builds a narrow spike on
purpose and asserts the ramp loses it. Reverted.

**That failure is the useful part.** If refusing the fast route leaves the
disagreement exactly where it was, the route is not the variable.

**And the remaining reading is no longer untested.** Sweeping the middle stop
and leaving everything else alone, the same case through both routes:

| middle stop | last section | worst |
|---|---|---|
| 0.9991748 | **0.029 px** | **6 levels** |
| 0.99 | 0.355 px | 0 |
| 0.95 | 1.773 px | 0 |
| 0.9 | 3.546 px | 0 |
| 0.5 | 17.728 px | 0 |
| 0.0 | 35.456 px | 0 |

It depends on the step's steepness, and it is gone well before a whole pixel --
already at 0.355 of one. Put beside the fix that did nothing, the two facts agree
on one reading: both sides walk the stops, their *parameter* differs by a hair
because `draw_rect` and `draw_path` generate the geometry separately, and a step
compressed into three hundredths of a pixel turns that hair into six levels.
Nothing here is wrong with either route.

Which bears on the remedy, and the call is made now: **a floor on what the
generator may produce.** Not "make the geometry paths agree", because a hair of
difference between independently generated geometry is not a defect to fix; and
not a named divergence, because the thing to exclude is a *class* the comparison
cannot speak about rather than one case that happens to fail.

`spaced_by_a_pixel` in `gradient_routes.rs` drops an interior stop sitting less
than one pixel of the shape's own axis from the one before it, or that close to
the endpoint. A pixel rather than the 0.355 measured clean, because the generated
rectangle may be transformed and the strategy sees it untransformed.

**What it costs, measured rather than assumed:** over 600 generated cases the
stop-count distribution goes from `{2: 204, 3: 205, 4: 191}` to
`{2: 211, 3: 212, 4: 177}`. Fourteen cases in six hundred lose one stop -- 2.3
per cent -- and two thirds still carry interior stops. The floor is not quietly
turning this into a two-stop test.

**And it still catches a real disagreement.** Shifting the interpolated route's
green by 0.02 inside `fast_gradient_sections` fails the generated test at six
levels. That control is the point: a floor that removed the comparison's teeth
along with the degenerate inputs would look identical from the test log.

Nine hundred fresh cases over three seeds are clean with the floor in, and the
shrunk case above replays clean through it, so its seed is committed as a
regression the way proptest's own note asks.

**The gate is green only because the case is set aside.** Committing the
regression file turns it red, which is the honest state for a defect nobody has
fixed, and is why it has not been committed without the call being made.

### The shader was never the ingredient, and the oracle has a floor, 2026-10-15

Two entries below say the **shader body** is what the second instability needs,
on the strength of a thirty-line fragment program that read zero of twelve where
the generated 964-line one read twelve. That is wrong, and the way it is wrong is
the one `a-residual-needs-a-control` names: the short program changed two things
at once.

**The minimal reproducer is fifty lines of shader, and it reproduces.** Starting
from the generated fragment and cutting only what this frame cannot reach -- the
tint blend's twenty-nine modes, the dither, the color filter, the four analytic
shape fields, morphology, the mesh, the four gradients, the glyph, the mipmap and
cubic samplers, three tile modes, the nearest-sampling snap -- it goes **964
lines to 188** with the picture **byte-identical** and twenty-four hits of
twenty-four at every step. Not one of those arms is an ingredient, and none of
them is dead code to the compiler either: the kind a draw takes is a uniform, so
every arm is live until the driver specializes it.

And then a thirty-line program written from scratch reproduces as well --
**twelve of twelve, and the same picture hash as the generated one**, which is a
stronger statement than reproducing: the two programs draw the same frame to the
byte.

**What the first measurement actually changed.** The short program's blur ran
nine iterations where the generated one computes eleven from its deviation. Move
only that, in either program, and the number moves:

| | hits of twelve |
|---|---:|
| the generated program | 12 |
| the short program, eleven iterations | 12 |
| the short program, nine iterations over a kernel sized for eleven | **0** |
| either program, nine iterations and the deviation that matches them | 12 |

So it is not the trip count either. It is the **picture**: a deviation of 3.13
sampled over nine taps is a different frame, and in that frame the error does not
clear eight bits.

**Three things say the miscompile is there all along.** `AMD_DEBUG=ps,nir` dumps
the same specializations at nine taps as at eleven --
`opt.inline_uniforms = 1 (0x3, 0x0, 0x0, 0x0)` among them, which is the Overlay
one. The renderer's own reducer reproduces at **every** deviation tried, 2.5
through 5.5, which is nine to nineteen iterations: `SIGMA=` on
`ablate-the-frame-loop` reads nine or ten of twelve at all five values. And the
probe reproduces at nine iterations the moment the deviation matches the count.

**So the oracle has a floor, and that is the lesson.** The error is one level. A
frame whose arithmetic puts it below half a quantum reads zero with the
miscompile fully in place, so **a zero from any of these probes means "not
visible in this frame", not "not miscompiled"** -- and that applies to every
control recorded in the two entries below as much as to the one it caught.

What keeps the five ablations standing is that they read zero in **two different
frames**: `subject-multisampled`, `no-layer-blur`, `subject-no-advanced`,
`others-single-sample` and `others-no-advanced` are zero of twelve in the
renderer's frame and zero of twelve in the probe's. One frame reading zero is
weak evidence; two frames whose arithmetic differs is not. The equation sweep has
the same corroboration, and `radeonsi_inline_uniforms=false` has better: it
leaves the picture hash unchanged, so there is no arithmetic to blame.

**The artifact is better for it.** `docs/mesa-blend-instability.c` is now
self-contained -- its own fifty lines of shader, no generated code, no files to
produce first:

    cc -O2 -o blend-instability docs/mesa-blend-instability.c -lEGL -lGLESv2
    ./blend-instability

reads twelve of twelve at **one** round of the disturbing frames, which is what
the renderer itself does. The dose dependence recorded below was the generated
shader's, not the defect's: under `--generated` one round is still seven or eight
of twelve and eight rounds is twelve, while the shaders it now carries saturate
at one. `TAPS=4` is the floor case, kept as a knob because it is what the trap
looks like from inside.

### The reproducer in C, and the state accumulates, 2026-10-15

**Superseded in two places by the entry above**: the dose table here is the
generated shader's rather than the defect's, and the `--small` control is the one
that was read wrongly. Kept as it stood, because the measurements are right and
only what they were taken to show has moved.

`docs/mesa-blend-instability.c` is the entry below's remaining step: the same
frame loop in EGL and GLES with no Rust in it, reading the two generated shaders
from files the probe prints. Nothing in this tree compiles it -- the tree is pure
Rust and says so -- and it builds with

    probe-the-layer-composite -- --vertex > solid.vert
    probe-the-layer-composite -- --shader > solid.frag
    cc -O2 -o blend-instability docs/mesa-blend-instability.c -lEGL -lGLESv2

**Twelve of twelve, three times in a row**, with the signature unchanged: worst
one level, fifteen of 65,536 bytes differing, every one lower and every one
green, and `[136, 87, 44]` then `[136, 86, 44]` at (6,85) where `llvmpipe` reads
`[136, 87, 44]` twice. Every control reads **0 of 12**:

| control | |
|---|---|
| `--small` | the thirty-line fragment program, same four passes |
| `radeonsi_inline_uniforms=false` | uniform inlining off |
| `AMD_DEBUG=nooptvariant` | no optimized variant |
| `EQUATION=0x929E` | `GL_DIFFERENCE_KHR` on the composite |
| `LIBGL_ALWAYS_SOFTWARE=1` | llvmpipe |

**And it is dose-dependent, which is new.** The three other frames run eight
times between the subject's two renders by default, and the hit rate follows how
many times they ran:

| rounds | hits of twelve |
|---|---:|
| 1 -- what the renderer itself does | 2 to 6 |
| 2 | 9 |
| 4 | 8 to 12 |
| 8 | **12**, three times over |

So the state the multisampled advanced-blend frames leave **accumulates** rather
than arriving all at once. Nothing else moves with it: every control above still
reads zero at eight rounds. That is the first thing known about the state itself,
which the entry below had to leave at "not established".

**One thing is unexplained, and is worth writing down rather than smoothing
over.** At one round the C reads two to six of twelve where the Rust probe reads
twelve of twelve, measured back to back in the same minute. The GL streams were
compared call for call and three candidates were ruled out: the host build's
speed (a `--release` probe still reads 12 of 12), an extra program bind per pass,
and the framebuffer-completeness queries the probe makes and the C had not. The
C needs about eight times the dose for the same rate, and why is not known. It
does not affect any conclusion here -- both reproduce, both carry the same
signature, every control agrees in both -- but a reader comparing the two numbers
should know it is a real difference and not a transcription error.

**The hand-filled paint block is checked rather than trusted.** The C fills the
shader's uniform block by hand, so a block whose layout moved would leave it
building, running and quietly not reproducing. `the_reproducer.rs` holds its
`#define`s against `material::layout` and `material::kind`, holds the two
generated names it looks up against `SOLID_FS_GLSL`, and pins which end inserts
the blend qualifier. Four tests, each mutation-checked.

What is left is filing it, which is not something this machine should do on its
own.

### A bare reproduction, and the shader is the ingredient, 2026-10-15

**The title is wrong and the entry is kept anyway**: the shader is not the
ingredient, and the entry two above says what the `small-shader` control actually
changed. The bare reproduction and everything else here stands.

`probe-the-layer-composite` reproduces the second instability with no renderer
in it: EGL, GL, and the renderer's fragment program as a string. The entry
below said this was not in hand and named what it would take -- a layer
composite rather than the first instability's three-target shape. That is what
it took.

**The arrangement came off the recording rather than out of a reading of the
code.** `record_scene` on the shrunk subject -- printing each pass's descriptor
and each draw's material, which is ten lines in an example and was thrown away
again -- says it is *four* single-sample passes, which is the thing
`probe-the-blend-instability` could never express:

| pass | what |
|---|---|
| 0 | the layer's content: two solid draws over a transparent clear |
| 1 | the first half of the layer blur, sampling pass 0, `Src` |
| 2 | the second half, sampling pass 1, `Src` |
| 3 | the frame: a solid draw, then pass 2 composited as an image under `GL_OVERLAY_KHR` at alpha 0.68 |

So `subject-no-layer-blur` reading zero of twelve was never about softness: the
blur is two whole passes, and taking it out takes them out. The old probe put
its nine taps *inside* the composite, which is one pass where this is three.

**Twelve runs a variant, beside the renderer's own table:**

| variant | renderer | bare |
|---|---:|---:|
| as-found | 10 of 12 | **11 of 12** |
| `subject-multisampled` | 0 | **0** |
| `no-layer-blur` | 0 | **0** |
| `subject-no-advanced` | 0 | **0** |
| `others-single-sample` | 0 | **0** |
| `others-no-advanced` | 0 | **0** |

Every ingredient agrees, and so does the damage. At the worst-differing pixel:

| | first render | second render |
|---|---|---|
| `radeonsi` | `[136, 87, 44]` | **`[136, 86, 44]`** |
| `llvmpipe`, four runs | `[136, 87, 44]` | `[136, 87, 44]` |

The same two values the renderer reads, to the byte, and the same signature:
**fifteen bytes differ, all of them lower, all of them green**. The first render
is the exact one.

**The same mechanism, from the same two knobs.** `radeonsi_inline_uniforms=false`
and `AMD_DEBUG=nooptvariant` each take it to **0 of 12**. And the equation sweep
comes out where the renderer's did -- all eleven separable modes on the
composite, four runs each:

| equation | hits |
|---|---:|
| `overlay` | 3 of 4 |
| `hardlight` | 3 of 4 |
| the other nine | 0 |

One equation with its operands swapped, as before. The other frames' equation
does not matter: `overlay`, `multiply` and `exclusion` there all reproduce,
which is what "they owe an advanced blend and not a particular one" means.

**And the control that attributes it.** `as-found` differs from the old probe in
two things at once -- the renderer's shader and the renderer's four passes -- so
on its own it cannot say which. `small-shader` changes exactly one: the same four
passes, the same paint block, the same varyings and sampler, with a thirty-line
fragment program in place of the generated one. **0 of 12.** So it is the
**shader body**, not the arrangement, and the open question from the entry below
is answered.

That control is honest about one thing: the short program draws a slightly
different picture, nine taps at a fixed spread against the tap count the
deviation implies, so it holds the GL stream fixed rather than the pixels. It
reads `[137, 87, 44]` where the renderer's shader reads `[136, 87, 44]` -- a
frame of the same picture, and not a blank one, which is what would have made
the zero meaningless.

**What is left before this is filed.** The fragment program reaches the probe as
text from `emblema-shaders`, which is why `--shader` prints it: what upstream
needs is that source and a draw that miscompiles it, and a C translation of this
file is the remaining step -- done, in the entry above. The hit rate also wanders between sessions -- the
renderer's reducer read 11 of 12 today against the 10 recorded below -- so a
report should name twelve runs rather than one.

### Which of the subject's two blends carries it: the layer's, 2026-10-15

The subject has two advanced blends, and every ablation so far has moved them
together: `LayerSpec::with_blend(Overlay)` on the layer and `.with_blend(Overlay)`
on one of the draws inside it. Split, at twelve runs each:

| | nonzero |
|---|---|
| *(as found, both)* | 8 of 12 |
| **the layer composites `Overlay`, the draw inside does not** | **4 of 12** |
| the draw inside blends `Overlay`, the layer composites `SrcOver` | **0 of 12** |

So it is the **layer's composite**, and the draw inside it is not a necessary
ingredient at all. And it is the same mechanism: `radeonsi_inline_uniforms=false`
takes the layer-only variant from 4 of 12 to **0 of 12**.

**Which is why a caller's own program cannot be the lever here.** The testkit can
give a *draw* a runtime effect -- `Fill::RuntimeEffect`, a fragment program with
no renderer code in it -- and that was the cheap way to ask whether the shader's
*body* is the ingredient, since the bare probe reaches the right variant with a
small one and reproduces nothing. The draw is the half that does not matter. The
composite is this renderer's own shader drawing the layer's resolved texture
with the equation on it, and nothing in the API replaces that.

**What it does narrow.** A bare reproduction has to express a *layer composite*:
an offscreen target rendered, resolved, and then drawn as a texture under
`GL_OVERLAY_KHR` into a single-sample target -- with multisampled advanced-blend
frames between the two renders of it. `probe-the-blend-instability`'s shapes
composite, but through its own small shader; what the renderer does there is the
7,172-line one with Mesa's lowering appended. That is the next thing to put in a
bare program, and it is a narrower ask than "the renderer's shader" was.

### A bare reproduction of the second instability is still not in hand, 2026-10-15

> **Superseded, same day, by *A bare reproduction, and the shader is the
> ingredient* above.** One exists: `probe-the-layer-composite`, eleven hits of
> twelve on `radeonsi` and zero on `llvmpipe`. The heading is left as it was
> written because the list below is still the record of what was ruled out, and
> because what it was missing is worth naming rather than deleting.
>
> **The arrangement is four passes, not three.** The layer's content, *two*
> separable blur passes, and the composite. Every negative below was measured
> against a three-pass arrangement, so none of them were ever tests of the thing
> -- the equation, the frame count, the size, the variant, the inlined value and
> the resolve were all eliminated from a shape that could not have reproduced it
> whatever they were set to. That is the honest reading: the list is sound about
> what it tried and was asking in the wrong place.

`probe-the-blend-instability` can now express the second instability's
*arrangement* and still does not reproduce it. `OTHERS=n` renders the subject,
then n frames of a different shape, then the subject again -- two sets of targets
and two `Ingredients`, which is what the single-frame-repeated loop could never
do. `EQUATION=overlay` selects `GL_OVERLAY_KHR`, the one equation that matters,
which this probe had never used: it was built for the first instability, where
Multiply and Difference are enough.

**Zero levels, every combination tried.** Equation Difference and Overlay;
`OTHERS` at 1, 2, 3, 10, 40 and 120; `shape-same-equation` so both draws take the
equation rather than only the composite; four repeats at the small counts.

So four explanations are ruled out, and they were the plausible ones:

| ruled out | how |
|---|---|
| the wrong equation | Overlay tried directly, and it is the one the renderer's reducer names |
| too few draws for the inline-uniforms heuristic | 120 other frames reproduces nothing |
| the composite taking the equation but not the inside draw | `shape-same-equation` tried |
| the probe not declaring `blend_support_all_equations` | it declares it in five places, so Mesa does append its lowering here |
| the frame being too small | `SIDE` raised to 128, the reducer's own size, and to 256: zero at both |
| the probe's shaders never getting the variant | it compiles eight, and **two carry `inline_uniforms = 1`** |
| the missing resolve | `SUBJECT_SAMPLES=4` makes the subject's layer multisampled, so the blit runs and the composite samples a resolved texture: still zero |

**The resolve was the last thing the description named that this arrangement did
not do**, and it is not the ingredient. `SUBJECT_SAMPLES` sets the subject's own
sample count independently of the variant, because at one sample the blit is
skipped and the composite samples the layer's own texture instead. At four the
blit runs. Under `nodccmsaa`, at one and four samples and with zero, one and
three frames between, four repeats each: **zero every time**.

**And this negative has the control the earlier ones lacked.** The same
arrangement without `nodccmsaa` reports **3 levels over 107 bytes** at four
samples with no frames between -- which is the first instability at Overlay, to
the byte, from the entry below. So the harness does see a frame-to-frame
difference when one exists, `nodccmsaa` does suppress the one it is meant to, and
the zeros above are the absence of the second instability rather than a probe
that cannot measure. `OTHERS=0` exists for exactly that comparison.

The inline-uniforms line above is the one that would have explained all the
others, and it does not: the probe reaches an inline-uniforms variant and still does not
reproduce.

**And the value is in the key after all**, so this does not stop here. The dump
prints it in parentheses beside the flag -- `opt.inline_uniforms = 1 (0x3, 0x0,
0x0, 0x0)` -- which is how the entry above read the blend mode out of the
renderer's variants without sweeping anything. Under `OTHERS=3 EQUATION=overlay`
the probe's four inlined variants carry:

| inlined | which mode |
|---|---|
| `(0x1, 0x0, 0x0, 0x0)` x2 | Multiply |
| `(0x1, 0x3f800000, 0x0, 0x0)` x2 | Multiply, and a float 1.0 beside it |
| `(0x3, 0x0, 0x0, 0x0)` x2 | **Overlay** |
| `(0x3, 0x3f800000, 0x0, 0x0)` | Overlay, and the float |

So the probe compiles the Overlay inline-uniforms variant -- the same
specialization the renderer miscompiles -- and reads **zero levels in every
shape**. The variant is not sufficient, and the hypothesis is dead by its own
value rather than by its flag.

**What that leaves.** The renderer's shader inlines *one* uniform
(`num_inlinable_uniforms: 1`, Mesa's own blend mode); the probe's inlines two in
half its variants, and its shader is a few lines where the renderer's is 7,172
of NIR. So the difference left to test is the **shader body**, not the
arrangement and not the variant -- and the experiment that settles it is the
renderer's own `SOLID_FS_GLSL`, qualifier injected, compiled into a program with
no renderer around it and drawn through this arrangement. If that reproduces,
the artifact upstream needs is that shader plus that draw; if it does not, the
arrangement owes something neither probe has expressed.

**And a note on an argument of mine that was half right.** The entry above
established the miscompiled code is Mesa's own lowering rather than one of this
renderer's shaders, and I took that to mean a renderer-free reproduction had
become the right artifact after all -- against the kept paragraph saying
"renderer-free" is meaningless here. The premise does flip: any program declaring
the qualifier gets Mesa's lowering, so whose shader it is was never the obstacle.
What the sweep above shows is that it was never the obstacle *in either
direction* -- something else in the renderer's arrangement is necessary, and a
bare program is no closer for knowing where the shader came from.

**One thing fell out of it.** The first instability's size depends on the
equation too: 15 levels over 317 bytes at `GL_DIFFERENCE_KHR`, and 3 over 107 at
`GL_OVERLAY_KHR`. The default is unchanged, so every figure recorded for it still
stands -- but the two instabilities now both have an equation-dependent
magnitude, which was not known of the first.

### What the second instability still owes, and why it is not a bare probe, 2026-10-14

The first instability has `probe-the-blend-instability`: EGL and GL and nothing
else. The second has only `ablate-the-frame-loop`, which goes through this
renderer. The symmetric thing to want is a bare probe for the second as well.
**That is the wrong artifact**, and the reason is worth writing down before
someone spends a day on it.

**The miscompiled thing is one of this renderer's shaders** -- wrong, and the
entry above says what it is instead: the code is Mesa's own lowering of
`KHR_blend_equation_advanced`, appended to our fragment shader when the blend
qualifier is injected. The paragraph is kept as it stood because the reasoning
it carries is still the reasoning, and only its premise moved. The mechanism is
ACO's optimized variant -- `nooptvariant`, `mono` and `usellvm` each clear it,
no DCC option touches it. So a program with no emblema code in it cannot
reproduce it except by carrying the same shader, which makes "renderer-free"
meaningless here. That is not a defense of the renderer and does not need to be:
a miscompile of a valid shader is the compiler's defect whoever wrote the
shader.

What upstream would need is therefore the **shader plus a minimal draw that
miscompiles it**, not a renderer-free loop. Which needs the variant identified,
and that is where it stops for now.

**Dumping the variant is reachable after all**, and the paragraph that stood
here was wrong. It said `AMD_DEBUG=ps` produced nothing so the flag must belong
to some other variable. The flag belongs to `AMD_DEBUG`; it is a *stage
selector* and says nothing about what to print. Paired with `nir` or `asm` it
works on this machine's stock Mesa 26.2.4:

| | lines captured |
|---|---|
| `AMD_DEBUG=ps` | **0** |
| `AMD_DEBUG=ps,nir` | 31 matching |
| `AMD_DEBUG=ps,asm` | 127 matching |

`MESA_SHADER_CACHE_DISABLE=true` beside it, since a shader served from the cache
is never compiled and so never printed. The colliding bit values in the help
dump were a red herring: two tables are printed, and the flag names do not
collide across them.

**Which puts a number on the search.** `ablate-the-frame-loop` under
`ps,asm` compiles **72** pixel shaders; under `ps,asm,nooptvariant` it compiles
**55**. Stable across runs. So **seventeen optimized variants** exist in the
configuration that reproduces and not in the one that does not, and one of them
is the miscompile. There are only **five** distinct `SHADER KEY` values and the
same five appear in both runs, so the key does not distinguish a variant from
its unoptimized twin -- narrowing inside the seventeen needs something other
than the key.

That was as far as it went that day. The entry above takes it the rest of the
way: the whole key separates a variant from its twin where the source hash does
not, one driconf knob suppresses the instability without touching the other
kind of variant, and the shader is named.

**And the bare probe, if built anyway, is not a small addition.** The second
instability needs a **single-sample** subject interleaved with **multisampled**
other frames, so the layer target's sample count differs between the subject and
the frames around it. `probe-the-blend-instability` builds one set of targets
from one `Ingredients` and renders it repeatedly; expressing this needs two sets
and a loop that alternates. Worth knowing the shape before estimating it.

### The corpus does not need the render-twice instrument, 2026-10-14

Asked for symmetry, since the catalog now has it on both backends, and the
answer is no -- with a reason rather than a passing test.

**The corpus cannot reach the condition.** Of its 74 scenes, **10 are
multisampled and none of those reaches an advanced blend.** The defect needs
both, so there is nothing there for the instrument to find, and a test over the
corpus would pass forever while asserting nothing about it.

Measured anyway, as a check on that reasoning rather than instead of it: every
corpus scene rendered twice in one context is identical on all three devices
here -- `radeonsi` through GLES 74 of 74, RADV 68 of 68, lavapipe 74 of 74.

**And the corpus is not short of a reference**, which is what made the catalog
case worth closing. Every corpus scene is already compared on the default device
against the software reference, with a per-scene tolerance; the 41 catalog scenes
in the entry below had no comparison at all. Adding a render-twice test here
would buy a green line, not coverage.

Recorded so the symmetry argument does not get made again from the shape of the
test list. If a multisampled advanced-blend scene is ever added to the corpus,
this entry is the thing that stops being true.

### The same question of Vulkan, and what the answer does not cover, 2026-10-13

The render-twice instrument below found two catalog scenes on `radeonsi`, one of
them 104 levels out. It was GLES only, which left Vulkan unasked rather than
answered. Asked now, of every Vulkan device this machine offers:

| device | rendered twice | unsupported | differ |
|---|---|---|---|
| RADV `RAPHAEL_MENDOCINO` | 397 | 41 | **0** |
| `llvmpipe` (lavapipe), LLVM 22.1.8 | 438 | 0 | **0** |

**What this does not establish, and the temptation is to read it as if it did.**
RADV cannot render the 41 advanced-blend scenes -- it has no
`VK_EXT_blend_operation_advanced` -- and those 41 are exactly where the GLES
defect lives. So RADV being clean over 397 scenes says nothing about whether it
would show the defect on the scenes that matter: it was never asked. This is
**not** evidence that the defect is GL-specific rather than something the
hardware does under an advanced blend, and the devices here cannot separate
those two, because the only hardware device that can advanced-blend at all is
`radeonsi` through GLES.

**What it does establish** is the half that was already suspected and now has
its best control: lavapipe renders all 438 twice identically, **including every
advanced-blend scene**. So the renderer is not the cause, and the defect is
`radeonsi`'s.

No exclusion list on the Vulkan side, unlike the GLES one -- nothing is known to
differ there, so anything that does is news and fails. Its count guard is
structural, `compared + unsupported == catalog().len()`, rather than a number of
comparisons a device owes: that was the mistake the sibling test shipped with
once, and CI caught it.
### The second instability turned the gate red with no change to the tree, 2026-10-13

Worth recording as an operational fact and not only a driver one: this defect
can take `main` red on this workstation between two runs, with nothing
committed in between.

`a_single_sample_scene_is_disturbed_by_multisampled_frames` failed **six of six**
on an unmodified `main`, having passed a full gate run shortly before. What
failed was the test's own control -- the subject rendered twice with nothing
between it must be exact, or whatever `others` then does cannot be read as a
frame-loop defect at all -- and it read 1.

**It is the second instability.** `AMD_DEBUG=nooptvariant` passes three of
three, which matches the entry below. **Mesa's shader cache is not the
mechanism**: that was the first guess here, on the reasoning that hundreds of
renders had warmed it and the bad variant was now loading promptly rather than
winning a race. `MESA_SHADER_CACHE_DISABLE=true` still fails **four of four**, so
the guess was wrong and is recorded as wrong.

**And the rate is not stable even on one machine with one binary.** Six of six
failing, then later three of three passing, nothing perturbed between them. The
probe's six-in-eight was already a rate; this is sharper, because across these
runs there was nothing to vary but time. It is the strongest evidence yet for
reading this as a race against the background compile, and the weakest possible
ground for trusting any single run of anything that touches it.

**So the control now attributes before it decides.** On a non-zero reading it
asks the software reference and splits three ways:

| the software reference | what happens |
|---|---|
| exact on the same subject | **skip**, naming the device, the level count and the knob that clears it |
| unstable too | **fail** -- nothing has shown this belongs to a driver |
| not available | **fail** -- there is nothing here to attribute with |

The two failing arms are the load-bearing ones. A renderer regression that made
subjects unstable on their own would look exactly like this defect from inside
the test, so a skip on a non-zero reading alone would fail open on the one thing
the control exists to catch. All three arms were forced and watched to fire.

### Half the gap closed, and the other half named, 2026-10-13

The entry below found two catalog scenes nothing compared, and the reason: on
this workstation `the_catalog_matches_across_backends` compares **397 of 438**
and reports 41 as gaps, because the Vulkan device has no advanced-blend
extension and a scene needing one is unsupported there -- while `golden.rs`
renders on Vulkan only. So 41 scenes' GLES output was held against nothing.

**A software Vulkan device has the extension**, so it can render what the
hardware one cannot, and GLES against it is a real comparison rather than a
missing one. `scenes_the_vulkan_device_cannot_render_are_compared_against_software`
does that:

| | scenes |
|---|---|
| compared, GLES against software Vulkan | **21** |
| held out, no reference available here | 20 |

**And the count guard it first shipped with was wrong**, which CI caught and
this workstation could not. It asserted that at least ten scenes had been
compared -- a property of *this* machine's devices, not of the code. CI's only
Vulkan device is a software one reporting **advanced blend: no**, so there `Auto`
and `Software` resolve to the same device, every one of the 41 is unreferenceable,
and the assertion fired at `only 0 of the hardware device's 41 gap scenes`.

The guard is now that every gap scene lands in exactly one bucket -- compared,
unreferenceable, or held out as a group composite -- which is a statement about
the walk rather than about how many comparisons a machine owes. When nothing can
be referenced it says `skipping:` and returns, so the census counts it as
coverage not got. Both the CI shape and the broken accounting were forced and
watched before this was written.

**All 21 pass the catalog's existing budget, with nothing added** -- 0 of 21
rejected at `Tolerance::new(1, 0.03)`. Most differ by one or two levels over
seven to nineteen per cent of the frame, which is two rasterizers disagreeing at
edges and exactly what that budget is for. The point is that this is coverage
that was missing, not a bound stretched to admit something: tightening it to
`EXACT` rejects immediately, which is how the comparison was shown to be live.

**The 20 held out, named rather than counted.** Fifteen `blend-mode-src-alpha-*`
plates, `framebuffer-advanced-blend-coverage`,
`draw-advanced-blend-partly-offscreen`,
`atlas/sprites-multiplied-into-what-is-behind`, and two `dl/` scenes. They are
the group composites and the known divergences, held out on the same probe the
cross-backend test uses -- lavapipe at Mesa 26.2.x writes nothing for a group
composited under an advanced blend, and a comparison cannot be held against a
device that drops the draw. On a software device that does composite them they
are compared like the rest, so this is a property of the reference and not a
permanent exclusion.

**What this test does and does not reach.** It compares
`blend/can-draw-paint-with-advanced-blend`, one of the two unstable scenes, and
that scene passes the budget -- its difference is five levels over sixteen bytes,
well inside. `draw-advanced-blend-partly-offscreen`, the one at 104 levels, is
among the held out. So this is not the instrument for either defect; the
render-twice test is. **This test catches nothing today**, and that is worth
writing down rather than dressing up: its value is that twenty-one scenes which
had no reference now have one, so the next thing to go wrong in them fails
against something.

### The catalog has two scenes nothing was looking at, 2026-10-13

The instability work had been done on probes and generated cases. Asking the
*fixed* scenes the same question found two of them affected, and found that
nothing in the suite had ever rendered them on the backend where it shows.

`every_catalog_scene_renders_the_same_twice_in_one_context` renders all 438
catalog scenes twice through one GLES context and compares them exactly. Two
differ:

| scene | worst | differing | runs |
|---|---|---|---|
| `blend/draw-advanced-blend-partly-offscreen` | **104 levels** | 6634 bytes, ~10% of the frame | 5 of 5 |
| `blend/can-draw-paint-with-advanced-blend` | 5 levels | 16 bytes | 2 of 5 |

**The software reference renders all 438 twice identically**, so both are
`radeonsi`. `nodccmsaa` removes the large one and `nooptvariant` does not, which
puts it with the DCC-for-MSAA defect; the small intermittent one sits at about
the shader-variant defect's rate, which is suggestive rather than attributed.

**What arms it is a prior advanced-blend draw in the context.** Rendering that
scene alone in a brand-new context, against rendering it after something else:

| what came before it | difference from rendering it alone |
|---|---|
| nothing -- first in a fresh context | -- |
| `blend/paint-blend-mode-is-respected`, four samples, **no** advanced blend | **0 levels** |
| `blend/can-draw-paint-with-advanced-blend`, four samples, advanced blend | **104 levels** |
| itself | **104 levels** |

So it is neither repetition nor any prior draw: it is a prior *advanced-blend*
draw. **Two readings were wrong before that table had both of its rows.** The
first control used a single-sample scene, which allocates no multisample target
and so was no control at all -- it read 0 and said "only re-rendering the same
scene matters". A multisampled scene without an advanced blend still read 0 and
seemed to confirm it. Only an advanced-blending one disagreed. A control has to
do the same *kind* of work as the thing it is controlling for, or it just agrees
with you.

**Nothing in the suite was looking.** Both scenes are in the 41 that
`the_catalog_matches_across_backends` reports as gaps -- it compares **397 of
438** -- because this workstation's Vulkan device has no advanced-blend
extension, so the scene is unsupported there and never compared. `golden.rs`
renders on Vulkan only. So no comparison in this repo had rendered either scene
on GLES, and their recorded appearance rested on a backend that skips them.

**And the predicate would not have found them.** `reaches_the_gles_instability`
requires a mask blur, and the mask blur is **not necessary**: `shape-no-blur`
still reports 15 levels, at 87 bytes against the full scene's 317. So that
clause describes the reduction that was convenient, not the condition -- which is
why this had to be found by rendering the scenes rather than by reasoning about
which ones qualify. `no_fixed_scene_reaches_the_condition_the_frame_loop_skips`
records the narrow version separately, over 512 fixed scenes, so the gap between
the two statements stays visible.

**Which raises whether the generated property is a latent flake, and it is not.**
If a mask blur is not necessary, a generated scene that is multisampled and
reaches an advanced blend without one is outside the predicate and inside the
first two clauses of the condition -- so the question is whether the generator
makes them and gets away with it. Both halves measured, 2026-10-13:

| | |
|---|---|
| generated scenes counted | 600 |
| multisampled **and** reaching an advanced blend | 144 |
| of those, carrying **no** mask blur -- outside the predicate | **91** |
| `a_generated_scene_survives_other_frames`, 1100 cases over four independent seeds | **clean** |

`PROPTEST_CASES` is what raises that, and it **overrides** the `cases: 48` in the
file's own `proptest_config` rather than losing to it -- worth knowing before
reading a sweep, since a literal in the source is the sort of thing that looks
like it wins. Checked by the clock rather than assumed: 48 cases take 16.9s
here, 0.351s each, and the 300-case rounds took 105.1s and 107.1s, which is
299.5 cases. Each process reseeds from entropy, so separate runs are separate
samples, which is the axis that matters here: a single run at any case count is
one seed, and one seed cannot show a property is clean.

So about one generated scene in seven sits in the gap between the predicate and
the condition, and the property does not fail on them. **The blur clause is not
what keeps it passing** -- the geometry is. The defect needs an edge partly
covering samples *inside* the layer, which the probe builds on purpose and this
generator produces rarely, and that is the real protection.

Recorded because the obvious repair is wrong. Widening the predicate to drop the
blur clause would exclude about a seventh more generated scenes and buy nothing,
which is the same trade in the other direction -- an exclusion fitted to a
mechanism rather than to a measurement.
`the_predicate_is_narrower_than_the_condition_it_names` keeps the count honest by
asserting the gap is **not empty**: if the strategy ever stops producing those
scenes, nothing here exercises the gap any more and this note becomes unfounded,
so it fails rather than passing quietly.

Both scenes are named in the new test and left out, with everything else exact --
the trade `frame_loop.rs` already makes, for the reason it gives: a bound raised
until the suite passes is a bound fitted to the defect.

### The two instabilities split by mechanism, 2026-10-13

The second one was called a different defect on the strength of its
ingredients. It is a different defect on the strength of its mechanism, and the
two are separated by knobs that each leave the other alone.

| `AMD_DEBUG` | first: levels / bytes, 3 runs | second: reproduced, 8 runs |
|---|---|---|
| *(none)* | 15 / 317, every run | 1 level, **6 of 8** |
| `nodccmsaa` | **0 / 0**, every run | 1 level, **8 of 8** |
| `nooptvariant` | 15 / 317, every run | **0 of 8** |
| `mono` | 15 / 317, every run | **0 of 8** |
| `usellvm` | 15 / 317, every run | **0 of 8** |

**Each is suppressed by exactly the family the other ignores.** The first is DCC
for MSAA and does not care what compiles its shaders; the second is shader
compilation and does not care about DCC.

**The second one's intermittency is now a number**, and it is why the rate had
to be measured rather than the knob tried once: at six of eight, a single clean
run under a knob is not evidence of anything. Three independent knobs at zero of
eight against that base rate is.

**`nodccmsaa` is the control that matters here.** It does not suppress the second
instability -- it makes it *more* reproducible, eight of eight against six. So
the three that do suppress it are not just perturbing the driver until a fragile
thing stops happening; something specific to them is responsible.

**Which points at ACO rather than at the variant machinery alone.** `usellvm`
swaps the compiler backend outright, and it is as clean as `nooptvariant`. So the
reading is that ACO's optimized variant of one of these shaders is miscompiled,
`nooptvariant` and `mono` avoid that variant, and `usellvm` compiles it with
something else.

That also offers the intermittency an explanation it did not have:
radeonsi compiles optimized variants in the background and draws with a generic
one until they are ready, so whether a given frame uses the bad variant is a
race with the compile thread. **Consistent, and not shown here** -- nothing
above timed the compile or caught a frame changing behavior mid-run, and the
shader itself is unidentified. The knob family is established; the specific
shader and the race are not.

**Both are this driver only.** The software reference reads 0 levels for the
second instability as it does for the first, so neither is this renderer's.

### A second instability, and it is the other way up, 2026-10-09

`a_generated_scene_survives_other_frames` found a scene that
`reaches_the_gles_instability` did not exclude, and the first reading was that
the predicate was not conservative enough. It is not: the case is a **different
defect**, and widening the first exclusion to cover it would have hidden it.

Reduced by `crates/emblema-testkit/examples/ablate-the-frame-loop.rs`, which takes the shrunk case and
removes one ingredient at a time. A context per variant, because what is
measured is what one frame leaves for the next.

| taken out | worst |
|---|---|
| *(nothing -- as found)* | **1** |
| the subject's single sample, raised to four | 0 |
| the subject's layer blur | 0 |
| the subject's advanced blend | 0 |
| the other frames' multisampling | 0 |
| the other frames' advanced blend | 0 |
| the other frames' mask blur | **1** |
| every clip and difference clip | **1** |

**So it needs a single-sample subject, and multisampled frames around it.** A
layer blur and an advanced blend on the subject, a multisample target and an
advanced blend on a frame that runs between its two renders. The first
instability needs the subject *multisampled*; this one is clean the moment the
subject is. That is why it is named apart --
`reaches_the_multisample_leak` reads both sides, and
`reaches_the_gles_instability` cannot be made to cover it without excluding
the scenes it was written for.

> **Corrected 2026-12-06.** The other frame was time and not an ingredient,
> and neither side's samples are one. The predicate is gone and the test
> attributes a difference when it sees one: see *The second instability
> never needed the other frame* above.

**It is not a clip.** `no-clips` is still one level, which is worth stating
plainly because `frame_loop.rs` exists for a scissor a clip left enabled, and
that is the first thing anyone will suspect. The clips in the generated case
are incidental.

**Nor is it the mask blur**, on either side. The subject's blur is a
`LayerSpec::blur` and is necessary; the other frames' `mask_blur` is not. That
also names a real gap in the first predicate, left alone deliberately:
`has_mask_blur` matches a `Draw`'s `mask_blur` and recurses into a layer's
children, so it never reads `layer.blur`. Whether a *multisampled* subject with
a layer blur reaches the first instability was unmeasured, and the trade of
widening a predicate on one negative is one this document refuses elsewhere.

**Measured instead, 2026-10-12: it does not, and the gap is already covered.**
Two readings, the second of which is the one that settles it.

A search first, because a handful of shapes cannot answer "does *any* such
scene do it": 240 scenes carrying a layer blur and no draw mask blur, at two
and four samples, with each of six advanced modes on the inside draw and on
the layer, over varied alpha and extents, a context apiece. **Worst zero.**
Against that, the first instability's own reduced scene -- the same shape with
the blur on the *draw* -- reads three. So it is the draw's mask blur that
reaches it and not a layer's blur. Adding a layer blur on top of the mask blur
reads two rather than three, so it does not even deepen it.

**And the existing property has been asserting this all along**, which is why
there was no counterexample to find. `layer()` gives one layer in four a blur
of one to five, and `reaches_the_gles_instability` does not exclude those
scenes -- it reads a `Draw`'s `mask_blur` and never `layer.blur` -- so
`a_generated_scene_survives_other_frames` already demands byte-exactness on
GLES for multisampled scenes with layer blurs, and gets it, every gate run.

So the gap stays, and now for a measured reason rather than a cautious one:
**widening `has_mask_blur` to read `layer.blur` would remove live coverage.**
Those scenes are exact today; excluding them from the strict assertion would
buy nothing and stop checking something that passes.

**Why the reduction took two attempts, recorded because the first was wrong.**
The case was reduced by hand first without its clips and without two of its
three other frames, and read **zero** -- a reduction that does not reproduce
says nothing about ingredients, and reporting its ablations would have been a
table of noise. The clips turned out to be unnecessary after all and the three
other frames reduce to one, but that is a result of the bisect rather than an
assumption that could be made before it.

The reproduction is `a_single_sample_scene_is_disturbed_by_multisampled_frames`,
asserted as a bound the way the first one is, so a fix makes it pass. It
carries its own control: the subject rendered twice with nothing between is
exact, which is what makes this a frame-loop defect rather than a second
reading of the first.

## What robust buffer access costs, board by board, measured 2026-12-01

`robustBufferAccess` gives a shader that reads a buffer outside its bounds a
defined value. The 2D renderer does not need it: its shaders are its own and
read what they bind. A caller that runs an application's shaders does, and
Flutter GPU is one, which is why the question came up. The feature is the
whole device's, so turning it on for that caller turns it on for every 2D
pipeline too, and what that costs was not known for any board.

It is now measured on ten devices, with an eleventh that cannot draw, and
the answer is a property of the driver and not of the feature.
`cargo xtask bench --robust-buffer-access`
makes each Vulkan device with it; the rows are then named `<device> robust`,
so a baseline never compares one against the other. Each device was run
without it, with it, without and with again, in one sitting, and the change
below is between the faster run of each pair.

| Device | Driver | Shader-heavy rows | The rest |
|---|---|---|---|
| Raspberry Pi 5, V3D 7.1 | Mesa V3DV | **+32 to +42%** | +8 to +22% |
| Raspberry Pi 4, V3D 4.2 | Mesa V3DV | **+21 to +35%** | +3 to +12% |
| VisionFive 2, PowerVR BXE-4-32 | Imagination, proprietary | +2 to +3% | noise |
| SA8155P, Adreno 640 | Qualcomm, proprietary | within 4% either way | noise |
| i.MX 8M Plus, GC7000UL | VeriSilicon, proprietary | within 0.5% either way | within 1%, bar two rows |
| BeaglePlay, PowerVR AXE-1-16M | Mesa pvr, Vulkan 1.2 | within 0.6% | **+3 to +7%** on four rows, at 640x480 |
| RK3588, Mali-G610 | Mesa PanVK, Vulkan 1.4 | within 0.6% | within 1.2% |
| Jetson Orin Nano, Ampere | NVIDIA, proprietary | within 1.1% | within 1% |
| Radeon 610M, RDNA2 integrated | Mesa RADV | 0.0% | 0.0% |
| Radeon RX 6950 XT, RDNA2 discrete | Mesa RADV | within 2% | within 2% |
| RK3566, Mali-G52 | Mesa PanVK, Vulkan 1.0 | not measurable | its draws fail |

"Shader-heavy" is the distance-field and stroked-field figures and the four
stages of the mixed frame, whose fragments each read a uniform block; the
rest are tessellated fills, the stacked interface and the concave grids.
On the Pi 5 the two runs of every row agreed to within two per cent, so the
forty is not noise. On the SA8155P the product's own stack was running and
held the load near sixteen, and on the VisionFive 2 the governor was
`ondemand`; their stable rows are what the figures are from. The RX 6950 XT
draws these frames in a tenth to seven tenths of a millisecond, which is
mostly the cost of submitting them, so "within two per cent" there says only
that nothing moved.

The Jetson needed more than two pairs. Its governor is `schedutil`, and a
row's time lands in one of two states up to half again apart from one run to
the next: the first four runs had "without" at 2.64 ms and 1.73 ms for the
same row, and the faster-of-each-pair rule then read fifty per cent from a
feature that costs nothing. Ten pairs and the median of each side is what
its row is from, and the medians agree to within 1.1 per cent on every row.
A board whose rows are bimodal needs that many before the rule above means
anything. The RK3588 has the same governor and was given six pairs for the
same reason; it did not need them, each side of every row repeating to
within two per cent, and its figures are medians too.

The BeaglePlay is the one board where the cost is on the other rows. Its
shader-heavy rows do not move at all, and the four that are mostly geometry
do, each by the same amount in every pair:

| Row, at 640x480 | Without, three runs | With, three runs | Change in the median |
|---|---|---|---|
| tessellated, 1 sample | 56.0, 55.1, 55.1 ms | 57.8, 56.8, 56.7 ms | +3.0% |
| stroked path, 1 sample | 37.9, 36.7, 36.7 ms | 40.5, 39.2, 39.3 ms | +6.9% |
| concave, 12 points | 24.2, 23.5, 23.5 ms | 25.9, 24.8, 24.8 ms | +5.7% |
| concave, 72 points | 46.9, 45.7, 45.8 ms | 50.9, 48.5, 48.4 ms | +6.1% |

Those are the rows with the most vertices and the least per fragment, where
V3D's are the reverse. It has no pipeline robustness, so a caller there
turns the feature on for the device and the 2D renderer pays this.

It was measured at 640x480 and not at the 1920x1080 every other row here is.
The AXE-1-16M draws the distance-field frame at 1920x1080 in 993 ms, so one
run of the bench is twenty-five minutes; `cargo xtask bench --size 640x480`
draws the same frames laid out at that size, 134 ms for that row, and names
each row's device with the size after it so that no baseline recorded at
the default is compared with it. One pair at 1280x720 agrees on the four
rows above (+3.1, +7.5, +7.4 and +6.5 per cent) and on the ones that do not
move. It disagrees on the two field rows, which read ten per cent *faster*
with the feature there; that is one pair, the first run at a new size, and
the first run of each side at 640x480 was the slow one too, so those two
figures are not read as anything.

One more thing shows in its numbers and is not about robust access: at
640x480 six of its fourteen rows land between 84.7 and 87.3 ms whatever
they draw, a wash of one rectangle and a frame of shadowed cards alike, and
at 1280x720 the same six land at 110 to 112. Something on that board costs
about 85 ms a frame before content does. What, was not looked into.

Where V3D's cost comes from was not measured. That it falls on the rows
whose fragments read a uniform block, and scales with them, fits a bounds
check added to each buffer read in the shader; that RADV shows nothing at
all fits hardware that checks a buffer's bounds itself. Both are readings of
the table, not findings.

### What follows from it

`VK_EXT_pipeline_robustness` lets one pipeline ask for robust access for
itself, and the device-wide feature stay off. It is the right tool wherever
it exists, and where it does not, the device-wide cost turns out to be
small:

| Device | Pipeline robustness | So a caller's shaders get robust access by |
|---|---|---|
| Pi 5, Pi 4 | yes | the pipeline, and the 2D renderer pays nothing |
| VisionFive 2 | yes | the pipeline |
| BeaglePlay | no | the device, at up to 7% on geometry-heavy frames |
| RK3588 | yes | the pipeline, though either would do |
| Jetson Orin Nano | yes | the pipeline, though either would do |
| Radeon, both | yes | the pipeline, though either would do |
| SA8155P | no | the device, at nothing above its noise |
| i.MX 8M Plus | no | the device, at nothing measurable |
| RK3566 | no, and no drawing | nothing; it offers no such caller a context |

So no board has to pay V3D's forty per cent, and
`ContextConfig::robust_buffer_access` is for the three that lack the
extension, of which only the BeaglePlay pays anything to speak of.
[`GpuSupport::pipeline_robustness`] is what a caller branches on.

### The rest of what each device offers such a caller

Read by the device tests on each, 2026-12-01, with the context at the
highest version the device and this build allow:

| Device | Runs at | Dynamic state 1 / 2 | Dynamic rendering | Push descriptors | Non-solid fill | Lazy memory | Uniform alignment |
|---|---|---|---|---|---|---|---|
| Radeon 610M, RX 6950 XT | 1.3 (driver 1.4) | yes / yes | yes | yes | yes | no | 4 |
| lavapipe | 1.3 (driver 1.4) | yes / yes | yes | yes | yes | no | 16 |
| Jetson Orin Nano | 1.3 | yes / yes | yes | yes | yes | no | 64 |
| RK3588 | 1.3 (driver 1.4) | yes / yes | yes | yes | **no** | no | 16 |
| Pi 5, Pi 4 | 1.3 | yes / yes | yes | **no** | yes | no | 32 |
| VisionFive 2 | 1.3 | yes / yes | yes | yes | **no** | yes | 4 |
| i.MX 8M Plus | 1.3 | yes / yes | yes | **no** | **no** | no | 256 |
| BeaglePlay | 1.2 | yes / yes | yes | **no** | **no** | no | 4 |
| SA8155P | 1.1 | **no / no** | **no** | yes | yes | yes | 64 |
| RK3566 | 1.0 | none of these | | | | | 16 |

No one path covers them. The Pis, the BeaglePlay and the i.MX 8M Plus need
descriptor pools where the others push descriptors; the SA8155P needs
pipelines keyed by the state the others set while recording; the VisionFive 2, the i.MX 8M Plus,
the BeaglePlay and the RK3588 cannot draw lines or points as a polygon mode
at all. Each
of those is a fallback that runs on a real board, and each is withheld on
lavapipe by a `Capability` so that it is tested where there is no such
board.

PanVK is on two of these boards and is two different things. On the RK3566's
Mali-G52, with Mesa 24.2, it is a 1.0 driver whose draws fail; on the
RK3588's Mali-G610, with Mesa 26.0, it is a 1.4 driver that passes every
device test and has every feature here but two. What a board offers is its
GPU generation and its Mesa, not the name of its driver.

### What the validation layer said on the boards that have one

The layer was on four devices by the end of 2026-12-01: the two Radeons, the
Pi 5, and then the BeaglePlay (Debian's `vulkan-validationlayers`, 1.4.309)
and the SA8155P, which has a 1.4.328 build of it and a loader to match under
`/home/root/mbv/vvl`, found with `VK_LAYER_PATH` and `LD_LIBRARY_PATH` and
not where the loader looks. The last two are the only ones below 1.3, and
each found what the 1.3 devices could not.

Both found the same fault here. The two HDR ASTC formats need an extension
below 1.3 and were asked about and used without it: on the BeaglePlay the
layer reported the question, and on the SA8155P, whose driver answered that
it samples them, the texture that was then made. They are unsupported
below 1.3 now, where the device is not asked; at 1.3 they are core and the
device answers.

The BeaglePlay's layer also reports six errors for every pipeline layout that
has a binding, each that a count of one "exceeds device
maxPerStageDescriptorUpdateAfterBind... limit (0)", for samplers, uniform
buffers and sampled images, per stage and per set. Those limits are the
driver's to report, and are required to be no smaller than the ordinary
limits beside them; Mesa 26.0.8's `pvr` reports zero. So a draw that reads a
uniform or a texture cannot pass a validated run on that board, for a reason
that is not in the draw. Its device tests, and the buffer and texture tests,
are clean under the layer.

The BeaglePlay's driver also gets one thing wrong, which the draw tests
found on 2026-12-01 and nothing else here does. A pass that loads an
attachment's contents, where the attachment is not its texture's base level
and first slice, begins with the contents of that base: level 1, cube face 3
and array layer 2 each start as a copy of level 0's first slice. A probe that
wrote a different value to every level and slice of a cube, an array and a
plain texture, then loaded each in turn, read the base's value back from
every one of them but the base, on Mesa 26.0.8's `pvr`; lavapipe on the same
board, through the same binary, read each one's own. Clearing any of them is
right, a draw into one lands in it, and no other level or slice is touched.
[`GpuSupport::subresource_load`] is false on that driver and such a pass is
refused there, so that it is an error and not a wrong picture. The driver
says of itself, on every start, that it is not conformant and for testing
only.

The BeaglePlay is the only driver here that is 1.2 by its own report, so it
is where the 1.2 path runs without a cap: both parts of dynamic state and
dynamic rendering come from their extensions there, and the device tests
pass on it, 24 of 24.

The i.MX 8M Plus is the one that shows the version tiers on hardware. Its
driver is 1.3; capped at 1.1 with `ContextConfig::max_api_version` it has no
dynamic rendering, because it does not offer that extension's two 1.2
dependencies by name, and at 1.2 and 1.3 it does.

Two columns are older than the rest. The version-tier build ran on the
Radeons, lavapipe, the Jetson, the RK3588, the BeaglePlay and the i.MX 8M
Plus; the Pis, the VisionFive 2 and the
RK3566 were off the bench by then, so the version each runs at is its
driver's own report (1.3.305 on the Pi 4, 1.3.225 on the VisionFive 2,
1.0.289 on the RK3566) and dynamic rendering is what a 1.3 driver must have.
The Pi 5's version was not read; it is listed beside the Pi 4 on the
strength of the same driver, which is an assumption until it is back.
The SA8155P's row was filled in later the same day: its driver reports
1.1.128, the one driver here that is 1.1 by its own report, and at 1.1 it
offers neither part of dynamic state and no dynamic rendering.

[`GpuSupport::pipeline_robustness`]: https://docs.rs/emblema-hal/latest/emblema_hal/struct.GpuSupport.html
[`GpuSupport::subresource_load`]: https://docs.rs/emblema-hal/latest/emblema_hal/struct.GpuSupport.html

## A caller's uniform arrays kept whole on Vivante's GLES, measured 2026-12-04

On the i.MX 8M Plus's GC7000UL, driver `6.4.11.p4.1190909`, a GLES draw whose
fragment program reads some but not all elements of an array in a uniform
block, at constant indices, reads and writes past the end of a 1,280-byte heap
block the driver allocated for the context. It is VIV-8 in
[vivante-spirv-crash](https://github.com/jwinarske/vivante-spirv-crash), with
a reproducer that shows it under valgrind. In a small process the overrun lands
in slack at the end of the block; in this repository's test binaries it is
what segfaulted `runtime_effect` on its first draw, every run, and what aborted
`catalog` and `cross_backend` with `munmap_chunk(): invalid pointer`. The
fixture effects read `stops[0]` and `stops[1]` of four, and `effect_wide` three
of 388 floats.

Which elements count as read is the driver compiler's decision. A program that
reads the rest only to multiply them by zero, or that copies the array to a
local first, still overruns, and the active-uniform queries report the
declared array either way. So the GLES backend does not refuse such programs;
on a driver whose `GL_VENDOR` names Vivante it renames the caller's `main` and
adds one that calls it, then, on a branch no fragment takes
(`gl_FragCoord.x < -1.0`), reads every element of each block array through an
index the compiler cannot fold. The built-in programs are left alone: none of
the forty variants reads part of an array.

| binary, GLES | `main` | arrays kept whole |
|---|---|---|
| `runtime_effect` | segfault, every run | passes, 5 of 5 |
| `cross_backend` | 8 failed, then an abort | 8 failed, no crash, 3 of 3 |
| `catalog` | aborted partway, `munmap_chunk()` | 21 passed, 16 failed, as with every effect replaced by a whole-array read |

The failures left are this driver's pixel differences, and were there before.
Under valgrind, `runtime_effect` shows no access past the driver's 1,280-byte
block, where `main` shows a read and a write past it on every such draw.
One `catalog` run of three died with SIGBUS after printing its result, at exit.
That is where VIV-9 is: Vivante's `libEGL` destroys, from an exit handler, the
GBM device the backend already destroyed after `eglTerminate`. It is a second
defect, with its own reproducer, and the runs with every effect replaced have
it too.

Vulkan is untouched. The same effects, on this driver's Vulkan, pass five runs
of five and show no access outside a heap block under valgrind.

## A texture made zeroed, measured 2026-12-05

`gpu::TextureDescriptor::zeroed` makes a texture whose every level and slice
holds zeros from the start, by a clear submitted when it is made, so that
what is refused for a texture nothing has written gives zeros instead
(#385). The tests that say so read back, copy out of, load and sample such
textures, and make an image of one. Each is made just after a texture of the
same shape is filled with other bytes and released, so that a clear that did
not happen shows as those bytes, not as fresh memory's zeros. With the clear
taken out, the test fails on the first level it reads.

Run under the validation layer, every test of `gpu_draw` and `gpu_image`:

| board, driver | `gpu_draw` | `gpu_image` | what was skipped |
|---|---|---|---|
| Raspberry Pi 4, V3DV | 50 of 50 | 7 of 7 | the stencil-only read back: no `S8Uint` |
| SA8155P, Adreno 640 | 50 of 50 | 7 of 7 | nothing of the zeroed tests |

Neither board's validation layer reported anything. On RADV, a depth clear
left out is not seen by the depth check, since the depth loaded from the
reused memory is already below the 0.001 tested; the stencil check, in the
same pass, is what fails there.

## Texture arrays, and a texture checked against its sampler, measured 2026-12-05

`gpu::TextureType::Texture2DArray`, `flutter_gpu`'s `texture2DArray`, is
sampled through a 2D-array view whatever its layer count, so that an array
of one layer is still an array to a `sampler2DArray` (#379). Every Vulkan
device reports `GpuSupport::texture_arrays`, since such a view is core.

Vulkan leaves a draw undefined where a view's type is not the one the
shader's sampler declares. So each shader's module is read, when it is
made, for the shape of every sampler its entry point reaches, and a texture
of another shape is refused at the draw: an array or a cube through a
`sampler2D`, a 2D texture of one layer or a cube through a `sampler2DArray`.

Run under the validation layer, every test of `gpu_draw` and `gpu_image`:

| board, driver | `gpu_draw` | `gpu_image` |
|---|---|---|
| Raspberry Pi 4, V3DV | 52 of 52 | 7 of 7 |
| SA8155P, Adreno 640 | 52 of 52 | 7 of 7 |

Neither board's validation layer reported anything, and each layer of a
three-layer array was sampled as its own color on both.

## A frame kept through a refused commit, measured 2026-12-05

A display commit that fails leaves the scanout target's frame acquired and
its fence in the slot, to be presented again or drawn again, and a Vulkan
fence gives its sync_file once (#396). The tests refuse commits from a
stand-in display, so they need a device that can allocate its own scanout
buffers, and need no display controller.

Run on `main` at c70287f, on boards with the validation layer installed,
one test at a time. Each row is the board's own GPU driver:

| board, driver | scanout | sync | `gpu_draw` | device loss |
|---|---|---|---|---|
| Raspberry Pi 4, V3DV | 23 of 23 | 12 of 12 | 52 of 52 | 11 of 11 |
| BeaglePlay, Mesa `pvr` at 650f0f9 | 23 of 23 | 12 of 12 | 51 of 52 | 11 of 11 |
| RK3566, PanVK from Mesa main of 2026-12-04 | 23 of 23 | 12 of 12 | 52 of 52 | 11 of 11 |
| i.MX 8M Plus, Vivante 6.4.11.p4 | skipped | 12 of 12 | 52 of 52 | 11 of 11 |

The i.MX's driver cannot allocate a scanout buffer, so the scanout tests
that need one skip there, and the one that reads the card's plane skips
because the plane advertises nothing; its sync tests export a sync_file
and ran. A second export from one fence is refused on all four drivers.
The SA8155P was in use elsewhere and was not run.

The same programs ran on lavapipe on the Pi 4, the BeaglePlay and the
RK3566. It exports neither a scanout buffer nor a sync_file there, so the
tests of both skip, and the rest pass but for the one below.

Two tests failed, one on `pvr` and one on lavapipe, and in both the test
was wrong, not the library. With the tests corrected, the first passes and
the second skips on the boards they failed on:

- On `pvr`, the zeroed-texture test loaded a level past the base, which is
  refused there because the driver loads the base into it instead (see
  `GpuSupport::subresource_load`). The test now expects that refusal where
  the driver has the fault, and loads the base level. The BeaglePlay was
  unreachable when the test was written.
- On lavapipe beside a real card, on the Pi 4 and the RK3566, the test that
  negotiates a layout with the card's plane had nothing from the render
  side to negotiate with. It skips now where the device advertises no
  format it can export and cannot allocate a scanout buffer. It failed the
  same way on the RK3566 on 2026-12-04. On the BeaglePlay it had skipped
  already, the card there refusing universal planes.

## A pass repeated makes no view and no framebuffer, measured 2026-12-05

A texture keeps the image views passes and draws make of it, and the
context keeps the framebuffer of each set of attachments, so a pass on
attachments drawn to before makes nothing on the device (#405). On
lavapipe of Mesa 26.2, which makes no image view until its queue thread has
finished drawing, `gpu_begin_pass` for such a pass behind a draw of twenty
million instances took about 2.5 s before, the whole of that draw, and
about 4 µs after, on an x86 desktop.

Only a pass repeated is spared. Each call below was timed on 2026-12-06
behind a draw of about 1.9 s on that desktop's lavapipe, of Mesa 26.2.8
(#410). A call that makes or destroys an image view waits for the whole of
the draw, and nothing else that was timed does:

| call, behind a draw of 1.9 s | took |
|---|---|
| `gpu_create_texture`, a render target | 25 µs |
| a pass repeated | 243 µs |
| the first pass on a level of its texture | 1.87 s |
| the first draw to sample its texture | 1.86 s |
| `gpu_write_texture` | 63 µs |
| `gpu_destroy_texture`, drawn to | 1.86 s |
| `gpu_destroy_texture`, sampled | 1.86 s |
| `gpu_destroy_texture`, neither | 29 µs |
| `gpu_create_buffer` | 36 µs |
| `gpu_destroy_buffer` | 25 µs |

The two passes are timed with their recording and submission, and the
destroyed textures had no unfinished user, so each was released in the call.
A view is kept for each level and slice attached, so a texture drawn to one
level at a time waits once for each. Making the views with the texture was
considered and left: it moves the wait to `gpu_create_texture`, which does
not wait now, and removes none of it. So the first use of a texture, and the
destruction of one that was used, wait on that lavapipe, and the
documentation of `gpu_begin_pass`, `gpu_draw` and `gpu_destroy_texture` says
so. Pipelines, shaders and render passes were not timed. Why it waits was
not traced.

It does not wait on a newer lavapipe. The same calls but the two on
buffers, timed the same day on the same desktop, on lavapipe built from
Mesa main at 3cab3758, which calls itself 27.0.0-devel, with the installed
26.2.8 timed again beside it:

| call, behind a draw of 1.7 to 2.0 s | Mesa 26.2.8 | Mesa main, 3cab3758 |
|---|---|---|
| `gpu_create_texture`, a render target | 38 µs | 33 to 54 µs |
| a pass repeated | 29 µs | 32 to 47 µs |
| the first pass on a level of its texture | 1.80 s | 0.11 to 0.13 ms |
| the first draw to sample its texture | 1.79 s | 0.66 to 0.72 ms |
| `gpu_write_texture` | 71 µs | 42 to 45 µs |
| `gpu_destroy_texture`, drawn to | 1.83 s | 44 to 49 µs |
| `gpu_destroy_texture`, sampled | 1.86 s | 43 to 51 µs |
| `gpu_destroy_texture`, neither | 22 µs | 36 to 48 µs |

Two runs on Mesa main, one on 26.2.8, and in every row on Mesa main the
long draw was still drawing when the call returned. The pass repeated is
quicker here than in the table above on both, a difference between runs
that was not looked into. `gpu_draw`, 60 of 60, `gpu`, 7 of 7, and the
device loss suite, 11 of 11, pass on the build from Mesa main under the
validation layer.

Why 26.2 waits was not traced, its source not being to hand. Mesa main's
lavapipe has no lock on its queue: it makes an image view's handles on the
screen, under a lock of llvmpipe's held briefly, and destroys them under
none. The tree's `26.3-branchpoint` tag, of 2026-10-15, reads the same, so
by its source 26.3 does not wait either; it was not measured, and which
commit made the change is older than the tree's history. So this is a limit
of lavapipe at Mesa 26.2, the one installed here, and not of Mesa main as of
2026-12-04.

Run on the change's branch, on boards with the validation layer installed,
one test at a time:

| board, driver | `gpu_draw` | `gpu` | device loss |
|---|---|---|---|
| Raspberry Pi 4, V3DV | 55 of 55 | 7 of 7 | 11 of 11 |
| Raspberry Pi 4, lavapipe | 55 of 55 | 7 of 7 | 11 of 11 |
| BeaglePlay, Mesa `pvr` at 650f0f9 | 55 of 55 | 7 of 7 | 11 of 11 |
| BeaglePlay, lavapipe | 55 of 55 | 7 of 7 | 11 of 11 |
| RK3566, PanVK from Mesa main of 2026-12-04 | 55 of 55 | 7 of 7 | 11 of 11 |
| RK3566, lavapipe | 55 of 55 | 7 of 7 | 11 of 11 |
| i.MX 8M Plus, Vivante 6.4.11.p4 | 55 of 55 | 7 of 7 | 11 of 11 |

The test that holds lavapipe to not waiting asserted on all three boards'
lavapipe; it did not skip. The SA8155P was in use elsewhere and was not
run.

A first run of the tests as first written failed twice, and in both the
test was wrong:

- The long draw was two million instances whatever the machine, a quarter
  of a second on the desktop and more than the two minutes the test allows
  on each board's lavapipe. It is sized now from a short draw timed first,
  to about a second.
- On `pvr` a pass loaded a level past the base, which is refused there
  (see `GpuSupport::subresource_load`). The test clears that level where
  the driver has the fault.

## What a stencil write mask does, asked of the device, measured 2026-12-06

Two drivers write stencil wrong through a write mask and are named for it:
VeriSilicon's on the GC7000UL writes every bit, and Qualcomm's on the Adreno
640 writes both faces through the front's mask. A device nobody measured
that has either fault was not refused, and drew a wrong stencil. The `gpu`
module now asks: the first draw that needs a mask to do what it says draws a
probe into a small target of its pass's stencil format and reads back what
the mask did (#363). The list stays, and a draw is accepted only where both
allow it.

Run on the change's branch, on boards with the validation layer installed,
one test at a time. The probe's own answer, whatever the device is named:

| board, driver | `gpu_draw` | a mask holds bits back | each face has its own |
|---|---|---|---|
| Raspberry Pi 4, V3DV | 60 of 60 | yes | yes |
| Raspberry Pi 4, lavapipe | 60 of 60 | yes | yes |
| BeaglePlay, Mesa `pvr` at 650f0f9 | 60 of 60 | yes | yes |
| BeaglePlay, lavapipe | 60 of 60 | yes | yes |
| RK3566, PanVK from Mesa main of 2026-12-04 | 60 of 60 | yes | yes |
| i.MX 8M Plus, Vivante 6.4.11.p4 | 60 of 60 | **no** | not measured |
| SA8155P, Adreno 640, Qualcomm 512.649.0 | 60 of 60 | yes | **no** |

Every stencil format the device draws into was measured and agrees: `S8`,
`D24S8` and `D32S8` on lavapipe, `pvr` and PanVK, `D24S8` alone on V3DV,
`S8` and `D24S8` on the i.MX, all three on the Adreno. The `gpu` suite, 7 of
7, and the device loss suite, 11 of 11, passed on each. The SA8155P was run
the same day on `main` at 0997f00, with the change merged and the product's
own stack running.

The last two rows are the ones that matter. Each driver is on the list,
and the probe, which does not read the list, finds each fault by drawing. On
the i.MX, of the 5 written through a mask of 4, 5 is there; the faces are
not measured there, since with every bit written there is nothing to tell
their masks apart by. On the Adreno a mask holds its bits back, and a quad
wound each way, front through 4 and back through 1, leaves the same value in
both halves. So both faults the probe is written to find have been found by
it on the device that has them, and not only by the probe drawing as if a
device had one, in
`a_stencil_fault_the_probe_finds_refuses_the_draws_it_would_get_wrong`.

## A circle or an oval whose stroke closed its hole, run 2026-12-06

A circle stroked at least as wide as its diameter, and an oval stroked at
least as wide as its shorter axis, is filled as what its outer edge encloses
where it was stroked as a band that lay over itself (#417 for the circle,
and the change after it for the oval; `docs/non-parity.md`, section 13). The
two tests that say so are in the public API suite, which takes Vulkan
wherever there is one, so for this run its context was made to take the
backend an environment variable names, a change to the test's harness that
is not in the tree. Not under the validation layer: that suite makes its
context without it.

| board, driver | Vulkan | GLES |
|---|---|---|
| Raspberry Pi 4, V3DV and V3D | 2 of 2 | 2 of 2 |
| Raspberry Pi 4, lavapipe | 2 of 2 | |
| BeaglePlay, Mesa `pvr` at 650f0f9 | 2 of 2 | |
| BeaglePlay, lavapipe and llvmpipe | 2 of 2 | 2 of 2 |
| RK3566, PanVK and Panfrost, Mesa main of 2026-12-04 for Vulkan | 2 of 2 | 2 of 2 |
| i.MX 8M Plus, the vendor's driver | 2 of 2 | 0 of 2 |

The circle's test alone ran first, at `6e10af1`, with the same result in
every cell.

The two that fail on the i.MX 8M Plus's GLES fail with most of that suite,
and not by anything these changes do (#419). The whole of it, run there on
GLES at `6e10af1`, passes 115 of 300. A probe drew seven shapes on each
backend, at four samples and at one. An antialiased solid circle, which the
distance field draws, came out right on both. A solid rectangle, a solid
circle without antialiasing, a solid triangle, and a gradient in a circle, a
rectangle and a stroked circle, came out right on Vulkan and left the target
as it was cleared on GLES, every draw returning without an error. So a draw
in a solid or a gradient material draws nothing there, on driver 6.4.11.p4,
and it is not new: the same probe built at the tree of 2026-12-01 gives the
same, restarting the compositor changes nothing, and the run saved on
2026-12-02, on the image before and driver 6.4.11.p2, already has the GLES
backend's one-quad test reading back zeros. Whether the driver or the
backend is at fault was not known when this was written; the next section
has the answer. This suite had not run on a board's GLES before, taking
Vulkan as it does. The log is kept outside the tree.

## A module-scope variable read as zero on Vivante's GLES, measured 2026-12-06

What drew nothing on the i.MX 8M Plus's GLES (#419) was one variable of the
built-in fragment shader. `solid.wgsl` carried a shape's coverage from
`shade` to `fs_main` in a module-scope variable, initialized to one and
written only by the arms that measure a coverage: the rounded rectangle, the
ellipse, the point field, the blurred rounded rectangle, the shadow mesh and
the glyph. `fs_main` multiplied every fragment by it. On the GC7000UL's GLES,
driver `6.4.11.p4.1190909`, `fs_main` read it as zero on every draw whose arm
did not write it, so a draw in a solid color or a gradient came out as
nothing, with no compile or link diagnostic and no error from the draw. Those
two are what was measured one at a time; an image, a mesh, and the blur and
morphology passes do not write it either. A draw whose arm wrote it, the
distance-field shapes and the glyphs, came out right, which is why those
were the only ones that had.

It was found by replacing the fragment source the backend links with a file
named in the environment, a change to `build_solid_program` that is not in
the tree, and running `a_full_quad_covers_the_target_in_the_paint_color`:
one quad over the whole target, solid red, `BlendMode::Src`. The read-back
pixel is what the shader wrote.

| the core variant's fragment stage | pixel read back |
|---|---|
| as translated | `[0, 0, 0, 0]` |
| without the multiply by the variable | `[255, 0, 0, 255]` |
| without the one store to the variable, in a function this draw does not call | `[255, 0, 0, 255]` |
| writing the variable to the red channel in place of the color | red 0 |
| the same, a second variable beside it that nothing writes, initialized to 0.5, to green | red 0, green 128 |
| the same, the variable read into a local before `shade` is called and that written too | both 255 |
| the variable assigned one as `main`'s first statement, with or without its initializer | red 0 |

So it is not the initializer that is lost: a variable no function writes
keeps its own, and assigning this one in `main` does not help. It is the
value after a call to a function that has a store to it somewhere, taken or
not. Cut down to a shader written by hand, it is this, with the paint's
uniform block declared above it and `params.y` zero as a solid color has it:

```glsl
float g = 1.0;
vec4 f() {
    if (p.params.y < 0.5) { return vec4(1.0, 0.0, 0.0, 1.0); }
    g = 0.75;
    return vec4(0.0, 1.0, 0.0, 1.0);
}
void main() { vec4 c = f(); o = c * g; }
```

That reads back `[0, 0, 0, 0]` where GLSL ES 3.00 says `[255, 0, 0, 255]`.
Without the store it reads back red. With the store in a function `f` calls,
in a branch that is not taken and has no early return before it, or in a
`switch` arm, it reads back zeros. With `float b = g;` before the call and
`o = c * g * b` it reads back red. It is the driver's compiler, and it is in
`6.4.11.p2` as well: the run saved on 2026-12-02 fails the same test.

The shader no longer has such a variable. `shade` takes a pointer to a local
of `fs_main` and writes the coverage through it, which the translator emits
as an `inout float`, and each shape's function returns its coverage in place
of a color. `no_stage_keeps_a_variable_at_module_scope`, in the shaders
crate, reads every GLSL source that crate emits, from a table its build step
writes, and fails if one comes back. A caller's own fragment program is not rewritten: a
runtime effect that keeps such a variable will meet the same compiler on
this driver.

Run on the four boards with the change, the public API suite made to take
the backend an environment variable names as in the section before, and not
under the validation layer. `render` is the GLES backend's own drawing
tests; the Vulkan backend's (`draw`, `paint`, `blend`, `msaa`, `stencil`,
`sampling`, `runtime_effect`, `batch`, `prepare`, `pixels`) pass whole on all
four, which is also what says Vivante's SPIR-V decoder takes a function
parameter that is a pointer, the first this shader has had.

| board, GLES and Vulkan drivers | `render` | public API, GLES | public API, Vulkan | `cross_backend` |
|---|---|---|---|---|
| Raspberry Pi 4, V3D and V3DV | 15 of 15 | 301 of 301 | 301 of 301 | 8 of 8 |
| RK3566, Panfrost, and PanVK of Mesa main, 2026-12-04 | 15 of 15 | 301 of 301 | 301 of 301 | 8 of 8 |
| BeaglePlay, llvmpipe, and Mesa `pvr` at 650f0f9 | 15 of 15 | 300 of 301 | 295 of 301 | 6 of 8 |
| i.MX 8M Plus, the vendor's driver | 15 of 15, from 6 | 295 of 301, from 115 of 300 | 237 of 301 | 2 of 8, from 0 |

What still fails is not this. On the BeaglePlay the same binary built with
the shader as it was fails the same six on Vulkan, and the one on GLES is
`the_backends_agree_on_a_layered_frame`, which draws on both and is one of
those six, differing by 127 before and after; `cross_backend` was not run
there with the shader as it was. On the i.MX 8M Plus's Vulkan each of the 64
is in the run saved on 2026-12-04, which had 66. Its six on GLES are three
that draw on both backends and fail on Vulkan with the values they had
before (`a_drawn_surface_is_sampled_as_an_image_on_both_backends`,
`a_layer_that_asks_for_nothing_keeps_the_tones_of_what_it_holds`,
`a_runtime_effect_reads_its_own_position_under_a_transform`), the layered
frame again at 127, and two that are GLES's own and small: a rotated
difference clip that removes 14,786 pixels where 14,784 are expected, and a
sprite stretched from two texels that reads 16 where 15 is expected. Its
`cross_backend` no longer has an empty frame from GLES; 53 of 74 corpus
scenes agree across its two backends, and which backend the other 21 are
wrong on has not been looked at. The logs are kept outside the tree.

## V3D's advanced blend equations are not used, measured 2026-12-07

On the Raspberry Pi 4 (V3D 4.2) and 5 (V3D 7.1), a scene that composites a
layer with an advanced blend mode rendered wrong, and differently each time
(#426). `frame_loop` failed 2 or 3 of its 6 tests on both boards. The
subject of #422 rendered twice in one context with nothing between read 255
levels apart. It had green at 255 in a scene with no green anywhere, and
alpha 165 over an opaque background. It is the same on Mesa 26.2.2, 26.2.8
and main at 42ebaf851fe, which was cross-built for the Pi 4.

The earlier Pi runs did not reach it. *Which driver the GLES instability
is* above records the Pi 5 as having no `advanced_blend` on 2026-10-07,
with no Mesa version, so whether that reading was wrong or an older Mesa is
not established. Mesa's source offers `GL_KHR_blend_equation_advanced` and
its coherent form on any driver with coherent framebuffer fetch, which V3D
has, and lowers each advanced equation into the fragment shader; that is
read from the source, not measured. V3D's Vulkan driver offers no
`VK_EXT_blend_operation_advanced`, so the Vulkan backend never takes this
path.

Placed with a scratch build carrying switches, `ablate-the-late-variant` on
both boards, two runs of three fresh contexts per row:

| change | Pi 4 | Pi 5 |
|---|---|---|
| none | 255 levels | 255 levels |
| `glFinish` after every pass | 255 | 255 |
| every new texture cleared to magenta on creation; no magenta appears | 255 | 255 |
| every texture unit unbound after every pass | 255 | 255 |
| the coherent form hidden, so a `glBlendBarrierKHR` precedes every advanced draw | 255 | 255 |
| the extension hidden, so the canvas blends in the shader | 0 on every variant | 0 on every variant |

A hash of every intermediate pass showed the passes before the composite
identical between renders. So it is not synchronization between passes, a
read of memory nothing wrote, a texture left bound or a missing barrier.
What the ablation needs is the layer composited by an advanced equation, a
draw that samples a texture. The advanced draw inside the layer is not
needed for it: with that draw blending `SrcOver`, it still fails.

A draw that samples a texture with an advanced equation is not enough by
itself, though. Three C programs with nothing of emblema's in them, in
`~/.cache/emblema-board-runs/repro-426/` on the development host, were right
on the Pi 4. `v3d-advanced-blend.c` draws a 64x64 texture over a cleared
target by `multiply`, `difference`, `overlay` and `screen`, within a level in
50 renders of 50; it included a shader written to make the compiler spill,
and V3D did not spill it. `v3d-advanced-blend-frame.c` takes the shape of the
catalog's `blend/blend-mode-src-alpha-*` plates: 0 of 20 frames wrong.
`v3d-advanced-blend-quad.c` draws `screen` and `multiply` as one triangle and
as a two-triangle quad, over an opaque backdrop and over the failing test's
translucent one: 0 of 20 renders wrong in every case, so neither the geometry
nor the backdrop is it.

**The renderer's own shader is what reaches it, and the fault is the
driver's.** An apitrace capture of
`every_advanced_mode_composites_a_group_by_its_equation`, with the extension
kept, replays headless with `eglretrace` (surfaceless) to exactly the failing
run's pixels. The failing draw is one quad over a 16x16 RGBA8 target cleared
to `(0.264, 0.396, 0.616, 0.88)`, sampling a uniform 16x16 layer
`[211, 94, 35, 235]`, with `glBlendFuncSeparate(ONE, ZERO, ONE, ZERO)` and
an advanced equation: one color attachment, single-sampled. The program
declares `blend_support_all_equations`, and the driver offers the coherent
form, so no barrier is needed.

`v3d-advanced-blend-traced.c`, beside the others, replays that draw with the
traced vertex and fragment shaders, vertex, index and uniform data, and
nothing else. Its `add` row blends with `GL_FUNC_ADD` instead, which shows the
shader's own output; that is exact, so the error is in applying the
equation:

| | Pi 4, Mesa 26.2.8 | Pi 4, Mesa main 42ebaf851fe | Pi 5, Mesa 26.2.2 |
|---|---|---|---|
| the shader alone (`add`) | exact | exact | exact |
| `screen` | 224 of 256 pixels wrong, worst 77 levels | the same | 62 of 256 wrong in the first wrong render, worst 77 |
| `multiply` | 224 of 256 wrong, worst 102 | not run | not run |
| `difference` | 224 of 256 wrong, worst 123 | the same | 62 of 256 wrong in the first wrong render, worst 123 |

On the Pi 4 the reproducer is wrong the same way every render; the
renderer's full scene varied between renders, which this one draw does not.
The middle pixel under `screen` reads `[223, 158, 93, 243]` against the
equation's `[223, 158, 170, 253]`, and `blend_modes` reported the same wrong
value, against its own `[223, 158, 171, 253]`. On the Pi 5 it differs between
renders: 2 of 9 renders differ from the first under `screen`, 8 of 9 under
`difference`. The wrong pixels are mostly in rectangular blocks: on the Pi 4
all but one 8x4 block, and on the Pi 5 mostly blocks of 8x4 and 4x2.

One difference between this shader and the ones that work is that it
spills, though it differs in size, loops, uniforms and samplers as well. V3D's
shader-db reports 2511 instructions, 2 threads and **7 spills and 10 fills**
on the Pi 4, and 2219 instructions with **33 spills and 20 fills** on the
Pi 5. That the spilling is what interacts with the lowered equation is a
reading, not a tested one.

With the extension kept (`EMBLEMA_WORKAROUNDS=avoid-advanced-blend=off`), the
existing suites see it on both boards:
`every_catalog_scene_renders_the_same_twice_in_one_context` fails, with
all fifteen `blend/blend-mode-src-alpha-*` plates 194 to 255 levels apart
between two renders. On the Pi 4,
`every_advanced_mode_composites_a_group_by_its_equation` in `blend_modes`
fails too. As the backend ships, `public_api` (301), `catalog` (37),
`blend_modes` (13), `cross_backend` (8 and 2), `conformance` (11), `golden`
and the GLES backend's own tests (31) all pass on both boards.

**What the backend does.** `avoid-advanced-blend`, in the registry in
`crates/emblema-hal-gles/src/workarounds.rs`, takes both extensions out of the
set a context reads its capabilities from, when `GL_RENDERER` begins
`V3D `. That is the subtraction a withheld `Capability::AdvancedBlend`
makes. `advanced_blend` is then false, and the canvas blends those modes in
the shader against a copy of the target. `EMBLEMA_WORKAROUNDS=avoid-advanced-blend=off`
keeps the extension, for measuring a later Mesa. With that, on both boards:

- `frame_loop`: 3 pass and 3 skip, in three runs each. The three that skip
  are the ones about the driver's equations, which failed or skipped
  before; they say the context has no advanced blending.
- Every `ablate-the-late-variant` variant reads 0, two runs each.
- 200 generated cases with `FRAME_LOOP_WAIT_MS=60` pass.

The cost is one full-target redraw per advanced draw, which the shader path
always costs. How much frame time that is on a Pi was not measured.

**Reported:** not yet. A Mesa issue is drafted from the traced reproducer,
in #336 with the other driver faults, and the results and the reproducer's
source are on #426.

Logs: `~/.cache/emblema-board-runs/{rpi4,rpi5}-2026-12-07-426/`, the trace
in `rpi4-2026-12-07-426/trace/`, and the reproducers in `repro-426/`, on the
development host.

## Every image is one texel wide on Vivante's Vulkan, measured 2026-12-07

On the i.MX 8M Plus (GC7000UL, VeriSilicon Vulkan 6.4.11), every image drew
from the wrong texels (#433): a checkerboard came out as its average color,
and `an_image_paint_draws_a_texture_through_the_api` read `[128, 128, 64]`
where a quadrant of red was drawn. That is the average of the test image's
four colors, and it is what a linear filter gives at the image's center.
The board's Vulkan `public_api` had failed 64 tests this way since before
the image update of 2026-12-04, images, sprites, meshes, blurs and
morphology among them. Its GLES backend drew the same images correctly.

The first guess was the varying defect above, the texture coordinate
arriving as the position builtin. Routing every varying the shader's arms
read through a `var` changed nothing: the same 64 failed.

Writing `textureDimensions(image_texture)` out as the color instead, divided
by eight, gave the answer:

| | level 0 | level 1 | level 2 |
|---|---|---|---|
| RADV | 4 | 2 | 1 |
| GC7000UL | **1** | **1** | **1** |

The level written as a signed or an unsigned integer made no difference. The
driver answered `OpImageQuerySizeLod` with one by one for that image, four
texels square, at each of its levels. Other sizes were not probed, but none
of the suite's image tests passed before the change, and all but one, below,
pass after it. `sample_image` holds the coordinate half a texel inside the image,
and with an image one texel wide both bounds are 0.5, so every fragment
samples the center. Nearest, cubic and mipmapped sampling, sprites and
meshes all read the same size.

**What the renderer does.** The shader no longer asks the texture.
`layout::TEXTURE_SIZE`, the first two floats of the fourth stop color,
which an image and a mesh do not use, carries the size of the texture bound
at the draw's slot. Both backends write it while packing the draw's block,
through `BatchDraw::to_uniform_sampling`, as they already write the dither.
`texture_size()` in `solid.wgsl` reads it. Every backend does this, not
Vivante alone, so one shader serves all of them.

With it, on the i.MX's Vulkan, `public_api` goes from 237 to 297 of 301,
with none newly failing. Of the four left, three failed the same way before
and are not about images: `a_difference_clip_removes_the_rectangle_and_nothing_else`,
`a_stencil_clip_survives_the_pass_a_backdrop_filter_cuts` and
`a_runtime_effect_reads_its_own_position_under_a_transform`. The fourth,
`a_sprite_can_be_drawn_from_a_sheet_by_naming_its_texels`, now gets past
the size and reads 16 where it wants 15 at a texel's center: one level, not
shown to be more than the filter's precision on this device.
`cross_backend` on the board goes from 2 to 7 of 8; it makes no surfaceless
GLES context there, so that is Vulkan alone, and the GLES backend on this
board was not run with the change. On the Pi 4, `public_api` (301) and
`catalog` (37) pass with it.

Logs: `~/.cache/emblema-board-runs/imx8mp-2026-12-07-433/` on the
development host.

## A path clip after an unclipped draw admits nothing on Vivante's Vulkan, measured 2026-12-07

On the i.MX 8M Plus (GC7000UL, VeriSilicon Vulkan 6.4.11), Flutter's
new_gallery drew nothing under its top-level `ClipRRect` through fl-engine
(#432). fl-engine's clip probe narrowed it: in one picture, a rounded-rect
clip alone and a star-shaped path clip alone drew nothing, while a
rectangular clip and every nested pair drew. `public_api`'s own path clip
tests passed on the board.

The probe rebuilt as an emblema test, run on the board and varied one thing
at a time (each cell is a `save`, a `clip_path`, a red rectangle and a
`restore`):

| what came before the clip in the pass | the clip |
|---|---|
| nothing: the clip is the pass's first draw | drew |
| a full-target background rectangle | **nothing** |
| a small rectangle nowhere near the clip | **nothing** |
| the previous cell's clip being undone by its `restore` | drew |
| an unclipped red rectangle, the cell before | **nothing** |

Preparing pipelines ahead and making the stencil buffers ahead, both of
which fl-engine does, changed nothing; neither did the sample count. What
decides it is whether the draw before the clip was unclipped. Once a pass has
a stencil buffer, an unclipped draw uses the content pipeline, which tests
the stencil and writes none, at a reference of zero. A clip at the first
depth narrows with a pipeline of its own, and compares against zero too. The
backend recorded `vkCmdSetStencilReference` only when the value changed, so
it set zero under the content pipeline and skipped it for the clip's. Vulkan keeps dynamic
state across a pipeline bind, but this driver evidently does not keep the
reference: the clip then compared against something other than zero, and
admitted nothing. Setting it again after every bind is what fixed it, so
that is the inference rather than a reading of the driver. A clip after a
`restore` worked because the undoing draw's reference was nonzero, so the
clip's own zero was set again.

**What the backend does.** `record_draw` in
`crates/emblema-hal-vulkan/src/render.rs` forgets the reference it recorded
whenever it binds a pipeline, so the next draw sets it again: one command
per bind, on every device. With that, every cell of the rebuilt probe draws
on the board. `a_path_clip_after_an_unclipped_draw_still_admits_its_inside`
covers the order the existing tests missed: on the board it fails without
the change and passes with it. Whether the scissor, also set only when it
changes, has the same trouble was not shown.

Logs: `~/.cache/emblema-board-runs/imx8mp-2026-12-07-432/` on the
development host.

## A member of a structure is passed wrongly on Vivante's stock Vulkan compiler, measured 2026-12-08

The i.MX 8M Plus image carries an implicit Vulkan layer,
`VK_LAYER_viv_spv_inline` ("Work around Vivante GC7000UL shader compiler and
driver defects"), which inlines every shader module before the driver sees
it. `VIV_SPV_INLINE_DISABLE=1` turns it off, and the driver then compiles
emblema's SPIR-V itself. fl-engine found images drawing as flat colors that
way in 0.8.1 (#438), as if #434 were not there.

`public_api` on the board, Vulkan. The last row fails the same three tests
both ways:

| build | with the layer | without it |
|---|---|---|
| main before #434 (cca7ce8) | -- | 201 of 301 |
| main (2382e51) | 299 of 302 | 208 of 302 |
| `shade` passing its arguments through `var`s | 299 of 302 | 296 of 302 |
| and `fs_main` passing the tint through one | 299 of 302 | **299 of 302** |

So #434 did not cause it: a hundred failed before it. It did change which.
Twelve passed after it and six others failed, layers and filters among them,
and all six pass with the change below. The three that fail with the layer
are older and unrelated: a difference clip two pixels off, a runtime effect
under a transform, and a sprite one level off.

A probe drew a 4x4 image of four colored quadrants at 128x128 and returned
intermediate values in place of the color. Without the layer, the texture's
size, the source rectangle and the clamp bounds all came out as they did with
it. The coordinate did not: `to_gradient_space(clip)` gave the same value at
every fragment, so the clamp held it at one texel. `shade` had passed
`in.clip`, a member of its `VertexOutput` parameter, straight to
`sample_image`. Gradients reach the same `to_gradient_space` through
`gradient_space(in)`, which takes the whole structure, and they passed.

Copying `in.clip` and `in.uv` into `var`s before `shade`'s switch fixed the
probe pixel for pixel and 88 of the 94 failing tests: images, meshes, blurs,
morphology, layers and the shapes measured from the vertex. Three of the six
left were atlas tests, where `fs_main` passed `in.tint` to `blend_tint`; a
`var` fixed those too. A component of a vector parameter, as `tile_uv`
passes `uv.x`, arrived intact, and so did a whole structure.

`the_shader_passes_no_member_of_a_parameter_to_a_call` reads the built SPIR-V
and fails if a call's argument is once again a member of a structure
parameter, or of the structure an entry point builds from its inputs. Without
these changes it finds ten.

Whether the layer is still needed for anything else was not measured: these
runs crashed nowhere without it.

Logs: `~/.cache/emblema-board-runs/imx8mp-2026-12-08-438/` on the
development host.

## A program rebound while still bound on the GC7000UL's GLES, measured 2026-12-08

On the i.MX 8M Plus's GLES (Vivante GC7000UL, driver `6.4.11.p4.1190909`), a
`Multiply` draw on the frame and then a `Multiply` draw in a layer at 0.3
opacity read alpha 255 at (10, 10) the first time a context rendered them and
112 every time after (#427). emblema makes and frees its layer targets every
render, which is VIV-5's workaround, and the fault stayed.

Changes made at the start of every submit, in a scratch copy:

| change | every render after the first |
|---|---|
| none | 112 |
| `glFinish` | 112 |
| relink every program, or only the advanced-blend ones, or one of them, at any pass | 255 |
| create and delete a program object | 112 |
| link a small unrelated program | 112 |
| `glBlendEquation(FUNC_ADD)`, `glBlendFunc(ONE, ZERO)` or `glDisable(BLEND)` | 112 |
| `glUseProgram(0)` | **255** |

Each pass binds its first program anew, but that program was usually still
bound from the pass before; linking leaves none bound, which fits the relinks.
Why the driver needs it is not known.

**What the backend does.** `submit_batch_textured` unbinds the program before
its draw loop. With that, every variant of the probe reads 255 on every
render. It is not VIV-5: that fault's raw-GL probe reads 31 in `stencil` and
`under-draw` with the unbind as without it, and fresh framebuffers, which cure
VIV-5, do not cure this.

`frame_loop` runs on this board's GLES without editing it: asked for the
surfaceless display, the backend takes GBM where Mesa's platform is absent,
built with the `gbm` feature. Its generated-scene property passed 200 cases
at 60 ms on GLES with and without the change, because the generator did not
draw this scene in that run; the probe is the evidence.

Logs: `~/.cache/emblema-board-runs/imx8mp-2026-12-08-427/` on the development
host.

## A vertex stage reading zeros on the GC7000UL's Vulkan, measured 2026-12-08

On the i.MX 8M Plus (Vivante GC7000UL, Vulkan driver `6.4.11.p4.1190909`),
every runtime effect read its own position as (0, 0), so
`a_runtime_effect_reads_its_own_position_under_a_transform` failed there on
Vulkan, with the inlining layer loaded and without it (#440). GLES on the same
board drew it right.

Probes, each a scratch copy of that test with a mode number in the caller's
floats, placed it. The effect's draw landed and its fragment stage read its
floats. A constant written to the `local` varying arrived intact. But the
vertex stage read every float as zero through `effect_mapping`, the vertex
stage's view of the paint buffer, which `solid.wgsl` declares at set 1,
binding 0 next to the fragment stage's `paint`. Read through `paint`, the same
floats came out right. Each entry point uses only its own variable, which
Vulkan allows; the driver does not serve the second.

**What the backend does.** `build.rs` emits `SOLID_VS_SPV`, `vs_main` alone,
which naga writes with only the variables it uses, and `build_pipeline` takes
every vertex stage from it. The variants keep both stages: their fragment
stage reads `paint`, which arrives intact. A test in `emblema-shaders` fails if
that module ever declares a binding twice or holds more than the vertex stage.

With it, `public_api` passes 300 of 302 on the board's Vulkan, with the
inlining layer loaded and with it turned off, where main passed 299; the
runtime effect test is the one that changed.

The two left were precision, and pass 302 of 302 both ways since. The sprite's
two-texel check allows two levels since #443, for lavapipe and KosmicKrisp,
which round the same 15.47 apart; the board's 16 is inside that. The rotated
difference clip removed 1598 pixels where 1600 centers lie inside it: the
board's Vulkan driver reports `subPixelPrecisionBits` 4, the least Vulkan
allows, and at that snapping 24 of those centers are near enough an edge to
go either way. The test now counts them and allows that many, on every
device; a bounding box is off by about 1150.

Logs for that run: `~/.cache/emblema-board-runs/imx8mp-2026-12-08-440b/`.

Logs: `~/.cache/emblema-board-runs/imx8mp-2026-12-08-440/` on the development
host.

## A compiler warning filed as an error on the VisionFive 2's GLES, measured 2026-12-08

On the VisionFive 2 (PowerVR B-Series BXE-4-32), Imagination's GLES driver
(`GL_VERSION` "OpenGL ES 3.2 build 1.19@6345021", the newest in StarFive's
driver repository on 2026-12-08) failed 5 of `frame_loop`'s 6 tests, built
for the board with `DisplayTarget::Gbm` substituted: each on "driver
reported errors" when its checked context was dropped, though what they drew
was right (#428). Every message listed was "For Shader N, WARNING: 0:3:
Interface block type in this shader".

A probe compiling emblema's GLSL on the board found it. No source compiles
with a warning as emitted; the warning comes from
`layout(blend_support_all_equations) out;`, which `with_advanced_blend`
inserts after the version line so `GL_KHR_blend_equation_advanced` may
blend the shader. Every legal spelling of the declaration gets it, and its
info log stops at "in this shader" too. Putting the qualifier on the output
variable is a compile error. With every debug message turned on, the driver
files that warning from `GL_DEBUG_SOURCE_SHADER_COMPILER` with
`GL_DEBUG_TYPE_OTHER` at high severity, which the checked context counts as
an error. Without every message turned on it does not file it at all.

**What the backend does.** `kept` in `crates/emblema-hal-gles/src/debug.rs`
keeps that one message, from that source and type, as a warning, on the
renderer named exactly "PowerVR B-Series BXE-4-32", as it already does for
one note on the Adreno 640. Anything else at high severity is still an
error. With that, `frame_loop` passes 6 of 6 on the board. The GLES
backend's `render` (15) and `context` (12) tests passed there before and
after: they never build the advanced-blend program.

Mesa is no alternative on this board for GLES: it has no PowerVR GLES
driver, and its Vulkan driver needs the upstream `powervr` kernel driver,
where the board runs Imagination's `pvrsrvkm`.

Logs: the two `vf2-2026-12-08-428` files in `~/.cache/emblema-board-runs/`
on the development host.

## Advanced modes blended in the shader on the GC7000UL's Vulkan, measured 2026-12-09

On the i.MX 8M Plus's Vulkan (Vivante GC7000UL, driver `6.4.11.p4.1190909`),
`frame_loop`'s generated-scene property failed: a layer at 0.3 opacity
compositing `Multiply` rendered differently after another frame, by 125
levels (#452). It had never run there before #443, since `vulkan()` asked only
for a software device.

The device has no `VK_EXT_blend_operation_advanced`, so the canvas blends the
advanced modes in the shader. It cuts the pass and has the draw read the cut
back as its destination. Every such draw was wrong on every render, and the
property saw only the pixels that also changed between renders. `blend_modes`
failed four tests there on main: every Vulkan equation check and the three
shader-blend tests. A scratch probe found two separate faults, each present
with the inlining layer loaded and with `VIV_SPV_INLINE_DISABLE=1`:

| probe, Screen with an opaque black source, which returns the destination | inside the draw |
|---|---|
| main | `(0, 255, 0, 255)` over every background but red, which gave black |
| the shader's output replaced by the destination it read | the background of the render before, in another context |
| as above, the background painted by a draw instead of the clear | right |
| `blend_tint`'s two `select`s written as `if`s | right where the background was painted; stale where it was cleared |
| the clear made by `vkCmdClearAttachments` instead of the load op | unchanged |
| the destination sampled at the pixel's center instead of fetched | right |
| both changes | right, every background, every mode tried |

1. **A fetch reads under a clear.** `textureLoad` of pixels a pass's clear
   wrote returned the memory under the clear, which was whatever an earlier
   render left there. A sampled read of the same texture was right, which is
   why the cut redrawn by an ordinary composite came out right around the
   draw. This fits a fast clear that the fetch path ignores, but that is a
   guess.
2. **A `select` between vectors gives the wrong one.** In `blend_tint`,
   `select(dst.rgb / da, vec3(0.0), da <= 0.0)` came out as zero or green
   whatever `dst` was. Dividing into a `let` first made no difference, and
   neither did a `select` on the undivided color. The `select`s in
   `rounded_rect_space` and `gradient_space` choose on a uniform and draw
   right there; why this one differs is not known.

**What the renderer does.** `blend_tint` unpremultiplies with an `if` for
each operand, on every device; it gives what the `select`s gave, and a
defined zero where alpha is NaN. The destination read is a choice of variant,
`emblema_shaders::Destination`: `Fetched` is the exact read every device
keeps, and `Sampled` reads with `textureSampleLevel`. The Vulkan backend asks
for `Sampled` only on this driver (`sample-destination`, by vendor, device
and driver version, as the stencil write mask's workaround is), and
`only_the_fetched_destination_variants_fetch` holds each variant to its read.

The sampled read was first written for every device, at `position.xy`
divided by the texture's queried size. A review found the risk in that: a
coordinate a rounding step short of a texel's center, under a filter that
truncates, weighs in the neighbor, where a fetch is exact. So it became this
driver's alone. Then one-pixel stripes showed the size query itself was
wrong there: the driver answered one by one, as it did for the images of
#434, and every fragment read the same pixel. The uniform backgrounds every
earlier check used could not show it. The coordinate now comes from the
clip position, which is the pixel's place in the target with no size asked.
A pass that reads a destination draws the cut back over its whole target
first, so it is never narrowed to a viewport, and that is the pixel's place
in the destination too. `a_destination_read_in_the_shader_lands_on_each_pixel` draws
the stripes at 1366 wide and 1080 tall, on both backends with the blend unit's
modes withheld, and on Vulkan a second time with
the `sample-destination` workaround turned on, which asks for the sampled read on
any device, so that path is tested off this board too. Off it, the sampled read
was not always exact: on a Mali-G57 and on SwiftShader the linear filter it
went through mixed in about 1/255 of the neighboring pixel, so it now reads
through a nearest sampler of its own (`on-android.md`, #460).

| on the board's Vulkan | fetch (main) | sampled at the queried size | sampled at the clip position |
|---|---|---|---|
| `blend_modes` | 9 of 13 | 13 of 13 | 14 of 14, with the stripes test |
| `public_api`, `--test-threads=1` | -- | 302 of 302 | 302 of 302 |
| `frame_loop` | fails, 125 levels | 6 of 6 | 6 of 6 |
| stripes, 128 to 1920 wide and 1080 to 1366 tall | -- | half of every picture wrong | exact |

Logs: `~/.cache/emblema-board-runs/imx8mp-2026-12-09-452/` on the development
host.

The table is from before the nearest sampler (#470). With it, on 2026-12-15 at
406823f, `blend_modes` still passes 14 of 14, the stripes test on `vulkan`,
`vulkan, sampled` and `gles` among them, and `public_api` 302 of 302. The tests
were built with `DisplayTarget::Gbm` for `Surfaceless`; `frame_loop` and the
wider stripes were not run again. Logs:
`~/.cache/emblema-board-runs/imx8mp-2026-12-15-460/`.

## A barrier V3DV loses between submissions

On a Raspberry Pi 5, flutter_scene drew skinned models cut into pieces along
the tiles (#474). Their vertex stage samples joint matrices from a texture that
`gpu_write_texture` has just written. The write is a submission of its own,
not waited for, and ends in a barrier that covers the submissions after it.
Mesa's V3DV drops a barrier still pending when a submission ends, so the next
pass could bin its geometry from the old texels. Mesa fixed it in a1afc781189,
"v3dv: store pending barriers for next submissions" (2026-11-25, marked for
26.3); which releases have it is not established here.

`a_vertex_stage_reads_what_the_submission_before_it_wrote` shows it without a
model: what the vertex stage reads decides which half of the target a quad
lands in, and changes every round.

A pass's outgoing dependency is the same trouble by another way. V3DV does not
lose it; it never acts on a dependency outside the pass, with that fix or
without. So a driver that has the fix still needs what follows after a pass.

**What the renderer does.** On Broadcom's vendor id, each recording of the `gpu`
module's opens with a barrier for every stage but the vertex ones, and so does a
2D frame that draws a texture of that module's. The frame was not seen to go
wrong without it; its own barrier does not name the copy, so it leans on the
lost one all the same.

The vertex stages have a barrier of their own before each pass, and it names one
image. V3DV runs a pass in two parts, the binning of its geometry and then the
rendering. Told that memory changed for the vertex stages, it holds back the
binning of any draw that reads a vertex or a uniform, which is every draw. Told
that an image did, it holds back a pass only if a vertex stage in it samples a
texture. Which image makes no difference, so it is the context's one-pixel one.
While a copy into a buffer is not known to be over, the barrier covers all
memory again, since a draw may read that buffer for its vertices.

The first form of this was one barrier over all memory for every stage. What the
narrower ones gain, measured by fl-engine on a Pi 5 at 1280x1440, in display
frames a second, with 3 runs each of fscene and 2 of Toon, all within 0.2:

| 2026-12-17 | one barrier (c804b11) | the narrower ones (f4f66d6) | none |
|---|---|---|---|
| fscene (animated) | 33.6 | 34.1 | 42.1 |
| Toon | 57.1 | 60.0, the display's limit | 60.0 |
| new 3D pictures a second, fscene | 11.2 | 11.4 | 14.0 |
| new 3D pictures a second, Toon | 20.0 | 20.9 | 22.4 |
| the model | whole | whole | cut up, much of it missing |

So the last column is not what the barriers cost: it leaves out much of the
drawing. How much of fscene's difference is that, and how much is waiting, is
not measured. Two pictures of each of five flutter_scene examples were whole
with the narrower ones, which would not show a rare fault.

| 2026-12-16 | without | with |
|---|---|---|
| Pi 4 (Mesa 26.2.8), the test above | wrong nearly every round, written or drawn | right |
| Pi 5 (Mesa 26.2.2), the test above | wrong in 47 of 48 rounds, written or drawn | right |
| a 2D frame after a write, both boards | right | right |
| `gpu_draw` and `gpu`, both boards | -- | 64 of 64, 7 of 7 |
| flutter_scene's Toon on the Pi 5, 12 s, one run each | cut up, 668 frames | whole, 660 frames |

The last row was measured by fl-engine with the same barrier patched into
0.9.0, before this change. The Pi 5's logs are in
`~/.cache/emblema-board-runs/pi5-2026-12-16-474/` on the development host.

The narrower barriers, with and without the vertex stages' own.
`a_draw_reads_the_vertices_the_submission_before_it_copied` is the same test for
a buffer:

| 2026-12-17 | without it | with it |
|---|---|---|
| Pi 4, a texture read by a vertex stage, 96 rounds | 95 wrong | right |
| Pi 5, the same | 93 wrong | right |
| a buffer read as vertices, 16 rounds, either board | 15 wrong | right |
| `gpu_draw`, `gpu`, `memory` and `device_lost`, both boards | -- | 65, 7, 5 and 11, all passed |

The logs are in `~/.cache/emblema-board-runs/pi4-2026-12-17-476/` and
`pi5-2026-12-17-476/`.

## Windows on ARM64, through Dozen

The boards above cross-build from a workstation; this one builds where it runs.
A Snapdragon X laptop -- Windows 11 on `aarch64-pc-windows-msvc`, the pinned
1.94.1 toolchain, Visual Studio 2022's Arm64 MSVC -- compiles the workspace
natively, with no sysroot to borrow and nothing to link against that is not
already there. `emblema-present-drm` is left out, as it is on any non-Linux
build: it is the DRM/KMS crate and has no counterpart here.

**2026-12-20:** a Snapdragon X laptop with Qualcomm's own driver installed too,
Vulkan 1.3.295, lists it beside Dozen. `DevicePreference::Auto` takes that one
since, and what follows is Dozen's alone. `VK_LOADER_DRIVERS_DISABLE=*dzn*`
hides Dozen from the loader.

There was no native Vulkan driver on the machine. What answers
`vkEnumeratePhysicalDevices` is Microsoft's Dozen -- Mesa's Vulkan-on-D3D12 --
which offers two devices: the Qualcomm Adreno X1-85, and WARP, Direct3D's
software rasterizer. Both report Vulkan 1.2.359, and both are Dozen as much as
they are the thing beneath it, which is the first thing to hold onto about every
result below. A translation layer is not the driver, and where it diverges is a
property of the layer.

What it says it can do, asked through `cargo xtask report`:

| | Adreno X1-85 | WARP |
|---|---|---|
| max texture | 16384 | 16384 |
| sample counts | 1, 4 | 1, 4 |
| advanced blend | no | no |
| float render targets | yes | yes |
| dma-buf, sync_file, scanout | no | no |

The last row is not a gap; it is the port working. dma-buf and `sync_file` are
Linux-kernel mechanisms, gated behind features the Windows target never turns
on, so the capabilities report them absent because the code that would back them
was never compiled -- the honest answer, and the same one a Linux board with no
exporter gives.

`cargo test --workspace --exclude emblema-present-drm` on the Adreno: 1221
passed, 9 failed. The nine are two kinds, and neither is the renderer being
wrong on this machine.

Six are Dozen diverging from a native driver, which is what running on a real
device is for:

| test | what it found |
|---|---|
| `gpu_features_are_reported_with_the_extensions_that_back_them` | WARP, the software device, lacks the `extended_dynamic_state` a software driver (lavapipe) has, so the positive control for it fails |
| `each_api_version_takes_its_own_path_to_each_feature` | the same, across the API-version paths |
| `every_call_that_would_reach_a_lost_device_refuses` | the device-lost path does not behave as the test drives it on Dozen |
| `a_deferred_multisampled_pass_draws_what_a_waiting_one_does` | deferring a multisampled pass changed the pixels; on Dozen the two are not equal |
| `every_catalog_scene_renders_the_same_twice_on_vulkan` | a scene rendered twice did not match itself |
| `a_baked_ramp_is_the_coarser_of_the_two_routes` | the two gradient routes, which walk the same list and should agree exactly, did not |

Two of those -- a pass that renders differently deferred than waited, and a
scene that does not match itself -- are Dozen not holding an invariant the
hardware this suite was built against holds. They are the reason to run on a
real device at all, and the reason not to put WARP-through-Dozen behind a green
check in CI without naming what it withholds.

The other three are not the GPU. The licensing and documentation tests want each
crate to carry a `LICENSE` -- and, for ported code, a `LICENSE-THIRD-PARTY` --
that is a symlink to the workspace's one. Git on Windows writes a symlink as a
text file holding its target unless symlink support is on, so a fresh checkout
here has sixteen `LICENSE` files that are not links and the test that looks for
the link fails. The fix is the checkout's, not the tree's: `git config
core.symlinks true`, with Developer Mode or the symlink privilege enabled, then
check out again. Nothing about them reaches a device.

A window presents. `playground`, which sits outside the workspace because a real
windowing library pulls the `cc` and `pkg-config` the renderer's graph bans,
opens one through `VK_KHR_win32_surface` and draws the scene corpus to it on the
Adreno. The advanced-blend scenes report themselves unsupported rather than
drawing wrong -- the device has no advanced-blend extension, and the renderer
branches on that rather than on which backend it is.

Last checked 2026-12-05, on `main` at the merge of #398.

## A seam in Panfrost's advanced blend on a Mali-T860, measured 2026-12-20

On a PinePhone Pro, the first Midgard GPU this ran on: `Mali-T860 (Panfrost)`,
OpenGL ES 3.1, Mesa 24.0.2. It has no Vulkan driver, so this is the GLES backend
alone. The 54 tests of `emblema-hal-gles` pass.

`shapes_and_gradients_blend_in_the_unit_as_in_the_shader` failed: color-burn and
multiply each 36 levels from the shader, where 32 is allowed. The pixels lie along
the diagonal a quad's two triangles share, filled ones among them. With overlay at
one of them the equation and the shader both give 180, 137, 167 and the blend unit
162, 128, 195, which is the mean of one blend and of two: half the samples there
were blended twice.

| | filled pixels, worst of all modes |
|---|---|
| Panfrost, 4 samples | 36 |
| Panfrost, 1 sample | 0 in a circle, 7 in a gradient |
| llvmpipe of the same Mesa, 4 samples | 0 in a circle, 7 in a gradient |

So `avoid-advanced-blend` is on there, as it is on V3D. Whether
a later Mesa still does it on this GPU is not known. A Mali-G52 does, on Mesa
25.0.7 (measured 2026-12-26), and has it on too.
`an_advanced_fill_has_no_seam_between_its_triangles` looks for it on any device
that uses the modes; `EMBLEMA_WORKAROUNDS=avoid-advanced-blend=off` has it look on
this one. It draws four rectangles and a circle through a canvas, and compares the
pixels inside each with each other. On the phone with the workaround off it fails
in 14 of the 15 modes, every one at four samples and none at one; hue alone shows
nothing. With it on, all of `blend_modes` passes.

| at 4 samples | levels apart | in the rectangle 12 wide, 24 tall |
|---|---|---|
| overlay | 28 | 14 |
| hard-light | 25 | 13 |
| multiply | 23 | 12 |
| difference | 20 | 10 |
| screen, color-burn, soft-light | 16 | 8 |
| color-dodge, color | 13 | 6 |
| darken | 12 | 6 |
| lighten | 10 | 5 |
| exclusion | 8 | 4 |
| luminosity | 5 | 2 |
| saturation | 3 | 2 |

Against the shader's result a rectangle 28 wide and 11 tall was 42 off in overlay,
the worst seen. The same rectangles and circles pushed into a `Batch` by hand have
no seam there, at four samples too. What the canvas does differently was not
looked for.

`the_two_shapes_still_agree_under_perspective` fails there too, 1.11% apart in
area, and passes with llvmpipe on the same phone. Why is not known.
