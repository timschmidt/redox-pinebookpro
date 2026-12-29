# Mali-T860 GPU on Redox

OpenGL ES 3.1 and OpenGL 3.1 (compatibility) run on the Mali-T860 through
Mesa 24.0.8 Panfrost (`GL_RENDERER` "Mali-T860 (Panfrost)"), in Orbital
windows through EGL and SDL2.

## Done (`base/drivers/graphics/rk3399-gpud`)

- Bring-up from the device tree (`arm,mali-t860` at `0xff9a0000`):
  `aclk_gpu` from CPLL at ≤200 MHz (firmware leaves NPLL/2 = 500 MHz), soft
  reset, feature registers, L2/tiler/shader power.
- Board: Mali-T860 r2p0 (GPU_ID `0x08602000`), 4 shader cores, 1 L2 slice,
  8 address spaces, job slots `0x7`, 48-bit VA, 40-bit PA.
- MMU: Mali LPAE page tables (Linux io-pgtable-arm `ARM_MALI_LPAE`): always
  4 levels from level 0, tables `addr | 3`, leaves type 1 at every level,
  permissions in bits 6/7, outer shareable, attribute index 0, no access
  flag; `TRANSTAB = table | READ_INNER | ADRMODE_TABLE`, `MEMATTR =
  0x888d88`. Identity address mode does **not** work on r2p0 (the MMU walks
  a table at address 0: fault `0xd0`, TRANSTAB bus fault level 0).
- Job manager: Write Value jobs (job slot 1) and a fragment job (slot 0)
  that clears a render target (framebuffer descriptor + RGBA8 linear render
  target, tiler disabled, "clean pixel write" on). Polled, no interrupts.
- Power: `--park` idles the GPU bus, powers the PD_GPU domain off and gates
  the clocks (Linux `rockchip_pd_power` sequence, QoS saved and restored);
  `12_rk3399-gpud.service` does it at boot.

## The stack

| Layer | Where | What it does |
| --- | --- | --- |
| `rk3399-gpud --serve` | base `drivers/graphics/rk3399-gpud` (`src/drm.rs`, `src/mem.rs`) | `/scheme/mali/render`, a Panfrost-compatible DRM render node. Per-client GPU VM (Mali LPAE tables, one address space switched per submit), BOs as zeroed uncached pages mapped at VA 32 MiB..4 GiB, `mmap` shares the pages, `SUBMIT` runs the chain synchronously (fragment jobs on slot 0, others on slot 1, 5 s timeout then reset), syncobjs are signalled at once. The GPU powers up on first open and powers down on last close. |
| relibc | `src/header/sys_ioctl/redox/drm.rs` | forwards DRM driver ioctls `0x40`–`0x9f`, `GEM_CLOSE` and the syncobj ioctls as raw structs (`sys_call_rw`/`sys_call_wo`, the function number as metadata). |
| Mesa | `recipes/libs/mesa/redox-panfrost.patch`, `-Dgallium-drivers=swrast,panfrost` | loader/EGL device fallbacks (no `drmGetDevice2` on Redox), Panfrost fences as signalled syncobjs (no sync files), and the Redox EGL platform's hardware path: a linear back buffer that follows the Orbital window, mapped and copied into the window on swap. Without a GPU (or with `LIBGL_ALWAYS_SOFTWARE=1`) it uses swrast as before; `REDOX_GPU_RENDER_NODE` picks another node, `REDOX_EGL_TIMING=1` prints swap timings. |
| SDL2 | `recipes/libs/sdl2/redox-egl.patch` | the Orbital GL backend creates an EGL context when `/scheme/mali/render` exists (`SDL_ORBITAL_OSMESA=1` keeps OSMesa). Apps need no relinking: the `gl*` they import from libOSMesa are libglapi dispatch stubs. |
| config | `config/base.toml` | `mali` in the desktop users' schemes. |

Tests (`rk3399-gpud/tests`, cross-compiled against the Mesa stage, see the
file headers): `gltri` (GBM + surfaceless EGL, GLES2 triangle, `glReadPixels`
check), `glwin` (GLES2 in an Orbital window through EGL), `sdlgl` (legacy
immediate-mode GL through SDL2). `rk3399-gpud --client-test` checks the render
node without Mesa.

Measured on the Pinebook Pro (frames per second):

