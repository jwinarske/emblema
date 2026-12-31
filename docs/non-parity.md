# Where this renderer knowingly differs from upstream Impeller

Upstream Impeller is the authority on *what* this renderer must express — the
`dart:ui` operations, their semantics, and the composition rules behind them. It
is not the authority on *how* that is reached. Rasterization strategy, sample
count and batching are answered against the devices this renderer targets, which
are not the devices upstream targets; and where upstream's own choice is an
artifact of its hardware or a known infelicity, this one may choose differently
and say so here.

That distinction is what separates the entries below from a list of debts. The
fill entry is the clearest case: upstream reaches a filled path through
stencil-then-cover and this renderer triangulates, because every pipeline here
compiles ahead of time and nothing requires compute, which is what lets one
binary serve any Vulkan 1.1 or GLES 3.0 device. Neither is a defect in the other.
Linear light is the other shape the distinction takes — a deliberate improvement
rather than a device constraint, and the reason a comparison of mixed colors can
only be a comparison of shape.

This file is the list of places the two differ, why, and what the difference
costs — so that a divergence is a decision somebody made and can find, rather
than something discovered later by whoever compares two pictures.

Two things this file is not. It is not the list of what is *unbuilt*: that is
[`parity.md`](parity.md) for the `dart:ui` surface and
[`playground-parity.md`](playground-parity.md) for the scenes. And it is not a
list of bugs — everything here is deliberate, and a difference that turns out
not to be deliberate belongs in a commit that removes it.

A fourth left it when the last of upstream's seven image filter kinds was
built. That entry had grown two paragraphs of scoping, and both turned out to
be arguing the job was larger than it was: the contract it worried about --
that a caller's program is handed its input as a texture with an identity
transform -- is one a filter pass here satisfies by construction, and the
storage question that looked like the real obstacle was answered by keeping the
program beside the layer rather than inside it. `Layer` is still `Copy` and
still a hundred and fifty-two bytes.

A third left it when a rounded rectangle here stopped having one radius. That
entry said the limit had never been a decision, only a generalization nobody had
written, and named where writing it would cost something -- the analytic route
is a signed distance to a shape with one circular radius, and eight numbers is a
different function rather than that one with more arguments. It was written the
way the entry said it should be: unequal corners tessellate, and a uniform
rounded rectangle still reaches the shader, including when a caller spells it
the general way.

Two entries left this file when the pipeline stopped working in light. Color was
linear here and encoded upstream, which was the deepest difference recorded and
the one most of the others followed from; and the dither's amplitude had to be
derived from the target because a step of the target was worth a different
amount of light at every brightness. Both are gone: the pipeline carries
sRGB-encoded components from the API boundary to the target write, as upstream's
does, and the dither is upstream's single `1.0 / 64.0`. What remains below is
what did not follow from that.

**Every upstream claim below was read at tip of tree**, in the `flutter/flutter`
monorepo under `engine/src/flutter/impeller`, not from a checkout. A parity
decision is worth exactly as much as the source it was read from, and a local
clone of unknown vintage can encode behavior upstream has since changed. Where
a claim names a symbol or a file, that is what to re-read when checking whether
this file has gone stale.

**Last re-read: 2026-09-16**, and the date is here because the sentence above it
is worthless without one. "It was checked" is not a fact a later reader can act
on; "it was checked on this day, and these are the symbols that were still
saying what this file says they say" is. The same lesson is written out at
length beside the timing baseline, which went eight commits pointing at a state
no run had passed against, for want of exactly this.

Ten entries name something in upstream specific enough to re-read. Six were read on
the date above. §1 and §19 were read at tip on **2026-09-29**, and §17, §20 and §21 on
**2026-09-30**, which is why five rows carry their own date.

§21's row says something the others do not, and the distinction is worth keeping in
this column: the code it cites exists and a search says nothing calls it. "Still true"
for that row means the mechanism is still there, not that upstream still uses it.

Two things about how those four arrived, because both are the failure this table
exists to catch. §17 quoted upstream code with a commit in its own text for as long
as it existed and was never listed here, so nothing said when it had last been
checked. And §20's row was written from §14's citation of `ExtractScale` rather than
from the file -- a row asserting a re-read that had not happened. Both were read
before this sentence was written:

| | claim | what was read | still true |
|---|---|---|---|
| §1 | 256 uniform stops | `gradient_generator.h`, `kMaxUniformGradientStops = 256u` | yes, again 2026-09-29 |
| §3 | the GLES shading language floors at 1.00 | `compiler.cc`, `sl_options.version = ... : 100`, and the `#ifndef IMPELLER_TARGET_OPENGLES` around `IPOrderedDither8x8` in `fast_gradient.frag` | yes |
| §5 | elevation is in logical pixels | `dl_dispatcher.cc`, `Scalar occluder_z = dpr * elevation` | yes |
| §6 | a blur reduces in one step | `gaussian_blur_filter_contents.cc`, `kMaxSigma = 500.0f` and one `downsample_scalar` through `texture_downsample.frag` | yes |
| §8 | the blurred rectangle's asymmetric term | `solid_rrect_like_blur_contents.cc`, `NegPos` and `1.25 * sigma * (eccentricV.x - eccentricV.y)` under the comment "Pull in long end" | yes |
| §10 | the squircle's conic-weight sawtooth | `round_superellipse_param.cc`, `frac * kPrecomputedVariables[left + 1][0] * sqrt(n)` | yes |
| §19 | a vertex-interpolated gradient path | `linear_gradient_contents.cc`, `CanApplyFastGradient` and `FastLinearGradient`, reached before the uniform path in `Render` | yes, read 2026-09-29 |
| §20 | a blur's deviations scale per axis | `filters/gaussian_blur_filter_contents.cc`, `Vector2 ExtractScale(...)` and the `Vector2 scaled_sigma` it feeds, which §14 cites for the same call | yes, read 2026-09-30 |
| §17 | a morphology radius per transformed direction | `filters/morphology_filter_contents.cc`, `transform.TransformDirection(direction_ * radius_.radius)` and `std::round(transformed_radius.GetLength())` | yes, read 2026-09-30 |
| §21 | opaque draws reordered to cull one another | `draw_order_resolver.h`, "reverse painter's order so that they cull one another"; `color_source_contents.h`, `depth_write_enabled = options.blend_mode == BlendMode::kSrc` | the machinery yes, the wiring no -- read 2026-09-30 |

Two of those six are upstream defects rather than differences of design -- §8's
asymmetry and §10's sawtooth -- and both are still there. §10 is the sharper
case now that the file has been read again: the comment four lines above the
line in question states the intended relation as `weight1 = factor1 * sqrt(n)`,
for the whole factor, which is what the code does to one term of the
interpolation and not the other. Neither has been reported.

## 1. Four stops fit in the paint block; upstream carries 256

**What differs.** Past `MAX_STOPS` — four — the recorder tabulates a gradient
into a 256-texel ramp texture and the shader samples it. Upstream's
`kMaxUniformGradientStops` is 256, and its storage-buffer path is bounded only
by the buffer, so it walks stops in the shader for effectively every real
gradient and reaches a texture only past 256 stops or on a device without either
facility.

**Why.** The paint block is one uniform block per draw and every member of it is
a four-component vector; carrying 256 colors and 128 stop pairs would mean the
dedicated secondary blocks upstream uses, which is a different design for the
material rather than a larger one.

**Impact.** A five-stop gradient allocates and samples a texture here where
upstream would walk uniforms. The picture is meant to be the same, and is
tested to one level per channel: the ramp holds exactly what the four-stop walk
produces, so no quantization enters that the walk does not also have. The cost
is an upload and a sampler binding per gradient past four stops, on a path
upstream would not have taken.

**That was written as a debt, and the measurement says it is the opposite.** The
sentence above and the paragraph that used to follow it read the texture as the
expensive thing. The bench's frame draws a full-screen five-stop gradient, so it is
on this path, and that draw is 75 per cent of the frame on a Pi 5 and 67 on a
VisionFive 2 -- which made it look as though a filtered fetch per fragment were the
largest item in a frame.

It is not. Measured on the Pi 5 on 2026-09-30, the same ground drawn three ways in
one run ([`on-a-board.md`](on-a-board.md) has the conditions):

| route | flat fill | 5 stops, ramp texture | 4 stops, paint block |
|---|---|---|---|
| Vulkan | 8.494 ms | 10.424 | **14.958** |
| GLES | 8.843 | 11.767 | **16.308** |

Two things follow, and neither was the expected one.

**Most of that draw is fill.** Evaluating the ramp adds 1.930 ms under Vulkan, so of
a 13.911 ms frame the whole business of deciding a gradient's color is 13.9 per
cent; the rest is covering two million pixels once, which no gradient path changes.

**The ramp texture is the cheaper way to evaluate it, by a factor of three.** The
four-stop walk costs 6.464 ms of evaluation against the ramp's 1.930 -- 3.3 times
as much on Vulkan and 2.6 on GLES. A filtered fetch from a 256-texel table that
fits in any texture cache beats a per-fragment walk with comparisons and
interpolation on this hardware.

**Impact.** The picture is the same either way, and is tested to one level per
channel: the ramp holds exactly what the four-stop walk produces, so no
quantization enters that the walk does not also have. The cost is an upload and a
sampler binding per gradient past four stops, which is a per-draw overhead, against
a per-fragment saving of 1.9 ms on a full-screen draw. On the devices this renderer
targets the trade is favorable, and **closing this gap would make them slower**:
raising `MAX_STOPS` toward upstream's 256 would move every gradient between five
and two hundred and fifty-six stops onto the path that costs 3.3 times more to
evaluate. By the rule at the top of this file that is a question about how the
pixels get there, answered against the target devices, and the answer is now
measured rather than assumed.

What remains unmeasured is the crossover: a gradient small enough that one upload
and one sampler binding outweigh the per-fragment saving. Every figure here is a
full-screen draw, where the per-fragment side dominates by construction.

Note the trap this sets, because it is easy to fall into and one commit here
already did. Upstream's *texture* path does not dither, and reading that across
to this renderer's ramp looks obviously right. It is backwards: upstream reaches
its texture past 256 stops and this renderer reaches its ramp past four, so
matching the mechanism would leave nearly every gradient here on the side
upstream nearly never uses. Both paths are dithered for that reason.

The same shape of mistake produced the paragraph this entry used to carry. Reading
a mechanism across from upstream implies upstream's is the one to want; here the
measurement says the ramp is the better of the two on this hardware, and the thing
to carry across was the dithering rather than the threshold.

## 2. The gradient ramp is half-float; upstream's is eight-bit

