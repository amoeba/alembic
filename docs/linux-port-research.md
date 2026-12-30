# Linux port of the `wall` launcher — research & decision record

**Status:** Research complete, no code written. Recommendation proposed, not yet accepted.
**Date:** 2026-12-26.
**Scope:** porting the `wall` gpui launcher (added in PR #89, macOS only) to Linux.
**Audience note:** this is a new area, so this records *everything we considered, and why each option was accepted or rejected*, not just the winner.

---

## 1. The bar to clear (from the macOS code)

What `wall` does today, straight from `crates/wall/src/capture.rs` and `main.rs`:

- **(a) Per-window capture.** One capture stream per client, keyed by the client's Windows PID; a 1 s rescan adds/removes/retries streams as clients come and go.
- **(b) Works while occluded.** ScreenCaptureKit captures each window even when it's behind others or unfocused (minimized is allowed to drop). Client windows must stay open behind the launcher.
- **(c) Many clients, two frame rates.** 10+ clients at once, each stream reconfigured on the fly between **tile mode** (~10 fps, 640 px wide) and **play mode** (up to 240 fps, full size) depending on which one you're viewing.
- **(d) Frames land on the GPU, drawn zero-copy.** Capture yields a CoreVideo `CVPixelBuffer` kept on the GPU; the draw path is literally one line — `main.rs:632`, `surface(frame.buffer)`.

The `Backend` struct in `crates/wall/src/backend.rs` already abstracts "what the window needs from the outside world, so it can be faked" (there's a `--demo` backend). So the capture + frame-delivery layer is the swappable piece; the UI above it is largely portable.

Input is **not** part of this problem: `cork relay` sends Win32 window messages *inside* the Wine prefix, which is host-OS-agnostic and already works.

---

## 2. The make-or-break finding (read this first)

**Upstream gpui cannot draw an app-provided GPU texture on Linux.** The `surface()` element `wall` uses is macOS-only: `SurfaceSource` has a single variant, `Surface(CVPixelBuffer)`, gated `#[cfg(target_os = "macos")]`; on every other platform the enum is empty and `Surface::paint` draws nothing. gpui's Linux renderer (**blade**, a Vulkan abstraction) exposes **no public external-texture / DMABUF / Vulkan-external-memory import API**. (Confirmed against gpui 0.2.2 and gpui-ce 0.3.3 source; blade has an internal `external` texture hook but never drives it for user textures.)

So the single line `surface(frame.buffer)` has **no Linux equivalent in stock gpui**. Every capture approach below is downstream of solving *this* — a great capture pipeline is useless if its frames can't reach the screen. This is the first thing to de-risk.

Also note: there is **no stable upstream `gpui` on crates.io.** The `~0.3` in the PR is a community republish (`gpui-ce` / `gpui-pre` / similar). Expect to own a toolchain pin and track a moving target regardless.

### Options for the frame→gpui path

| Option | Zero-copy on Linux? | Works on stock gpui? | Verdict |
|---|---|---|---|
| **`xgpui` fork + `xgpui-gpu-interop`** — renders captured frames into GPU "slots" the compositor waits on; Linux uses Vulkan opaque-fd + timeline semaphore | **Yes** (GPU→GPU, no CPU) | No — fork lock-in | **Accept as preferred**, pending a source audit of its Linux `present()` and whether its slot model composites under our layout (z-order/clipping) |
| **CPU upload via gpui's `img` element** (`RenderImage` into the sprite atlas) | No — map-to-CPU + re-upload every frame, per tile | Yes (works today; `gpui-video-player` does this on Linux) | **Accept only as thumbnail fallback** — likely too slow for a wall of full-rate HD clients, fine for small/low-fps previews |
| **Render video outside gpui, composite ourselves** (gpui draws chrome, a separate Vulkan layer/subsurface draws frames) | Yes | N/A | **Hold** — max control & perf but fights gpui's single-scene model; most code |
| **Upstream a Linux `SurfaceSource`** via blade's existing `external` hook | Yes | Would become yes | **Reject for now** — biggest effort, uncertain acceptance; revisit as a long-term contribution |

---

## 3. Capture approaches considered

Our clients are **X11 windows** — native X11, or **Xwayland** under a Wayland session — whose XIDs the launcher owns (it spawns them). That fact drives every verdict below.

### Accepted — primary: X11 XComposite pixmap → GPU texture
`XCompositeRedirectWindow(…AUTOMATIC)` + `XCompositeNameWindowPixmap` give each window its own off-screen backing pixmap, bound to a GPU texture via `GLX_EXT_texture_from_pixmap` / EGLImage (or DRI3 → dma-buf → Vulkan for the blade path). This is exactly OBS Studio's `xcomposite-input` source.

- **(a)** per-window: yes, inherent. **(b)** occluded/unfocused: **yes, for free** — a redirected window renders to its pixmap regardless of visibility. **(c)** many + rates: yes on native X11; you pull the texture at your own cadence (10 fps tiles, 240 fps active). **(d)** GPU: zero-copy to a *GL* texture; to feed blade (Vulkan) zero-copy you need the **DRI3→dma-buf→`VK_EXT_external_memory_dma_buf`** route (more unsafe FFI, less prior art, but proven by Smithay/Firefox).
- **Lightest option:** one compositor, no extra processes, direct pixmap→texture.
- **Two real risks:** (1) under **Xwayland on a Wayland session**, the compositor throttles occluded/unfocused windows to **~1 Hz** — this breaks (b)/(c) *on Wayland sessions specifically*, and can't be fixed from the capture side; (2) some **Wine/DXVK** windows render black/frozen under XComposite. AC is DX9 → likely wined3d(GL), friendlier than DXVK, but **unverified**.
- **Verdict:** primary on **native X11**; needs the fallback below for Wayland sessions and if Wine windows misbehave.

### Accepted — fallback: gamescope headless, one instance per client
Run each client as `gamescope --backend headless -- wine acclient.exe`. Each game gets its own private micro-compositor; gamescope exposes its output as a **PipeWire DMABUF** node and has **per-instance fps caps** — `-r` (focused) and `-o` (unfocused) — which map *exactly* onto our play/tile split.

- Meets **a/b/c/d end-to-end out of the box**: per-instance = per-window; isolation makes occlusion meaningless; `-r`/`-o` give the two rates natively; DMABUF feeds the GPU path cheaply.
- **Costs/risks:** 10+ gamescope + Xwayland + PipeWire processes to supervise; needs a Vulkan GPU; reports of headless rendering "cursor only" (gamescope #1984) and PipeWire/DMABUF crashes — **must be validated with a real `acclient.exe` before committing.**
- **Verdict:** the drop-in fallback if XComposite proves unreliable for occluded Wine/DirectX windows, and the better choice on Wayland sessions (sidesteps the Xwayland 1 Hz throttle entirely).

### Accepted — helper (under either path): Wine virtual desktop
`explorer /desktop=name,WxH acclient.exe` collapses each client to one stable, fixed-size top-level window, avoiding child-window / fullscreen-exclusive / mode-switch churn that makes raw game windows hard to capture. Not a capture method itself; a stabilizer usable under any X-based path. (Watch for the Wine 9.11 `/desktop` regression — pin/test the Wine version.)

### Rejected
| Approach | Why rejected |
|---|---|
| **Wayland xdg-desktop-portal + PipeWire** (`org.freedesktop.portal.ScreenCast`) | No programmatic per-window targeting — forces a **user picker for 10+ windows** on first run; `restore_token` is single-use and persistence is buggy across compositors; can't hit 240 fps; occlusion handling is compositor-version-fragile. Since our windows are Xwayland, XComposite beats it on every axis. *Keep on the shelf only for a far-future native-Wayland client.* |
| **`ext-image-copy-capture` + `ext-foreign-toplevel`** (programmatic Wayland window capture) | The right long-term successor (can target a toplevel by handle), but **wlroots/Sway-only** today; absent on Mutter and KWin. Watch it mature. |
| **Xvfb** | Software rendering (llvmpipe), CPU readback — fails (d); unusable for a DirectX game at speed. |
| **Xephyr** | Needs a real parent display, weak GL, not truly headless. |
| **Xpra** ("screen for X") | Per-window video, but it's an **encode→network→decode** pipeline — lossy, latency, defeats zero-copy. Keep only if `wall` ever shows clients from *another machine*. |
| **cage / weston headless** | "Roll-your-own gamescope" with more moving parts; weston's remoting path is deprecated (removed in 15). No reason to pick over gamescope. |
| **scrcpy** | Android-only; reference architecture only. |

### No prior art to copy
Lutris / Bottles / Heroic don't embed or preview running game windows — `wall`'s inline live-tile UX is **novel** in the Linux launcher ecosystem. AC-under-Wine itself is well-trodden (AConLinux, Lutris setups); N clients = N independent Xwayland top-levels = N pixmaps. Borrow prefix-isolation and window-matching tricks from multiboxing tooling (ISBoxer, GW2 Linux launchers), not their rendering.

---

## 3b. Should we drop gpui for another framework?

Considered because the make-or-break (§2) is a gpui limitation. Key realization: **"native widgets" and "draw live GPU video of 10+ clients" are opposing goals** — native toolkits (GTK/Cocoa/Win32) force a CPU round-trip per frame. What `wall` needs is a GPU compositor that accepts an app-provided texture, which is what gpui already is; the gap is only that gpui's external-texture import isn't wired on Linux.

- **`rungui` — REJECTED.** Thin wrapper over native toolkits (GTK3/Win32/Cocoa), CPU-only; its only image path is `ImageData` = RGBA8 CPU pixels copied every frame (our *slow* fallback, as the only option). No wgpu/Vulkan/DMABUF/texture API; no key-event API (can't play a client inline). Also one-day-old, pre-1.0, ~18 stars, README says it was "synthesized in 3 hours on a cheap model." Wrong tool.
- **If we ever do leave gpui**, the only candidates that keep the zero-copy GPU path are GPU-first frameworks: **egui** (`register_native_texture` + paint callbacks), **iced** (`Shader` custom-primitive widget, 0.13+), **Slint** (borrowed-texture import). Each means **rewriting all of #89's UI** (sidebar/wizard/menu/layout) and dropping or dual-maintaining the working macOS build.
- **Verdict:** stay on gpui; run the §5 spike #1 (`xgpui-gpu-interop`) first. A framework switch is only worth costing out if that spike fails — and then evaluate egui/iced/Slint, never a native-widget wrapper.

## 3c. Vendoring xgpui / xgpui-gpu-interop?

Considered as a way to escape dependency churn. **License: fine** — both are Apache-2.0 (fork of Zed gpui); vendoring is permitted, obligations are just include-the-license, mark-changed-files, preserve upstream notices ("Copyright 2022–2025 Zed Industries"); no root NOTICE to propagate.

**But wholesale vendoring is the wrong lever:**
- `xgpui` is not one crate — it's a large fork *workspace* (~90K SLoC for the `gpui` crate alone; a working app also needs backend crates `xgpui-wgpu`/`xgpui-apple`/`xgpui-windows`/`xgpui-linux` and six pinned `*-gpui-unofficial` helper crates).
- `xgpui-gpu-interop` is **not standalone** — repo-relative `path` deps to those siblings. Vendoring it ⇒ vendoring the whole workspace (~2M SLoC transitive).
- Single maintainer, ~7 stars, AI-generated contributions welcome, near-weekly breaking releases, and its own docs contradict which upstream gpui it tracks. Vendoring freezes us there and loses the maintainer's upstream-sync tooling — we'd own a fork of a fork.

**What we actually want is the technique** (Vulkan opaque-fd + timeline-semaphore external-texture import wired into blade), not the fork. Ladder:
1. **Spike without vendoring:** add `xgpui` + `xgpui-gpu-interop` as ordinary crate/git deps to prove the zero-copy Linux frame path. No commitment.
2. **If it works and we want independence:** vendor a *minimal fork of upstream gpui* and port just the external-texture element onto it (= the §2 "upstream a Linux `SurfaceSource`" option), not xgpui's whole universe.
3. **Vendor xgpui wholesale only as a last resort** — spike works, we can't reproduce the technique, and can't live with the churn.

## 4. Recommended architecture

```
Capture:  XComposite pixmap  ──(primary, native X11)──┐
          gamescope headless ──(fallback / Wayland)───┤
          [Wine virtual desktop as a window stabilizer under either]
                                                       │
                                            dma-buf / DMABUF frame
                                                       │
Frame→UI: xgpui + xgpui-gpu-interop  ← preferred (zero-copy GPU slots on Linux)
          gpui `img` CPU upload      ← fallback (thumbnails only)
                                                       │
UI:       the existing `wall` gpui layout, behind the `Backend` seam
```

Also needed, lower-risk: a `cfg(target_os = "linux")` dep set in `crates/wall/Cargo.toml` (today every dep is macOS-gated, so the crate builds to nothing on Linux); scanner additions for Steam/Proton, Bottles, flatpak prefix locations (Lutris already handled); audit the `cfg(target_os = "macos")` branches in `settings.rs`/`scanner/wine.rs`; Ctrl-vs-⌘ shortcuts and app packaging.

---

## 5. Suggested order of spikes (de-risk the make-or-break first)

1. **Frame→gpui on Linux.** Get *one* GPU texture drawn in a gpui window on Linux via `xgpui` + `xgpui-gpu-interop`. Audit its Linux `present()` and confirm its slot model composites under our layout. **If this can't be made to work, reconsider the whole UI framework before anything else.**
2. **XComposite capture of one real Wine `acclient.exe` window** → GL/dma-buf texture. Confirm it isn't black/frozen (the Wine/DirectX risk), on a **native X11** session first.
3. **Wire 1 → 2:** redirected pixmap → dma-buf → xgpui slot, one live tile end-to-end.
4. **Wayland check:** confirm the Xwayland 1 Hz throttle actually bites for occluded tiles; if so, stand up the **gamescope headless** fallback and validate `acclient.exe` renders under `--backend headless` (gamescope #1984) with `-r`/`-o`.
5. Only then: scale to 10+, the tile/play rate switch, and the dep-set/scanner/packaging cleanup.

---

## 5b. Spike results

**Spike #1 — external GPU frame into gpui on Linux: DONE, PASSED (2026-12-26).** `crates/wall-linux-spike` renders an animated gradient on its own wgpu/Vulkan device and composites it into an xgpui window via `xgpui-gpu-interop`'s `EngineSurface`. Verified on this machine (AMD RX 6600, RADV/Mesa 26.1.6, Wayland/GNOME): `SurfaceStats.composited` climbs in lockstep with `presents`, `would_block=0`, no `Unsupported`. The zero-copy external-memory path (opaque-fd + timeline semaphore) works end to end. **The make-or-break risk is retired** — the Linux port is viable on xgpui + interop.

Notable facts learned:
- Stack that works: `xgpui` 9.0.1 (lib name `gpui`), `xgpui-platform` 8.0.0 (`gpui_platform::application()`; needs `x11`+`wayland` features or it runs headless), `xgpui-gpu-interop` 0.9.0 (`wgpu` feature). Linux compositor is `xgpui-wgpu`, so interop's external-memory hooks apply.
- Build in the Sesh sandbox needs two workarounds (both in the crate): redirect `CARGO_HOME` to a writable dir (the real `~/.cargo` is mounted read-only), and local dev symlinks for `libxkbcommon`/`libxkbcommon-x11` (runtime `.so.0` present, `-dev` packages absent, no root to `apt install`). Build+run: `cd crates/wall-linux-spike && CARGO_HOME=$PWD/.cargohome cargo build` then run with `WAYLAND_DISPLAY=wayland-0 XDG_RUNTIME_DIR=/run/user/1000`.
- Single-GPU constraint was not a problem here despite two AMD GPUs; the HighPerformance adapter (discrete RX 6600) matched the compositor.

**Spike #2 — XComposite capture of X11/Xwayland windows: DONE, PASSED (2026-12-26).** `crates/wall-xcomposite-spike` (x11rb, pure Rust) redirects a window with `CompositeRedirectWindow(Automatic)`, names its backing pixmap, reads it back (CPU `GetImage`) and reports non-black coverage + PNG. Verified on this machine (GNOME/Wayland, RX 6600, `DISPLAY=:0` with the mutter Xwayland xauth) against three targets:
- **glxgears** (GL) — captured correctly.
- **Wine notepad** (GDI) — 100% non-black.
- **real `acclient.exe`** (DirectX) — the login/connect screen captured non-black (18.6%). **The flagged Wine/DirectX black-window risk does NOT bite for AC** (D3D via wined3d→GL under Wine-GE). Launch needs `-h -p -a -v` args (see `libalembic/src/command_line.rs`); a writable win32 prefix was built in `/tmp` by copying the prefix minus the 1.4G game data and symlinking it back.

Both big risks are now retired. **Remaining engineering (known-feasible, not yet done):** the zero-copy GPU path — DRI3 `BufferFromPixmap` → dma-buf fd → Vulkan external-memory import → feed an `xgpui-gpu-interop` slot — instead of the CPU `GetImage` readback this spike uses. Then: occlusion behavior under Xwayland (the ~1 Hz throttle — may force the gamescope fallback), multi-window, and the actual `wall` `Backend` port.

## 5c. Linux build prerequisites (system packages)

Beyond the Rust toolchain (rustup; needs a recent stable — edition 2024, built with 1.100), building `wall` on Linux needs these **Debian/Ubuntu** dev packages, which supply the unversioned `.so` symlinks the linker wants (xgpui's X11/Wayland windowing links `libxkbcommon`):

```sh
sudo apt install libxkbcommon-dev libxkbcommon-x11-dev
```

Already present on a typical desktop (and on this machine): `libx11-dev`, `libxcb1-dev`, `libssl-dev`. **Runtime** (GPU path) needs the Vulkan loader + a driver — `libvulkan1` + `mesa-vulkan-drivers` (RADV for AMD) — already installed here.

**Deliberately NOT required** (don't install these — we use pure-Rust bindings): `libwayland-dev`, `libxcomposite-dev` / `libxdamage-dev` / `libxfixes-dev` (the capture spike speaks the X protocol directly via `x11rb`), and `libvulkan-dev` (`ash` dlopens `libvulkan.so.1` at runtime; wgpu needs no Vulkan headers). The build was confirmed to link with only the two `xkbcommon` packages added.

Sandbox-only notes (not real system deps, irrelevant to a normal build): under the Sesh sandbox, `~/.cargo` is mounted read-only so builds here redirect `CARGO_HOME` to a writable dir; and GUI runs point at the Wayland/Xwayland socket explicitly (`WAYLAND_DISPLAY=wayland-0` / `DISPLAY=:0` with the mutter Xwayland xauth).

## 6. Sources
Full source URLs are in the research threads behind this record (XComposite protocol & OBS `xcomposite-input.c`; Xwayland throttling bugs on KWin/Mutter; xdg-desktop-portal ScreenCast docs & `ext-image-copy-capture`; gamescope capture/streaming & headless bug #1984; gpui `surface.rs` macOS gate, blade-graphics README, `xgpui-gpu-interop` docs; `gpui-video-player`). Re-request the threads for the link list when writing up any spike.