| Test | Mali-T860 | llvmpipe |
| --- | --- | --- |
| glwin 64×64 | 1518 | |
| glwin 320×240 | 485 (40 000 frames) | 166 |
| glwin 640×480 | 88–191 (copy 1.9 ms/frame; the rest varies with Orbital's compositing and the CPU clock) | |
| sdlgl 320×240 | 429 | 243 |

sdl2-gears and Neverball (800×600, desktop GL) render correctly on the GPU
from the installed image (slot A, 2026-12-13).

Limits and next steps:

- The swap copies the back buffer out of uncached memory with 64-byte NEON
  loads (2.0 ms at 640×480; memcpy took 7.1 ms), then Orbital composites
  the window (1.6–7.8 ms). Rendering straight into the window's memory
  would remove the copy.
- 300 back-to-back GL programs (each powering the GPU domain up and down)
  ran without a failure, also while 2.6 GB were pulled off the board over
  Wi-Fi at the same time. Before gpud 0ed1874d, 2 of 300 failed under that
  load: the power-up wait gave up without re-reading the status register
  after a sleep overran its 10 ms deadline.
- Until relibc b7b86b34, every program that shut EGL down (gltri, glwin)
  crashed at exit, after its last frame: Mesa's DRI driver registers an
  `atexit` handler, `eglTerminate` unloads the driver, and relibc's
  `dlclose` left the handler in place, so `exit()` jumped into unmapped
  memory. The tests above counted PASS lines, so this went unnoticed; the
  300-program run above "passed" with the same exit crash every time.
  `dlclose` now runs a library's exit handlers before unmapping it, as
  glibc does. SDL programs were not affected. The second board hang below
  came about a second after one of these exit crashes.
- Jobs run synchronously and the GPU is polled (no interrupts); one client
  at a time owns the job slots.
- No tiler heap growth on faults (the heap is allocated up front by Mesa),
  no `PRIME`/dma-buf, no sync files.
- Software-only programs linked against OSMesa directly (not through SDL)
  still render on the CPU.
- Twice on 2026-12-13 the board stopped responding (network and console)
  during GPU testing: once three minutes into an sdl2-gears run, once about
  a second after the GPU powered down following a passing `gltri`. gpud
  logged nothing unusual either time, and the NVMe Optane is known to stall
  the CPU on its own (see the PCIe notes). A 4.5-minute gears run, an
  82-second 40 000-frame glwin run and dozens of power cycles of the GPU
  domain went through without trouble. Cause unknown.

## Keeping the render node open across suspend

`rk3399-gpud` holds a [suspend inhibitor](light-sleep.md#driver-suspend-inhibitors)
through each synchronous hardware operation. A client can keep the
render file open while idle. After a change in `resume_count`, the
first register access restores the power domain and clock, resets the
GPU and compares its feature registers. The driver starts the cores
and cycle counter and forgets which client owned address space zero.
The next submission installs that client's existing page table again.
A failed restore returns an I/O error and leaves recovery pending.

The host register model in `scripts/test-bringup.sh` rejects access
through a stale mapping. It covers consecutive wakes, a failed domain
transition, changed features, a missing core, a shader power timeout
and a successful retry. It cannot exercise the physical bus.

On a trial that has already passed [timed wake](board-checks.md#one-attended-session),
run the following in one terminal with the normal render daemon active.

```sh
rk3399-gpud --client-test --wait-resume
```

Wait for `READY` after the Write Value check. From a second terminal
request the same timed sleep through the power scheme. The test waits
up to 120 seconds of awake time for the counter to change. Check the
log for `GPU restored for resume` with the new count. The process
must submit its prebuilt fragment job on the same render file and
verify all 4096 pixels. A freeze leaves the counter unchanged. Neither
the command nor the host test initiates suspend. This board test is
pending.

## Original plan for OpenGL ES through Mesa Panfrost

Mesa 24.0 (Redox fork, `recipes/libs/mesa`) contains Panfrost, including the
Midgard compiler. It talks to the kernel only through libdrm/`drmIoctl`:

| Call | Notes |
| --- | --- |
| `PANFROST_GET_PARAM` | feature registers (GPU_ID, *_PRESENT, *_FEATURES, JS_FEATURES n, THREAD_*) |
| `PANFROST_CREATE_BO` | size, flags (NOEXEC, HEAP); returns handle and GPU VA in [32 MiB, 4 GiB) |
| `PANFROST_MMAP_BO` | returns a fake offset for `mmap` on the device fd |
| `PANFROST_GET_BO_OFFSET`, `WAIT_BO`, `MADVISE` | simple |
| `PANFROST_SUBMIT` | `jc`, in-syncs, out-sync, BO handle array, `PANFROST_JD_REQ_FS` (fragment → slot 0, else slot 1) |
| `GEM_CLOSE`, `VERSION` ("panfrost") | generic DRM |
| `SYNCOBJ_CREATE/DESTROY/WAIT/RESET/SIGNAL` | fences |
| `PRIME_*`, `SYNCOBJ_*_SYNC_FILE` | display integration only |

Pieces:

1. **relibc**: `sys_ioctl/redox/drm.rs` forwards only the generic and KMS
   DRM ioctls. Driver ioctls (`0x40`–`0x9f`) must be forwarded too: flat
   structs as raw bytes (`sys_call_rw` with the function number as
   metadata), and `PANFROST_SUBMIT` / `SYNCOBJ_WAIT` with their pointed-to
   arrays copied inline (the driver cannot read the client's memory).
2. **rk3399-gpud as a scheme** (render node, e.g. `/scheme/gpu.mali`,
   `/dev/dri/renderD128` → it): per-fd GPU VM (address space + page table),
   BOs as uncached pages (physical addresses from `virttophys`), `mmap_prep`
   returning the BO's address in the daemon so the kernel shares the pages,
   job submission (first synchronously: SUBMIT returns when the chain is
   done, syncobjs are signalled at once), MMU fault and job fault reporting.
   The tiler heap (`PANFROST_BO_HEAP`) grows on page faults in Linux; here
   it can be allocated up front (capped).
3. **libdrm**: device discovery for the render node (`drmGetDevices2`,
   `drmOpenWithType`), on top of the existing Redox patch.
4. **Mesa**: `-Dgallium-drivers=swrast,panfrost` builds
   (`make r.mesa CONFIG_NAME=full` with `mesa = "source"`). First target:
   EGL surfaceless + GLES2, render a triangle, `glReadPixels`, compare.
   Then the Redox EGL platform: render with Panfrost, copy into the Orbital
   window (later: share the buffer with the display).