**What differs.** `CreateGradientTexture` builds a
`PixelFormat::kR8G8B8A8UNormInt` texture. This renderer's ramp is
`Rgba16Float`. Both hold sRGB-encoded components; what differs is the precision
they hold them at.

**Why.** Range rather than precision. An eight-bit table cannot hold a component
outside the sRGB primaries at all, and a wide-gamut gradient has them — a
Display P3 red restated against sRGB is `1.093` in red and negative in the other
two. Upstream's table cannot carry that either, and reaches a table so rarely
that it has not had to.

**Impact.** Two kilobytes against one, per gradient past four stops. In exchange
a gradient stated in Display P3 survives being tabulated, and the two gradient
paths agree to a level rather than to twenty-four. It follows §1: upstream's
texture path is a fallback past 256 stops where this one is the ordinary path
past four, so a limitation upstream can live with is one this cannot.

## 3. Gradients are dithered on GLES

**What differs.** Upstream does not dither on OpenGL ES at all. Its fast path
guards the call with `#ifndef IMPELLER_TARGET_OPENGLES`; its storage-buffer path
is the only other one that dithers and needs storage buffers, which are ES 3.1;
and its uniform and texture paths never dither. Here both backends dither.

**Why.** The guard exists for a constraint this project does not have, and the
constraint is worth stating exactly rather than from the comment beside it. The
shader compiler defaults its GLES target to GLSL ES 1.00 —
`sl_options.version = ... : 100` in `impeller/compiler/compiler.cc` — which is
the OpenGL ES *2.0* shading language. It has no `uint`, no bitwise operators and
no `%`, and `IPOrderedDither8x8` is built from all three, so on that target the
function cannot compile at all. The comment beside the guard says "mod operator"
and understates it.

Two things follow. Upstream's GLES users lose dithering because the shader is
compiled once at that floor, not because anybody decided a gradient should band
there — a modern ES 3.0 device gets the undithered shader along with everything
else. And this backend's floor is GLES 3.0, with 2.0 permanently out of scope,
so `uint` and `%` are present and the same shader compiles and runs.

The second reason is load-bearing on its own. The cross-backend comparison holds
the two backends to `Tolerance::ROUNDING`, one unit per channel with no
outliers, while a dither reaches two — so importing the guard would fail the L3
lane on every gradient scene in the corpus, trading a real invariant for a
copied workaround to a limitation this renderer does not have.

**Impact.** A gradient drawn through this renderer's GLES backend is smoother
than the same gradient through upstream's. Nothing a caller can be harmed by,
but a direct comparison against upstream on a GLES device would differ by up to
two levels across the gradient, and would differ *only* there.

If upstream ever raises its GLES floor past 2.0, this entry should disappear
rather than be re-argued: the divergence is entirely downstream of that one
number.

## 4. Wide gamut is `Rgba16Float`, and is not presented

**What differs.** Upstream renders wide-gamut content into `BGRA10_XR`, a Metal
format that is extended-range ten-bit fixed point. Here the wide format is
`Rgba16Float`. And nothing here presents in a wide-gamut color space: the
swapchain format list, the color space it asks for, and the DRM scanout list are
all untouched.

**Why.** `BGRA10_XR` has no portable equivalent — the property that matters is
extended range rather than depth, and `Rgb10A2Unorm`, which does exist on both
backends, is unsigned and so cannot hold the negative component a Display P3 red
needs. On presentation: the devices available to this project are llvmpipe and
vkms, so a wide-gamut presentation path could not be checked, and would be code
whose correctness rested on having read a specification.

**Impact.** Eight bytes per pixel against upstream's eight, so no memory
difference. The pipeline carries the gamut and can be read back through it, but
a caller cannot get a wide-gamut image onto a display through this renderer, and
should not read the parity tables as saying otherwise.

## 5. A shadow's elevation is in device pixels

**What differs.** One thing, and it is not the blur's width, its color, or what
it does with an occluder — those were all on this list and none is now.
`DlDispatcherBase::drawShadow` takes a `dpr` and computes
`occluder_z = dpr * elevation`, so its elevation is in logical pixels. There is
no such parameter here and an elevation is in device pixels.

**Why.** An API difference rather than an omission. `dpr` is supplied by the
engine upstream and does not appear on `dart:ui`'s `Canvas.drawShadow` at all,
and this renderer has no notion of logical pixels to convert from — so an
elevation here means what it says.

**Impact.** A caller working in logical pixels has to scale the elevation
themselves, by the same factor they scale everything else.

Device pixels for the offset too, which until #226 they were not. Upstream
moves the shadow with `PreConcat(MakeTranslation(0, occluder_z))`, the
translation before the current transform, so it falls `occluder_z` straight
down the screen. This translated in local units: under a scale of two the
shadow landed twice as far down, and under a rotation it fell along the
rotated axis. The offset is now mapped back through the transform's inverse,
and `a_shadows_offset_is_fixed_in_device_pixels` holds it under scales and
rotations. The same change moved the radius's division by the y scale ahead of
the conversion to a sigma, as upstream orders the two; dividing after had
divided the conversion's half pixel too.

Three things that were on this list and are not now, each removed by checking
rather than by deciding. The tonal color remap is ported. The occluder punch-out
is gone: upstream takes `transparent_occluder` and never reads it, and in the
arrangement the flag describes — an opaque caster drawn over its own shadow —
the punched and unpunched pictures were byte-identical while the punch cost a
layer, so every shadow was five passes where four will do. And
`drawShadow` divides its radius by `GetCurrentTransform().GetScale().y` -- the
y basis vector's length, which is what this divides by too -- which
read as a divergence until both sides were measured: upstream's blur sigma is in
*local* space — `gaussian_blur_filter_contents.cc` multiplies it by
`ExtractScale(entity.GetTransform().Basis())` — so that division exists to
cancel the multiplication and leave the shadow's softness fixed in device
pixels.

That entry used to end here by saying this renderer's sigma was already in
device space and reached the same behavior without dividing, and that copying
the division would break parity rather than add it. Both halves were true of
the convention then in force and neither is now: the sigma is in the space the
drawing is in, as `dart:ui` states it and upstream honors it, so the
multiplication the division exists to cancel is here too and the division is
here with it. `docs/architecture.md` has the change and what caught the half of
it that was not designed. The behavior a caller sees is unchanged — a shadow's
softness is fixed in device pixels, measured at a five-pixel tail under a unit
scale and a doubled one — which is the point of both arrangements and the
reason this paragraph is a correction rather than a new entry.

