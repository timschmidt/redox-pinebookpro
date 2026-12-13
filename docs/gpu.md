# Mali-T860 GPU on Redox: state and plan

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

## Plan for OpenGL ES through Mesa Panfrost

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
