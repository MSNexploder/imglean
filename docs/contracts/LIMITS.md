# Version 0.7 Resource Limits

This contract records limits version `v11`. `src/limits.rs` is authoritative;
changing a value requires a limits-version and boundary-test review.

## Hard byte and structure limits

- 128 explicit inputs per invocation.
- 64 MiB source bytes per input and 512 MiB in aggregate.
- 128 MiB per provider candidate.
- 256 MiB maximum controller-owned artifacts per active strategy worker.
- Three strategy workers maximum; two by default on machines exposing at least
  two CPUs and one by default otherwise. Thus tracked worker artifacts are
  bounded to 768 MiB at the explicit maximum.
- 64 KiB retained from each provider diagnostic stream; excess is drained and
  marked truncated.
- 32,768 pixels per dimension, 64 MiPixels, and 256 MiB decoder output storage.
- AVIF has an additional 8,192-pixel limit per dimension. The libavif
  decoder enforces the edge and area limits on the canvas before assembly.
  Bundled libaom enforces the same limits on individual AV1 frames before
  frame allocation.
- 64 MiB per PNG/WebP chunk or AVIF box, 4,096 chunks, boxes, or JPEG markers, and 16 MiB total
  ancillary payload.

Reads use inspected lengths or one-byte-over-limit detection. Arithmetic and
allocations are checked. Inputs run sequentially. Up to the selected worker
count of provider processes may run for the current input. A worker slot stays
occupied until its result has been consumed in registry order. The controller
holds at most one 128 MiB candidate per slot and one previous winner smaller
than the 64 MiB source limit. This bounds encoded candidate payloads to
192, 320, or 448 MiB for one, two, or three jobs, plus the source. Private
input verification uses an 8 KiB comparison buffer per worker. These figures
exclude decoder storage, allocation overhead, and provider address spaces.

Check mode changes only the location and lifetime of controller-owned worker
artifacts: they live in one invocation-owned platform temporary directory and
remain subject to the same per-worker and aggregate bounds.

## Elapsed-time limits

- PNG, JPEG, WebP, or AVIF validation: 5 seconds, checked around bounded parse/decode stages.
- External-provider discovery probe: 2 seconds or the remaining invocation
  time, whichever is shorter.
- Strategy-worker controller deadline: configurable from 6 through 600 seconds
  with `--timeout SECONDS`; default 60 seconds, capped by the remaining
  invocation time when each worker starts.
- OxiPNG's configured internal timeout: five seconds less than the effective
  strategy-worker deadline with a one-second floor; default 55 seconds.
- Complete invocation: 15 minutes, starting before provider discovery. The
  controller checks the deadline during discovery, before each input, before
  scheduling and validating results, before each queued strategy starts, at
  the check-mode decision, and after output verification before rename.

These are provider-configured or monitored deadlines, not real-time guarantees.
A blocking system call, scheduler delay, termination, or one bounded operation
may overshoot. ImgLean does not claim a portable hard address-space or CPU limit.

## Invocation-wide failures

An aggregate-source or invocation-time breach fails active work, prevents later
commits, cleans tracked uncommitted artifacts when possible, and reports later
inputs as not processed. Earlier published outputs remain valid.