Worth recording how the blur width was wrong, since the shape of the mistake is
more useful than the number. Elevation gives a kernel *radius*, and the blur
takes a *deviation*; upstream converts with `radius / sqrt(3) + 0.5`, and that
conversion was simply missing. Compounding it, the light ratio was read as
`800.0 / 600.0`. Upstream's dispatcher writes `constexpr Scalar kLightRadius =
800 / 600` with integer literals, so its value is one — while `DlCanvas` has a
*second* pair, `kShadowLightRadius` over `kShadowLightHeight`, which are floats
and do give one and a third, and which size the shadow's bounds rather than draw
it. Reading the wrong pair and skipping the conversion together made every
shadow here about twice as soft as the same elevation gives upstream.

## 6. A large blur is reduced by halving; upstream reduces in one step

**What differs.** Both blur a smaller copy of the image once the deviation is
wide, and both clamp the deviation at five hundred. The reduction is reached
differently: upstream computes a downsample scalar and resamples once through
`texture_downsample.frag`, where this halves repeatedly until the deviation
left is eight or less. Upstream starts reducing above a deviation of four.

**Why.** A linear sample taken at the center of a two-by-two block averages
exactly those four texels, so halving is a box filter and a chain of halvings
needs no kernel of its own. Reducing by eight in one step with a single
bilinear tap would read four texels of every sixty-four and call the rest
absent, which is how a downsample turns a smooth image into a crawling one —
so a single-step reduction needs the dedicated shader upstream wrote for it,
and the chain does not. A layer of an odd size does not halve exactly, and one
read a step drifts off its block across the picture, so a step takes four
reads, half a texel either side along each axis being halved
(`Sampling::Halving`): the same mean where the sizes are exact, and no banding
where they are not.

Eight rather than four because of what was measured: against the same blur at
full size, hard edges, lines a texel wide and single points come out within
six levels of 255 for every deviation to thirty when the reduction starts at
eight, and up to twelve apart when it starts at four.

**Impact.** Passes, and only past the threshold. At a deviation of eight or
less there is no reduction here; between four and eight upstream reduces and
this does not, and pays for it in taps. Above eight this spends one pass per
halving where upstream spends one in total, so a very wide blur costs two or
three passes more — each on an image already a quarter or a sixteenth of the
size, which is why it is worth having the reduction at all. The pictures
agree: the reduction preserves light, checked at a deviation of twenty-four by
the energy test, which takes this path.

The threshold was a deviation of about nineteen, where the radius outgrew the
thirty-two taps a pass may take, until #515: a full-screen blur of twelve at
1080p took 85 ms on a Raspberry Pi 5 where one of nineteen took 21.

## 7. A blurred path upstream meshes is blurred here in its other styles

**What differs.** Upstream has two ways of not running a blur pass, and both
are built here; one is built for the default style only.

- **A rounded rectangle**, all four corners sharing one circular radius:
  upstream's `AttemptDrawBlurredRRect` evaluates the blur in the fragment
  stage. **Built.** `Material::RoundedRectBlur` is Raph Levien's
  approximation, the method `SolidRRectBlurContents` evaluates, and a `Path`
  carries the shape that built it so a shadow reaches it too — `draw_shadow`
  takes a path, as `dart:ui` does, and upstream's `DlPath` answers the same
  question for the same reason.
- **Any other convex shape** — an oval that is not a circle, a rounded
  rectangle with unequal corners, a caller's convex outline: upstream's
  `DrawPath` sends a filled, solid-colored, positively-blurred path to
  `AttemptDrawBlurredPathSource`, which builds a **shadow mesh** whose
  vertices carry the falloff. **Built** for the default style:
  `emblema_geometry::shadow` is `ShadowPathGeometry` step for step, and
  `Material::ShadowMesh` maps its coefficients through the Gaussian's
  integral as `shadow_vertices.frag` does. One draw, no pass.

A concave path, or one of more than one contour, has no mesh upstream either
and is blurred through a layer on both sides. What is left is the other three
styles over a convex path: upstream clips the same mesh against the sharp
shape, and here the general route builds them from a blurred layer, one pass
for the content and two for the blur. The pictures differ by what the mesh
approximates: for a shape thinner than twice the blur's reach upstream's mesh
dims its umbra rather than convolving, and a blurred layer convolves.

**Impact, measured on a Raspberry Pi 5's V3D, release build**, when the
rounded rectangle was built and the mesh not. The bench frame's three shadows
fall on rounded cards, so they take the analytic route. The frame costs
**21.224 ms through Vulkan and 20.409 through GLES**, against 26.757 and 24.318
when they were blurred, and 18.928 and 17.676 with them left out entirely. So
three shadows cost 7.8 ms as passes and 2.3 ms as draws, and the frame is five
passes rather than fourteen. A shadow under an oval or a convex outline is now
a draw too.

Measured against upstream's own output, in fl-engine's shadows golden from
`flutter_tester` with Impeller: around an oval's shadow, 19.70% of pixels
differed with the layer and 4.29% with the mesh.

## 8. A blurred rectangle is symmetric here; upstream's is not

**What differs.** One term, in the analytic blurred rounded rectangle. The
approximation shortens the longer axis by an amount that falls away as either
side grows past the deviation — a rectangle much longer than it is wide
otherwise blurs to something the axis-wise expression makes too eccentric.
Upstream writes that as

```c++
double delta = 1.25 * sigma * (eccentricV.x - eccentricV.y);
rSize += NegPos(delta);            // NegPos(v) = {min(v, 0), max(v, 0)}
```

which shortens x when x is the long axis and *lengthens* y when y is. This
renderer shortens whichever axis is longer: `{min(delta, 0), min(-delta, 0)}`.

**Why.** Upstream's own comment on that line reads "Pull in long end (make less
eccentric)", which is what it does in one orientation and the opposite of what
it does in the other. The consequence is visible: at a deviation of five, a
100×20 rectangle blurs as though it were 98.8 long and a 20×100 one as though
it were 101.2 — the same shape, turned, coming out two and a half texels
different. `a_blurred_rectangle_is_the_same_turned_either_way` fails by
twenty-four levels against upstream's form and passes against this one. The
sampled route passes either way, which is what placed the asymmetry in the
approximation rather than in the rasterizer.

Deviating rather than matching, because a blur whose width depends on which way
the rectangle is turned is a defect rather than a convention, and because
matching it would mean keeping a test that asserts the wrong thing. Reported as
flutter/flutter#192189.

**Impact.** None on agreement with the sampled blur, which is the check that
matters for the approximation as a whole: the seven shapes in
`an_analytic_blurred_rectangle_agrees_with_the_blur_it_replaces` come to 13,
22, 17, 16, 18, 18 and 9 levels either way. The error was symmetric about the
sampled result — one orientation short, the other long — and is now the same
shortening in both.

## 9. Operations that are absent

These are listed in [`parity.md`](parity.md) with their reasoning and are
summarized here only so that this file is the one place to look.

- **Text shaping and font parsing.** Out of scope by design; `draw_glyphs` takes
  a positioned run and an atlas. *Impact:* a caller brings their own shaper.
- **`drawPicture` is composed as an image rather than replayed.** This entry
  used to say the geometry was re-walked and that the cost was recording time,
  which is not what `draw_recording` does and understates it twice over. A
  recording arrives with its passes already made: they are appended, its root
  becomes a texture this canvas samples, and the picture is placed by mapping a
  fragment back through the transform. So a picture costs a target and a pass of
  its own -- `picture-drawn-into-a-picture` in the corpus is three passes for two
  nested ones, one each and one for the frame, and `cost-baseline.txt` is where
  that is visible.

  *Impact:* two, and the second is the one a caller would notice. A pass per
  picture, where upstream dispatches the sub-picture's ops into the canvas it is
  already recording and spends none. And a picture is rasterized at its own
  extent before it is placed, so magnifying one resamples the picture it became
  rather than re-flattening its curves at the new scale --
  `dl/draw-picture-magnified` in the catalog draws exactly that, and a circle's
  edge is where it shows.

## 10. An upstream artifact carried on purpose

**The squircle's outline snaps at twelve corner radii, and it does here too.**

`draw_rsuperellipse` approximates each superellipse arc with two conics, and
the conic weights come from a fitted table interpolated on the curve's degree.
Upstream's interpolation multiplies `sqrt(n)` into only the right-hand term, so
the weight climbs across each interval and drops back at the next whole degree
-- a sawtooth with a forty percent step, twelve times over the table's range.

It shows. Sweeping the ratio of side to corner radius and measuring the drawn
outline against the analytic curve, a ratio of 2.700 lands within 0.005 of the
true shape and 2.705 lands 0.042 away. Two tenths of a percent of corner
radius, a ninefold change in how faithful the outline is, at a place where the
shape itself is perfectly continuous. A control animating its corner radius
crosses several of these.

The obvious repair -- applying the factor to the whole interpolation, which is
what upstream's own comment describes -- was implemented here and measured, and
it is worse everywhere: 0.056 at its worst against 0.046, and two to five times
the error past a ratio of five. The table was fitted against the formula as
written, so correcting the formula without refitting the table moves the shape
further from the curve it is approximating rather than closer.

So this is carried rather than fixed. Smoothing it would put this renderer's
squircle where Flutter's is not, which is the substitution refused everywhere
else here; refitting the table would be inventing a shape rather than matching
one. Reported as flutter/flutter#192190, including the measurement that says the
one-line fix is worse than the bug. *Impact:* none against upstream, which is the point -- the outline is
wrong in exactly the way Flutter's is. It is written down because the next
person to measure this shape will find the jump and reasonably think it is a
local mistake.

## 11. One thing that looks like a difference and is not

Worth stating because a reviewer raised it as a hole. **The advanced blend modes
are defined on `[0, 1]` here and clip in `set_lum`,** which looks like an
eight-bit assumption surviving into a wide-gamut pipeline. It is not: that clip
is the W3C compositing specification's `ClipColor`, part of the *definition* of
the non-separable modes, and upstream implements the same specification.
Matching it is parity. Extending those modes past the unit range would be
inventing behavior upstream does not have.

**Impact.** None, which is the reason for the entry. It is here so that the
next reader who notices the clip finds the answer rather than filing it, and so
that anyone tempted to "fix" it sees that doing so would *create* a divergence
rather than remove one.

## 12. A layer's matrix widens what it records, but not without limit

**What differed, and what was done.** `Layer::with_matrix` is `dart:ui`'s matrix
image filter on a save layer, and it resamples what the layer captured. What a
layer captured was bounded by its parent's target -- so a shape drawn outside
the frame was gone before the matrix ran, and a translation that would have
brought it into view brought in nothing. Upstream's
`MatrixImageFilterDoesntCullWhenTranslatedFromOffscreen` is that case by name,
and it drew nothing here.

A layer whose matrix will move its result now records over the *pre-image*: the
region that lands where the parent can see it once the matrix has been applied,
unioned with the parent for the content the matrix leaves where it was.

**Opening wide costs no memory, and that is what made it safe to do.** The entry
that stood here said the fix was a memory decision as much as an arithmetic one,
because the inverse of a minifying matrix is a magnifying one and layer
allocation is where this project has already run a machine out of texture
memory. That is true of the region a draw may *land* in and false of the region
that is *allocated*: the pass's extent comes from the narrowed target in
`finish_layer`, which is the content's own bounds. A matrix that magnifies its
pre-image a hundredfold widens where a draw may go without allocating for
anywhere no draw reached, so what is allocated stays bounded by what the caller
drew rather than by the matrix.

**What is left.** The widening is computed from the matrix alone, so it is exact
for the affine cases and refuses the rest: a matrix that folds the plane has no
inverse and one that carries the region across the vanishing line has no finite
pre-image, and both keep the old behavior of capturing what the parent holds.
A layer given explicit bounds is also unchanged -- the caller has said where the
content is, and a matrix does not make that statement wrong.

**Impact.** A caller who draws deliberately off-target and translates it in now
gets the picture, where before there was nothing. A caller who moves a layer
within the frame sees no difference, which was always nearly every use.

## 13. A translucent bevelled stroke covers a pixel twice

**What differs.** A stroke sent to the tessellator is a run of quads with a
join between each pair and a cap on each end, and where those quads land on the
same pixel the outline covers it more than once. At full opacity that is
invisible. At half it is not: each cover blends over the last, so the pixel
comes out darker than a stroke of that alpha should ever be.

Upstream draws exactly this picture to say it does not happen. Its
`CanRenderWideStrokedRectWithoutOverlap` and its `...RectPath...` twin are the
same six outlines, translucent blue, three joins where the stroke leaves a gap
down the middle and three where it is wider than the shape it outlines.

**Two of the three joins are fixed.** An evaluated distance field covers each
pixel exactly once, and a stroked rectangle now takes that route for a round
join and for a miter — the outline having become the difference of two offset
shapes rather than a band around one, which is what let a square corner stay
square. `docs/architecture.md` has the geometry. Measured on the plate's lower
row, where the stroke is twice the width of the rectangle: the round column
carries one cover over 776 pixels and the mitered column over 897, with nothing
above it in either.

What is left is the bevel, and it is left for a reason rather than pending. A
bevel cuts the corner off, which is neither the arc an offset gives nor the
point a miter does; no offset of a rounded rectangle is a bevelled one, so
there is no field to evaluate and the tessellator is the only route. Its column
still reads three covers and six where one is 140 in blue, 226 and 251.

The same is true of any stroked shape with no analytic form — a polygon, a
curve — which is the larger part of what remains. Fixing that is not a change
to the stroker: the quads have to overlap, that being how a join covers the
wedge between two segments, so what would have to change is that the whole
outline is resolved to coverage before the paint's alpha is applied. That is a
stencil pass or an offscreen per stroke, a cost every stroke would pay for a
case only a translucent self-overlapping one has.

A circle and an oval are spared where the stroke has closed the hole. A
circle stroked at least as wide as its diameter is the disc out to its outer
edge, and an oval stroked at least as wide as its shorter axis is everything
out to its outer edge, which is not an ellipse but the curve half the width
outside one. `draw_circle` fills that disc where the stroke would be
tessellated: a gradient, an image or a runtime effect in it, no
antialiasing, a mask blur, an image filter, or a blend that ignores
coverage. `draw_oval` fills its shape for those and for a solid antialiased
stroke as well, the distance field's distance to an ellipse being good near
the outline and not this far from it. Upstream does the same for the circle
since flutter/flutter#191102, there to stop a strip that crossed itself.
Measured before, in a gradient of alpha 0.5 on a plate of 128: a circle of
radius 10 stroked 40 wide was up to 105 levels from the disc over 952 pixels,
and an oval 40 across and 24 high stroked as wide up to 114 over 1038. After,
none is more than 2 from one cover away from the edge.

Three strokes of those shapes are not spared, and stay as this section
describes. One that leaves a hole lies over itself wherever half its width
passes the outline's radius of curvature, which on an oval it can do before
the hole closes. A dashed one keeps its gaps, which a filled shape would
paint over, and its dashes lie over one another at the center. One under a
pixel wide on the target is widened and dimmed as a stroke and would not be
as a fill.

**Impact.** Confined to a translucent stroke wide enough to reach across the
shape it outlines, or one whose path doubles back on itself inside a stroke
width, *and* drawn either with a bevel join or on a shape with no analytic
form. An opaque stroke of any width is unaffected, and so is a translucent one
narrow relative to its geometry, which is nearly every stroke drawn. Where it
shows, it shows as a darker patch at the joins rather than as anything
structural, and it is the same on both backends.

## 14. A blur turns with its caller, but by turning the passes rather than the space

**What differs, and it is now a mechanism rather than a result.** `dart:ui`
states a deviation per axis in the space the caller was drawing in. Where that
space is turned relative to the target, the blur turns with it here as it does
upstream -- a quarter turn transposes the picture exactly, pixel for pixel --
but the two get there by different routes, and the difference is worth keeping
written down.

**Upstream removes the rotation.** `GaussianBlurFilterContents` re-renders its
input into what its comment calls "un-rotated local space", scaled by the
transform but not turned by it:

    // Source space here is scaled by the entity's transform. [...] You can
    // think of this as "scaled source space" or "un-rotated local space". The
    // entity's rotation is applied to the result of the blur as part of the
    // result's transform.

`ExtractScale` takes the lengths of the transformed basis vectors, so a rotation
contributes nothing to it; the blur then runs along that space's own axes and
the finished image is drawn back under the full transform. An `FML_DCHECK` that
the snapshot's transform is translation-and-scale only holds the invariant in
place. The stated reason is quality rather than correctness: the comment says
the un-rotated space "is a requirement for text to be rendered correctly",
because taps landing on texel centers is what keeps a glyph sharp.

**This turns the passes instead.** That arrangement is not available here. A
layer is a recorded pass with a device-space target, a device-space scissor and
a stencil buffer to match, so its content cannot be re-rendered into a space of
its own choosing after the fact. What was available is the blur pass's `step`,
which was already a free two-vector rather than an axis flag -- the shader walks
its taps along whatever direction it is given. So `BlurBasis` takes the
directions the caller's axes point in once the transform has been applied, and
the two passes run along those.

The two are the same Gaussian. A blur with deviations along orthogonal
directions is separable along exactly those directions, so the picture is
upstream's. What differs is that a tap here lands between texels and is resolved
by the sampler, which costs a little sharpness upstream's arrangement does not
pay. Nothing in this repository renders text through a blur, which is the case
upstream's comment is about.

**What is refused, and it is the same set upstream loses.** A transform with
perspective has no single basis -- the directions would differ per fragment,
which a pass walking a constant step cannot express. And a transform whose image
axes are not perpendicular, which is a shear, leaves a Gaussian that two
separable passes cannot state at all: separability is a property of orthogonal
directions. Both fall back to the target's own axes. Upstream is no better off
here, its `ExtractScale` taking the lengths of the image axes and dropping the
shear entirely.

**Impact.** A blur under a rotation now smears the way the caller asked, which
is visible only where the two deviations differ -- an isotropic blur was always
correct under a rotation, a circular kernel being circular whichever way it is
turned. Under a shear or a perspective transform, an anisotropic blur still
runs along the target's axes.

## 15. A mask blur under a mode that ignores coverage erases its whole bounds

**What differs.** A mask blur that cannot be evaluated in the fragment stage is
drawn as a layer: the shape goes into a target, the target is blurred, and the
layer is composited onto the frame with the caller's blend. That composite
covers the layer's *bounds*, and a mode that writes where its source is
transparent writes across all of them -- so the shape becomes its bounding
rectangle.

Seven of `dart:ui`'s modes ignore coverage in that sense: the ones whose
destination factor is neither `One` nor `OneMinusSrcAlpha` -- `Clear`, `Src`,
`SrcIn`, `SrcOut`, `DstIn`, `DstATop` and `Modulate`. Every other mode,
`SrcOver` and all the advanced ones included, is unaffected at any deviation.

**`Clear` is fixed, and the other six are not.** That split is upstream's and
not an arbitrary stopping point. `Clear` is the one mode that can be admitted to
the *evaluated* blur anyway, because on a coverage it is not what its factors
say: clearing by an amount `c` is `dst * (1 - c)`, which is `DstOut` against a
white source -- and white is exact rather than approximate, since `Clear`
discards the source color by definition and cannot care which one it had. So the
guard that refuses a coverage-ignoring mode admits `Clear`, substituting white
and `DstOut`, and a blurred circle drawn to clear now erases by its falloff:
alpha climbs monotonically out of the hole, and a corner of what the bounds
would have been is untouched.

Upstream does exactly this and no more.
`SolidRRectLikeBlurContents::Render` checks for `BlendMode::kClear`, forces the
color to white, and sets a flag that turns the pipeline's blend into a reverse
subtraction -- destination factor `One`, source factor `DestinationColor`, so
`dst - src * dst`. Same arithmetic; upstream reaches it by subtraction because
its fragment writes coverage directly, and this reaches it by naming the mode
that already means it. The other six have no such reading, upstream does not
generalize the case, and neither does this.

**What is left.** Two residues, and both are the layer route rather than the
evaluated one. The other six modes over any mask blur. And `Clear` over a shape
that is not rounded-rectangle-like -- a polygon, a curve -- which has no
evaluated blur to be admitted to and falls through to the layer as before.
Fixing either means treating a layer's alpha as coverage rather than as an
image, `mix(dst, M(src, dst), src_alpha)` per mode, which is a table nobody
upstream has derived either.

**Impact.** Confined to a mask blur combined with one of those six modes, or to
`Clear` on a shape with no analytic form. `SrcOver` is what nearly every blurred
draw uses. Where it does bite it is loud rather than subtle: a rectangle appears
where a soft shape was asked for.

## 16. A tint blend in `Plus` saturates in the shader, not at the target

**What differs.** `Plus` reaches three different places here, and one of them
clamps. A paint's own blend mode goes to the hardware as `One, One`, and a `Plus`
color filter is affine in the destination so it becomes a color matrix; both leave
the saturation to the attachment, which means an eight-bit target clips the sum
and a floating-point one keeps it. A per-sprite *tint* on `draw_atlas`, and the
same field on a mesh, go through the shader's `blend_tint`, whose arm for the mode
is `min(src + dst, 1)`. So a tint sum stops at one wherever it is written.
Upstream's `DrawAtlasPlusWideGamut` is the scene that can see the difference: it
requires an extended-range default format and adds to a bright texel.

**Why.** The clamp was removed to make the three agree, and put back after
measuring what that cost. On a Raspberry Pi 5, against a baseline the commit
before it reproduced to within three tenths of a per cent on all eight rows over
three runs:

| row | with the clamp | without it | shift |
|---|---|---|---|
| Vulkan distance field | 8.85 ms | 9.06 ms | +2.4% |
| Vulkan tessellated, either sample count | — | — | +0.9% |
| Vulkan full frame | 13.96 ms | 14.18 ms | +1.6% |
| GLES full frame | 14.84 ms | 15.01 ms | +1.2% |
| GLES distance field, tessellated | — | — | flat |

Read state for state: that board's four Vulkan rows are bimodal and settle at
process start, so the fast state is compared with the fast state. The raw
`--check` output says +6.4%, which is a slow state against a fast one and
overstates it.

Removing one instruction made the shader slower, which is register allocation on
V3D rather than anything arithmetic, and is the same step-function behavior
`docs/architecture.md` records for shader work. Attribution is exact rather than
inferred: rebuilding the tree with only that line restored produces a
byte-identical binary to the commit that measured clean, because everything else
in the two commits between them is test and document text.

What the removal bought was agreement on a floating-point target. Nothing here
presents one -- §4 above -- so the only place the disagreement can be observed is
a test that creates such a target itself. Paying one to two and a half per cent on
every frame of the configurations that do ship, for a difference none of them can
show, is the wrong way round.

**Impact.** A tint or a mesh's per-vertex color combined with `Plus`, and only
where the sum would pass one, and only on a target that could have held it. On
every eight-bit target -- which is every target this renderer can present to --
the clamp is invisible, because the attachment would have clipped the sum anyway.
`an_atlas_tint_in_plus_is_clipped_where_the_other_routes_are_not` pins it, and is
written to fail if the clamp comes out again so that whoever notices the
inconsistency finds the cost recorded rather than rediscovering it.

## 17. A morphology radius turns and stretches with the transform, and the shape of that is now upstream's

**Closed, in two halves, and kept because the second half is a worked example of
how this file is meant to be used.** A dilate or erode radius used to be device
pixels here while upstream's was a local length, so a dilated layer under a scale
of two spread twice as far there and the same distance here. That was the first
half, fixed 2026-09-29: `Layer::scaled_by` converts it, `ImageFilter::scaled_by`
converts a dilation handed over as a filter, and `Morphology::applied_radius`
rounds to whole device texels where the device radius is known.

The second half was the *shape* of the conversion, and it is fixed too. Read at
`flutter/flutter` master `fab99153`, upstream builds two directional passes -- X
carrying `radius_x` with direction `Point(1, 0)`, Y carrying `radius_y` with
`Point(0, 1)` -- and each transforms its own direction vector:

```
transform          = entity.GetTransform() * effect_transform.Basis()
transformed_radius = transform.TransformDirection(direction_ * radius_.radius)
frag_info.radius   = round(transformed_radius.GetLength())
frag_info.uv_offset = ...TransformDirection(transformed_radius).Normalize() / extent
```

So upstream takes a *length per axis* from the transformed vector and walks each
pass along the transformed *direction*. This renderer now does both:
`axis_scales_of` takes the lengths of the transformed basis vectors, which is what
upstream's `ExtractScale` takes, and `morphology_passes` walks `BlurBasis`'s
directions the way `blur_passes` does.

**What is left, and it is shared with the blur.** Under a shear or a perspective
transform `BlurBasis` refuses to decompose and falls back to the target's own
axes, so a sheared dilation does not turn. Entry 14 records the same limit for the
blur and why: separability is a property of orthogonal directions, and running two
passes along oblique ones is not a wrong dilation so much as not a dilation.
Upstream's morphology has no such fallback -- `TransformDirection` takes the shear
-- so this is a real remaining difference, narrower than the one this entry started
with and bounded to transforms the corpus does not contain.

**Impact.** Under an anisotropic scale the two now agree: `scale(2, 5)` on radii of
eight and three reaches sixteen along x and fifteen along y in both. Before, one
factor -- the larger -- multiplied both, so x reached forty. Under a rotation a
dilation now spreads along the caller's axes, so a rotated square dilates to a
square in the right orientation, where before it dilated along the screen's.

Three tests hold it, and the way they were written is the point. Each asserted the
*old* behavior first, so the fix could not land quietly:

- `the_dilation_under_a_scale_reaches_twice_as_far` pins the units, over the corpus
  pair `layer-dilated` and `layer-dilated-under-scale`.
- `the_dilation_under_an_anisotropic_scale_converts_per_axis` pins the per-axis
  length, over `layer-dilated-under-anisotropic-scale`. It asserted forty and
  fifteen until the conversion landed, then failed with sixteen and fifteen and
  named its own replacement.
- `a_dilation_walks_the_callers_axes_after_a_quarter_turn` pins the direction, and
  is built from a `Canvas` rather than a scene because no picture could catch it:
  a rotation changes nothing a material carries except `step`.

`a_morphology_radius_is_the_same_length_either_way_and_scales` pins that both
spellings agree, including which factor each takes.

**The anisotropic scene is pinned twice, and the second pin was not designed.** A
pass covers `MORPHOLOGY_TAPS` texels, which is thirty-two, so the inflated forty
arrived as two passes where sixteen arrives as one. The scene's cost row went from
five passes to four when the conversion landed. The corpus pair could not have
shown that, eight and sixteen both fitting one pass -- which is why this file used
to say a cost table cannot catch a morphology convention. For that scene it can.

## 18. A filled path is triangulated here; upstream stencils and covers it

**What differs.** This is the deepest divergence in the file, and it is about how a
filled path becomes pixels at all rather than about any one operation.

Upstream, read at `flutter/flutter` master `fab99153` on 2026-09-29: a filled
path's winding is resolved by the *stencil buffer*, not by a triangulator.
`FillPathSourceGeometry::GetResultMode` returns `Mode::kNormal` for a convex path
and `kNonZero` or `kEvenOdd` otherwise, and
`ColorSourceContents::DrawGeometry` turns the latter into two draws -- a
preparation pass under `StencilMode::kStencilNonZeroFill`, which increments the
stencil on front faces and decrements on back, then a cover draw under
`kCoverCompare` over the geometry's bounds. What runs on the CPU is curve
*flattening* plus fan or strip index building: `Tessellator::TessellateConvex`,
documented as "Given a convex path, create a triangle fan structure", and it
produces the same vertex buffer for the convex direct draw and for the stencil
pass. A true arbitrary triangulator is in the tree and the renderer does not use
it -- `tessellator_libtess.h` wraps libtess2 and its only non-test consumer is the
Dart FFI shim. One comment states the purpose plainly: "for sufficiently complex
paths we may opt to use stencil-then-cover to avoid tessellation".

Here a filled path is triangulated on the CPU, by lyon, and those triangles *are*
the fill. `architecture.md` says it in a line: a recording is tessellated
geometry. No fill takes a stencil pass; the stencil serves clipping only.

**Where the two agree, which this framing makes easy to lose.** Both flatten
curves on the CPU. Both build stroke outlines on the CPU and neither expands a
stroke on the GPU -- upstream's `StrokePathSegmentReceiver` emits a triangle strip
carrying `Mode::kPreventOverdraw`, which is resolved by the depth buffer rather
than the stencil, and this one emits quads from lyon's stroker.

**And the analytic routes run closer than the entry's title suggests, in both
directions.** Upstream computes circle coverage from a distance function by
default -- `circle.frag`'s `distanceFromCircle`, shading a polygon mesh padded for
antialiasing -- and absorbs a symmetrically mask-blurred rounded rectangle into a
closed form in `rrect_blur.frag`, which is the same approximation this renderer
cites where it does the same thing. Its wider signed-distance family
(`uber_sdf.frag`, covering rect, oval, rounded rect and symmetric round
superellipse, filled and stroked) is **off by default**: `emblema::Flags`
declares `bool use_sdfs = false`, every one of the six call sites in
`display_list/canvas.cc` is gated on it, and only `--emblema-use-sdfs` turns it
on. So an unblurred rounded rectangle is a CPU polygon upstream today, where here
it is a field -- under a gate of nearly the same shape, both requiring
antialiasing, a solid color and no perspective.

**Why.** Reach, and it is stated in the first line of the README rather than
discovered here: every pipeline compiles ahead of time and nothing requires
compute, which is what lets one binary serve every Vulkan 1.1 and GLES 3.0 device
including embedded parts whose compute support is weak or immature. A triangulated
fill needs a vertex buffer and one draw. Stencil-then-cover needs a stencil
attachment on every pass that might fill a concave path, two draws where there was
one, and a cover whose bounds must be right.

What this project can say about the trade is narrower than it would like, and the
distinction matters because it is easy to overstate. It has never implemented
stencil-then-cover and has therefore never timed it. **There is still no
measurement here of stencil-then-cover against triangulation, and no claim about
which is faster** -- what is bounded below is the largest CPU saving it could
possibly offer, which is not the same thing. What is measured beside it is the
neighboring question -- moving coverage from
vertices into a fragment shader -- because this renderer has both routes for a
rounded rectangle and times all four. On a Raspberry Pi 5's V3D, from the
committed baseline:

| route | recording (CPU) | execute (GPU, Vulkan) |
|---|---|---|
| distance field | 0.099 ms | 8.852 ms |
| tessellated, 1 sample | 0.240 ms | 3.688 ms |
| stroked field | 0.098 ms | 9.431 ms |
| stroked path | 0.739 ms | 1.184 ms |

The field is two and a half times cheaper on the CPU for a fill and seven times
cheaper for a stroke, and on this hardware it costs two and a half times more GPU
for the fill and eight times more for the stroke. That is why the analytic routes
here are narrow rather than universal: on a tile-based part the saving reverses,
and a renderer aimed at such parts cannot take the CPU win as free. It says
nothing about the stencil, which costs a pass rather than a shader.

**What the stencil could save, as a ceiling.** The two designs do the same
flattening; they differ in what follows it, and only for concave paths, because
`fill` sends a single convex subpath to a fan and upstream sends one to
`TessellateConvex`. So the CPU stencil-then-cover could save is bounded above by
the time between flattening a path and filling it, and nothing in the rounded
rectangle above reaches that route at all -- it tessellates `fan=1, general=0`,
which is why the rows above cannot show this cost.

Measured on real map geometry rather than a synthetic shape, since a map is the
workload where concave fills dominate: one Berlin z14 vector tile, 527 polygon
features, 1,185 rings, 13,795 points, 38 of them multi-ring.

| device | flatten | flatten + fill | triangulation | share |
|---|---|---|---|---|
| x86-64 workstation | 0.102 ms | 1.585 ms | 1.483 ms | 93.6% |
| SA8155P, Kryo | 0.510 | 5.294 | 4.784 | 90.4% |
| Raspberry Pi 5, A76 | 0.479 | 5.668 | 5.189 | 91.6% |
| VisionFive 2, U74 | 2.291 | 21.300 | 19.010 | 89.2% |

Two readings, and the second is the one that matters. The *share* barely moves --
about nine tenths of the phase on every device from an x86-64 desktop to an
in-order U74 -- so the ceiling is a property of the work rather than of the part.
The *absolute* does move, by 3.7x between the two extremes, and nineteen
milliseconds for one tile is past a whole frame at sixty hertz.

**The bench has concave rows now, and they say the same thing from inside the
project.** The measurement above came from an external vector tile because nothing
this bench drew reached the general triangulator: the comparison rows are rounded
rectangles, which `fill` sends to a fan, and the two frames are rectangles, gradients
and blurs. `concave, 12 points` and `concave, 72 points` are a hundred and sixty
concave stars over the same grid the comparison rows use -- the same area, six times
the geometry -- and they are aliased so they stay on the triangulator rather than on
the distance field.

| config | cpu at 12 | cpu at 72 | gpu at 12 | gpu at 72 | cpu share, 12 -> 72 |
|---|---|---|---|---|---|
| Pi 5, Vulkan | 0.531 ms | 4.039 | 1.452 | 2.025 | 27% -> **67%** |
| Pi 5, GLES | 0.531 | 4.039 | 1.536 | 2.048 | 26% -> **66%** |
| VisionFive 2 | 3.633 | 25.423 | 5.608 | 8.042 | 39% -> **76%** |

Six times the points costs 6.9 to 7.6 times the processor and 1.3 to 1.4 times the
device, on three configurations across two architectures. That is this entry's claim
stated as a measurement rather than as a mechanism: **a concave fill's cost scales
with its vertex count on the processor and with its area on the device**, and which
half a frame is paid from therefore depends on the path rather than on the renderer.
At seventy-two points the VisionFive 2 spends 25.4 ms triangulating one frame, which
is past a sixty hertz budget before the device has drawn anything -- the same order as
the 19 ms that one Berlin tile cost, now reproducible from `cargo xtask bench`.

Four things that keep this from being a case for stencil-then-cover on its own.
It is a ceiling and not a saving: the stencil trades that CPU for a second draw
and an attachment, which a tiler does not give away. Vector tile geometry carries
no curves, so flattening here is line-segment work and cheap, and a curve-heavy
path would shift the share down. A tile is tessellated once and retained, so this
is a load cost amortized over frames rather than a per-frame one -- it would
appear as a stall when a pan lands many tiles at once, not as a lower frame rate.
And these are static-musl builds, which run about fourteen per cent slower than
glibc on the workstation where both were timed; the shares are unaffected.

**Both halves are measured now, on four parts, and there is a crossover on every one.**
Probed 2026-10-01 by drawing the concave grid the other way: a fan of `(center, p[i],
p[i+1])` per star -- the geometry nonzero winding resolves in the stencil, overlapping
where the star is concave -- then a cover quad over each shape's bounds. Point counts
swept from six to a hundred and ninety-two over the same grid, so area is fixed and
only the geometry grows.

Totals, processor plus device, in milliseconds:

| points | x86-64 | | Pi 5 V3D | | Adreno 640 | | i.MX8MP A53 cpu only | |
|---|---|---|---|---|---|---|---|---|
| | tri | stc | tri | stc | tri | stc | tri | stc |
| 6 | 0.204 | 0.400 | 1.611 | 4.402 | 2.728 | 7.837 | 1.662 | 1.130 |
| 12 | 0.290 | 0.437 | 1.993 | 4.723 | 3.351 | 8.320 | 3.094 | 1.553 |
| 24 | 0.464 | 0.493 | 2.672 | 5.139 | 4.269 | 8.896 | 6.222 | 2.113 |
| 48 | 0.834 | **0.604** | 4.223 | 5.884 | 6.185 | 10.404 | 12.497 | 3.311 |
| 96 | 1.768 | **0.793** | 8.017 | **7.184** | 10.819 | 13.306 | 28.809 | 5.679 |
| 192 | 4.690 | **1.158** | 18.782 | **9.590** | 23.333 | **16.800** | 74.995 | 9.758 |

**The crossover exists on all three parts with a device half, and it moves with the
processor-to-device ratio:** between twenty-four and forty-eight points on x86-64,
between forty-eight and ninety-six on V3D, between ninety-six and a hundred and
ninety-two on an Adreno 640. Below it, triangulating is cheaper everywhere measured;
above it, the stencil shape is, by twenty-eight to seventy-five per cent.

The mechanism is the same on each: the stencil shape costs a quarter to a third of the
processor -- 2.361 ms against 15.919 at a hundred and ninety-two points on the Pi --
and two to three times the device, because a fan over a concave star rasterizes
fragments the star does not cover. Which term dominates is a property of the part.

The i.MX8MP's A53 shows the processor half alone and shows it hardest: 74.995 ms to
triangulate one frame of a hundred and sixty dense stars, against 9.758 to fan them.
Its Vulkan could not supply the other half -- the driver takes SIGSEGV on the first
timed row, exit 139, `sig=11` -- and no GLES device enumerates there, so the board
bounds the processor term and says nothing about the device one.

Three things keep this a bound rather than a verdict. The probe draws the fan as a
*colored* mesh, because the public API cannot ask for a stencil-only pass, so it
rasterizes the same fragments and additionally writes them -- the real stencil side is
cheaper by an amount this cannot measure, which moves every crossover above *down*.
The Adreno numbers were taken with twenty-eight per cent background load on a working
vehicle board and its device rows are marked noisy, so its crossover is the least
certain of the three. And the VisionFive 2 was off the network, so PowerVR -- the worst
bandwidth and the slowest in-order processor here, pulling opposite ways -- is
unmeasured.

What the probe settles is the shape of the answer: **the crossover is real, and it
belongs to vertex density and to the part rather than to the renderer.**

**And a real map never reaches it.** The point counts above are per shape, so the
question is where map geometry sits on that axis. Decoded from the tile this entry
measured -- `protomaps-berlin-14-8802-5373.mvt`, counting polygon rings out of the
command stream:

| tile | rings | median | p90 | p99 | max |
|---|---|---|---|---|---|
| protomaps berlin z14 | 1,185 | 7 | 21 | 54 | **104** |
| streets z10 | 2,109 | 4 | -- | 123 | 1,244 |
| real-world z0 | 4,875 | 2 | -- | 15 | 566 |

Half the Berlin tile's rings are under eight points and eighty-one per cent under
sixteen; seven rings of 1,185 pass sixty-four, and none passes 104. A median of seven
is where triangulating wins by sixty-three per cent on V3D, and even the
ninety-ninth percentile at fifty-four is below that part's crossover. **So for tile
geometry, triangulating is the right route on every part measured, and the stencil
would not have helped.**

That also corrects the reading of the nineteen milliseconds this entry opens with. It
is not a few dense rings; it is 1,185 sparse ones. Many cheap triangulations rather
than few expensive ones -- and stencil-then-cover would answer it with 1,185 fans and
1,185 cover draws, which is the direction that costs more on a tiler.

Two things pull the other way and neither is enough. The star the probe draws is
pessimal for the stencil route -- an inner radius of 0.4 makes its fan overdraw
heavily, where a building footprint is closer to convex and would overdraw less, moving
every crossover down. And the denser outliers are real: `streets-10` carries a
1,244-point ring, past every crossover here. But that is one ring in two thousand.

One limit on all of this: these are tiles, which are simplified per zoom by the format's
own design. Unsimplified source geometry -- a coastline, an administrative boundary --
is far denser and would sit well past every crossover. A renderer consumes tiles, so
that case arrives only if something upstream of it stops simplifying.

It also names the prerequisite for building it rather than probing it. Nonzero winding
needs a stencil that increments on front faces and decrements on back, or an invert
for even-odd. `ClipRole` has one op per role -- `INCREMENT_AND_CLAMP` and
`DECREMENT_AND_CLAMP`, single-sided -- and `Narrow`'s own documentation requires a
triangulation rather than an overlapping fan, for exactly the reason a fan would break
it: a pixel covered twice steps forward twice. So the route needs two-sided stencil
state in the backends first.

**And the triangulating side got cheaper exactly where that distribution sits.** A
single simple contour of sixteen points or fewer is now triangulated by ear clipping
rather than by lyon's sweep -- verified simple first, and sent to lyon when it is not,
so fill rules are untouched. The bench's twelve-point concave recording goes from
0.175 ms to 0.118 ms, a third off. The cap is where proving a contour simple overtakes
what the sweep costs, which `emblema-geometry`'s `ear-crossover` example puts at thirty
points on x86-64 and at twenty on this project's reference A76; eighty-one per cent of
the Berlin tile's rings are under sixteen. So the win lands on the common case, and
every crossover above moves further out of the stencil's favor rather than toward it.

**Impact.** A concave fill costs a CPU triangulation here and two draws plus a stencil
attachment upstream. Which is dearer depends on the path and the part, measured above
for two of the three devices this project benches. Fill rules are not affected -- lyon resolves non-zero and
even-odd as the stencil does, so a self-intersecting path fills the same either
way, which is why nothing in `parity.md` or the corpus shows this. The visible
consequences are elsewhere: a concave path's cost here scales with its vertex
count on the CPU rather than with its area on the GPU, and a pathological path is
a CPU problem here and a bandwidth one upstream.

The honest reading of the whole entry: the two renderers agree closely on what a
picture should look like, and this file is the record of where they do not, but
they do not agree on the most basic question of how a fill is rasterized. Nobody
should infer the C++ design from this one, which is the reason this entry leads
with the mechanism instead of the consequence.

## 19. An axis-aligned gradient is interpolated across vertices, as upstream's is

**Closed.** This renderer now has upstream's three linear-gradient paths, and the
predicate that selects the first of them. What follows is the account of the difference
and of the two prerequisites that had to land first; the route itself is
`fast_gradient_sections` and `Canvas::draw_gradient_sections`, tried before the uniform
walk exactly as `LinearGradientContents::Render` tries `CanApplyFastGradient`.

Measured on landing, against the per-fragment route over identical geometry: the pictures
agree to **one level of 255**, where the reverted attempt managed two with a mean of 0.74
-- the difference being that the dither is now on both sides.
`the_two_gradient_routes_agree` asserts it, and asserts the two really took different
routes.

**One case the route gives up, found by generating the comparison rather than writing
it.** A gradient is interpolated in *straight* color -- `dart:ui` and Skia both do, and the
fragment walk follows, interpolating the stops and premultiplying the result. A vertex
color cannot work that way: what the rasterizer interpolates is what gets multiplied in,
so the colors are premultiplied before they reach it, and premultiplying then
interpolating is not interpolating then premultiplying unless alpha is constant. Measured
at **58 of 255** on a two-stop gradient from alpha one to alpha a tenth. So the predicate
requires one alpha across the stop list, which is the ordinary case -- a wash is opaque,
and a fading one is usually a layer's opacity rather than the gradient's.

This landed with the route and was wrong for a day: the hand-written comparison used
opaque stops, and `emblema-testkit`'s `gradient_routes.rs` failed on its fourth generated
case. The same file records the other asymmetry it turned up, which is not this route's:
past `MAX_STOPS` the fragment side samples a 256-texel ramp, so where a feature is narrow
against a texel the **vertex route is the more accurate of the two** -- 3 of 255 on a spike
a pixel and a half wide, and 0 for the same spike with four stops.

Of the corpus's seventy-four scenes exactly one satisfies the strict half of the
predicate, `gradient-many-stops`, which answers a question an earlier draft of this entry
left open. Its golden is unchanged and its recorded cost went from four vertices, six
indices, one baked ramp and one texture slot to twenty vertices, thirty indices and
neither -- the ramp is what a five-stop gradient no longer needs.

**What it costs on hardware, measured 2026-10-05 on a Pi 5.** The bench's `stacked, wash`
row goes 9.804 ms to **4.519** under Vulkan and 11.107 to **4.866** on GLES, a little over
half either way. An interface frame saves an eighth of that -- `stacked interface` 4.770 to
4.377 and 5.995 to 5.525, about eight per cent -- because occlusion culling has already
removed the wash fragments the panels cover, so most of the gradient work this route would
have saved is work no longer being done. The two overlap, and the order they landed in is
why this reads small. `docs/on-a-board.md` has the method, the spread and the control row.


**What differs.** Upstream has three linear-gradient paths and this renderer has
two. `LinearGradientContents::Render` tries `CanApplyFastGradient()` *first*: if
the effect transform inverts to identity, the geometry has coverage, and the
gradient is axis-aligned with its endpoints on the covered rect's edges — start
and end sharing an x for a vertical wash, sharing a y for a horizontal one — it
takes `FastLinearGradient`, which computes no gradient in the fragment shader at
all. It divides the rect into one section per pair of stops, emits six vertices a
section carrying the two stop colors, and lets the rasterizer interpolate between
them. `fast_gradient.frag` is left applying alpha and, off GLES, a dither.

Only when that fails does upstream reach the uniform path this file's §1 is
about, and only past 256 stops the texture path. This renderer's fastest path is
that uniform walk: four stops in the paint block, evaluated per fragment, and a
sampled ramp beyond. There is no vertex-interpolated path and no predicate that
would select one.

**Why.** No reason on record, which is what distinguishes this entry from its
neighbors. It is not a device constraint — vertex color interpolation is the one
thing every target here does in fixed-function hardware — and not a semantic
difference, since the two produce the same picture up to interpolation
precision. It is a missing optimization, listed here rather than in
[`parity.md`](parity.md) because the `dart:ui` operation is built and behaves;
what is absent is a route through it.

The honest account of how it stayed absent: the symbol was already cited in this
file, in §3's evidence column, as the file that dithers under an `#ifndef`.
Something can be read for one property and not seen for another.

**Impact, and it is bounded now rather than open.** For the most ordinary gradient
in an interface — a vertical or horizontal wash behind a card or a bar — upstream
does zero per-fragment gradient work where this renderer does a four-stop walk or a
filtered texture fetch per fragment.

What that is worth was given a ceiling here from §1's measurement — the evaluation
share of the draw, on the Pi 5 1.930 ms of a 13.911 ms frame under Vulkan and 2.924 of
14.866 under GLES, so **13.9 and 19.7 per cent of a frame**.

**The ceiling was wrong in both directions**, which the measurement recorded below
shows: the wash row saves 5.285 ms under Vulkan, well past it, and an interface frame
saves 0.39, well short of it. What still stands is that four fifths of that draw is the
fill underneath, which no gradient path touches — that is why the interface figure is
small. What the argument did not account for is occlusion culling removing the covered
fill first, nor whatever makes the wash saving exceed the evaluation share.

The earlier wording here pointed at the ground's 43.1 ms of 64.0 on the VisionFive 2
as the reason to expect this to matter, which overstated it in exactly that way.

**The measurement cannot be taken from anything here as it stands**, and the
bench is the reason. Its only gradient is the ground's, `[0, 0]` to `[w, h]` —
diagonal, so not a case this path would catch even if it existed. The corpus is
the other way round: of its thirty-eight linear gradients, nine share a y --
`[8, 0]` to `[120, 0]` among them -- so axis-aligned cases are not missing there,
though none share an x, and upstream's predicate takes a vertical wash as readily
as a horizontal one. What is unchecked is whether any of the nine satisfies the
stricter half of that predicate — endpoints landing on the *covered rect's* edges
rather than anywhere along the axis — because that depends on each scene's
geometry and was not worth resolving before a path exists to select. The corpus
checks pictures in any case, and a vertex-interpolated wash is meant to produce
the same one.

**Built and reverted on 2026-10-01, and the measurement is why it is worth writing
down.** The path is about a hundred lines and needs no shader: a section's vertices
carry premultiplied stop colors and the material is a white solid under `Modulate`,
which is the identity against them, so the interpolated vertex color is the result --
the arrangement `draw_vertices` already uses for a caller's mesh.

It works. Rendered against the shader route over identical geometry -- the same
rectangle drawn as a path, which the fast branch does not see -- the pictures agree to
**2/255 worst and 0.74 mean** over 65,536 channels, on a strong ramp and on a
0.50-to-0.52 gray. On x86-64 `stacked, wash` went **1.370 ms to 0.709**, and its
recording cost to zero, since a five-stop wash no longer bakes a 256-texel ramp.

Three things stopped it, and none is the arithmetic:

- **The 2/255 is the dither, and the dither is the point.** §3 records that both
  gradient paths here dither deliberately, and a vertex-interpolated one has no shader
  to dither in. `dithering_tracks_a_gradient_better_than_rounding_does` fails on it:
  dithering measured *worse* than rounding, 0.000574 against 0.000543, because there
  was none. Closing that means a material that dithers an interpolated vertex color,
  which is a shader change rather than a route.
- **It makes `BatchDraw::occludes` unsound** -- and that turned out to be live
  already, not a consequence of this path. `draw_vertices` builds the same pairing for
  a caller's mesh: an opaque `Material::Solid` under `Modulate` with per-vertex colors
  that may be translucent. An indexed quad of them passed both `occludes` and
  `covered`, so the draw beneath was culled and the picture was wrong by 128 of 255.
  The unindexed form of the same quad is refused by `covered`, which wants four
  distinct vertices against its six, and that is what kept it latent. Fixed by giving
  `occludes` the vertex buffer, which is the interface change this entry predicted;
  entry 21 depends on that predicate, so it was worth fixing before either path
  reaches it.
- **Several tests pin the structure it changes**, beyond the two above: a recording's
  ramp count, a mask blur over a gradient, a runtime-effect filter, and every corpus
  scene's cost row. The mask blur one was a real defect in the attempt rather than a
  pinned invariant -- the fast path went straight to the batch and skipped
  `draw_masked`, so the shape drew sharp and unmasked.

So the order was: a dithering material first, then the predicate's interface, then this.
All three are done.

**One thing the second attempt found that the first did not.** The sections merge into a
single draw, and `BatchDraw::splits_safely` refused it -- `Material::is_opaque` answers no
for `VertexGradient`, because the colors are not in the material. A refused draw is never
confined by culling, so the wash under the bench's interface painted every pixel the
panels cover: `the_stacked_frame_overdraws_by_what_its_prose_claims` read 127 draws
instead of 131. `splits_safely` already walks the vertices to check their alphas, and for
this material the result *is* the vertex color, so it can answer where the material cannot.
With that, the bench's draw counts and its occluder census are unchanged by the whole
change -- which is the result worth having, since trading a per-fragment evaluation for
forty per cent more fill would not have been one.
Reverted rather than carried, because a half-landed route that silently drops dither is
worse than none.

**The dithering material.** `Material::dithers` carries the decision and
`Batch::to_uniform` writes the amplitude from it, so the shader tests only whether there
is an amplitude. The kind test it used to run -- `params.y` against the four gradient
kinds -- was the mechanism by which the reverted attempt lost its dither: a route drawing
a gradient under another kind answered no. A route now dithers by saying so.

The remaining prerequisite, before any of that: an axis-aligned rect gradient in the
bench, which `stacked, wash` now is. Then the path, whose predicate is cheap and whose
geometry is the sections upstream already describes. The paint block's
four stops do not bound it — the sections are geometry, so a vertex-interpolated
wash is not limited the way the fragment walk is.

It would not narrow §1, though, which is what an earlier draft of this paragraph
claimed. §1 is about which of two *per-fragment* evaluations a gradient past four
stops takes, and the measurement there says this renderer already takes the cheaper
one. A vertex-interpolated path sidesteps both rather than improving either, and
only for the axis-aligned rect case the predicate admits.

## 20. A blur's deviations scale per axis, and so does a backdrop blur's single number

**Closed for the pair, open for the one number, and the pair is why this entry
exists.** `dart:ui` states a deviation per axis in the caller's space, and something
has to convert the pair into device pixels. Upstream's
`GaussianBlurFilterContents` uses `ExtractScale`, which takes the lengths of the
transformed basis vectors -- one length per axis. `Layer::scaled_by` multiplied both
deviations by `max_scale_of`, the *larger* of those two, until 2026-09-30.

**What that cost, measured before it was fixed.** A layer blurred with deviations of
six and two recorded eighteen and six under `scale(2, 3)` -- and the same eighteen
and six under `scale(3, 2)`. Two transforms that transpose each other produced an
identical blur, because one number cannot tell them apart. It now records twelve and
six, and eighteen and four, which transpose as the transforms do.

By the rule in this file's opening that was never a divergence to keep: it is not a
question about how the pixels get there but about what the picture is, and two
different transforms giving one picture is not an answer to it. It was recorded
rather than fixed for one commit because no corpus scene blurred a layer under an
anisotropic scale, and the scene comes before the fix here or the change is
unmeasured.

**`Layer::backdrop_blur` was the last of it, and closing it needed no API change
after all.** This entry said it did: the field is one `f32` and `with_backdrop_blur`
takes one sigma, so the reasoning was that an anisotropic backdrop blur is not
expressible and making it so means making the field a pair. That conflated what the
caller states with what the renderer converts it to.

One number is the right thing for a caller to state -- it means a blur that is round
*in their own space*, which is what nearly every caller wants. A round blur under a
transform whose axes scale differently is an oval in device space, and the mistake was
converting it to one number of device pixels: `Layer::scaled_by` multiplied it by the
single largest factor, so a frosted panel came out round at the larger scale on both
axes while the same deviations on the layer itself stretched, and `scale(2, 3)` and
`scale(3, 2)` were again indistinguishable.

The field now stays in the caller's space and `open_layer` converts it where it becomes
an `ImageFilter::Blur`, which has two components to put the answer in. Six under
`scale(2, 3)` reaches twelve across and eighteen down, and transposing the transform
transposes the blur. Nothing between the two points reads it as a length -- its only
other uses are `> 0.0` tests asking whether a backdrop is wanted at all -- and the
public API is untouched. `a_backdrop_blur_is_converted_per_axis` pins it.

**Impact.** None against upstream, under every transform `BlurBasis` can decompose:
the layer's deviations, a dilation's radii and a backdrop blur all take the length of
each transformed basis vector, as upstream's `ExtractScale` does. What is left is the
shear and perspective fallback entry 17 records, which both filters share.

Three tests hold it, written the way entry 17's were:

- `a_blur_under_an_anisotropic_scale_converts_per_axis` asserted eighteen and six
  until the conversion landed, then failed with twelve and six and named its
  replacement, over `layer-blurred-under-anisotropic-scale`. (The scene's
  deviations are a third of that now; see below.)
- `transposing_the_scale_transposes_the_deviations` is the property the single factor
  destroyed, and is built from a `Canvas` because the two halves have to be recorded
  in one test to be compared.
- `a_backdrop_blur_is_converted_per_axis` pins the last of it, and the transposition
  as well: four and six one way, six and four the other.

The scene's deviations are small deliberately, and entry 6 is why: a deviation drives
the reduction as well as the blur, so a scene crossing a halving threshold would move
its own pass count for a second reason and leave a reader unable to tell which one
did it. Eighteen was the largest in play against a threshold a little over nineteen;
since #515 the threshold is eight and the largest in play is six.
`the_scene_does_not_reach_the_reduction_either_way` pins that, on the whole
recording's pass count rather than on the blur materials -- a halving is a pass of its
own, so counting blurs would read two either way and prove nothing.

## 21. Draws go out in painter's order here; upstream has machinery to reorder opaque ones, mostly unwired

**Why this entry is here.** [`on-a-board.md`](on-a-board.md) measured a full-screen
gradient at three quarters of a frame on V3D and then measured four fifths of *that*
to be fill rather than gradient evaluation. Fill is now the largest identified cost
in the bench's frame and no entry in this file addressed it, so the question was what
upstream does about covering a pixel more than once.

**What differs.** This renderer submits draws in the order they were recorded.
`Batch`'s own documentation states the constraint: "2D drawing is painter's-algorithm
ordered: reordering two overlapping draws changes which one ends up on top. Deciding
when a reorder is safe needs either overlap analysis or a depth buffer, and that
belongs to the layer that knows what the draws represent." Nothing above it does that
yet, and no draw here writes or tests depth.

Upstream has the pieces for it, read at tip on 2026-09-30:

- `color_source_contents.h` sets `options.depth_write_enabled = options.blend_mode ==
  BlendMode::kSrc`, under the comment "Enable depth writing for all opaque entities in
  order to allow reordering."
- `draw_order_resolver.h` separates opaque from translucent and keeps the opaque set
  "order independent, and so we render these elements in reverse painter's order so
  that they cull one another." `GetSortedDraws` also takes `opaque_skip_count` and
  `translucent_skip_count` "used for the 'clear color' optimization", which hoists
  leading full-coverage draws out of the pass entirely.
- `GeometryResult::Mode::kPreventOverdraw` turns on `depth_write_enabled` with
  `CompareFunction::kGreater`, and `Entity::GetShaderTransform` puts each element's
  depth in z, scaled by `kDepthEpsilon`, so z grows with paint order.

**But the scene-level half of that is not wired at tip, and the entry would be wrong
to imply otherwise.** A code search for `DrawOrderResolver` across `flutter/flutter`
returns its own header, its own implementation and its own unit tests, and nothing
else. The comment justifying the opaque depth writes names `EntityPass::AddEntity`,
and there is no `class EntityPass` upstream any more -- only `EntityPassTarget` and
`EntityPassClipStack`. So the reordering that would exploit those depth writes looks
either staged or left behind by a refactor. What is demonstrably live is the narrower
`kPreventOverdraw`, whose stated purpose is a stroke not painting its own pixels
twice rather than one draw occluding another.

**Why, on this side.** No reason on record beyond `Batch`'s note, which frames
reordering as a way to cut pipeline binds rather than as a way to avoid overdraw --
a smaller prize, and it is the one the comment weighs.

**The attachment is the obstacle, which took a board to find out.** This entry used to
say it was not: `emblema-hal-vulkan`'s `stencil.rs` allocates a combined
`D24_UNORM_S8_UINT` or `D32_SFLOAT_S8_UINT` image for the clip, so the depth half looked
paid for. It is not paid for here. `uses_stencil` derives the attachment from the draws,
and `stacked interface` records twelve draws with none stencilled and none scissored, so
that frame carries no such image and would be adding one.

Measured 2026-10-02 on a Pi 5, two binaries differing only in whether the pass carries the
attachment, no reordering in either: at **one sample it is free** -- 8.212 ms against
8.217 on the field row -- and at **four samples it costs four times the pass**, 4.530
against 18.51. `stacked interface` goes 16.07 to 30.20. Against a prize of 9.81 ms that is
a loss of 14.1, and x86-64 puts the same cost at 9.4 per cent, so a desktop measurement
would have waved it through. `docs/on-a-board.md` has the conditions.

**Impact, estimated rather than measured, and small for the scene that prompted it.**
In the bench's frame the only opaque draws are the gradient ground and the three
cards; both shadows and the blurred highlight are translucent and cull nothing. Three
rounded rectangles of side 216 with radius 38.88 cover 136,075 of 2,073,600 pixels,
which is 6.6 per cent of the frame. Culling that much of the ground saves about 0.68
ms of a 13.911 ms Vulkan frame -- **near five per cent**. The clear-color hoist does
not apply at all, because the ground is a gradient and a clear is one color.

**The scene arrived, and the number is forty per cent.** `stacked interface` was added
for exactly the case this entry describes, and both boards measured it: three opaque
rectangles covering 94.1 per cent of the wash beneath them, so culling it saves about
9.81 ms of a 24.509 ms frame on V3D and 40.6 of 93.966 on PowerVR -- forty and
forty-three per cent, against five on the mixed frame. Two unrelated tile
architectures, the same answer. So the earlier sentence here was right that the prize
was a property of the scene, and wrong that this repository would not measure one.

**And then the predicate found nothing to reorder, which is the real blocker.**
`BatchDraw::occludes` admits a draw that replaces every sample it touches: an opaque
`Material::Solid`, unclipped, `Src` or `SrcOver`, no color filter, `Modulate` tinting.
Those conditions are not arbitrary -- each excludes a way alpha can arrive below one
after the fact, and the analytic materials are the case it exists for, since
`RoundedRect`, `Ellipse` and `RoundedRectBlur` compute coverage in the shader and blend
it, so an opaque *color* still leaves a soft edge that a depth write would hide the
background behind. It has since come to admit one other kind: a draw that the shader
blends with a copy of what is under it, and that is written in place.

Run over both bench frames, it first admitted **nothing at all**: every rectangle in
the stacked frame -- the bar, the sidebar, the panel and all eight rows, each a plain
opaque `draw_rect` -- recorded as `Material::RoundedRect` with a radius of zero,
because that was the route a rectangle took here.

**That is no longer the state. `draw_rect` tessellates a fill, and the stacked frame is
now eleven safe occluders out of twelve draws** -- the twelfth is the gradient wash,
which is what they would be culling. The mixed frame is still zero, its cards being
*rounded* rectangles that keep the field, so the two frames now differ in kind and not
only in degree. `what_in_each_bench_frame_is_a_safe_occluder` pins both counts.

The two ways to get there were different pieces of work, and the second was taken:

- **A conservative interior.** Let an analytic shape occlude over an inset of itself --
  a pixel or two in from its edge -- leaving the boundary to blend as it does now. The
  reordering then needs each draw's geometry rather than a boolean, which is a larger
  interface than `occludes` and the reason it is not one already.
- **A tessellated route for an unrounded rectangle. Taken.** A radius of zero through
  the analytic shader was paying for a distance field that computes a constant, and a
  plain rect fill now takes a solid fill whose coverage the rasterizer decides -- which
  makes these draws occlude outright.

  **Measured 2026-09-30, and it is worth more than this entry.** Interleaving two
  binaries that differ only in that branch, the tessellated route takes 34 per cent off
  `stacked interface` on V3D, 30 on PowerVR and 35 on x86-64 -- against the 40 per cent
  of the *wash* reordering would recover, which is a slice of a frame the route change
  has already made cheaper. `docs/on-a-board.md` has the conditions and the control.

  **What it cost, measured rather than described.** The two routes antialias
  differently, and the difference is the edge of a rotated rectangle: the field gives 70
  distinct partial coverage levels across 268 edge pixels and gets the area right to
  0.0015 per cent, the tessellated route gives **3** levels -- 64, 128, 191 -- across 164
  pixels and 0.028 per cent. Both are small errors; one edge is near-continuous and the
  other has three steps.

  It is also the edge upstream gives a rectangle. `FillRectGeometry::GetPositionBuffer`,
  read at tip on 2026-10-01, emits a four-vertex triangle strip under `Mode::kNormal`,
  and there is no fragment-evaluated rectangle fill upstream at all -- so the flip
  closed a divergence rather than opening one, which is why it was not treated as a
  trade of quality for speed alone.

  So the route came first and this entry second, and the occluders arrived as a side
  effect rather than a purpose. **Nothing consumes `occludes()` yet**: the reordering is
  the piece still to build, and it now has eleven draws to work with on the frame where
  the prize was measured at forty per cent.

Antialiasing is not the obstacle it looks like *for the predicate*, and that is worth
stating because it was the first thing checked. `Canvas::pass_samples` raises the whole
pass's sample count when any draw asks for antialiasing, and no draw blends its own
coverage for it, so an opaque solid fill is binary at every sample whether the pass is
multisampled or not -- which is exactly what a depth test wants. A renderer that
antialiased by blending coverage could not do this at all.

**It is the obstacle for the attachment, and that is the bind this repository created.** A
draw is a safe occluder when the rasterizer decides its coverage, and asking the rasterizer
for coverage is what raises the pass to four samples. Before the rectangle route flip the
stacked frame was one sample and had no occluders; after it the frame has eleven and is
four samples. The property that makes reordering possible is the property that makes its
attachment unaffordable on this device, and the two arrived together.

So **the depth route is closed on a tiler and the other way out is the live one.** That is
built now, and it is not reordering at all.

**`Batch::cull_occluded` confines each draw to the pixels no later opaque draw replaces.**
Draw order is untouched, so nothing can land on top of the wrong thing. For draws `i`
before `j`, if `j` replaces every sample of a pixel then nothing `i` wrote there can reach
the frame -- including by way of something between them that blended against it, whose
result is replaced too. `occludes` is already the "replaces every sample" predicate; what
was added is where it does so, and the rectilinear subtraction that answers what is left.

Only the *occluder* needs exactly-known coverage, which is what keeps this small. The draw
being narrowed needs none: a scissor restricts any geometry whatever its shape, and the
thing worth saving here is a gradient.

Measured on a Pi 5, three runs a side, against the frame as it stood:

| row | Vulkan | GLES |
|---|---|---|
| stacked, plus panels | 13.686 ms to **4.478** | 14.977 to **5.195** |
| stacked interface | 16.074 to **5.198** | 17.304 to **6.134** |
| full frame, mixed content | 13.924 to 13.923 | -- |

Two thirds of the frame, and sixty-two frames a second to a hundred and ninety-three.
`full frame` is the control and does not move, its cards being rounded and so not occluders.

**It beats this entry's own estimate.** The 9.81 ms above was for culling the wash alone;
this takes 10.88, because the panel under the rows is hidden too and a scissor does not care
how many layers deep the covering goes.

The cost is draws -- twelve become a hundred and thirty-one -- and processor time, the
recording row going 0.016 ms to 0.036. Twenty microseconds for eleven milliseconds of fill.
The draw count was expected to be the limit on a tiler and is not: at a cap of sixteen the
frame keeps 68 draws and is *slower*, 6.975 ms against 5.198.

Most of those hundred and thirty-one were not the wash's. A draw was cut around every
occluder on the target wherever it was itself, so the eleven rectangles were cut around each
other. Since #525 a draw is cut only around the occluders lying over where its geometry
reaches, and keeps only the pieces it reaches: the frame is 40 draws, and 3.22 ms became
2.89 on a Pi 5. A hundred opaque squares apart, each its own color, were 1762 draws and are
a hundred: 6.23 ms became 1.92.

So the forty per cent this entry opened with is no longer the number to beat, and `occludes`
is still unconsumed by any reordering -- which remains unbuilt and now has little left to
win.

## 22. A gradient in a layer is dithered by where it is on the frame

**What differs.** The dither repeats every eight pixels. Upstream places it by the
fragment's position in its render target, and a layer's target starts where its content
does, so the same gradient in the same place takes another pattern when something beside it
in the layer moves. Here the pattern is placed by the frame, wherever the layer starts.

**Why.** A gradient in a layer shimmered as the layer's content moved, and a frame of which
only a part is drawn again came out up to three levels of 255 from the same frame drawn
whole, along thin lines in a gradient.

**Impact.** Two more forms of the gradient shaders, 0.84 MB in a program that embeds
them all, and a pipeline to compile for the first such gradient. A gradient outside a layer
is drawn by the shader it had. Pictures of a layer differ from upstream's by the dither, a
level or two, as they do wherever the two size a layer differently.

A layer that a matrix moves still takes its pattern along, being an image by then.
